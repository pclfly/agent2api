//! 链式出网：`Clash 节点 → Agent Vault（注入凭据）→ 上游`。
//!
//! ── 为什么需要这一层 ────────────────────────────────────────
//! 单个 HTTP 代理只能表达**一跳**：`reqwest::Proxy` 会把 CONNECT 直接发给它
//! 配置的那一个地址。但本项目的注入型部署要求两跳：
//!
//!   ```text
//!   客户端 → ① Clash 本地监听器（选节点／地区）→ ② Vault MITM（注入密钥）→ 上游
//!   ```
//!
//! ①只负责出网路径（让请求从指定地区出去），②负责把上游鉴权头换成真密钥。
//! 少任何一跳都不成立：
//!   - 只有 ②：请求从本机 IP 出去，某些上游按地区拦截（Anthropic 等）；
//!   - 只有 ①：请求不经 vault，拿不到注入的 `x-goog-api-key` → 上游 401。
//!
//! ── 做法 ────────────────────────────────────────────────────
//! 在 `127.0.0.1:<临时端口>` 起一个最小 HTTP 代理：
//!   - 收到 `CONNECT host:port` → 先向**前置代理**（Clash）发 CONNECT 建隧道，
//!     再在隧道内对**第二跳代理**（vault）发带 `Proxy-Authorization` 的 CONNECT；
//!   - 两跳都 200 后，把客户端的字节与隧道对接（纯转发，不解析 TLS）。
//!
//! 这样 `reqwest` 只需要把出口指向 `127.0.0.1:<临时端口>`（普通单跳代理），
//! 完全不用改它的连接栈，TLS 仍由它自己做（证书校验也照常按配置走）。
//!
//! ── 生命周期 ────────────────────────────────────────────────
//! 每个「前置代理 + 第二跳」组合一个中转实例（按组合缓存）。进程退出即释放；
//! 中转本身无状态、不落盘、不记录凭据明文（只把 base64 认证串发给 vault）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::proxies::ResolvedProxy;

/// 一个两跳出口的本地中转入口。
#[derive(Clone)]
pub struct ChainEndpoint {
    /// `127.0.0.1:<port>`，交给 reqwest 当普通代理用
    pub local_addr: String,
    /// 组合标识（缓存键，也是日志里可读的描述）
    pub label: String,
}

/// 缓存：`前置代理 | 第二跳代理` → 中转入口。
///
/// 缓存键是完整两跳身份的哈希（含认证及临时节点代次），不保留凭据明文。
/// 同地址换密码或复用临时端口后不得继续使用旧中转。
const MAX_CHAIN_ENDPOINTS: usize = 128;
const CHAIN_IDLE: Duration = Duration::from_secs(300);

