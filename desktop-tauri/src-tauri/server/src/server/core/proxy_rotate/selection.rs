//! Explicit request ownership and sticky selection. No task-local route/attempt state.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use serde_json::{json, Value};
use crate::server::core::{egress, proxies::{self, ProxyResolution, ResolvedProxy}, proxy_pool};
use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use crate::server::core::sub_kernel::runtime::{self, TemporaryLease};
use super::{health, is_all, configured_ids};

pub(super) const MAX_ACCOUNTS: usize = 512;
pub(super) const RECHECK: Duration = Duration::from_secs(30);
pub(super) const PREPARE_TIMEOUT: Duration = Duration::from_secs(25);
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(1);

pub(super) fn generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::SeqCst)
}
pub(super) fn fingerprint(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}
pub(super) fn front_identity(front: Option<&ResolvedProxy>) -> Option<String> {
    front.map(health::proxy_identity)
}

/// Credential-free observation; reading this never clones a runtime lease.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressNode {
    pub proxy_id: String,
    pub label: String,
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: Option<u16>,
    pub on_demand: bool,
}

#[derive(Clone)]
pub(super) struct Selected {
    pub id: String,
    pub node_identity: String,
    pub identity: String,
    pub proxy: ResolvedProxy,
    pub lease: Option<Arc<TemporaryLease>>,
    pub managed_listener: bool,
    pub generation: u64,
}
impl Selected {
    pub fn snapshot(&self) -> EgressNode {
        EgressNode {
            proxy_id: self.id.clone(), label: self.proxy.label.clone(),
            name: self.proxy.label.clone(), protocol: self.proxy.protocol.clone(),
            host: self.proxy.host.clone(), port: self.proxy.port, on_demand: self.lease.is_some(),
        }
    }
    pub fn alive(&self) -> bool { self.lease.as_ref().is_none_or(|lease| lease.alive()) }
}

/// Keep this (or a clone) until the response BODY is dropped, including non-SSE bodies.
/// `proxy` is the raw backend endpoint; the sender must apply `front` through its
/// existing chain implementation. Neither this type nor the warmer owns admission.
#[derive(Clone)]
pub struct PreparedRoute {
    pub proxy: ResolvedProxy,
    pub front: Option<ResolvedProxy>,
    pub lease: Option<Arc<TemporaryLease>>,
    pub candidate_id: String,
    /// Stable pool-node + front identity, NOT the dynamic local listener port.
    pub identity: String,
    account: String,
    origin: String,
    epoch: u64,
    generation: u64,
    health: Arc<Mutex<AttemptHealth>>,
}
impl std::fmt::Debug for PreparedRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedRoute").field("candidate_id", &self.candidate_id)
            .field("identity", &self.identity).field("temporary", &self.lease.is_some()).finish()
    }
}
#[derive(Default)]
struct AttemptHealth {
    permit: Option<Arc<health::HealthPermit>>,
    success: bool,
    failed: bool,
    blocked: bool,
}
impl PreparedRoute {
    #[cfg(test)]
    pub(crate) fn for_test(proxy: ResolvedProxy, identity: &str) -> Self {
        Self { proxy, front: None, lease: None, candidate_id: identity.into(), identity: identity.into(),
            account: format!("test-{identity}"), origin: String::new(), epoch: 0, generation: generation(),
            health: Arc::new(Mutex::new(AttemptHealth::default())) }
    }
    pub fn origin(&self) -> &str { &self.origin }
    pub fn health_allowed(&self) -> bool {
        !self.health.lock().unwrap_or_else(|e| e.into_inner()).blocked
    }
}

/// Same concrete route and lease, a new target-origin reservation. A half-open
/// reservation that cannot be acquired is marked blocked; `admit_route` MUST be
/// used before sending, and will reject it without recording a node failure.
pub fn rebind_route(route: &PreparedRoute, origin: &str) -> PreparedRoute {
    let canonical = health::canonical_origin(origin).unwrap_or_default();
    if canonical == route.origin { return route.clone(); }
    let mut result = route.clone();
    result.origin = canonical;
    result.health = attempt_health(&result.account, &result.identity, &result.origin);
    if !origin.is_empty() && result.origin.is_empty() {
        result.health.lock().unwrap_or_else(|e| e.into_inner()).blocked = true;
    }
    result
}
fn attempt_health(account: &str, identity: &str, origin: &str) -> Arc<Mutex<AttemptHealth>> {
    let permit = if origin.is_empty() { None } else { health::acquire_identity(account, identity, origin).map(Arc::new) };
    Arc::new(Mutex::new(AttemptHealth { blocked: !origin.is_empty() && permit.is_none(), permit, ..Default::default() }))
}

