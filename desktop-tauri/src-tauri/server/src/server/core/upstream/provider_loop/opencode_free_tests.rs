//! 本地 HTTP 代理 fixture：走完整账号循环/发送/真实429/PreparedRoute，不访问上游。
//! 全局 config/pool 为 OnceLock；在独立 lib-test 子进程中跑，避免串写其他测试的库。
use super::*;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
use crate::server::core::{account_store::AccountStore, auth::AuthService, proxy_pool};
use crate::server::core::upstream::{ForwardRequest, usage::RequestTelemetry};

#[test]
fn opencode_free_local_proxy_regressions() {
    const CHILD: &str = "AGENT2API_OPENCODE_FIXTURE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        tokio::runtime::Runtime::new().unwrap().block_on(regressions());
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "server::core::upstream::provider_loop::opencode_free_tests::opencode_free_local_proxy_regressions", "--nocapture"])
        .env(CHILD, "1").env("AGENT2API_PROXY_HOME", home.path())
        .env("AGENT2API_ACCOUNT_KEY", "11".repeat(32))
        .output().unwrap();
    assert!(output.status.success(), "fixture child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "child must run the test");
}

struct Node { id: String, hits: Arc<AtomicUsize>, task: tokio::task::JoinHandle<()> }
impl Drop for Node { fn drop(&mut self) { self.task.abort(); } }
async fn node(status: u16) -> Node {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let count = count.clone();
        async move {
            assert_eq!(request.method(), "POST");
            assert!(request.uri().path().starts_with("/inference/v1/") || request.uri().path().starts_with("/zen/go/v1/"));
            assert_eq!(request.headers().get("host").unwrap(), "opencode.ai");
            count.fetch_add(1, Ordering::SeqCst);
            let body = if status == 200 {
                "data: {\"id\":\"fixture\",\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"fixture-ok\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            } else { "{\"error\":{\"message\":\"Free usage limit reached\"}}" };
            (axum::http::StatusCode::from_u16(status).unwrap(),
                [("content-type", if status == 200 { "text/event-stream" } else { "application/json" }), ("retry-after", "2")], body)
        }
    });
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let items = proxy_pool::create(&json!({"name":format!("fixture-{port}"),"protocol":"http","host":"127.0.0.1","port":port})).unwrap();
    Node { id: items[0]["id"].as_str().unwrap().into(), hits, task }
}

async fn request(service: &UpstreamService, provider: &str, pinned: Option<&str>, telemetry: Arc<RequestTelemetry>, stream: bool)
    -> Result<ForwardOutcome, GatewayError> {
    tokio::time::timeout(Duration::from_secs(12), service.forward(ForwardRequest {
        body: json!({"model":"fixture-model","messages":[{"role":"user","content":"local fixture only"}]}),
        stream, dedupe_key:String::new(), client_headers:Default::default(), telemetry,
        allowed_providers:Some(crate::server::core::key_scope::KeyScope::provider_only(provider)),
        pinned_account:pinned.map(str::to_string), ignore_model_gate:true, proxy_override:None,
    })).await.expect("local fixture must finish")
}

fn provider(id: &str, base: &str, headers: Value) {
    // 与真实create/update API写侧一致的object形态，必须经read归一保留。
    assert!(config::update_raw_field(custom_providers::KEY_CUSTOM_PROVIDERS, json!([{
        "id":id,"name":id,"protocol":"chat_completions","baseUrl":base,
        "clientEmulation":"opencode","headers":headers,"models":["fixture-model"]
    }])));
}
fn account(store: &AccountStore, provider: &str, nodes: &[Node], key: Option<&str>) -> String {
    let saved = store.add_custom_account(provider, &json!({
        "noAuth":key.is_none(),"apiKey":key.unwrap_or(""),
        "proxy":{"source":"rotate","all":false,"proxyIds":nodes.iter().map(|n| &n.id).collect::<Vec<_>>(),"failureMode":"smart"}
    }), None).unwrap();
    saved.account["id"].as_str().unwrap().into()
}
fn no_account_penalty(service: &UpstreamService, ids: &[String]) {
    let snapshot = service.route.snapshot("", logging::now_ms(), 0);
    for id in ids {
        assert!(!snapshot.sunk.contains_key(id), "exit quota must not sink account");
        assert!(!snapshot.resting.contains_key(id), "exit quota must not back off account");
        assert!(!snapshot.open.contains(id), "exit quota must not open account breaker");
        let stored = service.store.route_account(id).unwrap();
        assert_eq!(stored["noAuth"], true);
        assert_eq!(stored["hasApiKey"], false);
        let state = service.store.read_state();
        let record = state.accounts.iter().find(|record| record.id() == id).unwrap();
        assert!(record.get("rateLimits").is_none_or(|value| value.as_object().is_some_and(|map| map.is_empty())), "exit quota must not persist account cooldown");
    }
}

