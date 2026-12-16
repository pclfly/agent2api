use super::*;
use serde_json::json;

#[test]
fn route_rejects_rotate_front_and_missing_second_hop() {
    let rotate = json!({ "source": "rotate", "all": true });
    let custom =
        json!({ "source": "custom", "protocol": "http", "host": "127.0.0.1", "port": 18080 });
    let res = resolve_account_route(Some(&custom), Some(&rotate), None);
    assert!(res
        .and_then(|r| r.error().map(str::to_string))
        .is_some_and(|e| e.contains("第一跳")));

    let res_missing = resolve_account_route(None, Some(&custom), None);
    assert!(res_missing
        .and_then(|r| r.error().map(str::to_string))
        .is_some_and(|e| e.contains("缺少第二跳")));

    let res_same = resolve_account_route(Some(&custom), Some(&custom), None);
    assert!(res_same
        .and_then(|r| r.error().map(str::to_string))
        .is_some_and(|e| e.contains("同一个地址和端口")));
}

#[tokio::test]
async fn route_chains_two_http_connect_hops_end_to_end() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // Target HTTP server
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_port = target_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = target_listener.accept().await {
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nTWO_HOP_!",
                )
                .await;
        }
    });

    // Minimal HTTP CONNECT proxy spawner that records hop count
    async fn spawn_connect_proxy(hits: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut client, _)) = listener.accept().await {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut req = Vec::new();
                while !req.ends_with(b"\r\n\r\n") {
                    let mut b = [0u8; 1];
                    if client.read_exact(&mut b).await.is_err() {
                        return;
                    }
                    req.push(b[0]);
                }
                let line = String::from_utf8_lossy(&req);
                let dest = line
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .to_string();
                if let Ok(mut upstream) = tokio::net::TcpStream::connect(&dest).await {
                    let _ = client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await;
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
            }
        });
        port
    }

    let hop1_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hop2_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hop1_port = spawn_connect_proxy(hop1_hits.clone()).await;
    let hop2_port = spawn_connect_proxy(hop2_hits.clone()).await;

    let front =
        json!({ "source": "custom", "protocol": "http", "host": "127.0.0.1", "port": hop1_port });
    let back =
        json!({ "source": "custom", "protocol": "http", "host": "127.0.0.1", "port": hop2_port });
    let resolved = match resolve_account_route(Some(&back), Some(&front), None) {
        Some(ProxyResolution::Resolved(proxy)) => proxy,
        other => panic!("expected resolved chained proxy, got {other:?}"),
    };
    assert_eq!(resolved.source, "chain");
    assert!(resolved.label.contains('→'));

    let proxy_url = format!(
        "http://{}:{}@{}:{}",
        resolved.username,
        resolved.password,
        resolved.host,
        resolved.port.unwrap()
    );
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(&proxy_url).unwrap())
        .build()
        .unwrap();
    let body = client
        .get(format!("http://127.0.0.1:{target_port}/ping"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "TWO_HOP_!");
    assert_eq!(hop1_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(hop2_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn pool_refs_count_both_hops_once() {
    let account = json!({
        "frontProxy":{"config":{"source":"pool","proxyId":"first"}},
        "proxy":{"config":{"source":"rotate","all":false,"proxyIds":["first","other"]}}
    });
    let ids = account_pool_ids(&account);
    assert!(ids.contains("first") && ids.contains("other"));
    assert_eq!(ids.len(), 2);
}

#[test]
fn management_proxy_distinguishes_unset_direct_and_failed_routes() {
    let mut params = json!({"account":"demo"});
    apply_route(&mut params, &Value::Null, &Value::Null).unwrap();
    assert!(params.get("proxy").is_none());
    apply_route(&mut params, &json!({"source":"direct"}), &Value::Null).unwrap();
    assert_eq!(params.get("proxy"), Some(&Value::Null));
    assert_eq!(params["proxy_override"], true);
    let mut unconfigured = json!({});
    assert!(apply_route(&mut unconfigured, &Value::Null, &json!({"source":"rotate"})).is_err());
    assert!(unconfigured.get("proxy_override").is_none());
}
