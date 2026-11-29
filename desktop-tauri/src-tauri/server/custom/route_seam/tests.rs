//! 接缝的离线测试：全部用本机 mock sidecar，不连真实网关、不读凭据文件。
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

fn settings(base: &str, allow: &[&str], cidrs: &[&str], inflight: u32) -> Settings {
    Settings {
        base: reqwest::Url::parse(base).unwrap(),
        token: "fixture-token".to_string(),
        allow_hosts: allow.iter().map(|host| host.to_string()).collect(),
        allow_cidrs: cidrs.iter().filter_map(|item| Cidr::parse(item)).collect(),
        timeout: Duration::from_millis(300),
        max_ttl_ms: 600_000,
        max_inflight: inflight,
        client: reqwest::Client::builder()
            .timeout(Duration::from_millis(300))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
    }
}

struct Mock {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

async fn mock(responses: Vec<Value>) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    tokio::spawn(async move {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            read_request(&mut stream, &recorder).await;
            let body = response.to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len(),
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
            let _ = stream.flush().await;
        }
    });
    Mock { base: format!("http://{address}"), seen }
}

async fn read_request(stream: &mut tokio::net::TcpStream, seen: &Arc<Mutex<Vec<String>>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let needed = match header_end(&buffer) {
            Some(end) => end + content_length(&buffer[..end]),
            None => usize::MAX,
        };
        if needed != usize::MAX && buffer.len() >= needed {
            break;
        }
        let read = match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > 1_000_000 {
            break;
        }
    }
    seen.lock().unwrap().push(String::from_utf8_lossy(&buffer).to_string());
}


#[tokio::test]
async fn non_direct_candidate_uses_host_chain() {
    let mut declared = node("node-chain");
    declared["nonDirect"] = json!(true);
    let server = mock(vec![route(json!([declared])), json!({ "ok": true })]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
    match select_with(&settings, "req-chain", "fixture", "m", None).await {
        Selection::Route(proxy) => {
            assert!(proxy.non_direct, "nonDirect 由宿主按官方双跳语义执行");
            assert_eq!(proxy.port, Some(7890));
        }
        _ => panic!("应当选中候选"),
    }
    finish_with(Some(&settings), "req-chain");
}

#[tokio::test]
async fn sidecar_chosen_front_is_refused() {
    // 第二跳必须由宿主选择：sidecar 自带 front/chain 一律拒绝，不改用别的候选。
    for field in ["front", "chain"] {
        let mut payload = route(json!([node("node-front")]));
        payload[field] = json!({ "host": "127.0.0.1", "port": 7891 });
        let server = mock(vec![payload]).await;
        let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
        assert!(matches!(
            select_with(&settings, "req-front", "fixture", "m", None).await,
            Selection::Deny("sidecar_chain_unsupported"),
        ), "{field}");
        finish_with(Some(&settings), "req-front");
    }
}

#[tokio::test]
async fn https_node_cannot_claim_double_hop() {
    let mut declared = node("node-https");
    declared["protocol"] = json!("https");
    declared["nonDirect"] = json!(true);
    let server = mock(vec![route(json!([declared]))]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
    assert!(matches!(
        select_with(&settings, "req-https", "fixture", "m", None).await,
        Selection::Deny("no_candidate"),
    ));
    finish_with(Some(&settings), "req-https");
}

fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n").map(|index| index + 4)
}

fn content_length(head: &[u8]) -> usize {
    String::from_utf8_lossy(head).lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0)
}

fn route(candidates: Value) -> Value {
    json!({ "decision": "route", "candidates": candidates })
}

fn node(id: &str) -> Value {
    json!({
        "nodeId": id, "protocol": "http", "host": "127.0.0.1", "port": 7890,
        "ready": true, "generation": 7, "leaseMs": 60_000,
    })
}

