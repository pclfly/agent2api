//! Explicit in-memory route ownership for plugin maintenance RPCs.
//!
//! PendingCall owns the guard, including after its receiver times out or is dropped.
//! The current protocol has no parent RPC id on store callbacks. Those callbacks
//! therefore pin into the current host/generation call wave, not an invented task
//! local parent. The last operation drops every callback pin. Nothing survives an
//! idle host, and callback pins have a separate 16-route / 2-per-account bound.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

use agent2api_provider_protocol as proto;
use serde_json::Value;
use tokio::time::Instant;

use crate::server::core::proxies::ResolvedProxy;
use crate::server::core::{egress, provider_route, proxies, proxy_rotate};

const MAX_CALLBACK_ROUTES: usize = 16;
const MAX_ACCOUNT_ROUTES: usize = 2;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct RouteKey {
    account: String,
    fingerprint: String,
}

impl RouteKey {
    pub(super) fn new(account: &str, proxy: &Value, front: &Value) -> Self {
        use sha2::{Digest, Sha256};
        // Only proxy configuration is hashed. Never hash or retain account secrets.
        let bytes = serde_json::to_vec(&(proxy, front)).unwrap_or_default();
        Self {
            account: account.to_string(),
            fingerprint: format!("{:x}", Sha256::digest(bytes)),
        }
    }
}

struct Pins<R> {
    next: u64,
    active: HashSet<u64>,
    exact: HashMap<u64, (RouteKey, Arc<R>)>,
    callbacks: HashMap<RouteKey, Arc<R>>,
}

impl<R> Default for Pins<R> {
    fn default() -> Self {
        Self {
            next: 0,
            active: HashSet::new(),
            exact: HashMap::new(),
            callbacks: HashMap::new(),
        }
    }
}

struct Wave<R> {
    generation: u64,
    pins: Mutex<Pins<R>>,
    preparing: Arc<tokio::sync::Mutex<()>>,
    closed: tokio::sync::Notify,
}

pub(super) struct Operations<R = PinnedRoute> {
    wave: Mutex<Weak<Wave<R>>>,
}

impl<R> Default for Operations<R> {
    fn default() -> Self {
        Self {
            wave: Mutex::new(Weak::new()),
        }
    }
}

pub(super) struct OperationGuard<R = PinnedRoute> {
    wave: Arc<Wave<R>>,
    owner: u64,
}

struct PinScope<R> {
    wave: Weak<Wave<R>>,
    owner: Option<u64>,
}

impl<R> Clone for PinScope<R> {
    fn clone(&self) -> Self {
        Self {
            wave: self.wave.clone(),
            owner: self.owner,
        }
    }
}

impl<R> Operations<R> {
    pub(super) fn begin(&self, generation: u64) -> OperationGuard<R> {
        let mut current = self.wave.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(wave) = current
            .upgrade()
            .filter(|wave| wave.generation == generation)
        {
            let mut pins = wave.pins.lock().unwrap_or_else(|error| error.into_inner());
            if !pins.active.is_empty() {
                pins.next = pins
                    .next
                    .checked_add(1)
                    .expect("plugin operation id exhausted");
                let owner = pins.next;
                pins.active.insert(owner);
                drop(pins);
                return OperationGuard { wave, owner };
            }
        }
        // Never resurrect an idle wave: even a late callback holding an Arc
        // must not acquire ownership of the next wave's unrelated operations.
        let mut pins = Pins::default();
        pins.next = 1;
        pins.active.insert(1);
        let wave = Arc::new(Wave {
            generation,
            pins: Mutex::new(pins),
            preparing: Arc::new(tokio::sync::Mutex::new(())),
            closed: tokio::sync::Notify::new(),
        });
        *current = Arc::downgrade(&wave);
        OperationGuard { wave, owner: 1 }
    }

    fn callbacks(&self, generation: u64) -> PinScope<R> {
        let wave = self
            .wave
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .upgrade()
            .filter(|wave| wave.generation == generation);
        PinScope {
            wave: wave.as_ref().map(Arc::downgrade).unwrap_or_default(),
            owner: None,
        }
    }
}

impl<R> OperationGuard<R> {
    fn scope(&self) -> PinScope<R> {
        PinScope {
            wave: Arc::downgrade(&self.wave),
            owner: Some(self.owner),
        }
    }
}

