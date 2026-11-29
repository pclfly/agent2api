//! 路由接缝 v1（设计见 `docs/route-seam-design.md`）。
//!
//! 职责边界：sidecar 只给候选，本模块负责**校验、解析并钉住地址、租约记账**；
//! 目标 URL 永远由适配器给出。任何失败都返回 `Deny`，调用方必须直接失败，
//! 不得回退直连。
//!
//! 启用方式（环境变量，缺失 URL 即完全关闭、零开销）：
//! - `AGENT2API_ROUTE_SEAM_URL`：必须是指向 loopback 的 http(s) 根地址；
//! - `AGENT2API_ROUTE_SEAM_TOKEN_FILE`：0600 的单行 token 文件；
//! - `AGENT2API_ROUTE_SEAM_ALLOW_HOSTS`：逗号分隔的主机白名单（必填）；
//! - `AGENT2API_ROUTE_SEAM_ALLOW_CIDRS`：可选的地址范围（如 `10.0.0.0/8`）。

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::server::core::proxies::ResolvedProxy;
use crate::server::logging;

const URL_ENV: &str = "AGENT2API_ROUTE_SEAM_URL";
const TOKEN_ENV: &str = "AGENT2API_ROUTE_SEAM_TOKEN_FILE";
const HOSTS_ENV: &str = "AGENT2API_ROUTE_SEAM_ALLOW_HOSTS";
const CIDRS_ENV: &str = "AGENT2API_ROUTE_SEAM_ALLOW_CIDRS";
const TIMEOUT_ENV: &str = "AGENT2API_ROUTE_SEAM_TIMEOUT_MS";
const INFLIGHT_ENV: &str = "AGENT2API_ROUTE_SEAM_MAX_INFLIGHT";
const TTL_ENV: &str = "AGENT2API_ROUTE_SEAM_MAX_TTL_MS";

const BODY_LIMIT: usize = 64 * 1024;

pub(crate) enum Selection {
    /// 未配置接缝：调用方沿用原有出口逻辑。
    Disabled,
    Route(ResolvedProxy),
    /// 拒绝：调用方必须直接失败，且不得回退直连。
    Deny(&'static str),
}

pub(crate) struct Settings {
    base: reqwest::Url,
    token: String,
    allow_hosts: Vec<String>,
    allow_cidrs: Vec<Cidr>,
    timeout: Duration,
    max_ttl_ms: i64,
    max_inflight: u32,
    client: reqwest::Client,
}

#[derive(Clone, Debug, PartialEq)]
struct Cidr {
    base: IpAddr,
    len: u8,
}

impl Cidr {
    fn parse(text: &str) -> Option<Self> {
        let (addr, prefix) = text.trim().split_once('/')?;
        let base: IpAddr = addr.trim().parse().ok()?;
        let len: u8 = prefix.trim().parse().ok()?;
        let bits = if base.is_ipv4() { 32 } else { 128 };
        (len <= bits).then_some(Self { base, len })
    }

    fn contains(&self, ip: &IpAddr) -> bool {
        match (self.base, ip) {
            (IpAddr::V4(base), IpAddr::V4(ip)) => {
                let mask = if self.len == 0 { 0 } else { u32::MAX << (32 - self.len as u32) };
                (u32::from(base) & mask) == (u32::from(*ip) & mask)
            }
            (IpAddr::V6(base), IpAddr::V6(ip)) => {
                let mask = if self.len == 0 { 0 } else { u128::MAX << (128 - self.len as u32) };
                (u128::from(base) & mask) == (u128::from(*ip) & mask)
            }
            _ => false,
        }
    }
}

struct Candidate {
    node_id: String,
    protocol: String,
    host: String,
    port: u16,
    ready: bool,
    lease_ms: Option<i64>,
    /// 是否要求宿主叠加它的系统上游（官方 `chain` 语义的双跳）；第二跳永远由宿主决定。
    non_direct: bool,
    username: String,
    password: String,
}

impl Candidate {
    fn parse(value: &Value) -> Option<Self> {
        let text = |key: &str, max: usize| -> Option<String> {
            let text = value.get(key)?.as_str()?;
            (!text.is_empty() && text.len() <= max).then(|| text.to_string())
        };
        let port = value.get("port")?.as_u64()?;
        Some(Self {
            node_id: text("nodeId", 200)?,
            protocol: text("protocol", 16)?.to_ascii_lowercase(),
            host: text("host", 253)?,
            port: u16::try_from(port).ok()?,
            ready: value.get("ready")?.as_bool()?,
            lease_ms: value.get("leaseMs").and_then(Value::as_i64),
            non_direct: value.get("nonDirect").and_then(Value::as_bool).unwrap_or(false),
            username: value.get("username").and_then(Value::as_str).unwrap_or("").to_string(),
            password: value.get("password").and_then(Value::as_str).unwrap_or("").to_string(),
        })
    }
}

#[derive(Default)]
struct State {
    inflight: HashMap<String, u32>,
    leases: HashMap<String, Vec<Lease>>,
    tried: HashMap<String, HashSet<String>>,
    attempts: HashMap<String, u32>,
}

struct Lease {
    node_id: String,
    expires_at: i64,
}

impl State {
    fn sweep(&mut self, now: i64) {
        let expired: Vec<String> = self.leases.iter()
            .filter(|(_, list)| list.iter().any(|lease| lease.expires_at <= now))
            .map(|(id, _)| id.clone())
            .collect();
        for request_id in expired {
            self.release(&request_id);
        }
    }

