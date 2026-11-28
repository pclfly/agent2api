//! Bounded account-aware primary + standby preparation, adapted from the old
//! warmer without its task-local attempt context. All tasks own only explicit
//! candidate leases. Cancellation drops cache ownership, never in-flight bodies.
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use serde_json::Value;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use crate::server::core::{account_store::{AccountStore, state::StoredAccount}, proxy_pool};
use super::selection::{self as select, *};
use super::health;

const MAX_JOBS: usize = 4;
const RESCAN: Duration = Duration::from_secs(30);
const MAX_ATTEMPTS: usize = 5;
const MAX_TEMPORARY_ATTEMPTS: usize = 2;
/// Warm temporary sidecars are cache, not permanent infrastructure. Once no
/// request has touched the account for this long, release them and stay dormant
/// until a real request wakes the account again.
const IDLE_TEMPORARY_TTL: Duration = Duration::from_secs(15 * 60);
static RUNNING: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(true);
static ACCOUNT_REVISION: AtomicU64 = AtomicU64::new(1);

fn store() -> &'static Mutex<Option<AccountStore>> {
    static STORE: OnceLock<Mutex<Option<AccountStore>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(None))
}
pub(super) fn revision() -> u64 { ACCOUNT_REVISION.load(Ordering::SeqCst) }
fn installed_store() -> Option<AccountStore> {
    store().lock().unwrap_or_else(|e| e.into_inner()).clone()
}
fn jobs() -> &'static Arc<Semaphore> {
    static JOBS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    JOBS.get_or_init(|| Arc::new(Semaphore::new(MAX_JOBS)))
}
fn wake_signal() -> &'static Notify {
    static WAKE: OnceLock<Notify> = OnceLock::new();
    WAKE.get_or_init(Notify::new)
}
pub(super) fn wake() { wake_signal().notify_one(); }

/// Successful account writes must call this, including deletion and disabling.
/// Immediately invalidate epochs before asking the worker to read the database;
/// a slow old launch cannot publish while reconciliation is still queued.
pub fn account_changed(id: &str) {
    ACCOUNT_REVISION.fetch_add(1, Ordering::SeqCst);
    {
        let mut state = select::lock();
        state.accounts.remove(id);
    }
    DIRTY.store(true, Ordering::SeqCst); select::signal();
}
pub fn notify_accounts_changed() {
    ACCOUNT_REVISION.fetch_add(1, Ordering::SeqCst);
    // Called from some account transaction locks: do not read the store here.
    // Preserve sticky cache. The worker compares raw config/front/enabled, while
    // a work revision blocks any publication until that comparison has happened.
    DIRTY.store(true, Ordering::SeqCst); select::signal();
}
/// Pool/front changes invalidate publications by comparing fresh node/config
/// identity. Signal the raw-record scanner as well, without starting anything.
pub fn notify() {
    DIRTY.store(true, Ordering::SeqCst); select::signal();
}
pub fn capacity_changed() { select::signal(); }
pub fn halt() {
    let mut state = select::lock();
    state.halted = true;
    for account in state.accounts.values_mut() { account.invalidate(); }
    drop(state); select::signal();
}
pub fn resume() {
    let mut state = select::lock();
    if !state.stopped { state.halted = false; }
    drop(state); notify();
}
pub fn kernel_halted() { halt(); }
pub fn kernel_started() { resume(); }
pub fn shutdown() {
    let mut state = select::lock();
    state.stopped = true; state.halted = true; state.accounts.clear();
    drop(state); select::signal();
    health::persist_now();
    super::probe::clear();
}