struct ChainActivity {
    active: AtomicUsize,
    last_used: Mutex<Instant>,
    closed: AtomicBool,
}
impl ChainActivity {
    fn idle(&self) -> bool {
        self.active.load(Ordering::Acquire) == 0
            && self.last_used.lock().unwrap_or_else(|e| e.into_inner()).elapsed() >= CHAIN_IDLE
    }
}
struct ChainEntry {
    endpoint: ChainEndpoint,
    activity: Arc<ChainActivity>,
}
struct ActiveConnection(Arc<ChainActivity>);
impl Drop for ActiveConnection {
    fn drop(&mut self) {
        *self.0.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}
static CHAINS: OnceLock<Mutex<HashMap<String, ChainEntry>>> = OnceLock::new();

fn chains() -> &'static Mutex<HashMap<String, ChainEntry>> {
    CHAINS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn chain_key(first: &ResolvedProxy, second: &ResolvedProxy) -> String {
    use sha2::{Digest, Sha256};
    let identity = serde_json::to_vec(&(
        &first.source, &first.protocol, &first.host, first.port, &first.username, &first.password,
        &second.source, &second.protocol, &second.host, second.port, &second.username, &second.password,
    )).unwrap_or_default();
    format!("{:x}", Sha256::digest(identity))
}

/// 取（必要时创建）一个两跳出口的本地中转。
///
/// `front` 是前置代理（Clash 本地监听器，负责选地区），`back` 是第二跳
/// （Vault MITM，负责注入凭据）。任一为空时不该调用本函数 —— 单跳场景
/// 直接走 `egress::client_for` 即可。
pub fn chain_endpoint(front: &ResolvedProxy, back: &ResolvedProxy) -> Option<ChainEndpoint> {
    let key = chain_key(front, back);
    let mut guard = chains().lock().ok()?;
    guard.retain(|_, entry| !entry.activity.closed.load(Ordering::Acquire));
    if let Some(found) = guard.get(&key) {
        *found.activity.last_used.lock().ok()? = Instant::now();
        return Some(found.endpoint.clone());
    }
    // 不因临时节点换代无限增加中转线程。容量满时拒绝，不回退其他出口。
    if guard.len() >= MAX_CHAIN_ENDPOINTS { return None; }
    let activity = Arc::new(ChainActivity {
        active: AtomicUsize::new(0), last_used: Mutex::new(Instant::now()),
        closed: AtomicBool::new(false),
    });
    let worker_activity = activity.clone();

    // 同步阻塞地起监听器：调用点都在 tokio runtime 内，这里用 std 监听器
    // 拿端口后立刻转成 tokio 监听器（避免 0.0.0.0 抢端口时序问题）
    let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    listener.set_nonblocking(true).ok()?;
    let port = listener.local_addr().ok()?.port();
    let local_addr = format!("127.0.0.1:{port}");
    let label = format!(
        "{} 前置={}:{} 第二跳={}:{}",
        local_addr,
        front.host,
        front.port.unwrap_or(0),
        back.host,
        back.port.unwrap_or(0)
    );

    let front_owned = front.clone();
    let back_owned = back.clone();
    // 常驻任务：进程退出随 runtime 结束。失败只影响该出口，不影响进程。
    let spawned = std::thread::Builder::new()
        .name("proxy-chain".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .enable_time()
                .build()
            {
                Ok(rt) => rt,
                Err(_) => return,
            };
            let _ = runtime.block_on(async move {
                let listener = match TcpListener::from_std(listener) {
                    Ok(l) => l,
                    Err(_) => return,
                };
                loop {
                    let accepted = tokio::time::timeout(Duration::from_secs(30), listener.accept()).await;
                    let (client, _) = match accepted {
                        Ok(Ok(pair)) => pair,
                        Ok(Err(_)) => break,
                        Err(_) if worker_activity.idle() => break,
                        Err(_) => continue,
                    };
                    worker_activity.active.fetch_add(1, Ordering::AcqRel);
                    let connection = ActiveConnection(worker_activity.clone());
                    let f = front_owned.clone();
                    let b = back_owned.clone();
                    tokio::spawn(async move {
                        let _connection = connection;
                        let _ = serve_one(client, &f, &b).await;
                    });
                }
                worker_activity.closed.store(true, Ordering::Release);
            });
        })
        .ok()?;
    // 线程句柄不保留：它常驻到进程结束
    drop(spawned);

    let endpoint = ChainEndpoint { local_addr, label };
    guard.insert(key, ChainEntry { endpoint: endpoint.clone(), activity });
    Some(endpoint)
}

/// 读一个 HTTP 请求头（到 `\r\n\r\n` 为止），返回 (起始行, 头部原文)。
async fn read_headers(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 65536 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let first = text.lines().next()?.to_string();
    Some((first, buf))
}

/// 从 CONNECT 起始行里取目标 `host:port`。
fn connect_target(line: &str) -> Option<String> {
    // 形如 `CONNECT host:443 HTTP/1.1`
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    if !method.eq_ignore_ascii_case("CONNECT") {
        return None;
    }
    parts.next().map(str::to_string)
}