#[derive(Clone, Debug)]
pub enum PrepareError {
    Halted,
    Changed,
    Deadline,
    Capacity(String),
    Unavailable(String),
}
impl PrepareError {
    pub fn is_resource_wait(&self) -> bool { matches!(self, Self::Capacity(_)) }
    pub fn message(&self) -> String {
        match self {
            Self::Halted => "代理内核已手动暂停，轮询准备已停止".into(),
            Self::Changed => "账号或代理配置已变更，请重新选择账号".into(),
            Self::Deadline => "等待轮询出口准备超时（请求未发送）".into(),
            Self::Capacity(message) => format!("轮询临时出口容量繁忙（不是节点故障）：{message}"),
            Self::Unavailable(message) => format!("轮询没有可用出口：{message}"),
        }
    }
}
impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.message()) }
}
impl std::error::Error for PrepareError {}

#[derive(Default)]
pub(super) struct Cancellation {
    cancelled: std::sync::atomic::AtomicBool,
    notify: Notify,
}
impl Cancellation {
    pub fn cancel(&self) { self.cancelled.store(true, Ordering::SeqCst); self.notify.notify_waiters(); }
    pub fn cancelled(&self) -> bool { self.cancelled.load(Ordering::SeqCst) }
    pub async fn wait(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !self.cancelled() { notified.await; }
    }
}
pub(super) struct Job {
    pub id: u64,
    pub cancel: Arc<Cancellation>,
}
pub(super) struct Account {
    pub config: Value,
    pub raw_front: Option<Value>,
    pub front: Option<String>,
    pub scope_set: bool,
    pub epoch: u64,
    pub current: Option<Selected>,
    pub standby: Option<Selected>,
    pub job: Option<Job>,
    pub cursor: Option<String>,
    pub next: Instant,
    pub failures: u32,
    pub preparation: HashMap<String, (u32, Instant)>,
    pub scopes: Vec<String>,
    pub last_used: Option<Instant>,
    /// When the current/standby cache slots were last published or consumed.
    /// Idle temporary sidecars are released after `IDLE_TEMPORARY_TTL`.
    pub cached_at: Instant,
    /// Stable priority-rank starting offset: priority is the leading key, and
    /// accounts that still tie (duplicate/legacy data) are split by their
    /// rank in account-id order. A rank — not an id hash — guarantees two
    /// candidates still alternate between accounts. Auxiliary to the pool
    /// tier rotation; never alters the candidate set.
    pub seed: Option<usize>,
    /// No real request has touched this account since its warm cache was released.
    /// The scheduler must not immediately recreate sidecars for an idle account.
    pub dormant: bool,
}
impl Account {
    pub fn new(config: Value, raw_front: Option<Value>) -> Self {
        Self { config, raw_front, front: None, scope_set: false, epoch: generation(),
            current: None, standby: None, job: None, cursor: None, next: Instant::now(),
            failures: 0, preparation: HashMap::new(), scopes: Vec::new(), last_used: None,
            cached_at: Instant::now(), seed: None, dormant: false }
    }
    pub fn cancel_job(&mut self) { if let Some(job) = self.job.take() { job.cancel.cancel(); } }
    pub fn with_seed(mut self, seed: usize) -> Self { self.seed = Some(seed); self }
    pub fn touch(&mut self) { self.cached_at = Instant::now(); self.last_used = self.cached_at.into(); self.dormant = false; }
    pub fn wake(&mut self) { self.dormant = false; }
    pub fn invalidate(&mut self) {
        self.epoch = generation(); self.cancel_job(); self.current = None; self.standby = None;
        self.next = Instant::now();
    }
    pub fn observe_front(&mut self, front: Option<&ResolvedProxy>) {
        let identity = front_identity(front);
        if self.scope_set && self.front != identity { self.invalidate(); self.preparation.clear(); }
        self.front = identity; self.scope_set = true;
    }
    pub fn failed_preparation(&mut self, id: &str, now: Instant) {
        if !self.preparation.contains_key(id) && self.preparation.len() >= 1024 {
            self.preparation.retain(|_, (_, until)| *until > now);
            if self.preparation.len() >= 1024 { return; }
        }
        let (count, until) = self.preparation.entry(id.into()).or_insert((0, now));
        *count = count.saturating_add(1);
        *until = now + Duration::from_secs((1u64 << (*count).min(9)).min(300));
    }
}
impl Drop for Account { fn drop(&mut self) { self.cancel_job(); } }

#[derive(Default)]
pub(super) struct State {
    pub accounts: HashMap<String, Account>,
    pub halted: bool,
    pub stopped: bool,
    pub scheduler_cursor: Option<String>,
}
pub(super) fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}
pub(super) fn lock() -> MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|error| error.into_inner())
}
pub(super) fn changed() -> &'static Notify {
    static CHANGED: OnceLock<Notify> = OnceLock::new();
    CHANGED.get_or_init(Notify::new)
}
pub(super) fn signal() { changed().notify_waiters(); super::warm::wake(); }