async fn regressions() {
    let db = crate::server::db::Db::open(&crate::paths::config_dir().join("fixture.db")).unwrap();
    config::init(Some(db.clone()));
    assert!(config::set_routing(config::RoutingPatch { failover_backoff:Some(true), sink:Some(true),
        breaker_enabled:Some(true), breaker_threshold:Some(1), ..Default::default() }));
    proxy_pool::install(Some(db.clone()));
    let store = AccountStore::with_db(Some(db));
    let service = UpstreamService::new(store.clone(), AuthService::for_store(store.clone()));
    // A 的真实429没有IP关键字，smart仍须进入B；非流式聚合和流式都走真实发送链。
    for stream in [false, true] {
        provider("custom-fixture-ok", custom_providers::OPENCODE_BASE_URL, json!({}));
        let nodes = vec![node(429).await, node(200).await];
        let id = account(&store, "custom-fixture-ok", &nodes, None);
        // 存量错误限额必须经真实内部快照可读兼容，且读取本身不改盘。
        store.mark_rate_limited(&id, "fixture-model", 429, None,
            Some((logging::now_ms()+600_000) as f64), "上游返回 429: Free usage limit reached");
        let before = store.read_state().accounts.into_iter().find(|record| record.id() == id).unwrap();
        let route = store.route_account(&id).unwrap();
        assert!(route.get("rateLimits").is_some());
        assert_eq!(crate::server::core::routing::rate_limit_reset_at(&route,
            &crate::server::core::routing::CooldownKeys::new("fixture-model"), logging::now_ms()), 0);
        let after = store.read_state().accounts.into_iter().find(|record| record.id() == id).unwrap();
        assert_eq!(before.get("rateLimits"), after.get("rateLimits"));
        let _fixture = custom_forward::opencode_free::fixture::register(&id);
        let telemetry = Arc::new(RequestTelemetry::new());
        let outcome = request(&service, "custom-fixture-ok", Some(&id), telemetry.clone(), stream).await.unwrap_or_else(|e| panic!("A429->B200 failed: {e}"));
        match outcome {
            ForwardOutcome::Completion { body } => assert_eq!(body["choices"][0]["message"]["content"], "fixture-ok"),
            ForwardOutcome::Stream { mut stream, .. } => {
                use futures::StreamExt;
                let mut bytes = Vec::new();
                while let Some(chunk) = stream.next().await { bytes.extend_from_slice(&chunk.unwrap()); }
                assert!(String::from_utf8(bytes).unwrap().contains("fixture-ok"));
            }
        }
        assert_eq!(nodes[0].hits.load(Ordering::SeqCst), 1);
        assert_eq!(nodes[1].hits.load(Ordering::SeqCst), 1);
        assert_eq!(telemetry.snapshot().attempts, 1);
        no_account_penalty(&service, &[id]);
    }
    // 五个节点全429也只能真实发送首次+3；第二账号不得重开预算，且所有账号无处罚。
    provider("custom-fixture-fail", custom_providers::OPENCODE_BASE_URL, json!({}));
    let mut nodes = Vec::new(); for _ in 0..5 { nodes.push(node(429).await); }
    let first = account(&store, "custom-fixture-fail", &nodes, None);
    let second = account(&store, "custom-fixture-fail", &nodes, None);
    let _one = custom_forward::opencode_free::fixture::register(&first);
    let _two = custom_forward::opencode_free::fixture::register(&second);
    let telemetry = Arc::new(RequestTelemetry::new());
    let error = request(&service, "custom-fixture-fail", None, telemetry.clone(), false).await.err().unwrap();
    assert_eq!(error.status_code, 429); assert!(error.egress_quota && error.is_quota_limit());
    assert_eq!(error.payload()["error"]["type"], "rate_limit_exceeded");
    assert_eq!(telemetry.snapshot().attempts, 1);
    assert_eq!(nodes.iter().map(|n| n.hits.load(Ordering::SeqCst)).sum::<usize>(), 4);
    no_account_penalty(&service, &[first, second]);

    // 下一个节点已停止监听：保留A的上游429而不是503准备错误。
    provider("custom-fixture-unavailable", custom_providers::OPENCODE_BASE_URL, json!({}));
    let nodes = vec![node(429).await, node(200).await]; nodes[1].task.abort();
    tokio::task::yield_now().await;
    let id = account(&store, "custom-fixture-unavailable", &nodes, None);
    let _fixture = custom_forward::opencode_free::fixture::register(&id);
    let error = request(&service, "custom-fixture-unavailable", Some(&id), Arc::new(RequestTelemetry::new()), false).await.err().unwrap();
    assert_eq!(error.status_code, 429); assert!(error.egress_quota);
    assert!(error.message.contains("Free usage limit reached"));
    no_account_penalty(&service, &[id]);

    // 私人账号Key、静态私钥覆盖和Go的真实429不套匿名出口分类，仍只有一次发送。
    for (index, key, base, headers) in [
        (0, Some("fixture-private"), custom_providers::OPENCODE_BASE_URL, json!({})),
        (1, None, custom_providers::OPENCODE_BASE_URL, json!({"Authorization":"Bearer fixture-private"})),
        (2, None, custom_providers::OPENCODE_GO_BASE_URL, json!({})),
    ] {
        let name = format!("custom-fixture-boundary-{index}"); provider(&name, base, headers);
        let nodes = vec![node(429).await, node(200).await];
        let id = account(&store, &name, &nodes, key);
        let _fixture = custom_forward::opencode_free::fixture::register(&id);
        let error = request(&service, &name, Some(&id), Arc::new(RequestTelemetry::new()), false).await.err().unwrap();
        assert_eq!(error.status_code, 429); assert!(!error.egress_quota);
        assert_eq!(nodes.iter().map(|n| n.hits.load(Ordering::SeqCst)).sum::<usize>(), 1);
    }
    identity_and_legacy_boundaries();
}

