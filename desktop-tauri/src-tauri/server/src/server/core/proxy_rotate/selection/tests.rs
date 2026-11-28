use super::*;
use serde_json::json;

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
fn route(account: &Account, selected: &Selected) -> PreparedRoute {
    reserve("selection-tests",account,selected,None,"").unwrap()
}

#[test]
fn route_is_explicit_send_sync_and_credential_free_snapshot() {
    fn send_sync<T: Send+Sync+Clone>() {}
    send_sync::<PreparedRoute>();
    let selected=selected(&item("a",8123));
    let dto=serde_json::to_value(selected.snapshot()).unwrap();
    assert_eq!(dto["proxyId"],"a");
    assert_eq!(dto["onDemand"],false);
    assert!(dto.get("username").is_none());
    assert!(dto.get("password").is_none());
}

#[test]
fn subscription_identity_does_not_follow_dynamic_port_or_metadata() {
    let mut a=json!({"id":"sub-a","source":"subscription","providerId":"provider","node":"HK","enabled":true});
    let initial=node_identity(&a);
    a["port"]=json!(19001); a["name"]=json!("renamed"); a["lastTest"]=json!({"ok":false});
    assert_eq!(initial,node_identity(&a));
    a["port"]=json!(19002);
    assert_eq!(initial,node_identity(&a));
    a["node"]=json!("JP");
    assert_ne!(initial,node_identity(&a));
    assert_ne!(route_identity(&initial,None),route_identity(&initial,Some(&proxy(8080))));
}

#[test]
fn fair_cursor_stays_within_ready_tier_before_cold_candidates() {
    let config=json!({"source":"rotate","all":true});
    let items=vec![json!({"id":"cold","source":"subscription","providerId":"p","node":"n","enabled":true}),item("ready-a",8121),item("ready-b",8122)];
    assert_eq!(ordered(&config,&items,None),vec!["ready-a","ready-b","cold"]);
    assert_eq!(ordered(&config,&items,Some("ready-b")),vec!["ready-a","ready-b","cold"]);
    assert_eq!(ordered(&config,&items,Some("cold")),vec!["ready-a","ready-b","cold"]);
}

#[test]
fn failed_primary_promotes_exactly_once_and_never_clears_new_winner() {
    let config=json!({"source":"rotate","all":true});
    let items=vec![item("a",8131),item("b",8132)];
    let mut account=Account::new(config,None);
    let a=selected(&items[0]); let b=selected(&items[1]);
    let old=route(&account,&a);
    account.current=Some(a); account.standby=Some(b.clone());
    fail_selection(&mut account,&old,&items);
    assert_eq!(account.current.as_ref().unwrap().id,"b");
    assert!(account.standby.is_none());
    fail_selection(&mut account,&old,&items);
    assert_eq!(account.current.as_ref().unwrap().generation,b.generation);
}

#[test]
fn front_change_cancels_job_and_invalidates_old_epoch_without_losing_body() {
    let mut account=Account::new(json!({"source":"rotate","all":true}),None);
    account.observe_front(None);
    let a=selected(&item("a",8140));
    let in_flight=route(&account,&a);
    account.current=Some(a);
    let cancel=Arc::new(Cancellation::default());
    account.job=Some(Job{id:generation(),cancel:cancel.clone()});
    let epoch=account.epoch;
    account.observe_front(Some(&proxy(8081)));
    assert_ne!(account.epoch,epoch);
    assert!(cancel.cancelled()); assert!(account.current.is_none());
    assert_eq!(in_flight.proxy.port,Some(8140));
}

#[test]
fn preparation_backoff_is_bounded_and_does_not_change_fairness() {
    let mut account=Account::new(json!({"source":"rotate","all":true}),None);
    account.cursor=Some("previous".into());
    let now=Instant::now();
    for _ in 0..100 { account.failed_preparation("broken",now); }
    assert_eq!(account.preparation["broken"].1-now,Duration::from_secs(300));
    assert_eq!(account.cursor.as_deref(),Some("previous"));
}