fn record_config(record: &StoredAccount) -> Option<(Value, Option<Value>)> {
    if !record.enabled() { return None; }
    let raw = record.proxy();
    let config = raw.get("config").filter(|v| v.is_object()).unwrap_or(&raw);
    if !crate::server::core::proxies::is_rotate_config(config) { return None; }
    Some((config.clone(), record.get("frontProxy").filter(|v| !v.is_null()).cloned()))
}
/// Only raw enabled records are authoritative. Session/snapshot proxy DTOs can be
/// unresolved before preparation and must never decide whether an account exists.
pub(super) fn validate_request(key: &str, config: &Value, front: Option<&crate::server::core::proxies::ResolvedProxy>) -> Result<(), PrepareError> {
    let Some(store) = installed_store() else { return Ok(()) };
    let records = store.read_state().accounts;
    let (saved, raw_front) = records.iter().find(|record| record.id() == key)
        .and_then(record_config).ok_or(PrepareError::Changed)?;
    if saved != *config { return Err(PrepareError::Changed); }
    let actual_front = resolve_front(raw_front.as_ref())?;
    if front_identity(actual_front.as_ref()) != front_identity(front) { return Err(PrepareError::Changed); }
    Ok(())
}
fn reconcile(store: &AccountStore) {
    let revision = ACCOUNT_REVISION.load(Ordering::SeqCst);
    let records = store.read_state().accounts;
    let mut state = select::lock();
    if ACCOUNT_REVISION.load(Ordering::SeqCst) != revision {
        DIRTY.store(true, Ordering::SeqCst); return;
    }
    let configs: Vec<_> = records.iter().filter_map(|record| record_config(record)
        .map(|(config, raw_front)| (record.id().to_string(), config, raw_front, record.priority().max(0) as usize))).collect();
    let ids: HashSet<_> = configs.iter().map(|(id, _, _, _)| id.as_str()).collect();
    state.accounts.retain(|id, _| ids.contains(id.as_str()));
    for (id, config, raw_front, seed) in configs {
        if let Some(account) = state.accounts.get_mut(&id) {
            if account.config != config || account.raw_front != raw_front || account.seed != Some(seed) {
                *account = Account::new(config, raw_front).with_seed(seed);
            }
        } else if state.accounts.len() < MAX_ACCOUNTS {
            state.accounts.insert(id, Account::new(config, raw_front).with_seed(seed));
        }
    }
}