/// 对某个代理发 CONNECT，成功返回已建立的流。
async fn open_tunnel(
    mut stream: TcpStream,
    proxy: &ResolvedProxy,
    target: &str,
) -> Option<TcpStream> {
    proxy.port?;
    let auth = if proxy.username.is_empty() {
        String::new()
    } else if proxy.password.is_empty() {
        format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64_user_pass(&proxy.username, "")
        )
    } else {
        format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64_user_pass(&proxy.username, &proxy.password)
        )
    };
    let req = format!(
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{intro}Proxy-Connection: Keep-Alive\r\n\r\n",
        intro = auth
    );
    stream.write_all(req.as_bytes()).await.ok()?;
    let (line, _) = read_headers(&mut stream).await?;
    if line.contains(" 200") {
        Some(stream)
    } else {
        None
    }
}

fn base64_user_pass(user: &str, pass: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
}

/// 普通 HTTP 代理请求转成隧道内的 origin-form，不把代理认证带给目标。
fn http_request(head: &[u8]) -> Option<(String, Vec<u8>)> {
    let end = head.windows(4).position(|part| part == b"\r\n\r\n")?;
    let text = std::str::from_utf8(&head[..end]).ok()?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?;
    let uri = first.next()?;
    let version = first.next()?;
    if first.next().is_some() || !version.starts_with("HTTP/1.") { return None; }
    let url = url::Url::parse(uri).ok()?;
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    let host = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
    let target = format!("{host}:{}", url.port_or_known_default()?);
    let mut path = url.path().to_string();
    if path.is_empty() { path.push('/'); }
    if let Some(query) = url.query() { path.push('?'); path.push_str(query); }
    let mut request = format!("{method} {path} {version}\r\n");
    for line in lines {
        let (name, _) = line.split_once(':')?;
        if ["proxy-authorization", "proxy-connection", "connection"]
            .iter().any(|key| name.eq_ignore_ascii_case(key)) { continue; }
        request.push_str(line);
        request.push_str("\r\n");
    }
    // 一条连接只服务本目标，避免同一代理连接的后续请求跨 origin 串路。
    request.push_str("Connection: close\r\n\r\n");
    let mut bytes = request.into_bytes();
    bytes.extend_from_slice(&head[end + 4..]);
    Some((target, bytes))
}

/// 处理一条客户端连接：HTTPS CONNECT 与明文 HTTP 都通过两级 CONNECT。
async fn serve_one(mut client: TcpStream, front: &ResolvedProxy, back: &ResolvedProxy) -> Option<()> {
    let (first_line, head) = read_headers(&mut client).await?;
    let tunnel_target = connect_target(&first_line);
    let (target, initial) = if let Some(target) = tunnel_target.as_ref() {
        let end = head.windows(4).position(|part| part == b"\r\n\r\n")?;
        (target.clone(), head[end + 4..].to_vec())
    } else {
        http_request(&head)?
    };

    // 第一跳：经前置代理连到第二跳代理
    let front_addr = format!("{}:{}", front.host, front.port?);
    let hop1 = TcpStream::connect(&front_addr).await.ok()?;
    let back_addr = format!("{}:{}", back.host, back.port?);
    let hop1 = open_tunnel(hop1, front, &back_addr).await?;

    // 第二跳：在隧道内对 vault 发 CONNECT（带认证）
    let hop2 = open_tunnel(hop1, back, &target).await?;

    if tunnel_target.is_some() {
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.ok()?;
    }
    let (mut cr, mut cw) = client.into_split();
    let (mut sr, mut sw) = hop2.into_split();
    if !initial.is_empty() {
        sw.write_all(&initial).await.ok()?;
    }
    let up = async {
        let _ = tokio::io::copy(&mut cr, &mut sw).await;
        let _ = sw.shutdown().await;
    };
    let down = async {
        let _ = tokio::io::copy(&mut sr, &mut cw).await;
        let _ = cw.shutdown().await;
    };
    tokio::join!(up, down);
    Some(())
}