pub(super) fn text<'a>(item: &'a Value, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or("")
}
pub(super) fn cold(item: &Value) -> bool {
    proxy_pool::subscription_target(item).is_some()
        && item.get("port").and_then(Value::as_u64).is_none_or(|p| p == 0 || p > 65535)
}
/// 池条目是否声明了一个常驻监听端口（仅作廉价排序线索，不证明在监听）。
/// 真实就绪由异步准备/缓存复检检查，不能在全局锁或排序比较器里 connect。
///
/// 判据与 `cold()` 互斥：`cold` 是「订阅节点且没有端口」，这里要抓的是
/// 「有端口但**不是订阅节点**」（manual / clash 直引）之外的第三类 ——
/// 订阅节点里已经有常驻监听口的那些（账号固定引用、内核已分配）。
/// 它们由主内核托管，代价远低于为冷节点现开 sidecar，所以优先用。
fn resident(item: &Value) -> bool {
    proxy_pool::subscription_target(item).is_some()
        && item.get("port").and_then(Value::as_u64).is_some_and(|port| port > 0 && port <= 65535)
}

pub(super) fn ordered(config: &Value, items: &[Value], cursor: Option<&str>) -> Vec<String> {
    ordered_for(config, items, cursor, None)
}
/// Accounts are staggered by their reconcile-assigned priority rank (see
/// `warm::reconcile`). This keeps every account from warming the same pair.
pub(super) fn ordered_for(config: &Value, items: &[Value], cursor: Option<&str>, _seed: Option<&str>) -> Vec<String> {
    ordered_for_offset(config, items, cursor, None)
}
pub(super) fn ordered_for_offset(config: &Value, items: &[Value], cursor: Option<&str>, offset: Option<usize>) -> Vec<String> {
    let configured = configured_ids(config);
    let mut candidates: Vec<_> = if is_all(config) {
        items.iter().filter(|item| proxy_pool::is_enabled(item)).collect()
    } else {
        configured.iter().filter_map(|id| items.iter().find(|item|
            text(item, "id") == id && proxy_pool::is_enabled(item))).collect()
    };
    // Stable tiers sort by preparation cost (resident < manual < cold). The
    // initial offset applies INSIDE each tier so a different per-account rank
    // picks a different node from the same tier instead of merely reordering
    // a single global list whose head still holds the same two nodes.
    let mut seen = HashSet::new();
    candidates.retain(|item| !text(item, "id").is_empty() && seen.insert(text(item, "id").to_string()));
    let start = cursor.and_then(|id| candidates.iter().position(|item| text(item, "id") == id)
        .map(|index| (index + 1) % candidates.len()));
    if let Some(start) = start.filter(|_| !candidates.is_empty()) {
        candidates.rotate_left(start);
        candidates.sort_by_key(|item| (!resident(item), cold(item)));
        return candidates.into_iter().map(|item| text(item, "id").to_string()).collect();
    }
    candidates.sort_by_key(|item| (!resident(item), cold(item)));
    let mut ordered_ids: Vec<String> = Vec::with_capacity(candidates.len());
    let mut tier_start = 0;
    while tier_start < candidates.len() {
        let mut tier_end = tier_start + 1;
        while tier_end < candidates.len()
            && (!resident(candidates[tier_end]), cold(candidates[tier_end]))
                == (!resident(candidates[tier_start]), cold(candidates[tier_start])) {
            tier_end += 1;
        }
        let tier_len = tier_end - tier_start;
        if let Some(off) = offset {
            candidates[tier_start..tier_end].rotate_left(off % tier_len);
        }
        tier_start = tier_end;
    }
    ordered_ids.extend(candidates.into_iter().map(|item| text(item, "id").to_string()));
    ordered_ids
}
pub(super) fn seed_offset(_seed: &str) -> usize { 0 }

