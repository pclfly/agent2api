use super::*;

fn item(id: &str, port: u16) -> Value {
    json!({"id":id,"source":"manual","enabled":true,"protocol":"http","host":"127.0.0.1","port":port,"name":id})
}
fn proxy(port: u16) -> ResolvedProxy {
    ResolvedProxy { source:"test".into(), protocol:"http".into(), host:"127.0.0.1".into(), port:Some(port), username:String::new(),password:String::new(),label:"test".into() }
}
fn selected(item: &Value) -> Selected {
    let node_identity = node_identity(item);
    Selected { id:text(item,"id").into(),identity:route_identity(&node_identity,None),node_identity,
        proxy:proxy(item["port"].as_u64().unwrap() as u16),lease:None,
        managed_listener:proxy_pool::subscription_target(item).is_some(),generation:generation() }
}

fn config() -> Value { json!({"source":"rotate","all":true}) }
fn cleanup(key: &str) { lock().accounts.remove(key); }
fn deadline() -> tokio::time::Instant { tokio::time::Instant::now() + Duration::from_secs(3) }

#[test]
fn cursors_rotate_within_tiers_for_all_and_explicit_candidates() {
    let items = vec![
        json!({"id":"cold-a","source":"subscription","providerId":"p","node":"A"}),
        item("manual-a", 8123),
        json!({"id":"resident-a","source":"subscription","providerId":"p","node":"B","port":19101}),
        json!({"id":"resident-b","source":"subscription","providerId":"p","node":"C","port":19102}),
        item("manual-b", 8124),
        json!({"id":"cold-b","source":"subscription","providerId":"p","node":"D"}),
    ];
    for config in [config(), json!({"source":"rotate","all":false,"proxyIds":["cold-a","manual-a","resident-a","resident-b","manual-b","cold-b"]})] {
        assert_eq!(ordered(&config, &items, Some("resident-a")), vec!["resident-b","resident-a","manual-b","manual-a","cold-b","cold-a"]);
        for cursor in ["resident-b", "manual-a", "manual-b", "cold-a", "cold-b"] {
            let ids = ordered(&config, &items, Some(cursor));
            assert!(ids[..2].iter().all(|id| id.starts_with("resident")), "{cursor}: {ids:?}");
            assert!(ids[2..4].iter().all(|id| id.starts_with("manual")), "{cursor}: {ids:?}");
            assert!(ids[4..].iter().all(|id| id.starts_with("cold")), "{cursor}: {ids:?}");
        }
    }
}

#[test]
fn account_seed_staggers_initial_pair_without_crossing_ready_tier() {
    let items = vec![
        json!({"id":"cold-a","source":"subscription","providerId":"p","node":"A"}),
        item("manual-a", 8123),
        json!({"id":"resident-a","source":"subscription","providerId":"p","node":"B","port":19101}),
        json!({"id":"resident-b","source":"subscription","providerId":"p","node":"C","port":19102}),
        item("manual-b", 8124),
        json!({"id":"cold-b","source":"subscription","providerId":"p","node":"D"}),
    ];
    // Staggering now comes from the per-account rank offset, not an id hash.
    let a = ordered_for_offset(&config(), &items, None, Some(0));
    let b = ordered_for_offset(&config(), &items, None, Some(1));
    assert_ne!(a, b, "different accounts must not share the same initial candidate order");
    for ids in [&a, &b] {
        assert!(ids[..2].iter().all(|id| id.starts_with("resident")), "{ids:?}");
        assert!(ids[2..4].iter().all(|id| id.starts_with("manual")), "{ids:?}");
        assert!(ids[4..].iter().all(|id| id.starts_with("cold")), "{ids:?}");
    }
    assert_eq!(ordered_for_offset(&config(), &items, None, Some(0)), a, "rank must be deterministic");
    let explicit = json!({"source":"rotate","all":false,"proxyIds":["cold-a","manual-a","resident-b","resident-a"]});
    let ea = ordered_for_offset(&explicit, &items, None, Some(0));
    let eb = ordered_for_offset(&explicit, &items, None, Some(1));
    let mut sa = ea.clone(); sa.sort();
    let mut sb = eb.clone(); sb.sort();
    assert_eq!(sa, sb, "staggering must not change the selected candidate set");
    assert_ne!(ea, eb, "explicit candidate lists are staggered per account too");
    assert_eq!(ordered_for(&explicit, &items, Some("manual-a"), None), ordered(&explicit, &items, Some("manual-a")), "cursor still follows the user list");
}