async fn wait_for(seen: &Arc<Mutex<Vec<String>>>, needle: &str) -> bool {
    for _ in 0..100 {
        if seen.lock().unwrap().iter().any(|item| item.contains(needle)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn routes_to_pinned_address_and_releases_on_finish() {
    let server = mock(vec![route(json!([node("node-a")])), json!({ "ok": true })]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
    match select_with(&settings, "req-route", "fixture", "m", None).await {
        Selection::Route(proxy) => {
            assert_eq!(proxy.host, "127.0.0.1");
            assert_eq!(proxy.port, Some(7890));
            assert_eq!(proxy.protocol, "http");
            assert_eq!(proxy.label, "route-seam:node-a");
            assert!(!proxy.non_direct, "默认单跳：未声明 nonDirect 时不触发官方双跳");
        }
        _ => panic!("应当选中候选"),
    }
    finish_with(Some(&settings), "req-route");
    assert!(wait_for(&server.seen, "/route/release").await, "终态应触发释放");
}

#[tokio::test]
async fn denies_host_outside_allowlist() {
    let server = mock(vec![route(json!([{
        "nodeId": "node-evil", "protocol": "http", "host": "evil.example", "port": 7890,
        "ready": true, "leaseMs": null,
    }]))]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
    assert!(matches!(
        select_with(&settings, "req-evil", "fixture", "m", None).await,
        Selection::Deny("no_candidate"),
    ));
    finish_with(Some(&settings), "req-evil");
}

#[tokio::test]
async fn denies_when_sidecar_is_unreachable() {
    let settings = settings("http://127.0.0.1:9", &["127.0.0.1"], &[], 1);
    assert!(matches!(
        select_with(&settings, "req-down", "fixture", "m", None).await,
        Selection::Deny("sidecar_unreachable"),
    ));
}

#[tokio::test]
async fn capacity_blocks_second_request_until_release() {
    let server = mock(vec![
        route(json!([node("node-cap")])),
        route(json!([node("node-cap")])),
        route(json!([node("node-cap")])),
        json!({ "ok": true }),
    ]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
    assert!(matches!(
        select_with(&settings, "req-cap-1", "fixture", "m", None).await,
        Selection::Route(_),
    ));
    assert!(matches!(
        select_with(&settings, "req-cap-2", "fixture", "m", None).await,
        Selection::Deny("no_candidate"),
    ));
    finish_with(Some(&settings), "req-cap-1");
    assert!(matches!(
        select_with(&settings, "req-cap-3", "fixture", "m", None).await,
        Selection::Route(_),
    ));
    finish_with(Some(&settings), "req-cap-3");
}

#[tokio::test]
async fn retry_skips_the_node_already_tried() {
    let server = mock(vec![
        route(json!([node("node-retry")])),
        route(json!([node("node-retry")])),
    ]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 4);
    assert!(matches!(
        select_with(&settings, "req-retry", "fixture", "m", None).await,
        Selection::Route(_),
    ));
    // 同一个 requestId 的第二次选择必须排除第一次的节点；mock 仍只给同一个节点。
    assert!(matches!(
        select_with(&settings, "req-retry", "fixture", "m", None).await,
        Selection::Deny("no_candidate"),
    ));
    finish_with(Some(&settings), "req-retry");
}

#[tokio::test]
async fn cidr_restriction_rejects_address_outside_range() {
    let server = mock(vec![route(json!([node("node-cidr")]))]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &["10.0.0.0/8"], 1);
    assert!(matches!(
        select_with(&settings, "req-cidr", "fixture", "m", None).await,
        Selection::Deny("no_candidate"),
    ));
    finish_with(Some(&settings), "req-cidr");
}

#[tokio::test]
async fn invalid_protocol_is_skipped_without_failing_the_next() {
    let server = mock(vec![route(json!([
        { "nodeId": "bad", "protocol": "ftp", "host": "127.0.0.1", "port": 7890, "ready": true },
        node("good"),
    ]))]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
    match select_with(&settings, "req-proto", "fixture", "m", None).await {
        Selection::Route(proxy) => assert_eq!(proxy.label, "route-seam:good"),
        _ => panic!("非法协议应被跳过，合法项应被选中"),
    }
    finish_with(Some(&settings), "req-proto");
}

#[tokio::test]
async fn invalid_json_is_refused() {
    let server = mock(vec![json!({ "unexpected": true })]).await;
    let settings = settings(&server.base, &["127.0.0.1"], &[], 1);
    assert!(matches!(
        select_with(&settings, "req-json", "fixture", "m", None).await,
        Selection::Deny("sidecar_invalid"),
    ));
}