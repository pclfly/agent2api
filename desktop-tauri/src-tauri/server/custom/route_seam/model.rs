//! 路由接缝的**不落地模型**（不是生产代码，不被任何模块引用）。
//!
//! 目的：在动宿主之前，把契约里能被证明的部分固定下来 —— 候选校验、就绪门槛、
//! 失败关闭、租约获取/释放/过期。用 `rustc --test` 直接跑，不新增 Cargo 目标：
//!
//! ```text
//! rustc --edition 2021 --test custom/route_seam/model.rs -o "$TEMP/route_seam_model"
//! "$TEMP/route_seam_model"
//! ```
//!
//! 模型与宿主的分工：宿主只做本文件里的 `validate` 与 `Registry` 的两件事，
//! 候选从哪来（本地 Clash、订阅 sidecar、手工列表）完全不进入契约。
//!
//! 不做的事（故意留白，避免假保证）：
//! - 不判断节点“质量好不好”，只判断结构合法、就绪、容量与租约；
//! - 不做延迟/丢包探测（那是 sidecar 的算法）；
//! - 不决定上游 URL（目标地址永远由宿主适配器给出，sidecar 只能建议跳点）。

use std::collections::HashMap;

pub type Millis = i64;

/// 宿主侧静态策略：由配置给出，sidecar 无权修改。
#[derive(Clone, Debug, PartialEq)]
pub struct Policy {
    pub allowed_hosts: Vec<String>,
    pub min_port: u16,
    pub max_port: u16,
    pub max_ttl_ms: Millis,
    pub max_inflight_per_node: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            allowed_hosts: Vec::new(),
            min_port: 1024,
            max_port: 65535,
            max_ttl_ms: 10 * 60_000,
            max_inflight_per_node: 1,
        }
    }
}

/// sidecar 的一条建议。`generation` 用于回锁后复核（sidecar 换配置后旧值作废）。
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub node_id: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub ready: bool,
    pub generation: u64,
    /// `None` = 稳定端点，不需要租约；`Some(ms)` = 临时节点，必须在本值内释放。
    pub lease_ms: Option<Millis>,
}

/// 可选的地址范围限制。为空表示“不限制地址，只钉住第一次解析结果”。
#[derive(Clone, Debug, PartialEq)]
pub struct Cidr {
    base: std::net::IpAddr,
    len: u8,
}

impl Cidr {
    pub fn parse(text: &str) -> Option<Self> {
        let (addr, prefix) = text.split_once('/')?;
        let base: std::net::IpAddr = addr.parse().ok()?;
        let len: u8 = prefix.parse().ok()?;
        let bits = if base.is_ipv4() { 32 } else { 128 };
        (len <= bits).then_some(Self { base, len })
    }

    fn contains(&self, ip: &std::net::IpAddr) -> bool {
        match (self.base, ip) {
            (std::net::IpAddr::V4(base), std::net::IpAddr::V4(ip)) => {
                let mask = if self.len == 0 { 0 } else { u32::MAX << (32 - self.len as u32) };
                (u32::from(base) & mask) == (u32::from(*ip) & mask)
            }
            (std::net::IpAddr::V6(base), std::net::IpAddr::V6(ip)) => {
                let mask = if self.len == 0 { 0 } else { u128::MAX << (128 - self.len as u32) };
                (u128::from(base) & mask) == (u128::from(*ip) & mask)
            }
            _ => false,
        }
    }
}

/// 解析结果的固定顺序：IPv4 在前、同一族内按字节序。
/// 宿主每次挑第一个，保证同一份 DNS 答案的选择是确定的。
fn order(ip: &std::net::IpAddr) -> (u8, Vec<u8>) {
    match ip {
        std::net::IpAddr::V4(v4) => (0, v4.octets().to_vec()),
        std::net::IpAddr::V6(v6) => (1, v6.octets().to_vec()),
    }
}

/// 把一次解析的全部地址收敛成一个“钉住”的地址。
///
/// - 空结果 → 拒绝（不落回直连）；
/// - 配置了 `allowed` 时，**每一个**解析结果都必须在范围内（混合结果按拒绝处理，
///   避免攻击者用一条正常 A 记录掩护一条内网 AAAA）；
/// - 通过后按固定顺序取第一个，后续连接只用这个字面量，不再让 reqwest 重新解析。
pub fn pin(addrs: &[std::net::IpAddr], allowed: &[Cidr]) -> Result<std::net::IpAddr, &'static str> {
    if addrs.is_empty() {
        return Err("no_address");
    }
    if !allowed.is_empty() && !addrs.iter().all(|ip| allowed.iter().any(|net| net.contains(ip))) {
        return Err("address_not_allowed");
    }
    let mut sorted: Vec<std::net::IpAddr> = addrs.to_vec();
    sorted.sort_by_key(order);
    Ok(sorted[0])
}

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    Route {
        node_id: String,
        host: String,
        port: u16,
        lease: Option<String>,
    },
    /// 不路由。宿主在 fail-closed 下必须直接失败，不得回退直连。
    Deny(&'static str),
}