#[test]
fn priority_offsets_alternate_two_candidate_accounts() {
    let items = vec![
        json!({"id":"resident-a","source":"subscription","providerId":"p","node":"A","port":19102}),
        json!({"id":"resident-b","source":"subscription","providerId":"p","node":"B","port":19103}),
    ];
    let config = json!({"source":"rotate","all":false,"proxyIds":["resident-a","resident-b"]});
    let first = ordered_for_offset(&config, &items, None, Some(1));
    let second = ordered_for_offset(&config, &items, None, Some(2));
    assert_ne!(first, second, "consecutive priorities must not warm the same pair");
    assert_eq!(first.len(), 2);
    assert_eq!(second.len(), 2);
}

#[test]
fn resident_remapping_invalidates_snapshot_but_not_its_temporary_lease() {
    let mut entry = json!({"id":"resident-remap","source":"subscription","providerId":"p","node":"n","port":19211});
    let mut route = selected(&entry);
    assert!(matches(&route, &config(), &[entry.clone()]));
    entry["port"] = json!(19212);
    assert!(!matches(&route, &config(), &[entry.clone()]));
    route.lease = Some(runtime::mock_temporary_lease());
    assert!(matches(&route, &config(), &[entry.clone()]), "temporary listener is not the persistent pool port");
    entry["enabled"] = json!(false);
    assert!(!matches(&route, &config(), &[entry]));
}

#[tokio::test]
async fn cached_primary_lost_listener_promotes_ready_standby_before_returning() {
    let key = "readiness-promote";
    let stopped = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = stopped.local_addr().unwrap().port();
    let standby = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = item("readiness-dead", dead_port);
    let b = item("readiness-spare", standby.local_addr().unwrap().port());
    let mut account = Account::new(config(), None);
    account.current = Some(selected(&a));
    account.standby = Some(selected(&b));
    let epoch = account.epoch;
    lock().accounts.insert(key.into(), account);
    drop(stopped);
    let route = cached_route_with_items(key, &config(), epoch, None, "", &HashSet::new(), deadline(), || vec![a.clone(), b.clone()], || 0).await.unwrap().unwrap();
    assert_eq!(route.candidate_id, "readiness-spare");
    let state = lock();
    assert_eq!(state.accounts[key].current.as_ref().unwrap().id, "readiness-spare");
    assert!(state.accounts[key].standby.is_none());
    assert!(state.accounts[key].preparation.is_empty(), "listener failure is not upstream health");
    drop(state);
    cleanup(key);
}

#[tokio::test]
async fn alive_process_without_listener_cannot_be_returned_from_cache() {
    let key = "readiness-alive-not-listening";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry = item(key, listener.local_addr().unwrap().port());
    let lease = runtime::mock_alive_temporary_lease(listener.local_addr().unwrap().port());
    let old_stream = lease.clone();
    let mut cached = selected(&entry);
    cached.lease = Some(lease);
    let mut account = Account::new(config(), None);
    account.current = Some(cached);
    let epoch = account.epoch;
    lock().accounts.insert(key.into(), account);
    drop(listener);
    assert!(old_stream.alive(), "fixture has a live child but no listening socket");
    assert!(cached_route_with_items(key, &config(), epoch, None, "", &HashSet::new(), deadline(), || vec![entry.clone()], || 0).await.unwrap().is_none());
    assert!(lock().accounts[key].current.is_none());
    assert!(old_stream.retired(), "prevent shared pool handing this silent instance out again");
    assert!(old_stream.proxy.port.is_some(), "old response still owns its lease; cache invalidation does not destroy ownership");
    cleanup(key);
}

#[tokio::test]
async fn readiness_sends_no_head_or_inference_and_honors_actual_first_hop() {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let front = proxy(listener.local_addr().unwrap().port());
    let mut remote_back = selected(&item("private-chain-back", 9));
    remote_back.proxy.host = "private.invalid".into();
    assert!(selected_ready(&remote_back, Some(&front), deadline()).await);
    let (mut socket, _) = listener.accept().await.unwrap();
    assert_eq!(socket.read(&mut [0; 8]).await.unwrap(), 0, "readiness must send no HTTP request or proxy credential");
    remote_back.proxy.host = "127.0.0.1".into();
    remote_back.managed_listener = true;
    assert!(!selected_ready(&remote_back, Some(&front), deadline()).await, "resident subscription second hop must itself listen too");
    remote_back.lease = Some(runtime::mock_alive_temporary_lease(9));
    assert!(!selected_ready(&remote_back, Some(&front), deadline()).await, "managed temporary second hop must itself listen too");
}

#[tokio::test]
async fn first_hop_failure_does_not_retire_a_listening_shared_backend() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let front = proxy(dead_front.local_addr().unwrap().port());
    let mut backend = selected(&item("front-failed-backend-ready", listener.local_addr().unwrap().port()));
    let lease = runtime::mock_alive_temporary_lease(listener.local_addr().unwrap().port());
    backend.lease = Some(lease.clone());
    drop(dead_front);
    assert!(!selected_ready(&backend, Some(&front), deadline()).await);
    assert!(!lease.retired(), "first-hop failure says nothing about this backend's reuse eligibility");
    assert!(lease.alive());
}