#[tokio::test]
async fn preparation_only_opens_tcp_no_http_and_cancellation_drops_waiter() {
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port=listener.local_addr().unwrap().port();
    let checking=tokio::spawn(async move { endpoint_ready(&proxy(port)).await });
    let (mut socket,_)=listener.accept().await.unwrap();
    use tokio::io::AsyncReadExt;
    let mut data=[0u8;32];
    assert_eq!(socket.read(&mut data).await.unwrap(),0,"readiness must send no HEAD/business bytes");
    assert!(checking.await.unwrap());
    let cancel=Arc::new(Cancellation::default()); let waiter=cancel.clone();
    let task=tokio::spawn(async move {waiter.wait().await;});
    cancel.cancel(); task.await.unwrap();
}

#[test]
fn header_success_then_body_failure_is_recorded_once_across_clones() {
    let mut original=PreparedRoute::for_test(proxy(8151),"selection-stream-failure");
    original=rebind_route(&original,"https://selection-stream-failure.invalid");
    let other=original.clone();
    note_success(&original);
    note_success(&other);
    assert!(health::available_identity(&original.account,&original.identity,original.origin()));
    note_failure(&other,Duration::ZERO);
    assert!(!health::available_identity(&original.account,&original.identity,original.origin()));
    let before=health::summary(None);
    note_failure(&original,Duration::ZERO);
    let after=health::summary(None);
    let failures=|value:&Value| value["entries"].as_array().unwrap().iter()
        .find(|entry|entry["origin"]==original.origin()).unwrap()["failures"].as_u64().unwrap();
    assert_eq!(failures(&before),failures(&after));
}

#[test]
fn rebind_preserves_candidate_and_endpoint_without_preparing() {
    let account=Account::new(json!({"source":"rotate","all":true}),None);
    let original=route(&account,&selected(&item("a",8150)));
    let scoped=rebind_route(&original,"https://selection-rebind.invalid/path");
    assert_eq!(scoped.candidate_id,original.candidate_id);
    assert_eq!(scoped.proxy.port,original.proxy.port);
    assert_eq!(scoped.identity,original.identity);
    assert_eq!(scoped.origin(),"https://selection-rebind.invalid");
}

/// 已监听节点优先（O4）：混合池里「订阅节点已有常驻端口」的候选排在冷节点前，
/// 且这个偏好**不因为 cursor 存在而失效** —— 失败一轮之后仍应优先复用便宜的。
#[test]
fn resident_listeners_outrank_cold_nodes_even_after_a_cursor_advancement() {
    let config = json!({"source":"rotate","all":true});
    let items = vec![
        json!({"id":"cold-a","source":"subscription","providerId":"p","node":"A","enabled":true,"port":null}),
        json!({"id":"resident-a","source":"subscription","providerId":"p","node":"B","enabled":true,"port":19107}),
        json!({"id":"manual-a","source":"manual","enabled":true,"protocol":"http","host":"127.0.0.1","port":9060}),
    ];
    let fresh = ordered(&config, &items, None);
    assert_eq!(fresh.first().map(String::as_str), Some("resident-a"),
        "有常驻端口的订阅节点必须最先试: {fresh:?}");
    assert_eq!(fresh.last().map(String::as_str), Some("cold-a"), "冷节点排最后: {fresh:?}");
    // 游标不能跨优先级把冷节点或普通地址推到已有常驻端口之前。
    let advanced = ordered(&config, &items, Some("resident-a"));
    assert_eq!(advanced, vec!["resident-a", "manual-a", "cold-a"]);
}

/// 冷节点判定与「已监听」判定互补：有端口 != 冷，无端口 == 冷。
#[test]
fn resident_and_cold_are_complementary_for_subscription_items() {
    let mut subscription = json!({"id":"s","source":"subscription","providerId":"p","node":"N","enabled":true});
    assert!(cold(&subscription));
    assert!(!resident(&subscription));
    subscription["port"] = json!(19123);
    assert!(!cold(&subscription));
    assert!(resident(&subscription));
    // 非订阅条目两者都不成立（manual 本来就不靠端口注册表）。
    let manual = json!({"id":"m","source":"manual","enabled":true,"protocol":"http","host":"h","port":9060});
    assert!(!cold(&manual));
    assert!(!resident(&manual));
}