/// Subscription identity deliberately excludes its dynamically assigned port.
/// Display/test metadata never participates; manual and Clash credential changes do.
pub(super) fn node_identity(item: &Value) -> String {
    if let Some((provider, node)) = proxy_pool::subscription_target(item) {
        // Pool entry ids are mirrors and can be replaced; the subscription node is
        // the exit. Omitting id also keeps duplicate mirrors from becoming a
        // "standby" of the exact same exit.
        return fingerprint(&json!(["subscription", provider, node]));
    }
    let resolved = proxy_pool::resolve_item(item).and_then(|p| p.resolved().cloned());
    fingerprint(&json!([text(item, "id"), text(item, "source"), text(item, "listenerUid"),
        text(item, "protocol"), text(item, "host"), item.get("port"),
        text(item, "username"), text(item, "password"), resolved.as_ref().map(health::proxy_identity)]))
}
pub(super) fn route_identity(node: &str, front: Option<&ResolvedProxy>) -> String {
    fingerprint(&json!([node, front_identity(front)]))
}
pub(super) fn matches(selected: &Selected, config: &Value, items: &[Value]) -> bool {
    ordered(config, items, None).contains(&selected.id)
        && items.iter().find(|item| text(item, "id") == selected.id)
            .is_some_and(|item| node_identity(item) == selected.node_identity
                // Temporary routes own a dynamic listener independently of the
                // mirrored permanent port. Resident routes must follow remapping.
                && (selected.lease.is_some() || proxy_pool::subscription_target(item).is_none()
                    || item.get("port").and_then(Value::as_u64) == selected.proxy.port.map(u64::from)))
}

pub fn peek(config: &Value, key: &str) -> Option<EgressNode> { peek_slot(config, key, false) }
pub fn peek_standby(config: &Value, key: &str) -> Option<EgressNode> { peek_slot(config, key, true) }
fn peek_slot(config: &Value, key: &str, standby: bool) -> Option<EgressNode> {
    let items = proxy_pool::raw_items();
    let state = lock();
    if state.halted || state.stopped { return None; }
    let account = state.accounts.get(key).filter(|a| a.config == *config)?;
    let selected = if standby { account.standby.as_ref() } else { account.current.as_ref() }?;
    (matches(selected, config, &items) && selected.alive()).then(|| selected.snapshot())
}
/// Compatibility readers may observe ready manual/fixed endpoints without selecting
/// or starting anything. Unprepared subscription candidates never block or launch.
pub(super) fn peek_proxy(config: &Value, key: &str) -> Result<ResolvedProxy, String> {
    let items = proxy_pool::raw_items();
    let mut seed: Option<usize> = None;
    {
        let state = lock();
        if let Some(account) = state.accounts.get(key).filter(|a| a.config == *config) {
            if let Some(selected) = account.current.as_ref()
                .filter(|s| matches(s, config, &items) && s.alive()) {
                return Ok(selected.proxy.clone());
            }
            seed = account.seed;
        }
    }
    for id in ordered_for_offset(config, &items, None, seed) {
        let Some(item) = items.iter().find(|item| text(item, "id") == id) else { continue };
        if !cold(item) {
            if let Ok(proxy) = proxy_pool::resolve_reference(&id) { return Ok(proxy); }
        }
    }
    Err("轮询出口等待异步准备（读取配置不会启动节点）".into())
}

pub(super) fn resolve_front(raw: Option<&Value>) -> Result<Option<ResolvedProxy>, PrepareError> {
    match proxies::resolve_account_proxy(raw) {
        Some(ProxyResolution::Resolved(proxy)) => Ok(Some(proxy)),
        Some(ProxyResolution::Failed(reason)) => Err(PrepareError::Unavailable(reason)),
        None if raw.is_some_and(|raw| !raw.is_null() && raw.get("source").and_then(Value::as_str) != Some("direct")) =>
            Err(PrepareError::Unavailable("前置代理配置不可用".into())),
        None => Ok(None),
    }
}

pub(super) async fn endpoint_ready(proxy: &ResolvedProxy) -> bool {
    let Some(port) = proxy.port.filter(|port| *port > 0) else { return false };
    let host = proxy.host.trim_start_matches('[').trim_end_matches(']');
    matches!(tokio::time::timeout(ENDPOINT_TIMEOUT, tokio::net::TcpStream::connect((host, port))).await, Ok(Ok(_)))
}