#[tokio::test]
async fn stale_positive_resident_probe_falls_back_to_temporary_preparation() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry = json!({"id":"stale-resident-readiness","source":"subscription","enabled":true,
        "providerId":"missing-readiness-test-provider","node":"n","port":listener.local_addr().unwrap().port()});
    assert!(proxy_pool::resolve_candidate(&entry).unwrap().is_some());
    drop(listener);
    // The 3-second pool probe cache still says positive. No real provider or
    // process is installed: the error proves selection reached temporary setup.
    let error = prepare_candidate("stale-resident-account", &entry, None, None, deadline(), false).await.err().unwrap();
    assert!(error.message().contains("订阅不存在或已禁用"), "{error}");
}

#[tokio::test]
async fn post_check_epoch_change_does_not_publish_old_route() {
    use std::cell::Cell;
    let key = "readiness-epoch-race";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry = item(key, listener.local_addr().unwrap().port());
    let mut account = Account::new(config(), None);
    account.current = Some(selected(&entry));
    let epoch = account.epoch;
    lock().accounts.insert(key.into(), account);
    let calls = Cell::new(0);
    let result = cached_route_with_items(key, &config(), epoch, None, "", &HashSet::new(), deadline(), || {
        calls.set(calls.get() + 1);
        if calls.get() == 2 { lock().accounts.get_mut(key).unwrap().invalidate(); }
        vec![entry.clone()]
    }, || 0).await;
    assert!(matches!(result, Err(PrepareError::Changed)));
    assert!(lock().accounts[key].current.is_none());
    cleanup(key);
}

#[tokio::test]
async fn resident_cache_with_first_hop_rejects_a_silent_local_backend() {
    let key = "resident-chain-cache-readiness";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let front_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let front = proxy(front_listener.local_addr().unwrap().port());
    let entry = json!({"id":key,"source":"subscription","providerId":"p","node":"n","port":listener.local_addr().unwrap().port()});
    let mut account = Account::new(config(), None);
    account.current = Some(selected(&entry));
    let epoch = account.epoch;
    lock().accounts.insert(key.into(), account);
    drop(listener);
    let result = cached_route_with_items(key, &config(), epoch, Some(&front), "", &HashSet::new(), deadline(), || vec![entry.clone()], || 0).await.unwrap();
    assert!(result.is_none());
    assert!(lock().accounts[key].current.is_none());
    cleanup(key);
}

#[tokio::test]
async fn pool_revision_change_after_snapshot_rejects_cached_publication() {
    use std::cell::Cell;
    let key = "readiness-pool-revision-race";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry = item(key, listener.local_addr().unwrap().port());
    let mut account = Account::new(config(), None);
    account.current = Some(selected(&entry));
    let epoch = account.epoch;
    lock().accounts.insert(key.into(), account);
    let reads = Cell::new(0);
    let pool_revision = Cell::new(10);
    let result = cached_route_with_items(key, &config(), epoch, None, "", &HashSet::new(), deadline(), || {
        reads.set(reads.get() + 1);
        let old_snapshot = vec![entry.clone()];
        if reads.get() == 2 { pool_revision.set(11); } // Simulate commit after snapshot read.
        old_snapshot
    }, || pool_revision.get()).await;
    assert!(matches!(result, Err(PrepareError::Changed)));
    assert_eq!(lock().accounts[key].epoch, epoch, "pool mutation must be fenced even without an account epoch change");
    cleanup(key);
}

#[tokio::test]
async fn stale_numeric_ports_also_consume_the_two_temporary_attempt_budget() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut left = 2;
    let mut entered = 0;
    for n in 0..5 {
        let entry = json!({"id":format!("budget-stale-{n}"),"source":"subscription","providerId":"missing-readiness-budget-provider","node":format!("node-{n}"),"port":port});
        match prepare_candidate_budget("readiness-budget", &entry, None, None, deadline(), true, &mut left).await {
            Err(PrepareError::Unavailable(error)) => {
                assert!(error.contains("订阅不存在或已禁用"), "{error}");
                entered += 1;
            }
            Ok(None) => {},
            _ => panic!("unexpected preparation result"),
        }
    }
    assert_eq!(entered, 2, "only two candidates may reach temporary preparation per worker pass");
    assert_eq!(left, 0);
}

#[test]
fn discarding_old_generation_preserves_new_winner_and_other_response_lease() {
    let mut account = Account::new(config(), None);
    let old = selected(&item("old-cache", 1234));
    let new = selected(&item("new-cache", 1235));
    account.current = Some(new.clone());
    discard_unready(&mut account, &old);
    assert_eq!(account.current.as_ref().unwrap().generation, new.generation);
}