#[derive(Clone, Debug)]
struct Lease {
    node_id: String,
    expires_at: Millis,
}

/// 租约表 + 每节点在途计数。生产实现另需线程安全（Mutex），这里只建模。
#[derive(Default)]
pub struct Registry {
    leases: HashMap<String, Lease>,
    inflight: HashMap<String, u32>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 入站校验：结构、主机白名单、端口、就绪、租约上限。
    /// 任何一条不满足都整体拒绝，不做“降级成直连”。
    pub fn validate(proposal: &Proposal, policy: &Policy) -> Result<(), &'static str> {
        match proposal.protocol.as_str() {
            "http" | "https" | "socks5" | "socks5h" => {}
            _ => return Err("protocol"),
        }
        if proposal.port < policy.min_port || proposal.port > policy.max_port {
            return Err("port");
        }
        let host = proposal.host.trim();
        if host != proposal.host || host.is_empty() || host.len() > 253 {
            return Err("host");
        }
        if !host.is_ascii() || host.chars().any(|c| c.is_ascii_control() || c.is_whitespace()) {
            return Err("host");
        }
        // 只接受裸主机名/IP：不允许 scheme、凭证、路径、端口混写，避免拼出第二个目标。
        if host.contains("://") || host.contains('@') || host.contains('/') || host.contains(':') {
            return Err("host");
        }
        if !policy.allowed_hosts.iter().any(|allowed| allowed.eq_ignore_ascii_case(host)) {
            return Err("host_not_allowed");
        }
        if !proposal.ready {
            return Err("not_ready");
        }
        if let Some(ttl) = proposal.lease_ms {
            if ttl <= 0 || ttl > policy.max_ttl_ms {
                return Err("lease_ttl");
            }
        }
        Ok(())
    }

    /// 选一条：按 sidecar 给出的顺序取第一个合法、未排除、未满容的候选。
    /// `exclusions` 是本请求已经试过的节点（重试时不再选同一个）。
    pub fn select(
        &mut self,
        request_id: &str,
        exclusions: &[String],
        proposals: &[Proposal],
        policy: &Policy,
        now: Millis,
    ) -> Decision {
        for proposal in proposals {
            if exclusions.iter().any(|id| id == &proposal.node_id) {
                continue;
            }
            if Self::validate(proposal, policy).is_err() {
                continue;
            }
            let used = self.inflight.get(&proposal.node_id).copied().unwrap_or(0);
            if used >= policy.max_inflight_per_node {
                continue;
            }
            let lease = proposal.lease_ms.map(|ttl| {
                let id = format!("{request_id}/{}", proposal.node_id);
                self.leases.insert(id.clone(), Lease {
                    node_id: proposal.node_id.clone(),
                    expires_at: now + ttl,
                });
                id
            });
            *self.inflight.entry(proposal.node_id.clone()).or_insert(0) += 1;
            return Decision::Route {
                node_id: proposal.node_id.clone(),
                host: proposal.host.clone(),
                port: proposal.port,
                lease,
            };
        }
        Decision::Deny("no_candidate")
    }

    /// 请求终态释放：幂等，重复调用不会把计数减成负数。
    pub fn finish(&mut self, request_id: &str) -> usize {
        let ids: Vec<String> = self.leases.iter()
            .filter(|(id, _)| id.starts_with(&format!("{request_id}/")))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            if let Some(lease) = self.leases.remove(id) {
                self.release_node(&lease.node_id);
            }
        }
        ids.len()
    }

    /// 孤儿租约清理：宿主崩溃/漏调 finish 时由定时器兜底。
    pub fn sweep(&mut self, now: Millis) -> usize {
        let expired: Vec<String> = self.leases.iter()
            .filter(|(_, lease)| lease.expires_at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            if let Some(lease) = self.leases.remove(id) {
                self.release_node(&lease.node_id);
            }
        }
        expired.len()
    }

    fn release_node(&mut self, node_id: &str) {
        if let Some(count) = self.inflight.get_mut(node_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.inflight.remove(node_id);
            }
        }
    }

    pub fn inflight(&self, node_id: &str) -> u32 {
        self.inflight.get(node_id).copied().unwrap_or(0)
    }

    pub fn active_leases(&self) -> usize {
        self.leases.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Millis = 1_000_000;

    fn policy() -> Policy {
        Policy {
            allowed_hosts: vec!["node.example".into(), "10.0.0.7".into()],
            ..Policy::default()
        }
    }

    fn node(id: &str) -> Proposal {
        Proposal {
            node_id: id.into(),
            protocol: "http".into(),
            host: "node.example".into(),
            port: 7890,
            ready: true,
            generation: 1,
            lease_ms: Some(60_000),
        }
    }

    #[test]
    fn validate_rejects_non_allowlisted_and_malformed_hosts() {
        let p = policy();
        for host in [" user@node.example", "node.example:8080", "http://node.example",
            "node example", "ｎｏｄｅ.example"] {
            let mut proposal = node("n1");
            proposal.host = host.into();
            assert_eq!(Registry::validate(&proposal, &p), Err("host"), "{host}");
        }
        // 结构合法但不在白名单：必须与“格式错误”分开报，便于日志排障。
        for host in ["evil.example", "node.example.evil", "node.example."] {
            let mut proposal = node("n1");
            proposal.host = host.into();
            assert_eq!(Registry::validate(&proposal, &p), Err("host_not_allowed"), "{host}");
        }
        let mut ok = node("n1");
        ok.host = "NODE.EXAMPLE".into();
        assert!(Registry::validate(&ok, &p).is_ok());
    }

    #[test]
    fn validate_rejects_protocol_port_readiness_and_ttl() {
        let p = policy();
        let mut bad = node("n1");
        bad.protocol = "ftp".into();
        assert_eq!(Registry::validate(&bad, &p), Err("protocol"));
        let mut bad = node("n1");
        bad.port = 80;
        assert_eq!(Registry::validate(&bad, &p), Err("port"));
        let mut bad = node("n1");
        bad.ready = false;
        assert_eq!(Registry::validate(&bad, &p), Err("not_ready"));
        let mut bad = node("n1");
        bad.lease_ms = Some(0);
        assert_eq!(Registry::validate(&bad, &p), Err("lease_ttl"));
        let mut bad = node("n1");
        bad.lease_ms = Some(p.max_ttl_ms + 1);
        assert_eq!(Registry::validate(&bad, &p), Err("lease_ttl"));
        assert!(Registry::validate(&node("n1"), &p).is_ok());
    }

    #[test]
    fn deny_when_nothing_valid_never_falls_back_to_direct() {
        let mut registry = Registry::new();
        let p = policy();
        let mut stale = node("n1");
        stale.ready = false;
        let decision = registry.select("r1", &[], &[stale], &p, NOW);
        assert_eq!(decision, Decision::Deny("no_candidate"));
        assert_eq!(registry.active_leases(), 0);
        assert_eq!(registry.inflight("n1"), 0);
    }

    #[test]
    fn exclusions_skip_retried_nodes_and_pick_the_next() {
        let mut registry = Registry::new();
        let p = policy();
        let candidates = vec![node("n1"), node("n2")];
        let first = registry.select("r1", &[], &candidates, &p, NOW);
        assert!(matches!(first, Decision::Route { ref node_id, .. } if node_id == "n1"));
        let retry = registry.select("r1", &["n1".into()], &candidates, &p, NOW);
        assert!(matches!(retry, Decision::Route { ref node_id, .. } if node_id == "n2"));
        let none = registry.select("r1", &["n1".into(), "n2".into()], &candidates, &p, NOW);
        assert_eq!(none, Decision::Deny("no_candidate"));
    }

    #[test]
    fn capacity_is_per_node_not_global() {
        let mut registry = Registry::new();
        let p = Policy { max_inflight_per_node: 1, ..policy() };
        let candidates = vec![node("n1"), node("n2")];
        assert!(matches!(registry.select("r1", &[], &candidates, &p, NOW), Decision::Route { .. }));
        // n1 已满，第二个并发请求必须落到 n2，而不是共用同一个出口。
        let second = registry.select("r2", &[], &candidates, &p, NOW);
        assert!(matches!(second, Decision::Route { ref node_id, .. } if node_id == "n2"));
        let third = registry.select("r3", &[], &candidates, &p, NOW);
        assert_eq!(third, Decision::Deny("no_candidate"));
    }

    #[test]
    fn finish_releases_exactly_once_and_is_idempotent() {
        let mut registry = Registry::new();
        let p = policy();
        let decision = registry.select("r1", &[], &[node("n1")], &p, NOW);
        assert!(matches!(decision, Decision::Route { lease: Some(_), .. }));
        assert_eq!(registry.inflight("n1"), 1);
        assert_eq!(registry.finish("r1"), 1);
        assert_eq!(registry.finish("r1"), 0);
        assert_eq!(registry.inflight("n1"), 0);
        assert_eq!(registry.active_leases(), 0);
        // 释放后可以再次选到同一节点
        assert!(matches!(registry.select("r2", &[], &[node("n1")], &p, NOW), Decision::Route { .. }));
    }

    #[test]
    fn stable_node_without_lease_does_not_leak_bookkeeping() {
        let mut registry = Registry::new();
        let p = policy();
        let mut stable = node("n1");
        stable.lease_ms = None;
        let decision = registry.select("r1", &[], &[stable], &p, NOW);
        assert!(matches!(decision, Decision::Route { lease: None, .. }));
        assert_eq!(registry.active_leases(), 0);
        assert_eq!(registry.inflight("n1"), 1);
        assert_eq!(registry.finish("r1"), 0, "没有租约就没有可释放的 id");
    }

    #[test]
    fn ttl_sweep_releases_orphans_and_late_finish_does_not_go_negative() {
        let mut registry = Registry::new();
        let p = policy();
        assert!(matches!(registry.select("r1", &[], &[node("n1")], &p, NOW), Decision::Route { .. }));
        assert_eq!(registry.sweep(NOW + 59_999), 0);
        assert_eq!(registry.sweep(NOW + 60_000), 1);
        assert_eq!(registry.inflight("n1"), 0);
        assert_eq!(registry.finish("r1"), 0);
        assert_eq!(registry.inflight("n1"), 0);
    }

    #[test]
    fn selection_is_deterministic_for_the_same_input() {
        let p = policy();
        let candidates = vec![node("n1"), node("n2"), node("n3")];
        let mut a = Registry::new();
        let mut b = Registry::new();
        assert_eq!(
            a.select("r1", &[], &candidates, &p, NOW),
            b.select("r1", &[], &candidates, &p, NOW),
        );
    }

    #[test]
    fn pin_requires_resolution_and_rejects_empty_answers() {
        assert_eq!(pin(&[], &[]), Err("no_address"));
        let ip: std::net::IpAddr = "203.0.113.9".parse().unwrap();
        assert_eq!(pin(&[ip], &[]), Ok(ip));
    }

    #[test]
    fn pin_checks_every_resolved_address_against_cidrs() {
        let allowed = vec![Cidr::parse("203.0.113.0/24").unwrap()];
        let good: std::net::IpAddr = "203.0.113.9".parse().unwrap();
        let bad: std::net::IpAddr = "10.0.0.7".parse().unwrap();
        assert_eq!(pin(&[good], &allowed), Ok(good));
        assert_eq!(pin(&[bad], &allowed), Err("address_not_allowed"));
        // 混合答案必须整体拒绝：不能用一条正常记录掩护一条内网记录。
        assert_eq!(pin(&[good, bad], &allowed), Err("address_not_allowed"));
    }

    #[test]
    fn pin_keeps_families_apart_and_is_deterministic() {
        let v4: std::net::IpAddr = "203.0.113.9".parse().unwrap();
        let v6: std::net::IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(pin(&[v6, v4], &[]), Ok(v4));
        assert_eq!(pin(&[v4, v6], &[]), Ok(v4));
        let v6_only = vec![Cidr::parse("2001:db8::/32").unwrap()];
        assert_eq!(pin(&[v4], &v6_only), Err("address_not_allowed"));
        assert_eq!(pin(&[v6], &v6_only), Ok(v6));
        assert!(Cidr::parse("10.0.0.0/33").is_none());
        assert!(Cidr::parse("not-a-cidr").is_none());
    }

    #[test]
    fn invalid_first_candidate_does_not_block_a_valid_second() {
        let mut registry = Registry::new();
        let p = policy();
        let mut bad = node("bad");
        bad.host = "attacker.example".into();
        let decision = registry.select("r1", &[], &[bad, node("good")], &p, NOW);
        assert!(matches!(decision, Decision::Route { ref node_id, .. } if node_id == "good"));
    }
}