    fn release(&mut self, request_id: &str) {
        if let Some(list) = self.leases.remove(request_id) {
            for lease in list {
                if let Some(count) = self.inflight.get_mut(&lease.node_id) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        self.inflight.remove(&lease.node_id);
                    }
                }
            }
        }
        self.tried.remove(request_id);
        self.attempts.remove(request_id);
    }

    fn begin(&mut self, request_id: &str) -> u32 {
        let attempt = self.attempts.entry(request_id.to_string()).or_insert(0);
        *attempt += 1;
        *attempt
    }

    fn tried(&self, request_id: &str) -> HashSet<String> {
        self.tried.get(request_id).cloned().unwrap_or_default()
    }

    fn acquire(&mut self, request_id: &str, candidate: &Candidate, settings: &Settings, now: i64) -> bool {
        let used = self.inflight.get(&candidate.node_id).copied().unwrap_or(0);
        if used >= settings.max_inflight {
            return false;
        }
        *self.inflight.entry(candidate.node_id.clone()).or_insert(0) += 1;
        self.tried.entry(request_id.to_string()).or_default().insert(candidate.node_id.clone());
        if let Some(ttl) = candidate.lease_ms {
            self.leases.entry(request_id.to_string()).or_default().push(Lease {
                node_id: candidate.node_id.clone(),
                expires_at: now.saturating_add(ttl),
            });
        }
        true
    }
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default())).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn enabled() -> bool {
    std::env::var(URL_ENV).map(|value| !value.trim().is_empty()).unwrap_or(false)
}

fn settings() -> Result<&'static Settings, &'static str> {
    static CACHE: OnceLock<Result<Settings, &'static str>> = OnceLock::new();
    match CACHE.get_or_init(load) {
        Ok(settings) => Ok(settings),
        Err(reason) => Err(*reason),
    }
}

fn read_token(path: &Path) -> Result<String, &'static str> {
    let metadata = std::fs::metadata(path).map_err(|_| "seam_token")?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 8192 {
        return Err("seam_token");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("seam_token_mode");
        }
    }
    let raw = std::fs::read_to_string(path).map_err(|_| "seam_token")?;
    let token = raw.trim();
    if token.is_empty() || token.len() > 8192 || token.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("seam_token");
    }
    Ok(token.to_string())
}