pub(super) async fn prepare_candidate(
    key: &str, item: &Value, front: Option<&ResolvedProxy>, origin: Option<&str>,
    deadline: tokio::time::Instant, background: bool,
) -> Result<Selected, PrepareError> {
    let mut unlimited = usize::MAX;
    prepare_candidate_budget(key, item, front, origin, deadline, background, &mut unlimited).await?
        .ok_or_else(|| PrepareError::Capacity("本轮临时节点准备预算已耗尽".into()))
}
pub(super) async fn prepare_candidate_budget(
    key: &str, item: &Value, front: Option<&ResolvedProxy>, origin: Option<&str>,
    deadline: tokio::time::Instant, background: bool, temporary_left: &mut usize,
) -> Result<Option<Selected>, PrepareError> {
    let id = text(item, "id").to_string();
    let node_identity = node_identity(item);
    // Null AND stale permanent subscription ports need temporary preparation.
    // Use the pool's listener-aware resolver, not merely `port.is_some()`.
    let mut resolved = proxy_pool::resolve_candidate(item).map_err(PrepareError::Unavailable)?;
    // The pool's positive probe cache may outlive a stopped resident listener.
    // Confirm its local endpoint asynchronously before deciding no sidecar is needed.
    if proxy_pool::subscription_target(item).is_some() {
        if let Some(proxy) = resolved.as_ref() {
            if !tokio::time::timeout_at(deadline, endpoint_ready(proxy)).await.unwrap_or(false) { resolved = None; }
        }
    }
    let (mut proxy, lease) = if resolved.is_none() {
        // Charge the ACTUAL temporary path, including stale numeric resident
        // ports, before joining or creating a sidecar.
        if *temporary_left == 0 { return Ok(None); }
        *temporary_left -= 1;
        let (provider, node) = proxy_pool::subscription_target(item)
            .ok_or_else(|| PrepareError::Unavailable("订阅节点归属不完整".into()))?;
        let result = if background {
            runtime::try_prepare_temporary_node(key, &provider, &node, deadline).await
        } else {
            runtime::temporary_node_for_route(key, &provider, &node, deadline).await
        };
        match result {
            Ok(lease) => (lease.proxy.clone(), Some(lease)),
            Err(error) if error.is_resource_wait() => return Err(PrepareError::Capacity(error.to_string())),
            Err(error) => return Err(PrepareError::Unavailable(error.to_string())),
        }
    } else {
        (resolved.expect("resolved candidate"), None)
    };
    egress::validate_account_route(Some(&proxy), front).map_err(PrepareError::Unavailable)?;
    if let Some(front) = front {
        let is_loopback = |host: &str| host.trim_matches(['[', ']']).parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()) || host.eq_ignore_ascii_case("localhost");
        if is_loopback(&proxy.host) && !is_loopback(&front.host) {
            return Err(PrepareError::Unavailable("远端前置代理无法访问本机第二跳监听器；不支持此拨号链".into()));
        }
    }
    // Readiness is TCP-only. In particular never probe a back proxy directly
    // when a first hop is configured, or treat HEAD success as model health.
    let _ = origin;
    let name = text(item, "name");
    if !name.is_empty() { proxy.label = name.to_string(); }
    let identity = route_identity(&node_identity, front);
    proxy.source = format!("{}:rotate:{identity}", proxy.source);
    let selected = Selected { id, node_identity, identity, proxy, lease,
        managed_listener: proxy_pool::subscription_target(item).is_some(), generation: generation() };
    if !selected_ready(&selected, front, deadline).await {
        return Err(PrepareError::Unavailable("代理 TCP 端点尚未就绪".into()));
    }
    Ok(Some(selected))
}

/// Check outside all selection/account locks. An alive sidecar process alone is
/// insufficient: its listener may have failed. For a chain only the configured
/// first hop and our own managed subscription listener can be tested directly.
pub(super) async fn selected_ready(selected: &Selected, front: Option<&ResolvedProxy>, deadline: tokio::time::Instant) -> bool {
    if !selected.alive() { return false; }
    let check = async {
        if selected.managed_listener || selected.lease.is_some() {
            if !endpoint_ready(&selected.proxy).await {
                // Only an observed backend-listener failure retires its reuse.
                // A failed first hop must never poison another account's backend.
                if let Some(lease) = &selected.lease { lease.retire(); }
                return false;
            }
            if front.is_none() { return true; }
        }
        endpoint_ready(front.unwrap_or(&selected.proxy)).await
    };
    tokio::time::timeout_at(deadline, check).await.unwrap_or(false) && selected.alive()
}

fn reserve(key: &str, account: &Account, selected: &Selected, front: Option<&ResolvedProxy>, origin: &str) -> Option<PreparedRoute> {
    let health = attempt_health(key, &selected.identity, origin);
    if health.lock().unwrap_or_else(|e| e.into_inner()).blocked { return None; }
    Some(PreparedRoute { proxy: selected.proxy.clone(), front: front.cloned(), lease: selected.lease.clone(),
        candidate_id: selected.id.clone(), identity: selected.identity.clone(), account: key.into(),
        origin: origin.into(), epoch: account.epoch, generation: selected.generation, health })
}