impl<R> Drop for OperationGuard<R> {
    fn drop(&mut self) {
        let mut pins = self
            .wave
            .pins
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pins.active.remove(&self.owner);
        pins.exact.remove(&self.owner);
        if pins.active.is_empty() {
            pins.callbacks.clear();
            pins.exact.clear();
            self.wave.closed.notify_waiters();
        }
    }
}

impl<R> Wave<R> {
    async fn until_closed(&self) {
        loop {
            let closed = self.closed.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if self
                .pins
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .active
                .is_empty()
            {
                return;
            }
            closed.await;
        }
    }
}

impl<R> PinScope<R> {
    fn active(&self) -> bool {
        self.wave.upgrade().is_some_and(|wave| {
            let pins = wave.pins.lock().unwrap_or_else(|error| error.into_inner());
            !pins.active.is_empty() && self.owner.is_none_or(|owner| pins.active.contains(&owner))
        })
    }

    fn find(&self, key: &RouteKey) -> Option<Arc<R>> {
        let wave = self.wave.upgrade()?;
        let pins = wave.pins.lock().unwrap_or_else(|error| error.into_inner());
        if pins.active.is_empty()
            || self
                .owner
                .is_some_and(|owner| !pins.active.contains(&owner))
        {
            return None;
        }
        pins.callbacks.get(key).cloned().or_else(|| {
            pins.exact
                .values()
                .find(|(found, _)| found == key)
                .map(|(_, route)| route.clone())
        })
    }

    fn can_pin(pins: &Pins<R>, key: &RouteKey, owner: Option<u64>) -> bool {
        if pins.active.is_empty() || owner.is_some_and(|owner| !pins.active.contains(&owner)) {
            return false;
        }
        // Exact pins are naturally bounded by in-flight RPCs, not a global cache.
        // Only the protocol's ambiguous callback-wave cache needs a metadata cap.
        owner.is_some()
            || pins.callbacks.contains_key(key)
            || (pins.callbacks.len() < MAX_CALLBACK_ROUTES
                && pins
                    .callbacks
                    .keys()
                    .filter(|found| found.account == key.account)
                    .count()
                    < MAX_ACCOUNT_ROUTES)
    }

    fn pin(&self, key: RouteKey, route: Arc<R>) -> Result<(), proto::WireError> {
        let wave = self.wave.upgrade().ok_or_else(scope_closed)?;
        let mut pins = wave.pins.lock().unwrap_or_else(|error| error.into_inner());
        if !Self::can_pin(&pins, &key, self.owner) {
            return Err(scope_closed());
        }
        match self.owner {
            Some(owner) => {
                pins.exact.insert(owner, (key, route));
            }
            None => {
                pins.callbacks.entry(key).or_insert(route);
            }
        }
        Ok(())
    }
}

/// Opaque, explicit route scope passed by Host to the gateway implementation.
/// It contains neither an account credential nor a plugin-controlled parent id.
#[derive(Clone)]
pub struct MaintenanceScope {
    pins: PinScope<PinnedRoute>,
}

impl Default for MaintenanceScope {
    fn default() -> Self {
        Self {
            pins: PinScope {
                wave: Weak::new(),
                owner: None,
            },
        }
    }
}

impl Operations {
    pub(super) fn callback_scope(&self, generation: u64) -> MaintenanceScope {
        MaintenanceScope {
            pins: self.callbacks(generation),
        }
    }
}

impl OperationGuard {
    pub(super) fn maintenance_scope(&self) -> MaintenanceScope {
        MaintenanceScope { pins: self.scope() }
    }
}

/// Only routing material is retained; never keep the projected account / secret.
pub(super) struct PinnedRoute {
    effective: Option<ResolvedProxy>,
    // Keep the entire prepared reservation, not just its local listener address.
    // Its lease must outlive the RPC's terminal frame, not merely store.get.
    _prepared: Option<proxy_rotate::PreparedRoute>,
}

impl PinnedRoute {
    pub(super) fn requires_owner(&self) -> bool {
        self._prepared.is_some()
    }

