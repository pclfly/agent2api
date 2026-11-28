use super::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn header(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut next = [0];
        assert_eq!(stream.read(&mut next).await.unwrap(), 1);
        bytes.push(next[0]);
        assert!(bytes.len() < 65536);
    }
    String::from_utf8(bytes).unwrap()
}

fn proxy(port: u16, name: &str) -> ResolvedProxy {
    ResolvedProxy {
        source: format!("forward-test:{name}:{port}"), protocol: "http".into(),
        host: "127.0.0.1".into(), port: Some(port), username: name.into(),
        password: "fixture".into(), label: name.into(),
    }
}

async fn hop(
    listener: TcpListener, target: std::net::SocketAddr, username: &'static str,
) -> String {
    use base64::Engine;
    let (mut incoming, _) = listener.accept().await.unwrap();
    let request = header(&mut incoming).await;
    assert!(request.starts_with(&format!("CONNECT {target} HTTP/1.1\r\n")));
    let expected = base64::engine::general_purpose::STANDARD.encode(format!("{username}:fixture"));
    assert!(request.contains(&format!("Proxy-Authorization: Basic {expected}\r\n")));
    let mut outgoing = TcpStream::connect(target).await.unwrap();
    incoming.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.unwrap();
    tokio::io::copy_bidirectional(&mut incoming, &mut outgoing).await.unwrap();
    request
}

#[tokio::test]
async fn translated_custom_requests_really_cross_both_proxy_hops() {
    for kind in [OutboundKind::Responses, OutboundKind::Anthropic, OutboundKind::Vertex] {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let back = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let back_addr = back.local_addr().unwrap();
        let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front_addr = front.local_addr().unwrap();
        let target_task = tokio::spawn(async move {
            let (mut stream, _) = target.accept().await.unwrap();
            let request = header(&mut stream).await;
            assert!(request.starts_with("POST /"));
            assert!(!request.to_ascii_lowercase().contains("proxy-authorization:"));
            let length: usize = request.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
            }).unwrap();
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            let payload: Value = serde_json::from_slice(&body).unwrap();
            assert!(payload.is_object());
            let response = b"{\"error\":{\"message\":\"fixture reached through both hops\"}}";
            stream.write_all(format!("HTTP/1.1 418 Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", response.len()).as_bytes()).await.unwrap();
            stream.write_all(response).await.unwrap();
            request
        });
        let back_task = tokio::spawn(hop(back, target_addr, "back"));
        let front_task = tokio::spawn(hop(front, back_addr, "front"));
        let quirks = ProviderQuirks::from_provider(&json!({}));
        let telemetry = Arc::new(RequestTelemetry::new());
        let mut slot = None;
        let mut connections = ConnectionGuard::for_test();
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), forward_translated(
            kind, "custom-two-hop-fixture", "fixture-account", "fixture-key",
            &format!("http://{target_addr}"), &quirks, false,
            &json!({"model":"fixture-model","messages":[{"role":"user","content":"fixture"}]}),
            None, Some(proxy(back_addr.port(), "back")), Some(proxy(front_addr.port(), "front")),
            None, false, &telemetry, &mut slot, &mut connections,
        )).await.expect("two-hop request must complete");
        let error = match result { Err(error) => error, Ok(_) => panic!("fixture must return 418") };
        assert_eq!(error.status_code, 418);
        assert!(error.message.contains("fixture reached through both hops"));
        let request = target_task.await.unwrap();
        match kind {
            OutboundKind::Responses => assert!(request.starts_with("POST /responses ")),
            OutboundKind::Anthropic => assert!(request.starts_with("POST /v1/messages ")),
            OutboundKind::Vertex => assert!(request.contains(":streamGenerateContent?alt=sse ")),
            OutboundKind::Bedrock => unreachable!(),
        }
        front_task.await.unwrap();
        back_task.await.unwrap();
    }
}