fn discard_unready(account: &mut Account, selected: &Selected) {
    // Never remove a newer concurrent winner. Retiring only reuse eligibility
    // leaves all already-running responses in possession of their own lease.
    if account.current.as_ref().is_some_and(|s| s.generation == selected.generation) { account.current = None; }
    if account.standby.as_ref().is_some_and(|s| s.generation == selected.generation) { account.standby = None; }
    account.cancel_job();
    account.next = Instant::now();
}
async fn cached_route(
    account_id: &str, config: &Value, epoch: u64, front: Option<&ResolvedProxy>, origin: &str,
    attempted: &HashSet<String>, deadline: tokio::time::Instant,
) -> Result<Option<PreparedRoute>, PrepareError> {
    cached_route_with_items(account_id, config, epoch, front, origin, attempted, deadline, proxy_pool::raw_items, proxy_pool::routing_revision).await
}
async fn cached_route_with_items(
    account_id: &str, config: &Value, epoch: u64, front: Option<&ResolvedProxy>, origin: &str,
    attempted: &HashSet<String>, deadline: tokio::time::Instant, items_source: impl Fn() -> Vec<Value>, pool_revision: impl Fn() -> u64,
) -> Result<Option<PreparedRoute>, PrepareError> {
    let items = items_source();
    let slots: Vec<_> = {
        let mut state = lock();
        if state.halted || state.stopped { return Err(PrepareError::Halted); }
        let account = state.accounts.get_mut(account_id)
            .filter(|a| a.epoch == epoch && a.config == *config).ok_or(PrepareError::Changed)?;
        let invalid: Vec<_> = [account.current.as_ref(), account.standby.as_ref()].into_iter().flatten()
            .filter(|s| !matches(s, config, &items) || !s.alive()).cloned().collect();
        for selected in invalid { discard_unready(account, &selected); }
        [account.current.as_ref(), account.standby.as_ref()].into_iter().flatten()
            .filter(|s| !attempted.contains(&s.id) && matches(s, config, &items) && s.alive()
                && health::available_identity(account_id, &s.identity, origin)).cloned().collect()
    };
    for selected in slots {
        // No mutex guard across readiness I/O. The subsequent epoch/instance
        // checks prevent an old completion from reviving a replaced route.
        let ready = selected_ready(&selected, front, deadline).await;
        if tokio::time::Instant::now() >= deadline { return Err(PrepareError::Deadline); }
        let publication_revision = super::warm::revision();
        super::warm::validate_request(account_id, config, front)?;
        let publication_pool_revision = pool_revision();
        let fresh = items_source();
        let mut state = lock();
        if state.halted || state.stopped { return Err(PrepareError::Halted); }
        if super::warm::revision() != publication_revision || pool_revision() != publication_pool_revision { return Err(PrepareError::Changed); }
        let account = state.accounts.get_mut(account_id)
            .filter(|a| a.epoch == epoch && a.config == *config).ok_or(PrepareError::Changed)?;
        let same = [account.current.as_ref(), account.standby.as_ref()].into_iter().flatten()
            .any(|s| s.generation == selected.generation);
        if !same { continue; }
        if !ready || !matches(&selected, config, &fresh) || !selected.alive() {
            discard_unready(account, &selected);
            continue;
        }
        if let Some(route) = reserve(account_id, account, &selected, front, origin) {
            // A valid standby can replace an unreachable/cooling/excluded primary,
            // not merely a missing one. Concurrent/late failures remain generation-guarded.
            if account.standby.as_ref().is_some_and(|s| s.generation == selected.generation) {
                account.current = account.standby.take();
                account.cancel_job(); account.next = Instant::now();
            }
            account.touch();
            drop(state); signal();
            return Ok(Some(route));
        }
    }
    Ok(None)
}