    pub(super) fn wire(&self) -> Result<Value, proto::WireError> {
        let Some(proxy) = self.effective.as_ref() else {
            return Ok(Value::Null);
        };
        // Reuse the existing endpoint serialization, then strip host-internal
        // fields by crossing the protocol's WireProxy allowlist.
        let value = proxies::ProxyResolution::Resolved(proxy.clone()).to_json();
        let wire: proto::WireProxy =
            serde_json::from_value(value).map_err(|_| route_error("代理序列化失败"))?;
        serde_json::to_value(wire).map_err(|_| route_error("代理序列化失败"))
    }

    pub(super) fn store_proxy(&self) -> Result<Value, proto::WireError> {
        match &self.effective {
            Some(_) => Ok(serde_json::json!({ "state": "resolved", "proxy": self.wire()? })),
            None => Ok(serde_json::json!({ "state": "static", "config": { "source": "direct" } })),
        }
    }
}

pub(super) fn route_error(message: impl Into<String>) -> proto::WireError {
    proto::WireError::with_code(message, proto::WireError::LOCAL_PRECONDITION)
}

fn scope_closed() -> proto::WireError {
    route_error("插件维护调用已结束或回调出口容量繁忙，未发送网络请求")
}

pub(super) fn config_of(value: &Value) -> &Value {
    value
        .get("config")
        .filter(|value| value.is_object())
        .unwrap_or(value)
}

fn fixed_proxy(config: &Value, front: bool) -> Result<Option<ResolvedProxy>, proto::WireError> {
    if config.is_null()
        || config.as_str() == Some("")
        || config.get("source").and_then(Value::as_str) == Some("direct")
    {
        return Ok(None);
    }
    if proxies::is_rotate_config(config) {
        return Err(route_error(if front {
            "frontProxy 不支持轮询"
        } else {
            "轮询出口需要异步准备"
        }));
    }
    let normalized = proxies::normalize_account_proxy(config)
        .map_err(|error| route_error(error.message))?
        .ok_or_else(|| route_error("已配置的代理没有可用出口"))?;
    match proxies::resolve_account_proxy(Some(&normalized)) {
        Some(proxies::ProxyResolution::Resolved(proxy)) => {
            egress::validate_account_route(Some(&proxy), None).map_err(route_error)?;
            Ok(Some(proxy))
        }
        Some(proxies::ProxyResolution::Failed(reason)) => Err(route_error(reason)),
        None => Err(route_error("已配置的代理没有可用出口")),
    }
}

impl MaintenanceScope {
    /// store.list may reuse a route already owned by this wave, but must not
    /// prewarm every enabled account just because a plugin enumerated its store.
    pub(super) async fn route(
        &self,
        account: &str,
        proxy: &Value,
        front: &Value,
        deadline: Instant,
        allow_prepare: bool,
    ) -> Result<Arc<PinnedRoute>, proto::WireError> {
        let proxy = config_of(proxy);
        let front = config_of(front);
        let resolved_front = fixed_proxy(front, true)?;
        if !proxies::is_rotate_config(proxy) {
            let effective = provider_route::chain(fixed_proxy(proxy, false)?, resolved_front)
                .map_err(|error| route_error(error.message))?;
            return Ok(Arc::new(PinnedRoute {
                effective,
                _prepared: None,
            }));
        }
        // Validate the raw rotate shape without changing the warm selection key.
        proxies::normalize_account_proxy(proxy).map_err(|error| route_error(error.message))?;
        let key = RouteKey::new(account, proxy, front);
        if let Some(route) = self.pins.find(&key) {
            self.pins.pin(key, route.clone())?;
            return Ok(route);
        }
        if !allow_prepare {
            return Err(route_error("轮询出口尚未由维护操作准备，请按账号读取"));
        }
        let wave = self.pins.wave.upgrade().ok_or_else(scope_closed)?;
        let _preparing = tokio::select! {
            biased;
            _ = wave.until_closed() => return Err(scope_closed()),
            result = tokio::time::timeout_at(deadline, wave.preparing.clone().lock_owned()) => {
                result.map_err(|_| route_error("等待维护出口准备超时"))?
            }
        };
        if let Some(route) = self.pins.find(&key) {
            self.pins.pin(key, route.clone())?;
            return Ok(route);
        }
        {
            let pins = wave.pins.lock().unwrap_or_else(|error| error.into_inner());
            if !PinScope::can_pin(&pins, &key, self.pins.owner) {
                return Err(scope_closed());
            }
        }
        // No trusted target origin is available on the store protocol. Empty
        // origin requests endpoint readiness only, never upstream health credit.
        let excluded = HashSet::new();
        let prepared = tokio::select! {
            biased;
            _ = wave.until_closed() => return Err(scope_closed()),
            result = proxy_rotate::prepare_for_request(account, proxy, resolved_front.as_ref(), "", &excluded, deadline) => {
                result.map_err(|error| route_error(error.message()))?
            }
        };
        let effective = provider_route::chain(Some(prepared.proxy.clone()), prepared.front.clone())
            .map_err(|error| route_error(error.message))?;
        let route = Arc::new(PinnedRoute {
            effective,
            _prepared: Some(prepared),
        });
        self.pins.pin(key, route.clone())?;
        Ok(route)
    }