fn load() -> Result<Settings, &'static str> {
    let raw = std::env::var(URL_ENV).map_err(|_| "seam_url")?;
    let base = reqwest::Url::parse(raw.trim()).map_err(|_| "seam_url")?;
    if !matches!(base.scheme(), "http" | "https") || base.cannot_be_a_base()
        || base.username() != "" || base.password().is_some()
        || base.query().is_some() || base.fragment().is_some()
    {
        return Err("seam_url");
    }
    let host = base.host_str().ok_or("seam_url")?;
    if !matches!(host, "127.0.0.1" | "::1" | "localhost") || !matches!(base.path(), "" | "/") {
        return Err("seam_url");
    }
    let token_file = std::env::var(TOKEN_ENV).map_err(|_| "seam_token")?;
    let token = read_token(Path::new(&token_file))?;

    let hosts: Vec<String> = std::env::var(HOSTS_ENV).unwrap_or_default()
        .split(',').map(|item| item.trim().to_ascii_lowercase())
        .filter(|item| !item.is_empty()).collect();
    if hosts.is_empty() || hosts.iter().any(|host| host_syntax(host).is_err()) {
        return Err("seam_allowlist");
    }
    let mut allow_cidrs = Vec::new();
    for item in std::env::var(CIDRS_ENV).unwrap_or_default().split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        allow_cidrs.push(Cidr::parse(item).ok_or("seam_cidr")?);
    }
    let number = |key: &str, default: u64, min: u64, max: u64| -> Result<u64, &'static str> {
        match std::env::var(key) {
            Err(_) => Ok(default),
            Ok(text) => text.trim().parse::<u64>().ok()
                .filter(|value| (min..=max).contains(value))
                .ok_or("seam_config"),
        }
    };
    let timeout_ms = number(TIMEOUT_ENV, 500, 50, 10_000)?;
    let max_inflight = number(INFLIGHT_ENV, 1, 1, 64)? as u32;
    let max_ttl_ms = number(TTL_ENV, 600_000, 1_000, 3_600_000)? as i64;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "seam_client")?;
    Ok(Settings {
        base, token, allow_hosts: hosts, allow_cidrs,
        timeout: Duration::from_millis(timeout_ms), max_ttl_ms, max_inflight, client,
    })
}

fn host_syntax(host: &str) -> Result<(), &'static str> {
    if host.is_empty() || host.len() > 253 || !host.is_ascii()
        || host.chars().any(|c| c.is_ascii_control() || c.is_whitespace())
        || host.contains("://") || host.contains('@') || host.contains('/') || host.contains(':')
    {
        return Err("host");
    }
    Ok(())
}

fn validate(candidate: &Candidate, settings: &Settings) -> Result<(), &'static str> {
    if !matches!(candidate.protocol.as_str(), "http" | "https" | "socks5" | "socks5h") {
        return Err("protocol");
    }
    // 官方双跳只支持 HTTP / SOCKS5 作为链目标；HTTPS、SOCKS5H 只能单跳。
    if candidate.non_direct && !matches!(candidate.protocol.as_str(), "http" | "socks5") {
        return Err("protocol");
    }
    if candidate.port < 1024 {
        return Err("port");
    }
    host_syntax(&candidate.host)?;
    if !settings.allow_hosts.iter().any(|allowed| allowed.eq_ignore_ascii_case(&candidate.host)) {
        return Err("host_not_allowed");
    }
    if !candidate.ready {
        return Err("not_ready");
    }
    if let Some(ttl) = candidate.lease_ms {
        if ttl <= 0 || ttl > settings.max_ttl_ms {
            return Err("lease_ttl");
        }
    }
    if candidate.username.len() > 512 || candidate.password.len() > 512 {
        return Err("credentials");
    }
    Ok(())
}

fn order(ip: &IpAddr) -> (u8, Vec<u8>) {
    match ip {
        IpAddr::V4(v4) => (0, v4.octets().to_vec()),
        IpAddr::V6(v6) => (1, v6.octets().to_vec()),
    }
}

async fn pin(host: &str, settings: &Settings) -> Result<IpAddr, &'static str> {
    let mut addrs: Vec<IpAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => {
            let lookup = tokio::net::lookup_host((host, 0_u16));
            let list = tokio::time::timeout(settings.timeout.max(Duration::from_millis(1_000)), lookup)
                .await.map_err(|_| "dns_timeout")?.map_err(|_| "dns")?;
            list.map(|addr| addr.ip()).collect()
        }
    };
    if addrs.is_empty() {
        return Err("no_address");
    }
    if !settings.allow_cidrs.is_empty()
        && !addrs.iter().all(|ip| settings.allow_cidrs.iter().any(|net| net.contains(ip)))
    {
        return Err("address_not_allowed");
    }
    addrs.sort_by_key(order);
    Ok(addrs[0])
}

async fn post(settings: &Settings, path: &str, body: Value) -> Result<Value, &'static str> {
    let url = settings.base.join(path).map_err(|_| "seam_url")?;
    let response = settings.client.post(url)
        .header("authorization", format!("Bearer {}", settings.token))
        .header("content-type", "application/json")
        .json(&body)
        .send().await.map_err(|_| "sidecar_unreachable")?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("sidecar_status");
    }
    if !response.headers().get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"))
    {
        return Err("sidecar_content_type");
    }
    if response.content_length().is_some_and(|len| len > BODY_LIMIT as u64) {
        return Err("sidecar_large");
    }
    let bytes = response.bytes().await.map_err(|_| "sidecar_body")?;
    if bytes.len() > BODY_LIMIT {
        return Err("sidecar_large");
    }
    serde_json::from_slice(&bytes).map_err(|_| "sidecar_json")
}