/// The caller owns `excluded` for ONE logical request and inserts every returned
/// candidate ID before sending it. Failover budgets and error policy stay upstream.
pub async fn prepare_for_request(
    account_id: &str, config: &Value, front: Option<&ResolvedProxy>, origin: &str,
    excluded: &HashSet<String>, deadline: tokio::time::Instant,
) -> Result<PreparedRoute, PrepareError> {
    let canonical = if origin.is_empty() { String::new() } else {
        health::canonical_origin(origin).ok_or_else(|| PrepareError::Unavailable("目标 origin 非法".into()))?
    };
    super::warm::validate_request(account_id, config, front)?;
    let epoch = {
        let mut state = lock();
        if state.halted || state.stopped || crate::server::core::sub_kernel::is_manually_halted() { return Err(PrepareError::Halted); }
        if !state.accounts.contains_key(account_id) && state.accounts.len() >= MAX_ACCOUNTS {
            return Err(PrepareError::Capacity("账号预热表已满".into()));
        }
        // Borrow split: compute rank first, then insert/assign.
        // Fresh account created from a live request before reconcile runs:
        // count how many existing rotation accounts sort before this id.
        // This is a cheap rank, not an id hash — two accounts cannot both
        // get rank 0, so two candidates still alternate even without reconcile.
        let rank_seed = {
            let cfg = config.clone();
            let count = state.accounts.iter()
                .filter(|(id, other)| id.as_str() < account_id && other.config == cfg)
                .count();
            if state.accounts.contains_key(account_id) {
                let existing = state.accounts.get(account_id).expect("contains_key checked");
                if existing.seed.is_some() { None } else { Some(count) }
            } else {
                Some(count)
            }
        };
        let account = state.accounts.entry(account_id.into()).or_insert_with(|| Account::new(config.clone(), None));
        if account.config != *config { return Err(PrepareError::Changed); }
        if account.seed.is_none() {
            if let Some(rank) = rank_seed { account.seed = Some(rank); }
        }
        account.observe_front(front);
        account.touch();
        if !canonical.is_empty() && !account.scopes.contains(&canonical) {
            if account.scopes.len() >= 8 { account.scopes.remove(0); }
            account.scopes.push(canonical.clone());
        }
        account.epoch
    };
    let mut attempted = excluded.clone();
    let mut first_error = None;
    loop {
        if tokio::time::Instant::now() >= deadline { return Err(PrepareError::Deadline); }
        let notified = changed().notified(); tokio::pin!(notified); notified.as_mut().enable();
        if let Some(route) = cached_route(account_id, config, epoch, front, &canonical, &attempted, deadline).await? { return Ok(route); }
        let items = proxy_pool::raw_items();
        let candidate = {
            let mut state = lock();
            if state.halted || state.stopped { return Err(PrepareError::Halted); }
            let account = state.accounts.get_mut(account_id)
                .filter(|a| a.epoch == epoch && a.config == *config).ok_or(PrepareError::Changed)?;
            let current_identity = account.current.as_ref().map(|s| s.node_identity.clone());
            ordered_for_offset(config, &items, account.cursor.as_deref(),
                account.seed).into_iter()
                .filter(|id| !attempted.contains(id))
                .filter_map(|id| items.iter().find(|item| text(item, "id") == id).cloned())
                .find(|item| {
                    let id = text(item, "id");
                    // Standby must not be another pool entry of the same underlying
                    // subscription node: replaying the same exit is not failover.
                    current_identity.as_deref() != Some(node_identity(item).as_str())
                        && account.preparation.get(id).is_none_or(|(_, until)| *until <= Instant::now())
                        && health::available_identity(account_id, &route_identity(&node_identity(item), front), &canonical)
                })
        };
        let Some(item) = candidate else {
            return Err(first_error.unwrap_or_else(|| PrepareError::Unavailable("候选已尝试、禁用或处于冷却中".into())));
        };
        let id = text(&item, "id").to_string();
        let result = tokio::time::timeout_at(deadline, prepare_candidate(
            account_id, &item, front, Some(canonical.as_str()), deadline, false,
        )).await
            .map_err(|_| PrepareError::Deadline)?;
        // Re-read actual account configuration after an asynchronous launch. A
        // cancelled/config-old request must never resurrect an obsolete winner.
        let publication_revision = super::warm::revision();
        let publication_pool_revision = proxy_pool::routing_revision();
        super::warm::validate_request(account_id, config, front)?;
        if let Err(PrepareError::Capacity(reason)) = &result {
            // No selection guard exists in this lexical scope across the await.
            // Capacity is not a failure and must not advance candidate progress.
            if super::warm::reclaim_idle_capacity(account_id) { continue; }
            first_error = Some(PrepareError::Capacity(reason.clone()));
            tokio::select! {
                _ = notified => {},
                _ = tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_millis(100))) => {},
            }
            continue;
        }
        let mut state = lock();
        if state.halted || state.stopped { return Err(PrepareError::Halted); }
        if super::warm::revision() != publication_revision { return Err(PrepareError::Changed); }
        let account = state.accounts.get_mut(account_id)
            .filter(|a| a.epoch == epoch && a.config == *config).ok_or(PrepareError::Changed)?;
        match result {
            Err(error) => {
                account.cursor = Some(id.clone()); account.failed_preparation(&id, Instant::now());
                attempted.insert(id); first_error.get_or_insert(error);
            }
            Ok(mut selected) => {
                if let Some(published) = [account.current.as_ref(), account.standby.as_ref()].into_iter().flatten()
                    .find(|s| s.id == selected.id && s.identity == selected.identity && s.alive()) {
                    selected.generation = published.generation;
                }
                account.cursor = Some(id.clone());
                let fresh = proxy_pool::raw_items();
                if proxy_pool::routing_revision() != publication_pool_revision
                    || !matches(&selected, config, &fresh) || !selected.alive() { return Err(PrepareError::Changed); }
                if account.preparation.get(&id).is_some_and(|(_, until)| *until > Instant::now())
                    || !health::available_identity(account_id, &selected.identity, &canonical) {
                    attempted.insert(id); continue;
                }
                // A concurrent request may have already published the winner. Do
                // not replace it; this request keeps the exact route it prepared.
                if account.current.is_none() {
                    account.current = Some(selected.clone()); account.cancel_job(); account.next = Instant::now();
                } else if account.current.as_ref().is_some_and(|s| s.id != selected.id
                    && s.node_identity != selected.node_identity) && account.standby.is_none() {
                    account.standby = Some(selected.clone());
                }
                if let Some(route) = reserve(account_id, account, &selected, front, &canonical) {
                    account.last_used = Some(Instant::now());
                    drop(state); signal(); return Ok(route);
                }
                attempted.insert(id);
            }
        }
    }
}