    pub(super) fn active(&self) -> bool {
        self.pins.active()
    }
}

/// A preflight cancelled before any write has no plugin-side work to retain.
/// Once writing starts, the ordinary PendingCall terminal cleanup takes over.
pub(super) struct UnsentCall<'a> {
    host: &'a super::Host,
    id: Option<i64>,
}
impl<'a> UnsentCall<'a> {
    pub(super) fn new(host: &'a super::Host, id: i64) -> Self {
        Self { host, id: Some(id) }
    }
    pub(super) fn sent(&mut self) {
        self.id = None;
    }
}
impl Drop for UnsentCall<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            if let Ok(mut pending) = self.host.pending.lock() {
                pending.remove(&id);
            }
        }
    }
}

pub(super) fn prepares_account(method: &str, params: &Value) -> bool {
    if params.get("proxy_override").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    matches!(
        method,
        proto::methods::gateway::ADMIN_ACTION
            | proto::methods::gateway::TOKEN_ENSURE
            | proto::methods::gateway::TOKEN_REFRESH
            | proto::methods::gateway::MODELS_REFRESH
            | proto::methods::gateway::USAGE_QUERY
            | proto::methods::gateway::CHECKIN_CLAIM
            | proto::methods::gateway::CLAIM
            | proto::methods::gateway::CLAIM_STATUS
    ) && params
        .get("account")
        .and_then(Value::as_str)
        .is_some_and(|account| !account.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Probe(Arc<AtomicUsize>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn key(account: &str, version: usize) -> RouteKey {
        RouteKey::new(account, &json!({"version":version}), &Value::Null)
    }

    #[test]
    fn exact_owner_does_not_release_another_inflight_owner() {
        let operations = Operations::<Probe>::default();
        let first = operations.begin(1);
        let second = operations.begin(1);
        let drops = Arc::new(AtomicUsize::new(0));
        let route = Arc::new(Probe(drops.clone()));
        first.scope().pin(key("a", 1), route.clone()).unwrap();
        second.scope().pin(key("a", 1), route).unwrap();
        drop(first);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(second);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn callback_pin_survives_its_reader_until_last_call_ends() {
        let operations = Operations::<Probe>::default();
        let first = operations.begin(1);
        let second = operations.begin(1);
        let callback = operations.callbacks(1);
        let drops = Arc::new(AtomicUsize::new(0));
        let route = Arc::new(Probe(drops.clone()));
        first.scope().pin(key("a", 1), route).unwrap();
        let read = callback.find(&key("a", 1)).unwrap();
        callback.pin(key("a", 1), read).unwrap();
        drop(first);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(second);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!callback.active());
        assert!(callback.find(&key("a", 1)).is_none());
    }

    #[test]
    fn callback_scope_is_bounded_and_cannot_cross_idle_or_generation() {
        let operations = Operations::<Probe>::default();
        let owner = operations.begin(1);
        let scope = operations.callbacks(1);
        let drops = Arc::new(AtomicUsize::new(0));
        for version in 0..MAX_ACCOUNT_ROUTES {
            scope
                .pin(key("a", version), Arc::new(Probe(drops.clone())))
                .unwrap();
        }
        assert!(scope
            .pin(key("a", 99), Arc::new(Probe(drops.clone())))
            .is_err());
        for n in MAX_ACCOUNT_ROUTES..MAX_CALLBACK_ROUTES {
            scope
                .pin(key(&format!("a-{n}"), 0), Arc::new(Probe(drops.clone())))
                .unwrap();
        }
        assert!(scope
            .pin(key("overflow", 0), Arc::new(Probe(drops.clone())))
            .is_err());
        let replacement = operations.begin(2);
        assert!(operations.callbacks(2).find(&key("a", 0)).is_none());
        drop(owner);
        assert!(!scope.active());
        assert!(scope.pin(key("late", 0), Arc::new(Probe(drops))).is_err());
        drop(replacement);
        let next = operations.begin(2);
        assert!(!scope.active());
        assert!(next.scope().find(&key("a", 0)).is_none());
    }

    #[tokio::test]
    async fn last_pending_owner_wakes_and_cancels_callback_preparation() {
        let operations = Operations::<Probe>::default();
        let first = operations.begin(1);
        let second = operations.begin(1);
        let wave = first.wave.clone();
        drop(first);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(1), wave.until_closed())
                .await
                .is_err()
        );
        drop(second);
        tokio::time::timeout(std::time::Duration::from_millis(100), wave.until_closed())
            .await
            .unwrap();
        // A late callback still holding `wave` must not be adopted by a new wave.
        let next = operations.begin(1);
        assert!(!Arc::ptr_eq(&wave, &next.wave));
    }

    #[test]
    fn config_hash_and_generation_prevent_wrong_route_inheritance() {
        let operations = Operations::<Probe>::default();
        let owner = operations.begin(1);
        let drops = Arc::new(AtomicUsize::new(0));
        owner
            .scope()
            .pin(key("a", 1), Arc::new(Probe(drops)))
            .unwrap();
        assert!(operations.callbacks(1).find(&key("a", 2)).is_none());
        assert!(operations.callbacks(1).find(&key("b", 1)).is_none());
        assert!(operations.callbacks(2).find(&key("a", 1)).is_none());
    }

    #[test]
    fn explicit_override_and_noaccount_never_prepare_raw_rotation() {
        let method = proto::methods::gateway::USAGE_QUERY;
        assert!(prepares_account(method, &json!({"account":"a"})));
        assert!(!prepares_account(
            method,
            &json!({"account":"a","proxy_override":true,"proxy":null})
        ));
        assert!(!prepares_account(method, &json!({"account":""})));
        assert!(!prepares_account(
            proto::methods::gateway::CHAT,
            &json!({"account":"a"})
        ));
    }

    #[tokio::test]
    async fn strict_fixed_route_and_front_rotate_do_not_fall_back_to_direct() {
        let scope = MaintenanceScope::default();
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        assert!(scope
            .route(
                "a",
                &json!({"source":"custom","host":"127.0.0.1","port":0}),
                &Value::Null,
                deadline,
                true
            )
            .await
            .is_err());
        assert!(scope
            .route(
                "a",
                &json!({"source":"direct"}),
                &json!({"source":"custom","host":"127.0.0.1","port":8888}),
                deadline,
                true
            )
            .await
            .is_err());
        assert!(scope
            .route(
                "a",
                &json!({"source":"custom","host":"127.0.0.1","port":8888}),
                &json!({"source":"rotate","all":true}),
                deadline,
                true
            )
            .await
            .is_err());
        let direct = scope
            .route(
                "a",
                &json!({"source":"direct"}),
                &Value::Null,
                deadline,
                true,
            )
            .await
            .unwrap();
        assert_eq!(direct.store_proxy().unwrap()["config"]["source"], "direct");
    }

    #[tokio::test]
    async fn store_list_does_not_spawn_cold_rotation_and_wire_is_allowlisted() {
        let operations = Operations::default();
        let owner = operations.begin(1);
        let scope = owner.maintenance_scope();
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        assert!(scope
            .route(
                "a",
                &json!({"source":"rotate","all":true}),
                &Value::Null,
                deadline,
                false
            )
            .await
            .is_err());
        let fixed = scope.route("a", &json!({"source":"custom","protocol":"http","host":"127.0.0.1","port":8888,"username":"u","password":"p","secret":"hidden"}), &Value::Null, deadline, true).await.unwrap();
        let wire = fixed.wire().unwrap();
        assert_eq!(wire["host"], "127.0.0.1");
        assert_eq!(wire["password"], "p");
        assert!(wire.get("source").is_none());
        assert!(wire.get("secret").is_none());
        assert!(wire.get("label").is_none());
    }
}
