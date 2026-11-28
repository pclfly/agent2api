use super::*;
use serde_json::json;

fn selected(id: &str, port: u16) -> Selected {
    let item = json!({"id":id,"source":"manual","host":"127.0.0.1","protocol":"http","port":port});
    let node_identity = node_identity(&item);
    Selected { id:id.into(), identity:route_identity(&node_identity,None), node_identity,
        proxy: crate::server::core::proxies::ResolvedProxy { source:"test".into(), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(port), username:String::new(),password:String::new(),label:id.into() },
        lease:None,managed_listener:false,generation:generation() }
}
fn work(key: &str, account: &mut Account) -> Work {
    let id = generation(); let cancel = Arc::new(Cancellation::default());
    account.job = Some(Job { id, cancel:cancel.clone() });
    Work { key:key.into(), config:account.config.clone(), raw_front:None, epoch:account.epoch, id,
        revision:revision(), pool_revision:proxy_pool::routing_revision(), primary:account.current.as_ref().map(|s|s.generation),cancel,
        _permit:Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap() }
}

#[test]
fn idle_temporary_slots_are_released_and_request_wakes_dormant_account() {
    let mut account = Account::new(json!({"source":"rotate","all":true}), None);
    let lease = crate::server::core::sub_kernel::temporary::mock_alive_temporary_lease(60183);
    let weak = Arc::downgrade(&lease);
    let selected = Selected { id:"idle-temp".into(), identity:"idle".into(), node_identity:"node".into(),
        proxy: crate::server::core::proxies::ResolvedProxy { source:"temporary:test".into(), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(60183), username:String::new(),password:String::new(),label:"temp".into() },
        lease:Some(lease), managed_listener:true, generation:generation() };
    account.current = Some(selected);
    account.cached_at = Instant::now() - IDLE_TEMPORARY_TTL - Duration::from_secs(1);
    assert!(expire_idle_temporary(&mut account, Instant::now()));
    assert!(account.current.is_none());
    assert!(account.dormant);
    assert!(weak.upgrade().is_none(), "cache-only ownership is released");
    account.wake();
    assert!(!account.dormant);
}

#[test]
fn idle_sweep_keeps_a_temporary_slot_that_an_in_flight_request_owns() {
    let mut account = Account::new(json!({"source":"rotate","all":true}), None);
    let lease = crate::server::core::sub_kernel::temporary::mock_alive_temporary_lease(60191);
    let in_flight = lease.clone();
    let selected = Selected { id:"busy-temp".into(), identity:"busy".into(), node_identity:"node".into(),
        proxy: crate::server::core::proxies::ResolvedProxy { source:"temporary:test".into(), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(60191), username:String::new(),password:String::new(),label:"temp".into() },
        lease:Some(lease), managed_listener:true, generation:generation() };
    account.current = Some(selected);
    account.cached_at = Instant::now() - IDLE_TEMPORARY_TTL - Duration::from_secs(1);
    assert!(!expire_idle_temporary(&mut account, Instant::now()));
    assert!(account.current.is_some());
    assert!(!account.dormant);
    drop(in_flight);
}

#[test]
fn temporary_primary_yields_to_a_permanent_listener_for_the_same_node() {
    let mut account = Account::new(json!({"source":"rotate","all":true}), None);
    let entry = json!({"id":"upgrade-node","source":"subscription","providerId":"p","node":"N"});
    let selected = Selected { id:"upgrade-node".into(), identity:"temp".into(), node_identity:node_identity(&entry),
        proxy: crate::server::core::proxies::ResolvedProxy { source:"temporary:test".into(), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(60183), username:String::new(),password:String::new(),label:"temp".into() },
        lease:Some(crate::server::core::sub_kernel::temporary::mock_alive_temporary_lease(60183)), managed_listener:true, generation:generation() };
    let old_lease = selected.lease.clone().unwrap();
    account.current = Some(selected);
    let epoch = account.epoch;
    let mut permanent = entry.clone(); permanent["port"] = json!(19102);
    refresh_slots("upgrade-primary", &mut account, &[permanent], Instant::now());
    assert!(account.current.is_none(), "cached temp must give way to the main kernel listener");
    assert_eq!(account.epoch, epoch, "this is a slot change, not a config change");
    assert!(old_lease.alive(), "in-flight response ownership is not killed");
}

#[test]
fn standby_candidates_skip_another_entry_for_the_same_underlying_node() {
    let key = "dedupe-underlying-node";
    let mut account = Account::new(json!({"source":"rotate","all":true}), None);
    let first = json!({"id":"dup-a","source":"subscription","providerId":"p","node":"same"});
    let duplicate = json!({"id":"dup-b","source":"subscription","providerId":"p","node":"same"});
    let other = json!({"id":"other","source":"subscription","providerId":"p","node":"different"});
    account.current = Some(Selected { id:"dup-a".into(), identity:"a".into(), node_identity:node_identity(&first),
        proxy: crate::server::core::proxies::ResolvedProxy { source:"test".into(), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(1), username:String::new(),password:String::new(),label:"a".into() },
        lease:None, managed_listener:true, generation:generation() });
    let ids = standby_candidates(&account, &[first, duplicate, other], key);
    assert!(ids.contains(&"other".to_string()), "a different node is a valid standby");
    assert!(!ids.contains(&"dup-b".to_string()), "duplicate pool entry of the same node must not become standby");
}

#[test]
fn dead_primary_does_not_invalidate_ready_standby_or_account_epoch() {
    let mut account = Account::new(json!({"source":"rotate","all":true}), None);
    let mut dead = selected("dead", 19100);
    dead.lease = Some(crate::server::core::sub_kernel::runtime::mock_temporary_lease());
    let standby = selected("standby", 19101);
    let generation = standby.generation;
    account.current = Some(dead);
    account.standby = Some(standby);
    let epoch = account.epoch;
    refresh_slots("refresh-readiness", &mut account, &[json!({"id":"standby","source":"manual","host":"127.0.0.1","protocol":"http","port":19101})], Instant::now());
    assert!(account.current.is_none());
    assert_eq!(account.epoch, epoch);
    assert_eq!(account.standby.as_ref().unwrap().generation, generation);
}

#[tokio::test]
async fn worker_rechecks_silent_primary_even_when_it_has_a_standby() {
    let key = "warm-worker-listener-recheck";
    let stopped = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let standby_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut account = Account::new(json!({"source":"rotate","all":true}), None);
    account.current = Some(selected("silent-primary", stopped.local_addr().unwrap().port()));
    let standby = selected("warm-ready-spare", standby_listener.local_addr().unwrap().port());
    let generation = standby.generation;
    account.standby = Some(standby);
    let work = work(key, &mut account);
    let epoch = account.epoch;
    select::lock().accounts.insert(key.into(), account);
    drop(stopped);
    assert!(!prepare(&work).await.unwrap());
    finish(&work, Ok(false));
    let mut state = select::lock();
    let account = state.accounts.remove(key).unwrap();
    assert!(account.current.is_none());
    assert_eq!(account.standby.as_ref().unwrap().generation, generation);
    assert_eq!(account.epoch, epoch);
    assert!(account.preparation.is_empty(), "missing local listener must not mark upstream unhealthy");
    assert!(account.job.is_none());
    assert!(account.next <= Instant::now());
}