struct Work {
    key: String,
    config: Value,
    raw_front: Option<Value>,
    epoch: u64,
    id: u64,
    revision: u64,
    pool_revision: u64,
    primary: Option<u64>,
    cancel: Arc<Cancellation>,
    _permit: OwnedSemaphorePermit,
}
fn current(state: &State, work: &Work) -> bool {
    !state.halted && !state.stopped && ACCOUNT_REVISION.load(Ordering::SeqCst) == work.revision
        && proxy_pool::routing_revision() == work.pool_revision
        && state.accounts.get(&work.key).is_some_and(|a|
        a.epoch == work.epoch && a.config == work.config && a.raw_front == work.raw_front
        && a.current.as_ref().map(|s| s.generation) == work.primary
        && a.job.as_ref().is_some_and(|job| job.id == work.id && !job.cancel.cancelled()))
}
fn ordered_accounts(state: &State) -> Vec<String> {
    let mut keys: Vec<_> = state.accounts.keys().cloned().collect(); keys.sort();
    if let Some(index) = state.scheduler_cursor.as_ref().and_then(|last| keys.iter().position(|key| key == last)) {
        let len = keys.len(); keys.rotate_left((index + 1) % len);
    }
    keys
}
fn schedule() -> Vec<Work> {
    let pool_revision = proxy_pool::routing_revision();
    let items = proxy_pool::raw_items();
    let mut state = select::lock();
    let mut work = Vec::new();
    if state.halted || state.stopped || crate::server::core::sub_kernel::is_manually_halted() { return work; }
    let now = Instant::now();
    for key in ordered_accounts(&state) {
        let account = state.accounts.get_mut(&key).unwrap();
        refresh_slots(&key, account, &items, now);
        expire_idle_temporary(account, now);
        if account.dormant || account.job.is_some() || account.next > now { continue; }
        let Ok(permit) = jobs().clone().try_acquire_owned() else { break };
        let id = generation(); let cancel = Arc::new(Cancellation::default());
        account.job = Some(Job { id, cancel: cancel.clone() });
        work.push(Work { key: key.clone(), config: account.config.clone(), raw_front: account.raw_front.clone(),
            epoch: account.epoch, id, revision: ACCOUNT_REVISION.load(Ordering::SeqCst), pool_revision,
            primary: account.current.as_ref().map(|s| s.generation), cancel, _permit: permit });
        state.scheduler_cursor = Some(key);
    }
    work
}
/// A temporary sidecar must yield once the pool has a managed permanent listener
/// for the same node: that port is already paid for by the main kernel. Old bodies
/// keep their own leases; only the cache slot is invalidated for a fresh pick.
fn upgraded_to_resident(selected: &Selected, items: &[Value]) -> bool {
    if selected.lease.is_none() { return false; }
    items.iter().find(|item| text(item, "id") == selected.id).is_some_and(|item|
        proxy_pool::subscription_target(item).is_some()
            && item.get("port").and_then(Value::as_u64).is_some_and(|port| port > 0 && port <= 65535
                && selected.proxy.port.map(u64::from) != Some(port))
            // A stale saved port must not cause a clear/re-temp loop. The 300ms
            // cached local probe makes this a real, listener-backed upgrade.
            && proxy_pool::is_listening(item))
}
fn refresh_slots(key: &str, account: &mut Account, items: &[Value], now: Instant) {
    if account.current.as_ref().is_some_and(|s| !matches(s, &account.config, items) || !s.alive()
        || upgraded_to_resident(s, items)) {
        // Listener death/remapping is a slot failure, not a config epoch change.
        // Preserve the ready standby and all in-flight response ownership.
        account.current = None; account.cancel_job(); account.next = now;
    }
    if account.standby.as_ref().is_some_and(|s| !matches(s, &account.config, items) || !s.alive()
        || upgraded_to_resident(s, items)
        || account.scopes.iter().any(|origin| !health::available_identity(key, &s.identity, origin))) {
        account.standby = None; account.cancel_job(); account.next = now;
    }
}
/// Cache ownership only: an extra Arc means a request/response still owns the
/// sidecar, so it must not be released. Idle accounts become dormant to prevent
/// the warmer from immediately recreating the sidecar it just released.
fn expire_idle_temporary(account: &mut Account, now: Instant) -> bool {
    if now.saturating_duration_since(account.cached_at) < IDLE_TEMPORARY_TTL { return false; }
    let cache_only = |selected: &Selected| selected.lease.as_ref()
        .is_some_and(|lease| Arc::strong_count(lease) == 1);
    let mut cleared = false;
    if account.current.as_ref().is_some_and(cache_only) { account.current = None; cleared = true; }
    if account.standby.as_ref().is_some_and(cache_only) { account.standby = None; cleared = true; }
    if cleared {
        account.cancel_job();
        account.next = now;
        account.dormant = true;
    }
    cleared
}
fn candidates(work: &Work) -> Vec<String> {
    let items = proxy_pool::raw_items();
    let state = select::lock();
    if !current(&state, work) { return Vec::new(); }
    standby_candidates(&state.accounts[&work.key], &items, &work.key)
}
fn standby_candidates(account: &Account, items: &[Value], _seed: &str) -> Vec<String> {
    let mut ids = ordered_for_offset(&account.config, items, account.cursor.as_deref(),
        account.seed);
    // Recheck the standby rather than creating an unnecessary third process.
    let standby = account.standby.as_ref().map(|s| s.id.as_str());
    ids.sort_by_key(|id| Some(id.as_str()) != standby);
    ids.into_iter().filter(|id| account.current.as_ref().is_none_or(|s| s.id != *id
        && items.iter().find(|item| text(item, "id") == *id)
            .is_none_or(|item| node_identity(item) != s.node_identity)))
        .filter(|id| account.preparation.get(id.as_str()).is_none_or(|(_, until)| *until <= Instant::now()))
        .take(MAX_ATTEMPTS).collect()
}
fn advance(work: &Work, id: &str, failed: bool) {
    let mut state = select::lock();
    if !current(&state, work) { return; }
    let account = state.accounts.get_mut(&work.key).unwrap();
    if !account.standby.as_ref().is_some_and(|s| s.id == id) { account.cursor = Some(id.into()); }
    if failed {
        account.failed_preparation(id, Instant::now());
        if account.standby.as_ref().is_some_and(|s| s.id == id) { account.standby = None; }
    }
}
fn publish(work: &Work, selected: Selected) -> bool {
    let Some(store) = installed_store() else { return false };
    // This read is intentionally after the await. The immediate notification
    // epochs additionally cover a write racing this read/publication lock.
    let records = store.read_state().accounts;
    if !records.iter().find(|record| record.id() == work.key).and_then(record_config)
        .is_some_and(|(config, front)| config == work.config && front == work.raw_front) { return false; }
    let items = proxy_pool::raw_items();
    let Ok(front) = resolve_front(work.raw_front.as_ref()) else { return false };
    if route_identity(&selected.node_identity, front.as_ref()) != selected.identity { return false; }
    let mut state = select::lock();
    if !current(&state, work) || !matches(&selected, &work.config, &items) || !selected.alive() { return false; }
    let account = state.accounts.get_mut(&work.key).unwrap();
    if account.scopes.iter().any(|origin| !health::available_identity(&work.key, &selected.identity, origin)) { return false; }
    account.preparation.remove(&selected.id);
    account.touch();
    if account.current.is_none() {
        if account.standby.as_ref().is_some_and(|s| s.id == selected.id) { account.standby = None; }
        account.current = Some(selected);
    } else if account.current.as_ref().is_some_and(|s| s.node_identity != selected.node_identity) {
        account.standby = Some(selected);
    } else { return false; }
    drop(state); select::signal(); true
}
async fn prepare(work: &Work) -> Result<bool, PrepareError> {
    let front = resolve_front(work.raw_front.as_ref())?;
    {
        let mut state = select::lock();
        if !current(&state, work) { return Ok(false); }
        // A changed live Clash front invalidates old selections immediately.
        let account = state.accounts.get_mut(&work.key).unwrap();
        let identity = front_identity(front.as_ref());
        if account.scope_set && account.front != identity {
            account.invalidate(); account.front = identity; return Ok(false);
        }
        account.scope_set = true; account.front = identity;
    }
    let mut temporary_left = MAX_TEMPORARY_ATTEMPTS;
    // Recheck the primary even when standby candidates exist. Previously a
    // healthy spare could keep a silent primary displayed/selected indefinitely.
    let primary = {
        let state = select::lock();
        if !current(&state, work) { return Ok(false); }
        state.accounts[&work.key].current.clone()
    };
    if let Some(primary) = primary {
        if !selected_ready(&primary, front.as_ref(), tokio::time::Instant::now() + PREPARE_TIMEOUT).await {
            let mut state = select::lock();
            if current(&state, work) {
                let account = state.accounts.get_mut(&work.key).unwrap();
                account.current = None;
                account.next = Instant::now();
            }
            // The next pass promotes/reprepares the standby. Old bodies keep
            // their own leases; no upstream-health failure is manufactured.
            return Ok(false);
        }
    }
    let ids = candidates(work);
    if ids.is_empty() && work.primary.is_some() { return Ok(true); }
    for id in ids {
        if work.cancel.cancelled() { return Ok(false); }
        let Some(item) = proxy_pool::find_item(&id).filter(proxy_pool::is_enabled) else { continue };
        let identity = route_identity(&node_identity(&item), front.as_ref());
        let cached = {
            let state = select::lock();
            if !current(&state, work) { return Ok(false); }
            let account = &state.accounts[&work.key];
            // A cache entry with the same underlying node as the primary is not a
            // standby; let the normal candidate loop pick a different node.
            if account.current.as_ref().is_some_and(|s| s.node_identity == identity) { continue; }
            if account.scopes.iter().any(|origin| !health::available_identity(&work.key, &identity, origin)) { continue; }
            account.standby.as_ref().filter(|s| s.id == id && s.alive()).cloned()
        };
        let prepared = if let Some(selected) = cached {
            if selected_ready(&selected, front.as_ref(), tokio::time::Instant::now() + PREPARE_TIMEOUT).await { Ok(selected) }
            else { Err(PrepareError::Unavailable("备用 TCP 端点尚未就绪".into())) }
        } else {
            match prepare_candidate_budget(&work.key, &item, front.as_ref(), None,
                tokio::time::Instant::now() + PREPARE_TIMEOUT, true, &mut temporary_left).await {
                Ok(Some(selected)) => Ok(selected),
                Ok(None) => continue, // Budget is not a failure of this node.
                Err(error) => Err(error),
            }
        };
        match prepared {
            Err(error) if error.is_resource_wait() => return Err(error),
            Ok(selected) => { advance(work, &id, false); return Ok(publish(work, selected)); }
            Err(_) => advance(work, &id, true),
        }
    }
    Ok(false)
}
fn finish(work: &Work, result: Result<bool, PrepareError>) {
    let mut state = select::lock();
    if !current(&state, work) {
        // Initial primary publication changes `primary`; still retire its job if
        // the account epoch and job ID match. Never touch a successor's job.
        let Some(account) = state.accounts.get_mut(&work.key).filter(|a|
            a.epoch == work.epoch && a.job.as_ref().is_some_and(|j| j.id == work.id)) else { return };
        account.job = None; account.next = Instant::now();
        drop(state); wake(); return;
    }
    let account = state.accounts.get_mut(&work.key).unwrap();
    account.job = None;
    let delay = match result {
        Ok(true) => { account.failures = 0; RECHECK }
        Err(PrepareError::Capacity(_)) => Duration::from_secs(1),
        _ => { account.failures = account.failures.saturating_add(1); Duration::from_secs((1u64 << account.failures.min(5)).min(30)) }
    };
    account.next = Instant::now() + delay;
    drop(state); select::signal();
}