fn identity_and_legacy_boundaries() {
    use custom_forward::opencode_free::{is_anonymous_request, ignores_legacy_limit};
    let url = "https://opencode.ai/inference/v1/chat/completions";
    let headers = vec![("Authorization".into(), "Bearer public".into())];
    assert!(is_anonymous_request(url, true, false, true, true, &headers));
    for (url, no_auth, key, rotate, emulate) in [
        (url, false, false, true, true), (url, true, true, true, true),
        (url, true, false, false, true), (url, true, false, true, false),
        ("https://relay.invalid/inference/v1/chat/completions", true, false, true, true),
        ("https://opencode.ai/inference/v1/chat/completions?api_key=private", true, false, true, true),
        ("https://opencode.ai/zen/go/v1/chat/completions", true, false, true, true),
        ("https://opencode.ai.evil.invalid/inference/v1/chat/completions", true, false, true, true),
    ] { assert!(!is_anonymous_request(url, no_auth, key, rotate, emulate, &headers)); }
    let mut private = headers.clone(); private.push(("x-api-key".into(), "private".into()));
    assert!(!is_anonymous_request(url, true, false, true, true, &private));
    provider("custom-fixture-legacy", custom_providers::OPENCODE_BASE_URL, json!({}));
    let original = json!({"provider":"custom-fixture-legacy","noAuth":true,"hasApiKey":false,
        "proxy":{"config":{"source":"rotate"}},"rateLimits":{"fixture-model":{
            "status":429,"message":"上游返回 429: Free usage limit reached","resetAt":logging::now_ms()+600_000}}});
    let limit = &original["rateLimits"]["fixture-model"];
    assert!(ignores_legacy_limit(&original, limit));
    assert_eq!(crate::server::core::routing::rate_limit_reset_at(&original, &crate::server::core::routing::CooldownKeys::new("fixture-model"), logging::now_ms()), 0);
    for (field, value) in [("noAuth", json!(false)), ("hasApiKey", json!(true)), ("baseUrl", json!(custom_providers::OPENCODE_GO_BASE_URL)), ("baseUrl", json!("https://relay.invalid/v1")), ("proxy", json!({"config":{"source":"direct"}}))] {
        let mut account = original.clone(); account[field] = value;
        assert!(!ignores_legacy_limit(&account, limit));
    }
    for change in [json!({"status":403,"message":"Free usage limit reached"}), json!({"status":429,"message":"private account quota"})] {
        assert!(!ignores_legacy_limit(&original, &change));
    }
    provider("custom-fixture-legacy", custom_providers::OPENCODE_BASE_URL, json!({"authorization":"Bearer private"}));
    assert!(!ignores_legacy_limit(&original, limit));
    // 已有429不吞控制面终止；客户端取消优先级由生产select与外层检查保持。
    let mut quota = GatewayError::with_status(429, "Free usage limit reached"); quota.egress_quota = true;
    for error in [proxy_rotate::PrepareError::Changed, proxy_rotate::PrepareError::Halted] {
        let error = RequestRoutes::preparation_error(error, Some(&quota));
        assert_eq!(error.status_code, 503); assert!(!error.egress_quota);
    }
}