fn account_ref(account_id: Option<&str>) -> String {
    let Some(id) = account_id.filter(|id| !id.is_empty()) else { return String::new() };
    let digest = Sha256::digest(id.as_bytes());
    digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) async fn select(
    request_id: &str,
    provider: &str,
    model: &str,
    account_id: Option<&str>,
) -> Selection {
    if !enabled() {
        return Selection::Disabled;
    }
    if request_id.is_empty() {
        return Selection::Deny("no_request_id");
    }
    let settings = match settings() {
        Ok(settings) => settings,
        Err(reason) => return Selection::Deny(reason),
    };
    select_with(settings, request_id, provider, model, account_id).await
}

async fn select_with(
    settings: &Settings,
    request_id: &str,
    provider: &str,
    model: &str,
    account_id: Option<&str>,
) -> Selection {
    let now = logging::now_ms();
    let (attempt, exclusions) = {
        let mut state = state();
        state.sweep(now);
        (state.begin(request_id), state.tried(request_id))
    };
    let body = json!({
        "requestId": request_id,
        "attempt": attempt,
        "exclusions": exclusions.iter().cloned().collect::<Vec<_>>(),
        "provider": provider,
        "model": model,
        "accountRef": account_ref(account_id),
    });
    let value = match post(settings, "route/select", body).await {
        Ok(value) => value,
        Err(reason) => return Selection::Deny(reason),
    };
    // 第二跳由宿主选择：sidecar 指定 front 会让“谁决定出口”变得不可审计。
    if value.get("front").is_some() || value.get("chain").is_some() {
        return Selection::Deny("sidecar_chain_unsupported");
    }
    match value.get("decision").and_then(Value::as_str) {
        Some("route") => {}
        Some("deny") => return Selection::Deny("sidecar_deny"),
        _ => return Selection::Deny("sidecar_invalid"),
    }
    let Some(candidates) = value.get("candidates").and_then(Value::as_array) else {
        return Selection::Deny("sidecar_invalid");
    };
    for raw in candidates {
        let Some(candidate) = Candidate::parse(raw) else { continue };
        if exclusions.contains(&candidate.node_id) || validate(&candidate, settings).is_err() {
            continue;
        }
        let Ok(address) = pin(&candidate.host, settings).await else { continue };
        {
            let mut state = state();
            state.sweep(logging::now_ms());
            if !state.acquire(request_id, &candidate, settings, now) {
                continue;
            }
        }
        logging::log("[RouteSeam]", &format!(
            "请求 {request_id} 第 {attempt} 次尝试选用节点 {}（{}:{}）",
            candidate.node_id, candidate.host, candidate.port,
        ));
        return Selection::Route(ResolvedProxy {
            source: "route_seam".to_string(),
            protocol: candidate.protocol,
            host: address.to_string(),
            port: Some(candidate.port),
            username: candidate.username,
            password: candidate.password,
            label: format!("route-seam:{}", candidate.node_id),
            // `non_direct` 由 sidecar 声明、宿主校验：true 时官方 `chain` 会在该节点
            // 之上再叠宿主自己的系统上游，第二跳仍是宿主配置，不接受 sidecar 指定。
            non_direct: candidate.non_direct,
        });
    }
    Selection::Deny("no_candidate")
}

/// 请求终态释放：本地记账立即清掉，远端 release 尽力而为（失败由 sidecar TTL 兜底）。
pub(crate) fn finish(request_id: &str) {
    if !enabled() || request_id.is_empty() {
        return;
    }
    finish_with(settings().ok(), request_id);
}

fn finish_with(settings: Option<&Settings>, request_id: &str) {
    let had_leases = {
        let mut state = state();
        let had = state.leases.contains_key(request_id);
        state.release(request_id);
        had
    };
    if !had_leases {
        return;
    }
    let Some(settings) = settings else { return };
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
    let base = settings.base.clone();
    let token = settings.token.clone();
    let client = settings.client.clone();
    let request_id = request_id.to_string();
    handle.spawn(async move {
        let url = match base.join("route/release") {
            Ok(url) => url,
            Err(_) => return,
        };
        let _ = client.post(url)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .json(&json!({ "requestId": request_id }))
            .send().await;
    });
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;