/// Reclaim only idle CACHE ownership. Request/body Arc leases are never retired
/// or killed. Back off refill so an active request has a chance to acquire first.
pub fn reclaim_idle_capacity(account_id: &str) -> bool {
    let mut state = select::lock();
    let mut keys = ordered_accounts(&state);
    keys.sort_by_key(|key| key != account_id);
    for key in keys {
        let account = state.accounts.get_mut(&key).unwrap();
        let releasable = |s: &Selected| s.lease.as_ref().is_some_and(|lease| Arc::strong_count(lease) == 1);
        if account.standby.as_ref().is_some_and(releasable) {
            account.standby = None; account.cancel_job(); account.next = Instant::now() + RECHECK;
            return true;
        }
        if account.last_used.is_none_or(|last| last.elapsed() >= Duration::from_secs(120))
            && account.current.as_ref().is_some_and(releasable) {
            account.current = None; account.cancel_job(); account.next = Instant::now() + RECHECK;
            return true;
        }
    }
    false
}

pub fn start_warmer(store_value: AccountStore) {
    if RUNNING.swap(true, Ordering::SeqCst) { return; }
    // Old sidecars may have outlived a previous process crash. Their configs can
    // contain credentials, so sweep stale directories on startup (active
    // listeners and recent starts are skipped).
    crate::server::core::sub_kernel::temporary::cleanup_stale_directories();
    *store().lock().unwrap_or_else(|e| e.into_inner()) = Some(store_value.clone());
    {
        let mut state = select::lock(); state.stopped = false;
        state.halted = crate::server::core::sub_kernel::is_manually_halted();
    }
    reconcile(&store_value);
    let future = async move {
        struct Running;
        impl Drop for Running { fn drop(&mut self) { RUNNING.store(false, Ordering::SeqCst); } }
        let _running = Running;
        let mut last_scan = Instant::now();
        loop {
            if select::lock().stopped { break; }
            if DIRTY.swap(false, Ordering::SeqCst) || last_scan.elapsed() >= RESCAN {
                reconcile(&store_value); last_scan = Instant::now();
            }
            for work in schedule() {
                // Deliberately plain spawn, not spawn_task (no inherited request
                // telemetry/body ownership). The semaphore includes draining jobs.
                tokio::spawn(async move {
                    let result = tokio::select! {
                        biased;
                        _ = work.cancel.wait() => Ok(false),
                        result = tokio::time::timeout(PREPARE_TIMEOUT, prepare(&work)) => result.unwrap_or(Ok(false)),
                    };
                    finish(&work, result);
                });
            }
            tokio::select! {
                _ = wake_signal().notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => { runtime.spawn(future); }
        Err(_) => { crate::global_runtime().spawn(future); }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod readiness_tests;