/// Transport failures retire reuse eligibility, not the process: old body leases
/// remain alive until their owners drain. HTTP statuses must not call this.
pub fn retire_failed_route(route: &PreparedRoute) {
    if let Some(lease) = &route.lease { lease.retire(); }
}

pub fn note_success(route: &PreparedRoute) {
    let state = lock();
    if route.epoch != 0 && state.accounts.get(&route.account).is_none_or(|a| a.epoch != route.epoch) { return; }
    let mut attempt = route.health.lock().unwrap_or_else(|e| e.into_inner());
    if attempt.failed || attempt.success || attempt.blocked { return; }
    attempt.success = true;
    if let Some(permit) = &attempt.permit {
        attempt.permit = health::finish_and_continue(permit, true, Duration::ZERO).1;
    }
}
/// Call only when existing smart/all_errors and the caller's retry policy say
/// this was a route failure. Capacity/config/admission errors must never reach it.
pub fn note_failure(route: &PreparedRoute, retry_after: Duration) {
    let items = proxy_pool::raw_items();
    let mut state = lock();
    if route.epoch != 0 && state.accounts.get(&route.account).is_none_or(|a| a.epoch != route.epoch) { return; }
    {
        let mut attempt = route.health.lock().unwrap_or_else(|e| e.into_inner());
        if attempt.failed || attempt.blocked { return; }
        attempt.failed = true;
        if let Some(permit) = attempt.permit.take() {
            // Reset/revision-old responses may neither restore health cooldowns
            // nor reintroduce preparation avoidance or rotate a newer winner.
            if !health::finish_and_continue(&permit, false, retry_after).0 { return; }
        }
    }
    let Some(account) = state.accounts.get_mut(&route.account).filter(|a| a.epoch == route.epoch) else { return };
    fail_selection(account, route, &items);
    drop(state); signal();
}
fn fail_selection(account: &mut Account, route: &PreparedRoute, items: &[Value]) {
    account.failed_preparation(&route.candidate_id, Instant::now());
    if account.current.as_ref().is_some_and(|s| s.generation == route.generation) {
        account.current = None;
        if let Some(standby) = account.standby.take().filter(|s| s.id != route.candidate_id
            && matches(s, &account.config, &items) && s.alive()
            && health::available_identity(&route.account, &s.identity, &route.origin)) {
            account.current = Some(standby);
        }
        account.cancel_job();
    } else if account.standby.as_ref().is_some_and(|s| s.generation == route.generation) {
        account.standby = None;
    }
    account.next = Instant::now();
}

/// Unsaved draft tests share the REAL account capacity owner but never read or
/// publish its managed sticky slots. The caller still holds route/permit to body.
pub async fn prepare_test_route(
    account_id: &str, config: &Value, front: Option<&ResolvedProxy>, origin: &str,
    excluded: &HashSet<String>, deadline: tokio::time::Instant,
) -> Result<PreparedRoute, PrepareError> {
    let canonical = if origin.is_empty() { String::new() } else {
        health::canonical_origin(origin).ok_or_else(|| PrepareError::Unavailable("目标 origin 非法".into()))?
    };
    let items = proxy_pool::raw_items();
    let account = Account::new(config.clone(), None);
    let mut error = PrepareError::Unavailable("没有启用的候选".into());
    for id in ordered(config, &items, None).into_iter().filter(|id| !excluded.contains(id)) {
        if select_halted() { return Err(PrepareError::Halted); }
        let Some(item) = items.iter().find(|item| text(item, "id") == id) else { continue };
        let selected = match tokio::time::timeout_at(deadline, prepare_candidate(
            account_id, item, front, Some(canonical.as_str()), deadline, false,
        )).await {
            Err(_) => return Err(PrepareError::Deadline),
            Ok(Err(failure)) if failure.is_resource_wait() => return Err(failure),
            Ok(Err(failure)) => { error = failure; continue; },
            Ok(Ok(selected)) => selected,
        };
        if select_halted() { return Err(PrepareError::Halted); }
        if let Some(mut route) = reserve(account_id, &account, &selected, front, &canonical) {
            route.epoch = 0; return Ok(route);
        }
    }
    Err(error)
}
fn select_halted() -> bool {
    let state = lock();
    state.halted || state.stopped || crate::server::core::sub_kernel::is_manually_halted()
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod readiness_tests;
