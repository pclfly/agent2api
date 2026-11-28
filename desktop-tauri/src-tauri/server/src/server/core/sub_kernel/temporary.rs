//! Account-owned, independent on-demand sidecars. No persistent port publication.

use std::collections::HashMap;
use std::net::TcpListener;
use std::process::Stdio;
use std::time::Duration;
use serde_json::{json, Value};
use super::runtime::{node_key, random_secret, read_provider_definitions};

#[cfg(test)]
mod temporary_lease_tests {
    use super::*;
    #[test]
    fn total_owner_budget_includes_pending_and_shared_processes() {
        let mut pool = TemporaryPool::default();
        let shared = fixture();
        let owners: Vec<_> = (0..MAX_TEMPORARY_OWNERS - 1)
            .map(|index| pool.attach(&format!("owner-{index}"), &shared).unwrap()).collect();
        let pending = pool.reserve("pending", "different-node").unwrap();
        assert!(pool.attach("overflow", &shared).is_err());
        pool.provisioning.remove(&pending);
        let _last = pool.attach("last", &shared).unwrap();
        assert_eq!(owners.len() + 1, MAX_TEMPORARY_OWNERS);
        assert_eq!(pool.live.len(), 1, "shared process costs one physical slot");
    }
    #[test]
    fn physical_slot_survives_last_node_owner_until_reaper_token_drops() {
        let mut pool = TemporaryPool::default();
        let node = fixture();
        let lease = pool.attach("owner", &node).unwrap();
        let reaper = node.lifetime.clone();
        drop(lease); drop(node); pool.prune();
        assert_eq!(pool.owners.len(), 0);
        assert_eq!(pool.live.len(), 1, "exiting process is still physically charged");
        drop(reaper); pool.prune();
        assert!(pool.live.is_empty());
    }
    fn fixture() -> std::sync::Arc<TemporaryNode> {
        let dir=std::env::temp_dir().join(format!("agent2api-lease-test-{}",random_secret()));
        std::fs::create_dir(&dir).unwrap(); std::fs::write(dir.join("config.yaml"),"local mock secret").unwrap();
        std::sync::Arc::new(TemporaryNode { proxy:crate::server::core::proxies::ResolvedProxy {
            source:"temporary:mock".into(), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(1), username:String::new(),password:String::new(),label:"test".into()
        },child:std::sync::Mutex::new(None),dir,retired:Default::default(), lifetime: Default::default() })
    }
    #[tokio::test]
    async fn subscription_refresh_retires_reuse_but_preserves_stream_owner() {
        let provider = format!("refresh-retire-{}", random_secret());
        let node = fixture();
        let stream = node.clone();
        temporary_pool().lock().unwrap().nodes.insert(node_key(&provider, "same"), std::sync::Arc::downgrade(&node));
        retire_temporary_provider(&provider);
        assert!(node.retired.load(std::sync::atomic::Ordering::Acquire));
        assert!(!temporary_pool().lock().unwrap().nodes.contains_key(&node_key(&provider, "same")));
        assert!(!node.alive());
        drop(node);
        assert!(stream.dir.exists(), "in-flight stream retains ownership until drain");
    }
    #[tokio::test]
    async fn dead_child_is_not_reused_while_old_body_still_owns_node() {
        let node=fixture();let old_body=node.clone();let mut pool=TemporaryPool::default();
        #[cfg(windows)]
        let mut command={let mut c=tokio::process::Command::new("cmd.exe");c.args(["/D","/C","exit 0"]);c};
        #[cfg(not(windows))]
        let mut command={let mut c=tokio::process::Command::new("sh");c.args(["-c","exit 0"]);c};
        let mut child=command.kill_on_drop(true).spawn().unwrap();child.wait().await.unwrap();
        *node.child.lock().unwrap()=Some(child);
        pool.nodes.insert("node".into(),std::sync::Arc::downgrade(&node));let _owner=pool.attach("account",&node).unwrap();
        assert!(pool.reusable("node").is_none());assert!(!pool.nodes.contains_key("node"));
        assert_eq!(pool.owners.len(),1);assert!(old_body.dir.exists());
        // The vacant reuse key can be republished without overwriting/dropping old owners.
        let replacement=fixture();let _replacement_owner=pool.attach("account",&replacement).unwrap();pool.nodes.insert("node".into(),std::sync::Arc::downgrade(&replacement));
        assert_eq!(pool.owners.len(),2);assert!(!pool.nodes["node"].ptr_eq(&std::sync::Arc::downgrade(&old_body)));
        assert!(pool.reusable("node").is_none()); // no child is also never reusable
    }
    #[test]
    fn temporary_pool_limits_share_nodes_and_count_retired_streams() {
        let mut pool = TemporaryPool::default();
        let a = fixture(); let b = fixture(); let c = fixture();
        let lease_a = pool.attach("account", &a).unwrap();
        assert!(std::sync::Arc::ptr_eq(&lease_a, &pool.attach("account", &a).unwrap()));
        let _lease_b = pool.attach("account", &b).unwrap();
        assert!(pool.attach("account", &c).is_err());
        let other_account = pool.attach("another", &a).unwrap();
        let stream = lease_a.clone();
        drop(lease_a);
        pool.prune();
        assert!(pool.attach("account", &c).is_err(), "same-account old stream still occupies a slot");
        drop(stream);
        pool.prune();
        let _lease_c = pool.attach("account", &c).unwrap();
        assert_eq!(pool.owners.iter().filter(|(a, _)| a == "account").count(), 2);
        assert!(other_account.dir.exists(), "another account still owns the shared process");
        assert_eq!(pool.live.len(), 3);
    }
    #[test]
    fn temporary_global_cap_counts_replaced_nodes_and_reuse_costs_no_extra_slot() {
        let mut pool = TemporaryPool::default();
        let mut leases = Vec::new();
        for i in 0..MAX_TEMPORARY_NODES {
            let node = fixture();
            leases.push(pool.attach(&format!("account-{i}"), &node).unwrap());
            // Simulate replacement of the reuse key while old streams still hold nodes.
            pool.nodes.insert("same-key".into(), std::sync::Arc::downgrade(&node));
        }
        assert_eq!(pool.nodes.len(), 1);
        assert!(pool.check_global().is_err());
        let _shared = pool.attach("another", &leases[1].node).unwrap();
        let extra = fixture();
        assert!(pool.attach("extra", &extra).is_err());
        leases.remove(0);
        pool.prune();
        let _replacement = pool.attach("extra", &extra).unwrap();
        assert_eq!(pool.live.len(), MAX_TEMPORARY_NODES);
    }
    #[test]
    fn provisioning_reservation_blocks_third_account_node_and_counts_globally() {
        let mut pool = TemporaryPool::default();
        let a = fixture(); let b = fixture(); let c = fixture();
        let _a = pool.attach("account", &a).unwrap();
        let _c = pool.attach("other", &c).unwrap();
        let reservation = pool.reserve("account", "pending-b").unwrap();
        assert!(pool.attach("account", &c).is_err(), "reusing a shared node cannot steal a startup reservation");
        pool.provisioning.remove(&reservation);
        let _b = pool.attach("account", &b).unwrap();
        assert_eq!(pool.owners.iter().filter(|(key, _)| key == "account").count(), 2);
        for i in 0..(MAX_TEMPORARY_NODES - pool.live.len()) {
            pool.reserve(&format!("pending-{i}"), &format!("pending-{i}")).unwrap();
        }
        assert!(pool.reserve("overflow", "overflow").is_err());
    }
    #[tokio::test]
    async fn cancelled_reservation_releases_account_capacity() {
        let key = format!("reservation-cancel-{}", random_secret());
        let reservation = {
            let mut pool = temporary_pool().lock().unwrap();
            let id = pool.reserve(&key, &key).unwrap();
            ProvisioningReservation { id, completed: pool.provisioning[&id].completed.clone() }
        };
        let id = reservation.id;
        let task = tokio::spawn(async move { let _reservation = reservation; std::future::pending::<()>().await; });
        tokio::task::yield_now().await;
        task.abort(); let _ = task.await;
        assert!(!temporary_pool().lock().unwrap().provisioning.contains_key(&id));
    }
    #[tokio::test]
    async fn foreground_joins_pending_standby_while_old_stream_occupies_other_slot() {
        let account = format!("join-pending-{}", random_secret());
        let key = format!("{account}-b");
        let old = fixture();
        let old_stream = {
            let mut pool = temporary_pool().lock().unwrap();
            pool.attach(&account, &old).unwrap()
        };
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let background_account = account.clone(); let background_key = key.clone();
        let background = tokio::spawn(async move {
            acquire_temporary_with(&background_account, &background_key, true, |_| async {
                started_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(mock_alive_node(1))
            }).await.unwrap()
        });
        started_rx.await.unwrap();
        let foreground_account = account.clone(); let foreground_key = key.clone();
        let mut foreground = tokio::spawn(async move {
            acquire_temporary_with(&foreground_account, &foreground_key, false, |_| async {
                panic!("foreground must reuse B, never launch another process")
            }).await.unwrap()
        });
        assert!(tokio::time::timeout(Duration::from_millis(30), &mut foreground).await.is_err(), "request must wait, not fail capacity checks");
        release_tx.send(()).unwrap();
        let warmed = background.await.unwrap();
        let used = foreground.await.unwrap();
        assert!(std::sync::Arc::ptr_eq(&warmed, &used));
        assert_eq!(temporary_pool().lock().unwrap().owners.iter().filter(|(a, w)| a == &account && w.strong_count() > 0).count(), 2);
        drop(used); drop(warmed); drop(old_stream); drop(old);
        temporary_pool().lock().unwrap().prune();
    }
    #[tokio::test]
    async fn retired_instance_is_never_reused_even_while_its_listener_is_alive() {
        // Transport failure leaves the local listener healthy; retirement is what
        // must stop the next request from being handed the same failed exit.
        let node = mock_alive_temporary_lease(1);
        let mut pool = TemporaryPool::default();
        assert!(node.alive(), "fixture listener must be alive for this test to mean anything");
        pool.nodes.insert("key".into(), std::sync::Arc::downgrade(&node.node));
        assert!(pool.reusable("key").is_some());
        node.retire();
        assert!(pool.reusable("key").is_none(), "retired instance must be dropped from reuse");
        assert!(!pool.nodes.contains_key("key"));
        assert!(!node.alive(), "retirement must be visible to alive() before the process dies");
        // An in-flight owner still holds its own process; retirement only stops reuse.
        assert!(node.dir.exists());
    }
    #[tokio::test]
    async fn retired_lease_keeps_concurrent_owner_and_removes_secret_after_last_drop() {
        let owner=fixture(); let stream=owner.clone(); let dir=owner.dir.clone();
        drop(owner); assert!(dir.join("config.yaml").exists());
        drop(stream);
        tokio::time::timeout(Duration::from_secs(2),async { while dir.exists() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    }
    #[tokio::test]
    async fn fair_capacity_wait_is_bounded_and_retries_only_resource_errors() {
        let mut calls = 0;
        let result = wait_for_capacity(tokio::time::Instant::now()+Duration::from_millis(150), || {
            calls += 1;
            std::future::ready(Err::<(),_>(TemporaryError::Capacity("full".into())))
        }).await;
        assert!(matches!(result,Err(TemporaryError::Capacity(_))));
        assert!((1..=3).contains(&calls),"must sleep, not busy-loop: {calls}");
        let mut calls = 0;
        let result = wait_for_capacity(tokio::time::Instant::now()+Duration::from_secs(1), || {
            calls += 1;
            std::future::ready(if calls == 1 { Err(TemporaryError::Busy) } else { Ok(42) })
        }).await;
        assert_eq!(result.unwrap(),42); assert_eq!(calls,2);
        let mut calls = 0;
        let result = wait_for_capacity(tokio::time::Instant::now()+Duration::from_secs(1), || {
            calls += 1;
            std::future::ready(Err::<(),_>(TemporaryError::Preparation("bad definition".into())))
        }).await;
        assert!(matches!(result,Err(TemporaryError::Preparation(_)))); assert_eq!(calls,1);
    }
    #[test]
    fn stale_sidecar_dirs_are_removed_but_live_listener_dirs_survive() {
        let base = std::env::temp_dir().join(format!("agent2api-cleanup-test-{}", random_secret()));
        std::fs::create_dir_all(&base).unwrap();
        let stale = base.join("agent2api-egress-stale");
        std::fs::create_dir(&stale).unwrap();
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);
        std::fs::write(stale.join("config.yaml"), format!("listeners:
  - port: {closed_port}
")).unwrap();
        let live = base.join("agent2api-egress-live");
        std::fs::create_dir(&live).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(live.join("config.yaml"), format!("listeners:
  - port: {}
", listener.local_addr().unwrap().port())).unwrap();
        let empty = base.join("agent2api-egress-empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(cleanup_stale_in(&base, Duration::ZERO) >= 2);
        assert!(!stale.exists());
        assert!(!empty.exists());
        assert!(live.exists(), "a live sidecar listener must not lose its config");
        drop(listener);
        let _ = std::fs::remove_dir_all(&base);
    }
    #[tokio::test]
    async fn cancelled_provisioning_drops_directory_guard() {
        let owner=fixture(); let dir=owner.dir.clone();
        let task=tokio::spawn(async move { let _guard=owner; std::future::pending::<()>().await; });
        tokio::task::yield_now().await; task.abort(); let _=task.await;
        tokio::time::timeout(Duration::from_secs(2),async { while dir.exists() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    }
}

/// An independent, single-node kernel. Never touches main config/state/controller.
#[derive(Debug)]
pub struct TemporaryNode {
    pub proxy: crate::server::core::proxies::ResolvedProxy,
    child: std::sync::Mutex<Option<tokio::process::Child>>,
    dir: std::path::PathBuf,
    retired: std::sync::atomic::AtomicBool,
    // The reaper also holds this token: physical capacity outlives the last Arc.
    lifetime: std::sync::Arc<()>,
}
impl Drop for TemporaryNode {
    fn drop(&mut self) {
        let mut child = self.child.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(child) = &mut child { let _ = child.start_kill(); }
        let dir = self.dir.clone();
        // Reap independently of Tokio cancellation; account for the physical
        // process until it has exited, not merely until its last Arc disappears.
        let lifetime = child.as_ref().map(|_| self.lifetime.clone());
        std::thread::spawn(move || {
            while child.as_mut().is_some_and(|c| !matches!(c.try_wait(), Ok(Some(_)))) {
                std::thread::sleep(Duration::from_millis(25));
            }
            drop(lifetime);
            for _ in 0..100 {
                if !dir.exists() || std::fs::remove_dir_all(&dir).is_ok() { break; }
                std::thread::sleep(Duration::from_millis(50));
            }
            crate::server::core::proxy_rotate::capacity_changed();
        });
    }
}

static TEMPORARY_STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LIFECYCLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) fn temporary_stopping() -> bool { TEMPORARY_STOPPING.load(std::sync::atomic::Ordering::SeqCst) }
fn gate_error(epoch: u64) -> Option<String> {
    if temporary_stopping() { return Some("服务正在关闭".into()); }
    if super::is_manually_halted() || LIFECYCLE.load(std::sync::atomic::Ordering::SeqCst) != epoch {
        return Some("内核已手动关闭，请先启动内核".into());
    }
    None
}
async fn cancelled(epoch: u64) -> String {
    loop {
        if let Some(error) = gate_error(epoch) { return error; }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
pub(super) fn halt_temporary_nodes() {
    LIFECYCLE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
    for node in pool.nodes.values().filter_map(std::sync::Weak::upgrade) { node.retire(); }
    pool.nodes.clear();
    for pending in pool.provisioning.values() { pending.completed.finish(); }
}
pub(super) fn status_json() -> Value {
    let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
    pool.prune();
    json!({"physical": pool.live.len() + pool.provisioning.len(),
        "owners": pool.owners.len() + pool.provisioning.len(), "preparing": pool.provisioning.len(),
        "limit": MAX_TEMPORARY_NODES, "perAccountLimit": MAX_TEMPORARY_PER_ACCOUNT, "ownerLimit": MAX_TEMPORARY_OWNERS})
}
fn temporary_nodes() -> &'static std::sync::Mutex<Vec<std::sync::Weak<TemporaryNode>>> {
    static NODES: std::sync::OnceLock<std::sync::Mutex<Vec<std::sync::Weak<TemporaryNode>>>> = std::sync::OnceLock::new();
    NODES.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}
pub fn shutdown_temporary_nodes() {
    TEMPORARY_STOPPING.store(true, std::sync::atomic::Ordering::SeqCst);
    halt_temporary_nodes();
    let nodes = {
        let mut nodes = temporary_nodes().lock().unwrap_or_else(|e| e.into_inner());
        TEMPORARY_STOPPING.store(true, std::sync::atomic::Ordering::SeqCst);
        std::mem::take(&mut *nodes)
    };
    for node in nodes.into_iter().filter_map(|n| n.upgrade()) {
        if let Some(mut child) = node.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.start_kill();
            for _ in 0..100 {
                if child.try_wait().ok().flatten().is_some() { break; }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = std::fs::remove_dir_all(&node.dir);
    }
}
/// One account's ownership of a shared kernel. Requests and response bodies clone
/// this lease, not the physical node: another account keeping that node alive must
/// not keep charging this account after its last request has finished.
#[derive(Debug)]
pub struct TemporaryLease {
    node: std::sync::Arc<TemporaryNode>,
}
#[cfg(test)]
pub(crate) fn mock_temporary_lease() -> std::sync::Arc<TemporaryLease> {
    let dir = std::env::temp_dir().join(format!("agent2api-warm-lease-test-{}", random_secret()));
    std::fs::create_dir(&dir).unwrap();
    std::sync::Arc::new(TemporaryLease { node: std::sync::Arc::new(TemporaryNode {
        proxy: crate::server::core::proxies::ResolvedProxy {
            source: "temporary:mock-warm".into(), protocol: "http".into(), host: "127.0.0.1".into(),
            port: Some(1), username: String::new(), password: String::new(), label: "mock".into(),
        }, child: std::sync::Mutex::new(None), dir, retired: Default::default(), lifetime: Default::default(),
    }) })
}
/// A node whose listener process is genuinely alive, so `alive()` answers true
/// until the instance is retired. Tests that assert "a failed exit is not reused"
/// need this: a child-less fixture is indistinguishable from a crashed listener.
#[cfg(test)]
pub(crate) fn mock_alive_node(port: u16) -> std::sync::Arc<TemporaryNode> {
    let dir = std::env::temp_dir().join(format!("agent2api-alive-node-test-{}", random_secret()));
    std::fs::create_dir(&dir).unwrap();
    #[cfg(windows)]
    let child = { let mut command = tokio::process::Command::new("cmd.exe"); command.args(["/D", "/C", "ping -n 60 127.0.0.1 >nul"]); command.kill_on_drop(true).spawn().unwrap() };
    #[cfg(not(windows))]
    let child = { let mut command = tokio::process::Command::new("sh"); command.args(["-c", "sleep 60"]); command.kill_on_drop(true).spawn().unwrap() };
    std::sync::Arc::new(TemporaryNode {
        proxy: crate::server::core::proxies::ResolvedProxy {
            source: "temporary:mock-alive".into(), protocol: "http".into(), host: "127.0.0.1".into(),
            port: Some(port), username: String::new(), password: String::new(), label: "mock".into(),
        }, child: std::sync::Mutex::new(Some(child)), dir, retired: Default::default(), lifetime: Default::default(),
    })
}
#[cfg(test)]
pub(crate) fn mock_alive_temporary_lease(port: u16) -> std::sync::Arc<TemporaryLease> {
    std::sync::Arc::new(TemporaryLease { node: mock_alive_node(port) })
}
impl std::ops::Deref for TemporaryLease {
    type Target = TemporaryNode;
    fn deref(&self) -> &Self::Target { &self.node }
}
impl Drop for TemporaryLease {
    fn drop(&mut self) {
        crate::server::core::proxy_rotate::capacity_changed();
    }
}
impl TemporaryNode {
    pub(crate) fn alive(&self) -> bool {
        if self.retired.load(std::sync::atomic::Ordering::Acquire) { return false; }
        self.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }
    /// Real upstream failure: the listener process may still be healthy, but this
    /// instance already failed for traffic and must never be handed out again.
    /// The process is only killed when its last in-flight lease drops (see Drop),
    /// so retiring never interrupts a request/stream that is still using it.
    pub(crate) fn retire(&self) {
        self.retired.store(true, std::sync::atomic::Ordering::Release);
    }
    /// Instance already retired by real traffic, as opposed to a listener that
    /// merely died. Rotation distinguishes the two: a retired exit must be
    /// skipped, a crashed process may simply be started again.
    pub(crate) fn retired(&self) -> bool {
        self.retired.load(std::sync::atomic::Ordering::Acquire)
    }
}

const MAX_TEMPORARY_NODES: usize = 16;
const MAX_TEMPORARY_PER_ACCOUNT: usize = 2;
const MAX_TEMPORARY_OWNERS: usize = 512;
#[derive(Default)]
struct TemporaryPool {
    nodes: HashMap<String, std::sync::Weak<TemporaryNode>>,
    // Includes replaced/dead children still held by draining response bodies.
    live: Vec<std::sync::Weak<()>>,
    owners: Vec<(String, std::sync::Weak<TemporaryLease>)>,
    provisioning: HashMap<u64, PendingStart>,
}
struct PendingStart {
    account: String,
    key: String,
    completed: std::sync::Arc<StartCompleted>,
    lifetime: std::sync::Arc<()>,
}
#[derive(Default)]
struct StartCompleted {
    done: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}
impl StartCompleted {
    fn finish(&self) {
        self.done.store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    async fn wait(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !self.done.load(std::sync::atomic::Ordering::SeqCst) { notified.await; }
    }
}
#[derive(Debug)]
pub(crate) enum TemporaryError {
    Capacity(String),
    Busy,
    Preparation(String),
}
impl TemporaryError {
    pub(crate) fn is_resource_wait(&self) -> bool { matches!(self, Self::Capacity(_) | Self::Busy) }
}
impl std::fmt::Display for TemporaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Capacity(message) | Self::Preparation(message) => f.write_str(message),
            Self::Busy => f.write_str("临时节点正在准备，备用延后补充"),
        }
    }
}
impl TemporaryPool {
    fn prune(&mut self) {
        self.nodes.retain(|_, n| n.strong_count() > 0);
        self.live.retain(|n| n.strong_count() > 0);
        self.owners.retain(|(_, n)| n.strong_count() > 0);
    }
    fn reusable(&mut self, key: &str) -> Option<std::sync::Arc<TemporaryNode>> {
        let node = self.nodes.get(key).and_then(std::sync::Weak::upgrade)?;
        if node.alive() { Some(node) } else {
            self.nodes.remove(key);
            None
        }
    }
    fn attach(&mut self, account: &str, node: &std::sync::Arc<TemporaryNode>) -> Result<std::sync::Arc<TemporaryLease>, String> {
        if let Some(lease) = self.owners.iter().filter(|(a, _)| a == account)
            .filter_map(|(_, lease)| lease.upgrade())
            .find(|lease| std::sync::Arc::ptr_eq(&lease.node, node)) {
            return Ok(lease);
        }
        self.check_account(account)?;
        let weak = std::sync::Arc::downgrade(&node.lifetime);
        if !self.live.iter().any(|n| n.ptr_eq(&weak)) {
            self.check_global()?;
            self.live.push(weak);
        }
        let lease = std::sync::Arc::new(TemporaryLease { node: node.clone() });
        self.owners.push((account.to_string(), std::sync::Arc::downgrade(&lease)));
        Ok(lease)
    }
    fn check_account(&self, account: &str) -> Result<(), String> {
        if self.owners.len() + self.provisioning.len() >= MAX_TEMPORARY_OWNERS
            || self.owners.iter().filter(|(a,_)| a == account).count()
                + self.provisioning.values().filter(|pending| pending.account == account).count() >= MAX_TEMPORARY_PER_ACCOUNT {
            return Err("临时节点账号并发上限已达（2），保留在途请求".into());
        }
        Ok(())
    }
    fn check_global(&self) -> Result<(), String> {
        if self.live.len() + self.provisioning.len() >= MAX_TEMPORARY_NODES {
            return Err("临时节点全局上限已达（16），保留在途请求".into());
        }
        Ok(())
    }
    fn reserve(&mut self, account: &str, key: &str) -> Result<u64, String> {
        self.check_account(account)?;
        self.check_global()?;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.provisioning.insert(id, PendingStart { account: account.into(), key: key.into(), completed: Default::default(), lifetime: Default::default() });
        Ok(id)
    }
    fn pending(&self, key: &str) -> Option<std::sync::Arc<StartCompleted>> {
        self.provisioning.values().find(|pending| pending.key == key).map(|pending| pending.completed.clone())
    }
    fn needs_slot(&mut self, account: &str, node: &std::sync::Arc<TemporaryNode>) -> bool {
        !self.owners.iter().filter(|(a, _)| a == account).filter_map(|(_, lease)| lease.upgrade())
            .any(|lease| std::sync::Arc::ptr_eq(&lease.node, node))
    }
}
struct ProvisioningReservation {
    id: u64,
    completed: std::sync::Arc<StartCompleted>,
}
impl Drop for ProvisioningReservation {
    fn drop(&mut self) {
        {
            let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pending) = pool.provisioning.remove(&self.id) {
                // A cancelled startup may still be reaping its child.
                if std::sync::Arc::strong_count(&pending.lifetime) > 1 {
                    pool.live.push(std::sync::Arc::downgrade(&pending.lifetime));
                }
            }
        }
        self.completed.finish();
        crate::server::core::proxy_rotate::capacity_changed();
    }
}
fn temporary_pool() -> &'static std::sync::Mutex<TemporaryPool> {
    static POOL: std::sync::OnceLock<std::sync::Mutex<TemporaryPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| std::sync::Mutex::new(TemporaryPool::default()))
}
pub(super) fn retire_temporary_provider(provider_id: &str) {
    let prefix = format!("{provider_id}::");
    let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
    pool.nodes.retain(|key, weak| {
        if !key.starts_with(&prefix) { return true; }
        if let Some(node) = weak.upgrade() {
            node.retired.store(true, std::sync::atomic::Ordering::Release);
        }
        false
    });
}

fn temporary_provisioner() -> &'static tokio::sync::Mutex<()> {
    static START: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    START.get_or_init(|| tokio::sync::Mutex::new(()))
}
/// Only new process starts are serialized. Reusing a ready node never waits for
/// another slow startup. Background work does not queue ahead of real requests.
/// Weak pool entries own neither processes nor account slots; draining leases do.
pub async fn temporary_node(account: &str, provider_id: &str, node: &str) -> Result<std::sync::Arc<TemporaryLease>, String> {
    temporary_node_for_route(account, provider_id, node, tokio::time::Instant::now() + Duration::from_secs(12))
        .await.map_err(|error| error.to_string())
}
/// Foreground resource waits share one small budget; existing acquisition owns
/// the reclaim policy and never terminates an in-flight lease.
pub(crate) async fn temporary_node_for_route(account: &str, provider_id: &str, node: &str, deadline: tokio::time::Instant) -> Result<std::sync::Arc<TemporaryLease>, TemporaryError> {
    tokio::time::timeout_at(deadline, wait_for_capacity(deadline, || acquire_temporary_node(account, provider_id, node, false)))
        .await.map_err(|_| TemporaryError::Busy)?
}
pub(crate) async fn temporary_node_for_account(account: &str, provider_id: &str, node: &str, deadline: tokio::time::Instant) -> Result<std::sync::Arc<TemporaryLease>, TemporaryError> {
    temporary_node_for_route(account, provider_id, node, deadline).await
}
async fn wait_for_capacity<T, F, Fut>(deadline: tokio::time::Instant, mut acquire: F) -> Result<T, TemporaryError>
where F: FnMut() -> Fut, Fut: std::future::Future<Output = Result<T, TemporaryError>> {
    let wait_until = deadline.min(tokio::time::Instant::now() + Duration::from_secs(2));
    loop {
        match acquire().await {
            Err(error) if error.is_resource_wait() => {
                let remaining = wait_until.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() { return Err(error); }
                // Timed wake is intentional: lease Drop notifies before its owned
                // Arc is fully released. Also bounds missed capacity notifications.
                tokio::time::sleep(remaining.min(Duration::from_millis(100))).await;
                if tokio::time::Instant::now() >= wait_until { return Err(error); }
            }
            result => return result,
        }
    }
}
/// Reuse an already-running node without joining a start, reserving a new
/// process, reclaiming warm ownership or waiting for the provisioner. Attach a
/// lease for the requesting account so shared processes still obey its 2 slots.
pub(crate) fn try_reuse_temporary_node(account: &str, provider_id: &str, node: &str) -> Result<Option<std::sync::Arc<TemporaryLease>>, TemporaryError> {
    let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(error) = gate_error(LIFECYCLE.load(std::sync::atomic::Ordering::SeqCst)) { return Err(TemporaryError::Preparation(error)); }
    pool.prune();
    let Some(existing) = pool.reusable(&node_key(provider_id, node)) else { return Ok(None) };
    pool.attach(account, &existing).map(Some).map_err(TemporaryError::Capacity)
}
/// One bounded scheduler pass may attempt a new process, but must never queue
/// on the global provisioner. Reuse and capacity limits remain shared with the
/// normal selector; background mode uses try_lock and leaves reclamation alone.
pub(crate) async fn try_prepare_temporary_node(account: &str, provider_id: &str, node: &str, deadline: tokio::time::Instant) -> Result<std::sync::Arc<TemporaryLease>, TemporaryError> {
    tokio::time::timeout_at(deadline, acquire_temporary_node(account, provider_id, node, true)).await
        .map_err(|_| TemporaryError::Busy)?
}
pub(crate) async fn warm_temporary_node(account: &str, provider_id: &str, node: &str) -> Result<std::sync::Arc<TemporaryLease>, TemporaryError> {
    try_prepare_temporary_node(account, provider_id, node, tokio::time::Instant::now() + Duration::from_secs(10)).await
}
async fn acquire_temporary_node(account: &str, provider_id: &str, node: &str, background: bool) -> Result<std::sync::Arc<TemporaryLease>, TemporaryError> {
    acquire_temporary_with(account, &node_key(provider_id, node), background, |lifetime| start_temporary_node(provider_id, node, lifetime)).await
}
async fn acquire_temporary_with<F, Fut>(account: &str, key: &str, background: bool, start: F) -> Result<std::sync::Arc<TemporaryLease>, TemporaryError>
where
    F: FnOnce(std::sync::Arc<()>) -> Fut,
    Fut: std::future::Future<Output = Result<std::sync::Arc<TemporaryNode>, String>>,
{
    let epoch = LIFECYCLE.load(std::sync::atomic::Ordering::SeqCst);
    if let Some(error) = gate_error(epoch) { return Err(TemporaryError::Preparation(error)); }
    // Rotation owns idle-cache reclamation; never acquire its locks from here.
    loop {
        if let Some(error) = gate_error(epoch) { return Err(TemporaryError::Preparation(error)); }
        // Join the same in-progress node before checking limits: its reservation
        // already owns the capacity this request needs. The caller's route deadline
        // bounds this wait. Background jobs never queue behind another startup.
        let pending = temporary_pool().lock().unwrap_or_else(|e| e.into_inner()).pending(key);
        if let Some(pending) = pending {
            if background { return Err(TemporaryError::Busy); }
            tokio::select! {
                _ = pending.wait() => {},
                error = cancelled(epoch) => return Err(TemporaryError::Preparation(error)),
            }
            continue;
        }
        let (account_full, global_full) = {
            let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(error) = gate_error(epoch) { return Err(TemporaryError::Preparation(error)); }
            pool.prune();
            // A start may have been reserved since the earlier pending read.
            if pool.pending(key).is_some() { continue; }
            let existing = pool.reusable(key);
            if let Some(existing) = &existing {
                if !pool.needs_slot(account, existing) { return pool.attach(account, existing).map_err(TemporaryError::Capacity); }
            }
            let account_full = pool.check_account(account).err();
            let global_full = if existing.is_none() { pool.check_global().err() } else { None };
            if account_full.is_none() && global_full.is_none() {
                if let Some(existing) = existing { return pool.attach(account, &existing).map_err(TemporaryError::Capacity); }
            }
            (account_full, global_full)
        };
        if account_full.is_none() && global_full.is_none() { break; }
        return Err(TemporaryError::Capacity(account_full.or(global_full).unwrap()));
    }
    let _start = if background {
        temporary_provisioner().try_lock().map_err(|_| TemporaryError::Busy)?
    } else {
        tokio::select! {
            guard = temporary_provisioner().lock() => guard,
            error = cancelled(epoch) => return Err(TemporaryError::Preparation(error)),
        }
    };
    let reservation = loop {
        let result = {
            let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(error) = gate_error(epoch) { return Err(TemporaryError::Preparation(error)); }
            pool.prune();
            if let Some(existing) = pool.reusable(key) {
                if !pool.needs_slot(account, &existing) || pool.check_account(account).is_ok() {
                    return pool.attach(account, &existing).map_err(TemporaryError::Capacity);
                }
            }
            match pool.reserve(account, key) {
                Ok(id) => Ok(ProvisioningReservation { id, completed: pool.provisioning[&id].completed.clone() }),
                Err(error) => Err((error, pool.check_account(account).is_err())),
            }
        };
        match result {
            Ok(reservation) => break reservation,
            Err((error, _)) => return Err(TemporaryError::Capacity(error)),
        }
    };
    let lifetime = temporary_pool().lock().unwrap_or_else(|e| e.into_inner()).provisioning[&reservation.id].lifetime.clone();
    let owned = tokio::select! {
        result = start(lifetime) => result.map_err(TemporaryError::Preparation)?,
        error = cancelled(epoch) => return Err(TemporaryError::Preparation(error)),
    };
    let result = {
        let mut pool = temporary_pool().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(error) = gate_error(epoch) { return Err(TemporaryError::Preparation(error)); }
        pool.prune();
        pool.provisioning.remove(&reservation.id);
        let lease = pool.attach(account, &owned).map_err(TemporaryError::Capacity)?;
        pool.nodes.insert(key.to_string(), std::sync::Arc::downgrade(&owned));
        Ok(lease)
    };
    drop(reservation);
    result
}
async fn start_temporary_node(provider_id: &str, node: &str, lifetime: std::sync::Arc<()>) -> Result<std::sync::Arc<TemporaryNode>, String> {
    let providers = crate::server::core::subscriptions::enabled_provider_inputs();
    let provider = providers.iter().find(|p| p.id == provider_id)
        .ok_or_else(|| "订阅不存在或已禁用".to_string())?;
    // Local subscriptions may never have started the resident kernel: parse their
    // stored content directly rather than requiring a stale cache file.
    let mut definition = if provider.content.is_empty() {
        read_provider_definitions(std::slice::from_ref(provider)).remove(&node_key(provider_id, node))
    } else {
        super::runtime::definition_from_content(provider, node)
    }.ok_or_else(|| "订阅缓存里没有该节点定义（或节点已被过滤）".to_string())?;
    if definition.get("dialer-proxy").is_some() {
        return Err("该订阅节点依赖 dialer-proxy，不能独立开放临时端口".into());
    }
    definition["name"] = json!("temporary-exit");
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let generation = random_secret();
    let dir = std::env::temp_dir().join(format!("agent2api-egress-{generation}"));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let owned = std::sync::Arc::new(TemporaryNode {
        proxy: crate::server::core::proxies::ResolvedProxy {
            source: format!("temporary:{}:{generation}", super::runtime::short_hash(&node_key(provider_id, node))), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(port),
            username:String::new(), password:String::new(), label:format!("{node}（临时 :{port}）"),
        }, child:std::sync::Mutex::new(None), dir:dir.clone(), retired:Default::default(), lifetime,
    });
    let result = async {
        let config = json!({
                "mode":"rule", "log-level":"silent", "ipv6":false,
                "profile":{"store-selected":false},
                "proxies":[definition], "rules":["MATCH,REJECT"],
                "listeners":[{"name":"temporary-in", "type":"mixed", "listen":"127.0.0.1", "port":port, "proxy":"temporary-exit"}]
            });
        std::fs::write(dir.join("config.yaml"), serde_yaml::to_string(&config).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let binary = crate::server::core::sub_kernel::kernel_dir().join(crate::server::core::sub_kernel::kernel_binary_name());
        let mut command = tokio::process::Command::new(binary);
        command.arg("-d").arg(&dir).arg("-f").arg(dir.join("config.yaml"))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        drop(listener);
        {
            let mut nodes = temporary_nodes().lock().unwrap_or_else(|e| e.into_inner());
            if temporary_stopping() { return Err("服务正在关闭".into()); }
            nodes.retain(|n| n.strong_count() > 0);
            nodes.push(std::sync::Arc::downgrade(&owned));
            *owned.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(command.spawn().map_err(|e| format!("临时节点启动失败: {e}"))?);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if temporary_stopping() { return Err("服务正在关闭".into()); }
            {
                let mut child = owned.child.lock().unwrap_or_else(|e| e.into_inner());
                if child.as_mut().ok_or("临时进程已停止")?.try_wait().map_err(|e| e.to_string())?.is_some() { return Err("临时节点进程已退出".into()); }
            }
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() { break; }
            if tokio::time::Instant::now() >= deadline { return Err("临时节点监听超时".into()); }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<(), String>(())
    }.await;
    result?;
    if temporary_stopping() { return Err("服务正在关闭".into()); }
    Ok(owned)
}


/// Remove temp sidecar directories left behind by a crash or by a cleanup that
/// could not delete a locked directory. Runs in the background at startup so it
/// never delays the server. Directories whose generated listener is still alive
/// are skipped; recent directories are skipped to avoid racing a concurrent start.
pub(crate) fn cleanup_stale_directories() {
    let base = std::env::temp_dir();
    std::thread::spawn(move || {
        let removed = cleanup_stale_in(&base, Duration::from_secs(600));
        if removed > 0 {
            crate::server::logging::log(
                "[ProxyRotate]",
                &format!("🧹 已清理 {removed} 个残留临时出口目录"),
            );
        }
    });
}

fn cleanup_stale_in(base: &std::path::Path, min_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(base) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("agent2api-egress-") { continue; }
        let path = entry.path();
        if !path.is_dir() { continue; }
        let old_enough = entry.metadata().ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= min_age);
        if !old_enough { continue; }
        // A live sidecar may still own this directory; its config declares the
        // generated listener port, and a successful local connect proves it.
        if listener_port(&path).is_some_and(port_listening) { continue; }
        if std::fs::remove_dir_all(&path).is_ok() { removed += 1; }
    }
    removed
}

fn listener_port(dir: &std::path::Path) -> Option<u16> {
    let text = std::fs::read_to_string(dir.join("config.yaml")).ok()?;
    let config: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
    config.get("listeners")?.as_sequence()?.first()?.get("port")?
        .as_u64().and_then(|port| u16::try_from(port).ok())
}

fn port_listening(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(250)).is_ok()
}
