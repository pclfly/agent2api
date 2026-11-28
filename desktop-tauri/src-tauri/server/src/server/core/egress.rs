//! 出网统一入口：按出口缓存 reqwest Client + 出口连通性测试。
//!
//! 对照 Node 版 src/workbuddy-proxy.mjs 的 `dispatchFor` / `createDispatcher` /
//! `proxyFetch` / `testProxyConnectivity` 四块。
//!
//! ── 为什么需要缓存 Client ───────────────────────────────────
//! Node 版用 undici 的 dispatcher 缓存：每个出口一个 dispatcher（内含连接池），
//! 否则每个请求都要**重新和代理建一条 TCP 连接**，SSE 长连接场景下开销很直观。
//! reqwest 的等价物是 `Client`：`Client` 内部自带连接池，因此「一个出口一个
//! Client」就是「一个出口一个连接池」。
//!
//! ── 超时旋钮的映射（重要：Node 与 reqwest 不是一一对应）──────
//! Node 版（undici）给的是三个**传输层**超时：
//!   connectTimeout: 30s     TCP 建连（含到代理的那一段）
//!   headersTimeout: 600s    建连完成 → 收到响应头
//!   bodyTimeout:    0       响应体读取**不限时**（SSE 长连接靠调用方的 signal 控制）
//!
//! reqwest 只有两个旋钮，且语义不同：
//!   connect_timeout             ← 对应 undici 的 connectTimeout（同语义，直接映射），
//!                                 值来自设置页「请求超时 → 连接中超时」
//!   read_timeout                ← 每个读取操作之间的传输层后备：它作用于**每一次**
//!                                 read（收到头、以及之后每一段 body），每次成功读取后
//!                                 重新计时。值取「等待响应超时」与「流式空闲超时」
//!                                 两者的大者（`TimeoutSettings::read_timeout_backstop_ms`），
//!                                 保证它不会成为哪个旋钮的隐藏天花板。
//!   **不用 `.timeout()`（总超时）**：那会让 SSE 长连接在固定时刻被无条件掐断，
//!   而 Node 版明确是 `bodyTimeout: 0`（不限时）。
//!   → 与 Node 的差异：body 数据块的间隔被限制在「流空闲」设置内（Node 是完全不限时）。
//!     这个差异是**有意的**：SSE 心跳通常 15-30 秒一次，长时间没有任何数据
//!     说明连接已经僵死，此时断开比无限挂着更有用。
//!
//! 四个阶段真正的判定在转发层自己的计时器上（连接除外，它只能用建 Client
//! 时的旋钮）：等待响应头在 `upstream::request`、流空闲在 `upstream::ForwardStream`、
//! 非流式总预算在 `upstream::aggregate`。这里的两项只是传输层兜底。
//!
//! ── 缓存淘汰 ────────────────────────────────────────────────
//! Node 版：`MAX_DISPATCHERS = 24`，超出时关掉**最久未用**的那个（Map 保持
//! 插入序，命中时挪到末尾）。这里用同样的策略：`HashMap` + 最近使用序号，
//! 超限时淘汰序号最小的（即最久未用），并记录最后一轮的使用序号。
//! 与 Node 的差异：Node 的淘汰会显式 `destroyDispatcher` 关掉连接池，
//! reqwest 的 `Client` 没有「强制关闭」接口（只能 drop，drop 时连接池随句柄
//! 引用计数归零而释放）。这里就是 drop —— 效果一致，但释放时点取决于
//! 是否还有在途请求持有该 Client 的 Arc 克隆（在途请求会正常跑完）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::server::config::TimeoutSettings;
use crate::server::core::proxies::ResolvedProxy;
use crate::server::logging;

/// 默认 User-Agent，**必须设置**。
///
/// ── 为什么这条不是「顺手加的」而是必需 ────────────────────────
/// reqwest 默认**不发** User-Agent 头；undici（Node 版用的 fetch）默认发
/// `undici`。实测（2026-09）计费接口在缺失 User-Agent 时直接返回
/// `HTTP 403 {"code":10085,"msg":"请求不合法，如有疑问请联系客服"}`，
/// 带上任意非空 UA 就正常返回 `code:0`。
///
/// 换句话说：不设这个头，Rust 版会在「Node 版跑得通」的同一账号上稳定复现 403。
/// 这里取 `undici` 与 Node 版完全一致 —— 上游看到的就是同一个 UA，
/// 不做「顺手改成 WorkBuddy 客户端 UA」这种会改变上游风控判定的改动
/// （计费链路 Node 版本来就不带客户端 UA，只有 banner 的白名单头带）。
///
/// 客户端级默认头**不会覆盖**请求级头（reqwest 只在 HeaderMap 空缺时插入），
/// 所以 banner 的 `whitelistHeaders` 里那个真正的 WorkBuddy UA 依然生效。
const DEFAULT_USER_AGENT: &str = "undici";

/// Client 缓存上限（对照 Node 版 MAX_DISPATCHERS）
const MAX_CLIENTS: usize = 24;

/// 出口 IP 查询服务：拿不到只当作附加信息缺失，不影响连通性结论
const IP_ECHO_URL: &str = "https://api.ipify.org?format=json";
/// 连通性测试的默认目标：**上游站点**而不是第三方站点（判据见 test_connectivity）。
/// 用户可在「网络代理」页的设置里换成自家上游（`core::proxy_settings::test_url`），
/// 未配置（空）时回落到这里 —— 字面量与 `core::proxy_settings::DEFAULT_TEST_URL`
/// 保持一致，改一处要同步另一处。
const DEFAULT_TEST_URL: &str = "https://copilot.tencent.com/v2/config";
/// 连通性测试默认超时
const DEFAULT_TEST_TIMEOUT_MS: u64 = 15_000;
/// 出口 IP 查询的超时上限（即便测试超时给得更大，也不要在这里耗太久）
const IP_LOOKUP_MAX_MS: u64 = 6_000;

/// 缓存里的一个 Client：`(最近一次取用的序号, 客户端)`
struct CacheEntry {
    used_at: u64,
    client: Arc<reqwest::Client>,
}

/// 出口 → Client 的缓存。
///
/// 键包含出口身份与凭据的 SHA-256，不保留凭据明文。同地址不同认证、
/// 不同临时实例 generation 必须使用不同连接池；TLS 与超时旋钮也进键。
#[derive(Default)]
struct ClientCache {
    entries: HashMap<String, CacheEntry>,
    /// 单调递增的取用序号（替代 Node 用 Map 插入序做的 LRU）
    clock: u64,
}

static CLIENTS: Mutex<Option<ClientCache>> = Mutex::new(None);

/// 直连缓存的独立身份（代理身份使用完整字段的哈希）。
///
/// 直连（proxy 为 None）不在这里 —— 它走独立的 `DIRECT` 键，
/// 保证「某个出口被淘汰」不会把直连的客户端也一起丢掉。
const DIRECT_KEY: &str = "__direct__";

/// 出口缓存键；非法配置构造失败不会写入缓存，严格入口原样返回错误。
///
/// `timeouts` 拼在键里：两项传输层超时（连接 / 读取后备）是**建 Client 时**
/// 固定的（reqwest 没有逐请求改它们的入口），配置一改必须建新 Client ——
/// 把值放进键里，「改设置 → 下一次取用自动命中新键 → 新客户端」就是自然结果，
/// 旧值对应的条目由 LRU 淘汰（在途请求仍持着旧 Client 的 Arc 跑完）。
fn cache_key(proxy: Option<&ResolvedProxy>, timeouts: &TimeoutSettings) -> String {
    cache_key_with_tls(proxy, timeouts, false)
}

/// source 携带运行时实例 generation；凭据只以哈希进入缓存和 breaker 身份。
/// 显式序列化字段边界，避免字符串拼接产生碰撞；展示 label 不影响连接身份。
pub(crate) fn route_identity(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
    system_proxy_when_unset: bool,
) -> String {
    use sha2::{Digest, Sha256};
    fn hop(proxy: &ResolvedProxy) -> (&str, &str, &str, Option<u16>, &str, &str) {
        (&proxy.source, &proxy.protocol, &proxy.host, proxy.port, &proxy.username, &proxy.password)
    }
    let identity = serde_json::to_vec(&(
        proxy.map(hop), front.map(hop), system_proxy_when_unset,
    )).unwrap_or_default();
    format!("{:x}", Sha256::digest(identity))
}

fn cache_key_with_tls(
    proxy: Option<&ResolvedProxy>,
    timeouts: &TimeoutSettings,
    accept_any_cert: bool,
) -> String {
    let egress = if proxy.is_some() { route_identity(proxy, None, false) } else { DIRECT_KEY.to_string() };
    format!("{egress}|c{}|r{}|tls{}", timeouts.connect_ms(),
        timeouts.read_timeout_backstop_ms(), if accept_any_cert { "any" } else { "verify" })
}

/// 构造代理 URI：`协议://[用户名[:密码]@]主机:端口`。
///
/// 用户名/密码按 Node 版 `buildProxyUrl` 做百分号编码（对照 JS 的
/// `encodeURIComponent`）—— 代理密码里出现 `@` `:` `/` 时不编码会把 URI 拆坏。
/// IPv6 主机按 Node 的做法加方括号（`::1` → `[::1]`）。
///
/// **socks5 映射成 socks5h**（有意偏离 Node 的 URI 字面量，行为却更贴近）：
/// undici 的 Socks5ProxyAgent 把目标主机名按域名（ATYP=0x03）交给代理去解析，
/// 即「远端解析」；而 reqwest 的 `socks5://` 是**本地**解析（socks5h 才是远端）。
/// 用户配 socks5 出口往往正是为了绕开本机 DNS 污染，用 `socks5://` 会让这个
/// 意图落空。因此这里在构造 reqwest 代理 URI 时换成 socks5h ——
/// 账号里存的、UI 上显示的仍然是 socks5，只有内部实现换了个等价 scheme。
fn build_proxy_url(proxy: &ResolvedProxy) -> String {
    let auth = if proxy.username.is_empty() {
        String::new()
    } else if proxy.password.is_empty() {
        format!("{}@", urlencoding(&proxy.username))
    } else {
        format!("{}:{}@", urlencoding(&proxy.username), urlencoding(&proxy.password))
    };
    let needs_brackets = proxy.host.contains(':') && !proxy.host.starts_with('[');
    let host = if needs_brackets {
        format!("[{}]", proxy.host)
    } else {
        proxy.host.clone()
    };
    let scheme = if proxy.protocol == "socks5" { "socks5h" } else { &proxy.protocol };
    format!("{}://{}{}:{}", scheme, auth, host, proxy.port.unwrap_or(0))
}

/// 百分号编码（对照 JS 的 `encodeURIComponent`）。
///
/// 与 core::auth::urlencoding 是同一套编码规则，但那个函数在 auth 模块里
/// 承载的是「查询串编码」的语义；这里为了不让 egress 依赖 auth（auth 已经
/// 依赖了出网），复制一份实现。规则本身只有 4 行，重复的代价小于引入依赖环。
fn urlencoding(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
        {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 去掉代理 URI 里的凭证，供日志展示（密码不进日志）
fn describe_proxy(proxy: &ResolvedProxy) -> &str {
    if proxy.label.is_empty() {
        &proxy.host
    } else {
        &proxy.label
    }
}

/// 公共的 ClientBuilder 设置（两个出口构造共用的那一段）。
///
/// 抽出来是因为 `build_client`（显式出口）与 `build_system_proxy_client`
/// （跟随系统代理）只差「代理怎么装」一段，超时 / UA / 连接池必须逐字一致。
fn base_builder(timeouts: &TimeoutSettings) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(timeouts.connect_ms()))
        // 单次读取超时（等响应头 + 数据块间隔的传输层后备，取两项设置的大者）；
        // **没有**设总超时（.timeout()）—— 那会掐断 SSE 长连接。各阶段真正的
        // 判定在转发层自己的计时器上（见 egress 头部的旋钮映射与模块头）
        .read_timeout(Duration::from_millis(timeouts.read_timeout_backstop_ms()))
        // 默认 UA（理由见 DEFAULT_USER_AGENT）：不设会被计费接口判为「请求不合法」
        .user_agent(DEFAULT_USER_AGENT)
        .pool_idle_timeout(Some(Duration::from_secs(90)))
        .pool_max_idle_per_host(8)
}

/// 构造一个出口对应的 reqwest Client。
///
/// 注意 `Builder::proxy()` 会**同时关掉系统代理自动探测**（reqwest 的文档明说
/// "Adding a proxy will disable the automatic usage of the system proxy"）——
/// 这正是我们要的：出口由账号配置决定，不能被 `HTTPS_PROXY` 之类环境变量
/// 悄悄改写（否则「直连」可能实际上走了环境里的代理，与 UI 显示不符）。
/// 反过来，构造**直连** Client 时必须显式 `.no_proxy()`：reqwest 默认会去读
/// 环境变量里的代理设置，不关掉的话用户机器上设了 `HTTPS_PROXY` 就会
/// 「配置为直连却走了代理」。
/// 出口构造器：`no_redirect` 为真时**不自动跟随 3xx**，TLS 仅显式放宽。
///
/// 为什么需要这个开关：多步登录链路（商汤日日新的 OAuth2 + PKCE，见
/// `providers::custom::sensenova_auth`）要自己读每一步的 `Location` 与
/// `Set-Cookie`，自动跟转会把这些中间响应吞掉。reqwest 0.12 的跳转策略只能
/// 在建 Client 时定（`RequestBuilder` 上没有逐请求的 `redirect()`），
/// 所以它做成一个构造开关而不是请求参数。
fn build_client_with(
    proxy: Option<&ResolvedProxy>,
    timeouts: &TimeoutSettings,
    no_redirect: bool,
    accept_any_cert: bool,
) -> Result<reqwest::Client, String> {
    validate_account_route(proxy, None)?;
    let mut builder = base_builder(timeouts).danger_accept_invalid_certs(accept_any_cert);
    if no_redirect {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }

    match proxy {
        None => {
            // 显式关闭系统代理探测：配置为直连就必须真的直连
            builder = builder.no_proxy();
        }
        Some(proxy) => {
            let port = proxy
                .port
                .ok_or_else(|| format!("代理端口非法（{}）", describe_proxy(proxy)))?;
            let url = build_proxy_url(&ResolvedProxy { port: Some(port), ..proxy.clone() });
            // Proxy::all 返回 Result：release 是 panic=abort，绝不能用 unwrap
            let parsed = reqwest::Proxy::all(&url)
                .map_err(|error| format!("代理地址无效（{}）: {error}", describe_proxy(proxy)))?;
            // reqwest 从 URI 里解析用户名/密码作为 basic auth（build_proxy_url 已编码），
            // http/socks5 两种协议都支持；这里不再单独调 basic_auth，
            // 免得两个来源的凭证打架
            builder = builder.proxy(parsed);
        }
    }

    builder
        .build()
        .map_err(|error| format!("创建 HTTP 客户端失败: {error}"))
}

/// 构造一个**跟随系统代理**的 Client（Windows / macOS 的系统设置 + 环境变量）。
///
/// ── 为什么需要第三条出口 ────────────────────────────────────
/// 另外两条出口（直连 / 指定代理）都显式关掉了 reqwest 的自动探测：
/// 转发链路的出口由账号配置决定，不能被机器环境悄悄改写 —— 这条口径对转发
/// 是对的，但对「没有账号可挂」的请求不成立：
///   - **登录链路**（Antigravity 的换码 / userinfo / 粘贴校验 / project 发现）：
///     此刻账号还不存在，谈不上「账号配了什么出口」；
///   - **Antigravity 的账号级请求**在账号未显式配代理时（刷新 / 目录）：
///     它的上游是 Google，多数网络里只有经代理才可达，而用户机器上「已经能
///     访问 Google 的那个代理」就写在系统设置里（浏览器能打开授权页正是靠它）。
/// 因此这条出口的语义是「与浏览器同口径」：系统配了代理就跟随它，没配就是
/// 直连 —— 不是「一定走代理」。显式配了代理的账号仍走 `client_for(Some(..))`。
fn build_system_proxy_client(timeouts: &TimeoutSettings) -> Result<reqwest::Client, String> {
    // 既不调 `.no_proxy()` 也不调 `.proxy()`：reqwest 的 `auto_sys_proxy`
    // 因此保持默认开启（`system-proxy` feature，见 server/Cargo.toml 的说明）
    base_builder(timeouts)
        .build()
        .map_err(|error| format!("创建 HTTP 客户端失败: {error}"))
}

/// **不自动跟随跳转**、也不进缓存的 Client（每次调用新建一个）。
///
/// 只服务需要自己管 Cookie、逐步读 `Location` / `Set-Cookie` 的多步登录链路
/// （商汤日日新，见 `providers::custom::sensenova_auth`）——那种链路一步一跳，
/// 自动跟转会吞掉中间响应，而 reqwest 的跳转策略只能建 Client 时定。
/// 不进 LRU 缓存是刻意的：跳转策略与其它出口的 key 不同维，混进同一张表会
/// 让「同一个代理有时跟转、有时不跟」这种最难查的行为分叉成为可能；而登录
/// 是低频动作（每个账号一天几次），新建 Client 的代价可以忽略。
///
/// 构造失败退回 `client_for(proxy)`（自动跟转的那条出口）：那条链路会失败，
/// 但错误会如实回到用户面前 —— 硬约束是绝不 panic（release 是 panic=abort）。
pub fn client_without_redirects(proxy: Option<&ResolvedProxy>) -> Arc<reqwest::Client> {
    let timeouts = crate::server::config::timeout_settings();
    match build_client_with(proxy, &timeouts, true, false) {
        Ok(client) => Arc::new(client),
        Err(error) => {
            logging::log(
                "[Upstream]",
                &format!("⚠️ {error}（不跟跳转的出口回退自动跟转）"),
            );
            client_for(proxy)
        }
    }
}

pub fn image_download_client(
    proxy: Option<&ResolvedProxy>,
    system_proxy_when_unset: bool,
    host: &str,
    addresses: &[std::net::SocketAddr],
) -> Result<reqwest::Client, String> {
    resolved_client(proxy, system_proxy_when_unset, host, addresses)
}

pub fn resolved_client(
    proxy: Option<&ResolvedProxy>,
    system_proxy_when_unset: bool,
    host: &str,
    addresses: &[std::net::SocketAddr],
) -> Result<reqwest::Client, String> {
    resolved_route_client(proxy, None, system_proxy_when_unset, host, addresses, false)
}

/// policy DNS/origin 容错不能丢掉前置跳；只有完全无显式代理时可跟随系统代理。
/// 地址固定仅作用于直连，不能绕开任一显式代理的远端 DNS。
pub fn resolved_route_client(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
    system_proxy_when_unset: bool,
    host: &str,
    addresses: &[std::net::SocketAddr],
    accept_any_cert: bool,
) -> Result<reqwest::Client, String> {
    let effective = effective_route_proxy(proxy, front)?;
    let timeouts = crate::server::config::timeout_settings();
    let mut builder = base_builder(&timeouts)
        .danger_accept_invalid_certs(accept_any_cert)
        .redirect(reqwest::redirect::Policy::none());
    if effective.is_none() && !system_proxy_when_unset && !addresses.is_empty() {
        builder = builder.resolve_to_addrs(host, addresses);
    }
    if let Some(proxy) = effective.as_ref() {
        let parsed = reqwest::Proxy::all(build_proxy_url(proxy))
            .map_err(|_| "代理地址无效".to_string())?;
        builder = builder.no_proxy().proxy(parsed);
    } else if !system_proxy_when_unset {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|_| "无法创建出站连接".to_string())
}

pub fn client_for_github(proxy: Option<&ResolvedProxy>) -> Result<Arc<reqwest::Client>, String> {
    let timeouts = crate::server::config::timeout_settings();
    let key = format!("github|{}", cache_key(proxy, &timeouts));
    {
        let mut guard = lock_clients();
        let cache = guard.get_or_insert_with(ClientCache::default);
        cache.clock += 1;
        let now = cache.clock;
        if let Some(entry) = cache.entries.get_mut(&key) {
            entry.used_at = now;
            return Ok(entry.client.clone());
        }
    }
    // 跳转逐跳检查域名和凭证，客户端构造失败不能回落到自动跟转的客户端。
    let client = Arc::new(build_client_with(proxy, &timeouts, true, false)?);
    let mut guard = lock_clients();
    let cache = guard.get_or_insert_with(ClientCache::default);
    cache.clock += 1;
    let now = cache.clock;
    if let Some(entry) = cache.entries.get_mut(&key) {
        entry.used_at = now;
        return Ok(entry.client.clone());
    }
    while cache.entries.len() >= MAX_CLIENTS {
        let Some(oldest) = cache
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.used_at)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        cache.entries.remove(&oldest);
    }
    cache.entries.insert(
        key,
        CacheEntry {
            used_at: now,
            client: client.clone(),
        },
    );
    Ok(client)
}

/// 跟随系统代理的 Client（进程级缓存一份）。
///
/// 与 `client_for` 不同**不进 LRU**：它没有「出口参数」这一维，进程内一份
/// 即可。系统代理改了要重启网关才生效（reqwest 在 build 时探测一次）——
/// 登录与 Antigravity 的请求都是低频操作，这个取舍不影响正确性。
pub fn client_for_system_proxy() -> Arc<reqwest::Client> {
    static CLIENT: OnceLock<Arc<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let timeouts = crate::server::config::timeout_settings();
            Arc::new(build_system_proxy_client(&timeouts).unwrap_or_else(|error| {
                // 这条与 client_for 的兜底同一取舍：构造失败只可能发生在
                // TLS 后端初始化（几乎不可能），记一次日志即可。这里的兜底
                // **保持「跟随系统代理」语义**（Client::new() 的 auto_sys_proxy
                // 同样默认开启），只是少了自定义超时。
                logging::log("[Upstream]", &format!("⚠️ {error}，系统代理出口回退默认客户端"));
                reqwest::Client::new()
            }))
        })
        .clone()
}

/// 取（或创建）某个出口对应的 Client；`proxy` 为 None 时是直连客户端。
///
/// 返回 `Arc<Client>`：调用方克隆这个 Arc 而不是 Client 本身
/// （reqwest 的 Client 内部已经是 Arc，但显式包一层让缓存与丢弃的语义更清楚）。
///
/// ── 为什么构造在锁外 ──────────────────────────────────────
/// `reqwest::Proxy::all(...)` 对 socks5 URI 会调 `url.socket_addrs()` 做一次
/// **阻塞式 DNS 解析**（http 代理不需要，但 socks 分支要走）。硬约束是
/// 「持锁不阻塞」—— 所以在锁外构造，锁内只做一次查表 + 插入。
/// 并发构造同一个出口时两次都建 Client（各自持自己的连接池），
/// 后者覆盖前者 —— 最坏结果是多建了一个池，不影响正确性。
pub fn client_for(proxy: Option<&ResolvedProxy>) -> Arc<reqwest::Client> {
    client_for_with_tls(proxy, false)
}

/// 兼容客户端入口；严格的维护/测试/两跳调用必须用 try_client_for_with_tls。
/// 构造失败的历史直连兜底不进入缓存，不能污染随后严格调用。
pub fn client_for_with_tls(proxy: Option<&ResolvedProxy>, accept_any_cert: bool) -> Arc<reqwest::Client> {
    match try_client_for_with_tls(proxy, accept_any_cert) {
        Ok(client) => client,
        Err(error) => {
            logging::log("[Upstream]", &format!("{error}，本次回退直连"));
            Arc::new(reqwest::Client::builder().no_proxy().build().unwrap_or_else(|_| reqwest::Client::new()))
        }
    }
}

pub fn try_client_for_with_tls(
    proxy: Option<&ResolvedProxy>,
    accept_any_cert: bool,
) -> Result<Arc<reqwest::Client>, String> {
    // 超时、TLS、generation 和凭据身份均在缓存键中。
    let timeouts = crate::server::config::timeout_settings();
    let key = cache_key_with_tls(proxy, &timeouts, accept_any_cert);
    // ① 先查缓存（快速路径）
    {
        let mut guard = lock_clients();
        let cache = guard.get_or_insert_with(ClientCache::default);
        cache.clock += 1;
        let now = cache.clock;
        if let Some(entry) = cache.entries.get_mut(&key) {
            entry.used_at = now;
            return Ok(entry.client.clone());
        }
    }
    // ② 未命中才构造（锁外，可能阻塞）
    let client = Arc::new(build_client_with(proxy, &timeouts, false, accept_any_cert)?);
    // ③ 回填缓存（锁内只做插入与淘汰）
    let mut guard = lock_clients();
    let cache = guard.get_or_insert_with(ClientCache::default);
    cache.clock += 1;
    let now = cache.clock;
    // 并发情况下可能已有别的线程放进去了 —— 用先到的那个，少丢一个连接池
    let client = match cache.entries.get(&key) {
        Some(entry) => entry.client.clone(),
        None => {
            // 超限淘汰最久未用的（Node 的 idleDispatcher 语义：Map 插入序 + 命中挪末尾）
            while cache.entries.len() >= MAX_CLIENTS {
                let Some(oldest) = cache
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.used_at)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                cache.entries.remove(&oldest);
            }
            cache.entries.insert(key, CacheEntry { used_at: now, client: client.clone() });
            client
        }
    };
    Ok(client)
}

/// 取 Client 缓存的锁；锁中毒（某次持锁 panic）不致命，接管内部数据继续用
fn lock_clients() -> std::sync::MutexGuard<'static, Option<ClientCache>> {
    match CLIENTS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

// ─── 出口连通性测试 ─────────────────────────────────────────

/// 出口连通性测试结果（对应 Node 版 testProxyConnectivity 的返回对象）。
#[derive(Clone, Debug)]
pub struct ConnectivityResult {
    pub success: bool,
    pub status: Option<u16>,
    pub ip: String,
    pub duration_ms: i64,
    pub error: Option<String>,
}

impl ConnectivityResult {
    /// 转成响应 JSON：`{success, status?, ip?, durationMs, error?}`
    /// （字段只在有值时出现，与 Node 的对象字面量一致）
    pub fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("success".to_string(), Value::Bool(self.success));
        if self.success {
            if let Some(status) = self.status {
                map.insert("status".to_string(), Value::from(status));
            }
            map.insert("ip".to_string(), Value::String(self.ip.clone()));
        }
        map.insert("durationMs".to_string(), Value::from(self.duration_ms));
        if let Some(error) = &self.error {
            map.insert("error".to_string(), Value::String(error.clone()));
        }
        Value::Object(map)
    }
}

/// 出口 IP 查询（附加信息，失败只返回空串）。
///
/// 单独打 ipify 而不是从上游响应里读 —— 上游不回显客户端 IP；
/// 查不到不代表出口不可用，所以这里的错误一律吞掉。
async fn read_exit_ip(client: &reqwest::Client, proxy: Option<&ResolvedProxy>, timeout_ms: u64) -> String {
    let _ = proxy; // 出口已由 client 决定；保留参数是为了调用处可读
    let request = client
        .get(IP_ECHO_URL)
        .header("Accept", "application/json")
        .timeout(Duration::from_millis(timeout_ms));
    let Ok(response) = request.send().await else {
        return String::new();
    };
    if !response.status().is_success() {
        return String::new();
    }
    let Ok(text) = response.text().await else {
        return String::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => value
            .get("ip")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_default(),
        // 返回的不是 JSON（某些镜像返回纯文本 IP）时截断到 64 字符直接用
        Err(_) => text.trim().chars().take(64).collect(),
    }
}

/// 连通性测试专用的**独立**客户端：不进 LRU 缓存、不与其它出口共享连接池。
///
/// 为什么不能复用 [`client_for`]：出口缓存的键只有「协议 / 主机 / 端口 / 凭据」，
/// 而订阅节点的统一测试口（`sub_kernel::runtime::select_test_node`）是**同一个**
/// `127.0.0.1:<testPort>` 后面切换不同节点 —— 在缓存看来它们全是同一个出口。
/// 复用缓存客户端会把上一条节点建立的 keep-alive 隧道一起带过来，内核里的
/// 策略组虽然切了，新连接却没有建立，于是批量测试里排在后面的节点都从第一个
/// 节点的 IP 出去。探针问的是「此刻的出口通不通」，必须当场建新连接，与
/// [`account_route_client`] 同一取舍。构造失败如实返回（不回退缓存或直连）。
fn test_client(proxy: Option<&ResolvedProxy>) -> Result<reqwest::Client, String> {
    build_client_with(proxy, &crate::server::config::timeout_settings(), false, false)
}

/// 测试某个出口是否可用。
///
/// 判据是「能否连上 WorkBuddy 上游」，而**不是**能否访问第三方站点：
/// 上游在国内可直连、国外站点常常恰恰相反，用第三方站点当判据会把能用的
/// 配置报成失败。只要能拿到 HTTP 响应（含 401/404 这类未鉴权响应）就算通。
///
/// `target_url` 为 None 时用 `https://copilot.tencent.com/v2/config`。
pub async fn test_connectivity(
    proxy: Option<&ResolvedProxy>,
    timeout_ms: u64,
    target_url: Option<&str>,
) -> ConnectivityResult {
    let started = logging::now_ms();
    let url = target_url.unwrap_or(DEFAULT_TEST_URL);
    let client = match test_client(proxy) {
        Ok(client) => client,
        Err(error) => {
            return ConnectivityResult {
                success: false,
                status: None,
                ip: String::new(),
                duration_ms: logging::now_ms() - started,
                error: Some(error),
            };
        }
    };
    let request = client
        .get(url)
        .header("Accept", "application/json")
        // 单请求超时覆盖这里（测试用的是总超时，与 Node 的 AbortSignal.timeout 同语义；
        // 客户端上的 read_timeout 不会妨碍它 —— 总超时更短就先触发）
        .timeout(Duration::from_millis(timeout_ms));
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let duration_ms = logging::now_ms() - started;
            // 只关心「连得上」，不读响应体（drop 掉即可，连接会回到池里或直接关闭）
            drop(response);
            let ip = read_exit_ip(&client, proxy, timeout_ms.min(IP_LOOKUP_MAX_MS)).await;
            ConnectivityResult {
                success: true,
                status: Some(status),
                ip,
                duration_ms,
                error: None,
            }
        }
        Err(error) => ConnectivityResult {
            success: false,
            status: None,
            ip: String::new(),
            duration_ms: logging::now_ms() - started,
            error: Some(if error.is_timeout() {
                // 照抄 Node 的文案（秒数四舍五入到整秒）
                format!("连接超时（{} 秒）", (timeout_ms as f64 / 1000.0).round() as i64)
            } else {
                describe_error_detail(&error)
            }),
        },
    }
}

/// 用默认超时与测试目标测试出口（路由层的入口）。
///
/// 测试目标：代理设置里自定义的网址优先（`core::proxy_settings::test_url`），
/// 未配置回落 `DEFAULT_TEST_URL` —— 「网络代理」页设置弹窗的写入方，
/// 语义见 `core::proxy_settings` 的模块头。
pub async fn test_proxy(proxy: Option<&ResolvedProxy>) -> ConnectivityResult {
    let url = crate::server::core::proxy_settings::test_url();
    test_connectivity(
        proxy,
        DEFAULT_TEST_TIMEOUT_MS,
        url.as_deref().or(Some(DEFAULT_TEST_URL)),
    )
    .await
}

/// 错误链的可读描述（对照 Node 版 `proxyErrorDetail`）。
///
/// Node 版从 `error.cause` 一路下钻拼出 `分段 → 分段`，因为 undici 的连接类
/// 错误（ECONNREFUSED / ETIMEDOUT）常挂在 cause 上。reqwest 的错误链用
/// `source()` 表达（如 `error sending request` → `client error (Connect)` →
/// `tcp connect error` → `Connection refused`），所以这里用
/// `std::error::Error::source()` 做同样的下钻。
///
/// 去重是必要的：reqwest 的若干层 source 文案会重复（如 `error sending request`）。
pub fn describe_error_detail(error: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    // 顶层 reqwest 错误自己的文案（含 URL 与超时语义）
    let head = error.to_string();
    if !head.is_empty() {
        parts.push(head);
    }
    let mut current: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(error);
    while let Some(source) = current {
        let text = source.to_string();
        if !text.is_empty() && !parts.iter().any(|part| part == &text) {
            parts.push(text);
        }
        current = source.source();
    }
    if parts.is_empty() {
        return "未知错误".to_string();
    }
    parts.join(" → ")
}

/// 出口的公开描述（`{label, host, port}`，不含用户名/密码）——
/// 路由层在测试响应里回显它，方便前端在结果旁标明测的是哪个出口。
pub fn describe_public(proxy: Option<&ResolvedProxy>) -> Value {
    match proxy {
        None => Value::Null,
        Some(proxy) => json!({
            "label": proxy.label,
            "host": proxy.host,
            "port": proxy.port_json(),
        }),
    }
}

/// 一次发送**实际走出的出口**（凭证无关的可达事实）。
///
/// ── 与 `proxy_rotate::EgressNode` 不是一回事 ────────────────────
/// 那个是**代理池条目快照**（`proxy_id` / `protocol` / `on_demand`），回答
/// 「轮询档现在选中了哪条池条目」，供账号页展示；本类型回答的是「这一次
/// 上游请求从哪儿出去」—— 可能压根没有池条目（直连、跟随系统代理），
/// 也可能是两跳链。两者的字段因此没有交集，各自独立定义。
///
/// ── 为什么 `kind` 是字符串而不是枚举 ──────────────────────────
/// 它要跨模块交给记账点（`upstream::usage` → `request_stats`）落进请求日志的
/// `attemptDetails` JSON 列，最终出现在报表与前端 —— 契约里它就是字符串
/// （与 `attempt.provider` 存 provider id 同一理由）。前端对未知取值一律
/// 当「动态名字」渲染，所以后端将来加一种档位不会让老前端渲染成空白。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EgressNode {
    /// 池条目 id（轮询 / 池档才有；直连、系统代理与手填 host:port 为空串）
    #[serde(default)]
    pub id: String,
    /// 展示名：池条目的 label（订阅节点即节点名），静态档位是固定文案
    #[serde(default)]
    pub name: String,
    /// 出口主机（静态档位为空串 —— 那几种档位没有已知端点）
    #[serde(default)]
    pub host: String,
    /// 出口端口（None = 没有已知端口，落库为 null 而不是 0）
    #[serde(default)]
    pub port: Option<u16>,
    /// 是否临时端点（按需拉起的订阅节点监听器；见 `sub_kernel::TemporaryLease`）
    #[serde(default)]
    pub temporary: bool,
    /// 档位：`proxy` / `chain` / `direct` / `system` / `unknown`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

impl EgressNode {
    fn static_kind(kind: &str, name: &str) -> Self {
        Self {
            id: String::new(),
            name: name.to_string(),
            host: String::new(),
            port: None,
            temporary: false,
            kind: Some(kind.to_string()),
        }
    }

    /// 明确直连（账号没配代理）。
    pub fn direct() -> Self {
        Self::static_kind("direct", "直连")
    }

    /// 账号没配代理、本家能力位要求**跟随系统代理**：走操作系统代理出去，
    /// 但端点由系统决定、本进程看不到。
    pub fn system() -> Self {
        Self::static_kind("system", "系统代理自动（端点未知）")
    }

    /// 出口无法归因（本进程没参与这次发送）。宁可如实说未知，也不写成直连 ——
    /// 「没记录」与「确实直连」是两件事，把后者当前者会让用户以为账号在裸奔。
    pub fn unknown() -> Self {
        Self::static_kind("unknown", "出口未知")
    }

    /// 一个真实代理出口。`label` 为空时按 `主机:端口` 兜底 —— 池条目一定带
    /// label（`proxy_pool::resolve_entry` 会填），手填 host:port 的账号不会。
    pub fn proxy(proxy: &ResolvedProxy) -> Self {
        let name = if proxy.label.trim().is_empty() {
            format!("{}:{}", proxy.host, proxy.port.map(|port| port.to_string()).unwrap_or_else(|| "?".to_string()))
        } else {
            proxy.label.clone()
        };
        Self {
            id: String::new(),
            name,
            host: proxy.host.clone(),
            port: proxy.port,
            // 与 `proxy_pool` 的临时节点同一条判据（source 前缀），不另立一套
            temporary: proxy.source.starts_with("temporary:"),
            kind: Some("proxy".to_string()),
        }
    }

    /// 记上出口的池条目 id（轮询 / 池档的稳定身份）。
    ///
    /// 为什么值得记：名字会随订阅刷新变（节点改名、重排），端口会随监听器重建
    /// 变，只有池条目 id 能把「日志里这一次」与「池里那一条」对上。
    pub fn with_id(mut self, id: &str) -> Self {
        if self.id.is_empty() {
            self.id = id.trim().to_string();
        }
        self
    }

    /// 前面还有一跳（`frontProxy`）：名字排成 `前置 → 第二跳`。
    ///
    /// 顺序不是随意的：请求**真的**先经前置跳出去（Clash 选地区），再由第二跳
    /// 注入凭据。反过来写会让人以为地区由第二跳决定。
    pub fn with_front(mut self, front: &ResolvedProxy) -> Self {
        self.name = format!("{} → {}", Self::proxy(front).name, self.name);
        // 两跳链没有单条 pool id 能代表它；留下空 id 比留下第二跳的 id 更诚实
        self.id = String::new();
        // 任一跳是临时端点，整条链就依赖那个临时监听器
        self.temporary = self.temporary || front.source.starts_with("temporary:");
        self.kind = Some("chain".to_string());
        self
    }
}

/// 按一次发送的出口参数取出观测快照。
///
/// 三态与 `TransportRequest` 的构造口径一一对应（`upstream::request`）：
///   · `proxy` 有值 → 真实出口（`front` 同时有值则是两跳链）；
///   · `proxy` 无值且 `system_proxy_when_unset` → 系统代理；
///   · 其余 → 显式直连。
///
/// `id` 是出口的池条目 id（轮询 / 池档的稳定身份；没有就传空串）。**为什么
/// 由这里分配而不是给调用方一个 setter**：只有这一处知道最终档位，而两跳链不
/// 该带单条池条目的 id —— 落在调用方就会变成「先设 id 还是先接前置跳」的顺序
/// 依赖，那正是最容易写错的地方。
///
/// 调用点必须与**真正取客户端**的那一处同源：这份快照声称的是「这次从哪儿
/// 出去」，在选路阶段提前取会和实际发送分叉（例如准入失败后换出口重发）。
pub fn observation(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
    system_proxy_when_unset: bool,
    id: &str,
) -> EgressNode {
    let mut node = match (proxy, front) {
        // 名字会随订阅刷新变（节点改名、重排），端口会随监听器重建变 ——
        // 只有池条目 id 能把「日志里这一次」与「池里那一条」对上
        (Some(back), Some(front)) => EgressNode::proxy(back).with_front(front),
        (Some(back), None) => {
            let mut node = EgressNode::proxy(back);
            node.id = id.trim().to_string();
            node
        }
        (None, _) if system_proxy_when_unset => EgressNode::system(),
        (None, _) => EgressNode::direct(),
    };
    // 静态档位（直连 / 系统代理）不认池条目 id：传进来也丢掉
    if node.kind.as_deref() != Some("proxy") {
        node.id = String::new();
    }
    node
}

// ── 两跳出口（前置代理 + 第二跳）─────────────────────────────────
//
// v3.4.0 把两跳链路整体删掉了，`ResolvedProxy` 只剩单跳语义。但账号记录里的
// `frontProxy` 仍是存量契约（本地库里已有配置），删掉会让这些账号**静默退回
// 直连** —— 出口地区变了，上游按地区拦截时表现为莫名其妙的 401/403。
//
// 这里补回四件事：
//   1. `validate_account_route`：两跳的配置闸门（只支持 HTTP CONNECT）；
//   2. `chain_local_proxy`：把 `ChainEndpoint` 变成 reqwest 能用的单跳描述；
//   3. `client_for_route`：两跳时先建中转再取客户端；
//   4. `test_account_route`：账号链路探针（只 GET origin，不带凭证）。

/// 两跳的配置闸门：协议、主机、端口，以及「前置跳必须有第二跳」。
///
/// 两跳实现只会发明文 HTTP CONNECT，不能把 SOCKS 或 HTTPS 代理当 HTTP 用；
/// 单跳仍沿用已有的 HTTP / SOCKS5 能力。
pub fn validate_account_route(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
) -> Result<(), String> {
    if front.is_some() && proxy.is_none() {
        return Err("frontProxy 需要同时配置 proxy（第二跳代理）".to_string());
    }
    for (name, hop) in [("proxy", proxy), ("frontProxy", front)] {
        let Some(hop) = hop else { continue };
        if !matches!(hop.protocol.as_str(), "http" | "socks5") {
            return Err(format!("{name}: 代理协议只支持 http 或 socks5"));
        }
        if front.is_some() && hop.protocol != "http" {
            return Err(format!("{name}: 两跳代理链只支持 HTTP CONNECT，两跳协议均须为 http"));
        }
        let valid_host = if hop.host.contains(':') || hop.host.contains('[') || hop.host.contains(']') {
            // 只接受完整裸IPv6或成对方括号，拒绝URI端口/用户信息和残缺括号。
            let host = hop.host.strip_prefix('[').and_then(|value| value.strip_suffix(']'))
                .unwrap_or(&hop.host);
            host.parse::<std::net::Ipv6Addr>().is_ok()
        } else {
            url::Host::parse(&hop.host).is_ok()
        };
        if hop.port.is_none() || hop.port == Some(0) || hop.host.is_empty() || !valid_host
            || hop.host.chars().any(|ch| ch.is_whitespace() || ch.is_control() || "/\\@?#".contains(ch))
        {
            return Err(format!("{name}: 代理主机或端口无效"));
        }
    }
    Ok(())
}

/// 把两跳中转的本地入口描述成一个普通单跳代理（交给 reqwest）。
///
/// 中转不需要认证：两跳的凭据在建立隧道时已经用掉，本机回环端口不该再要求
/// 一次 `Proxy-Authorization`。
fn chain_local_proxy(endpoint: &super::proxy_chain::ChainEndpoint) -> Result<ResolvedProxy, String> {
    let address: std::net::SocketAddr = endpoint
        .local_addr
        .parse()
        .map_err(|_| "代理链本地端点无效".to_string())?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("代理链本地端点必须是有效的 loopback 地址".to_string());
    }
    Ok(ResolvedProxy {
        source: "custom".to_string(),
        protocol: "http".to_string(),
        host: address.ip().to_string(),
        port: Some(address.port()),
        username: String::new(),
        password: String::new(),
        label: endpoint.label.clone(),
    })
}

/// 取（或创建）带前置跳的严格出口客户端；无前置跳也不允许构造失败直连。
///
/// 两跳的兑现方式是**在本地起一个中转端口**，然后把它当普通代理交给 reqwest
/// —— reqwest 的连接栈完全不用改，TLS 仍由它自己做（证书校验照常）。
pub fn client_for_route(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
) -> Result<(Arc<reqwest::Client>, Option<ResolvedProxy>), String> {
    client_for_route_tls(proxy, front, false)
}

/// 只解析最终代理端点，不构造客户端；供插件 WireProxy 和维护链路共用。
/// 建链/配置失败必须传播，不能用 None 表示失败（None 只表示显式直连）。
pub fn effective_route_proxy(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
) -> Result<Option<ResolvedProxy>, String> {
    validate_account_route(proxy, front)?;
    let (Some(front), Some(back)) = (front, proxy) else { return Ok(proxy.cloned()) };
    let endpoint = super::proxy_chain::chain_endpoint(front, back)
        .ok_or_else(|| "建立代理链失败（不会回退单跳或直连）".to_string())?;
    let mut local = chain_local_proxy(&endpoint)?;
    // 中转端点和完整route身份共同隔离池；source包含运行时临时generation。
    local.source = format!("chain:{}", route_identity(proxy, Some(front), false));
    Ok(Some(local))
}

pub fn client_for_route_tls(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
    accept_any_cert: bool,
) -> Result<(Arc<reqwest::Client>, Option<ResolvedProxy>), String> {
    let effective = effective_route_proxy(proxy, front)?;
    let client = try_client_for_with_tls(effective.as_ref(), accept_any_cert)?;
    Ok((client, effective))
}

/// 独立探针不复用连接池或重定向策略；保留当前传输层超时/UA旋钮。
pub(crate) fn account_route_client(proxy: Option<&ResolvedProxy>, accept_any_cert: bool) -> Result<reqwest::Client, String> {
    build_client_with(proxy, &crate::server::config::timeout_settings(), true, accept_any_cert)
}

fn account_route_error(detail: String) -> String {
    if detail.to_ascii_lowercase().contains("unknownissuer") {
        format!("{detail}；TLS 签发者不受信任：请配置客户端信任的 CA，或核对提供商的 TLS 设置（仅 vertex 的显式 insecureTls: true 可关闭校验）；测试不会自动开启 insecureTls")
    } else {
        detail
    }
}

/// HTTP 目标也必须经两跳 CONNECT。reqwest 对 http:// 发 absolute-form GET，
/// 而现有 proxy_chain 只接受 CONNECT；这里显式建隧道后只发根路径 GET。
/// HTTPS 仍交给 reqwest 完成 CONNECT + TLS，并使用与真实转发相同的 TLS builder。
async fn test_plain_http_chain(local: &ResolvedProxy, target: &url::Url) -> Result<u16, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn read_head(stream: &mut tokio::net::TcpStream) -> Result<u16, String> {
        let mut head = Vec::new();
        let mut byte = [0; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= 65_536 {
                return Err("HTTP 响应头超过 64 KiB".to_string());
            }
            stream.read_exact(&mut byte).await.map_err(|error| format!("读取 HTTP 响应失败: {error}"))?;
            head.push(byte[0]);
        }
        let text = std::str::from_utf8(&head).map_err(|_| "HTTP 响应头无效".to_string())?;
        let mut parts = text.lines().next().unwrap_or("").split_whitespace();
        if !matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
            return Err("未收到有效 HTTP 响应".to_string());
        }
        parts.next().filter(|code| code.len() == 3).and_then(|code| code.parse::<u16>().ok())
            .filter(|code| (100..600).contains(code)).ok_or_else(|| "HTTP 状态码无效".to_string())
    }
    let host = &target[url::Position::BeforeHost..url::Position::AfterHost];
    let authority = format!("{host}:{}", target.port_or_known_default().ok_or("目标端口无效")?);
    let mut stream = tokio::net::TcpStream::connect((local.host.as_str(), local.port.ok_or("代理链端口无效")?))
        .await.map_err(|error| format!("连接代理链失败: {error}"))?;
    let auth = if local.username.is_empty() { String::new() } else {
        use base64::Engine;
        format!("Proxy-Authorization: Basic {}\r\n", base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", local.username, local.password)))
    };
    stream.write_all(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n{auth}\r\n").as_bytes())
        .await.map_err(|error| format!("建立 CONNECT 隧道失败: {error}"))?;
    if read_head(&mut stream).await? != 200 {
        return Err("代理链 CONNECT 未成功，未收到目标 HTTP 响应".to_string());
    }
    stream.write_all(format!("GET / HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: {DEFAULT_USER_AGENT}\r\nAccept: application/json\r\nConnection: close\r\n\r\n").as_bytes())
        .await.map_err(|error| format!("发送目标 GET 失败: {error}"))?;
    // 不跟随 Location，也不把代理的 200 Connection Established 当成目标响应。
    loop {
        let status = read_head(&mut stream).await?;
        if status >= 200 || status == 101 {
            return Ok(status);
        }
    }
}

/// 兼容入口；TLS 测试仅由已保存的 provider 配置显式开启。
pub async fn test_account_route(
    proxy: Option<&ResolvedProxy>,
    front: Option<&ResolvedProxy>,
    target_url: &str,
) -> Value {
    test_account_route_with_tls(front, proxy, target_url, false).await
}

/// 完整账号路由探针，15 秒覆盖构造、CONNECT、TLS 和目标响应头。
/// 只请求 origin 根路径，不跟跳转、不带账号认证、失败不回退单跳或直连。
pub async fn test_account_route_with_tls(
    front: Option<&ResolvedProxy>,
    proxy: Option<&ResolvedProxy>,
    target_url: &str,
    accept_any_cert: bool,
) -> Value {
    let started = std::time::Instant::now();
    let parsed = url::Url::parse(target_url).map_err(|_| "测试目标 URL 无效".to_string())
        .and_then(|mut target| {
            if !matches!(target.scheme(), "http" | "https") || target.host_str().is_none()
                || !target.username().is_empty() || target.password().is_some() || target.port() == Some(0)
            {
                return Err("测试目标必须是无凭证的 HTTP/HTTPS 地址".to_string());
            }
            target.set_path("/");
            target.set_query(None);
            target.set_fragment(None);
            Ok(target)
        });
    let public_target = parsed.as_ref().map(|url| url.as_str()).unwrap_or("").to_string();
    let probe = async {
        validate_account_route(proxy, front)?;
        let target = parsed?;
        let (back_owned, front_owned) = (proxy.cloned(), front.cloned());
        let effective = tokio::task::spawn_blocking(move || effective_route_proxy(back_owned.as_ref(), front_owned.as_ref()))
            .await.map_err(|error| format!("创建代理链失败: {error}"))??;
        // reqwest 的明文 HTTP 代理请求是 absolute-form GET；此处明确 CONNECT，
        // 两跳不会因 http:// 目标变成只走一跳，单跳认证也只发给代理。
        if let Some(local) = effective.as_ref().filter(|hop| hop.protocol == "http" && target.scheme() == "http") {
            return test_plain_http_chain(local, &target).await;
        }
        let client = tokio::task::spawn_blocking(move || account_route_client(effective.as_ref(), accept_any_cert))
            .await.map_err(|error| format!("创建测试客户端失败: {error}"))??;
        let response = client.get(target).header("Accept", "application/json")
            .timeout(Duration::from_millis(DEFAULT_TEST_TIMEOUT_MS))
            .send().await.map_err(|error| describe_error_detail(&error))?;
        Ok(response.status().as_u16())
    };
    let result = match tokio::time::timeout(Duration::from_millis(DEFAULT_TEST_TIMEOUT_MS), probe).await {
        Ok(result) => result,
        Err(_) => Err("连接超时（15 秒，包含完整代理链）".to_string()),
    };
    let mut data = json!({
        "success": result.is_ok(),
        "durationMs": started.elapsed().as_millis() as u64,
        "targetUrl": public_target,
        "tlsVerification": if accept_any_cert { "disabled" } else { "strict" },
        "chained": front.is_some() && proxy.is_some(),
        "proxy": describe_public(proxy),
        "frontProxy": describe_public(front),
        "note": "成功仅表示收到目标 HTTP 响应，不代表账号鉴权、模型权限或付费生成成功",
    });
    match result {
        Ok(status) => data["status"] = json!(status),
        Err(error) => data["error"] = json!(account_route_error(error)),
    }
    data
}

#[cfg(test)]
mod egress_observation_tests {
    use super::*;

    fn node(source: &str, label: &str, host: &str, port: Option<u16>) -> ResolvedProxy {
        ResolvedProxy {
            source: source.into(), protocol: "http".into(), host: host.into(), port,
            username: String::new(), password: String::new(), label: label.into(),
        }
    }

    /// 三种档位各自成一种 `kind`，直连与系统代理不认池条目 id。
    #[test]
    fn static_kinds_are_distinct_and_never_borrow_a_pool_id() {
        let direct = observation(None, None, false, "pool-1");
        assert_eq!(direct.kind.as_deref(), Some("direct"));
        assert_eq!(direct.name, "直连");
        assert!(direct.id.is_empty() && direct.host.is_empty() && direct.port.is_none());
        let system = observation(None, None, true, "pool-1");
        assert_eq!(system.kind.as_deref(), Some("system"));
        assert!(!system.temporary && system.id.is_empty() && system.host.is_empty());
        // 前端对未知取值一律当动态名字渲染，未知不能写成直连（那是在骗人）
        assert_ne!(EgressNode::unknown().kind, direct.kind);
        assert_eq!(observation(Some(&node("custom", "", "10.0.0.1", Some(8080))), None, true, "").kind.as_deref(), Some("proxy"));
    }

    /// 无 label 的出口用 `host:port` 兜底；端口未知写成 `?` 而不是编一个 0。
    #[test]
    fn unlabeled_proxy_falls_back_to_address_and_keeps_null_port() {
        let labeled = node("pool:p1", " 香港一 ", "127.0.0.1", Some(19101));
        let observed = observation(Some(&labeled), None, false, "p1");
        assert_eq!(observed.name, " 香港一 ");
        assert_eq!(observed.id, "p1");
        assert_eq!(observed.port, Some(19101));
        let bare = observation(Some(&node("custom", "   ", "10.0.0.1", Some(8080))), None, false, "");
        assert_eq!(bare.name, "10.0.0.1:8080");
        let homeless = observation(Some(&node("custom", "", "10.0.0.1", None)), None, false, "");
        assert_eq!(homeless.name, "10.0.0.1:?");
        assert_eq!(homeless.port, None);
    }

    /// 两跳链按「前置 → 第二跳」排序，不带单条池条目 id，任一跳临时即整条临时。
    #[test]
    fn chain_orders_front_first_and_has_no_single_pool_identity() {
        let front = node("custom", "Clash 本地", "127.0.0.1", Some(7890));
        let back = node("pool:p2", "Vault 出口", "127.0.0.1", Some(19102));
        let observed = observation(Some(&back), Some(&front), false, "p2");
        assert_eq!(observed.name, "Clash 本地 → Vault 出口");
        assert_eq!(observed.kind.as_deref(), Some("chain"));
        assert!(observed.id.is_empty(), "两跳链不该带第二跳的池条目 id");
        assert_eq!(observed.host, back.host);
        assert!(!observed.temporary);
        let temporary_front = node("temporary:mock", "临时节点", "127.0.0.1", Some(19103));
        assert!(observation(Some(&back), Some(&temporary_front), false, "").temporary);
        assert!(observation(Some(&node("temporary:mock", "临时节点", "127.0.0.1", Some(19104))), None, false, "").temporary);
    }

    /// 落库形态与前端读侧共用同一份 JSON 键；缺端口是 null 而不是 0。
    #[test]
    fn json_shape_is_stable_and_omits_kind_when_absent() {
        let value = serde_json::to_value(observation(None, None, false, "")).unwrap();
        assert_eq!(value["kind"], "direct");
        assert_eq!(value["port"], serde_json::Value::Null);
        assert_eq!(value["temporary"], false);
        let decoded: EgressNode = serde_json::from_value(serde_json::json!({"id":"a","name":"A","host":"127.0.0.1","port":null,"temporary":true})).unwrap();
        assert_eq!(decoded.kind, None);
        assert_eq!(decoded.port, None);
        assert!(decoded.temporary);
    }
}

#[cfg(test)]
mod account_route_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    fn proxy(port: u16) -> ResolvedProxy {
        ResolvedProxy {
            source: "custom".into(), protocol: "http".into(), host: "127.0.0.1".into(),
            port: Some(port), username: String::new(), password: String::new(), label: "local test".into(),
        }
    }

    async fn head(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            assert!(bytes.len() < 65_536);
            bytes.push(stream.read_u8().await.expect("complete HTTP headers"));
        }
        String::from_utf8(bytes).unwrap()
    }

    // 保证测试失败也会终止本测试的监听/转发任务；不使用真实网络或数据库。
    struct Task(JoinHandle<()>);
    impl Drop for Task {
        fn drop(&mut self) { self.0.abort(); }
    }

    async fn origin(status: u16, location: Option<String>) -> (String, tokio::sync::oneshot::Receiver<String>, Task) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let task = Task(tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = head(&mut stream).await;
            sender.send(request).unwrap();
            let location = location.map(|value| format!("Location: {value}\r\n")).unwrap_or_default();
            stream.write_all(format!("HTTP/1.1 {status} Test\r\n{location}Content-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        }));
        (url, receiver, task)
    }

    async fn connect_hop(expected_target: String, reject: bool) -> (ResolvedProxy, tokio::sync::oneshot::Receiver<String>, Task) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = proxy(listener.local_addr().unwrap().port());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let task = Task(tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let request = head(&mut client).await;
            assert_eq!(request.lines().next().unwrap(), format!("CONNECT {expected_target} HTTP/1.1"));
            sender.send(request).unwrap();
            if reject {
                client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                return;
            }
            // expected_target 由本测试的 loopback listener 生成，不解析任意请求目标。
            let mut upstream = TcpStream::connect(&expected_target).await.unwrap();
            client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        }));
        (proxy, receiver, task)
    }

    #[test]
    fn route_validation_and_local_endpoint_are_fail_closed() {
        let back = proxy(8080);
        let mut front = proxy(8081);
        assert!(validate_account_route(None, Some(&front)).is_err());
        front.protocol = "socks5".into();
        assert!(validate_account_route(Some(&back), Some(&front)).is_err());
        assert!(validate_account_route(Some(&front), Some(&back)).is_err());
        assert!(validate_account_route(Some(&front), None).is_ok());
        for port in [None, Some(0)] {
            front.port = port;
            assert!(validate_account_route(Some(&front), None).is_err());
        }
        for address in ["bad", "192.0.2.1:8080", "127.0.0.1:0"] {
            assert!(chain_local_proxy(&super::super::proxy_chain::ChainEndpoint { local_addr: address.into(), label: "test".into() }).is_err());
        }
        let local = chain_local_proxy(&super::super::proxy_chain::ChainEndpoint { local_addr: "127.0.0.1:8080".into(), label: "test".into() }).unwrap();
        assert_eq!(local.protocol, "http");
        assert!(local.username.is_empty() && local.password.is_empty());
        assert!(account_route_client(Some(&ResolvedProxy { port: None, ..back }), false).is_err());
    }

    #[test]
    fn strict_client_returns_construction_errors() {
        let mut invalid = proxy(8080);
        invalid.source = "test:strict-construction-errors".into();
        invalid.port = None;
        for accept_any_cert in [false, true] {
            let error = try_client_for_with_tls(Some(&invalid), accept_any_cert).unwrap_err();
            assert!(error.contains("代理主机或端口无效"), "{error}");
        }
        invalid.port = Some(8080);
        invalid.host = "[invalid".into();
        let error = try_client_for_with_tls(Some(&invalid), false).unwrap_err();
        assert!(error.contains("代理主机或端口无效"), "{error}");
    }

    #[test]
    fn strict_client_still_errors_after_legacy_fallback() {
        let mut invalid = proxy(8080);
        invalid.source = "test:legacy-fallback-isolation".into();
        invalid.port = None;
        for accept_any_cert in [false, true] {
            let _fallback = client_for_with_tls(Some(&invalid), accept_any_cert);
            let error = try_client_for_with_tls(Some(&invalid), accept_any_cert).unwrap_err();
            assert!(error.contains("代理主机或端口无效"), "{error}");
            let key = cache_key_with_tls(
                Some(&invalid), &crate::server::config::timeout_settings(), accept_any_cert,
            );
            let guard = lock_clients();
            assert!(!guard.as_ref().unwrap().entries.contains_key(&key));
        }
    }

    #[test]
    fn strict_client_reuses_valid_proxy_cache_with_legacy_wrapper() {
        let mut valid = proxy(8080);
        valid.source = "test:strict-cache-reuse".into();
        let first = try_client_for_with_tls(Some(&valid), false).unwrap();
        let second = try_client_for_with_tls(Some(&valid), false).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(Arc::ptr_eq(&first, &client_for_with_tls(Some(&valid), false)));
    }

    #[test]
    fn strict_client_cache_isolates_tls_modes() {
        let mut valid = proxy(8080);
        valid.source = "test:strict-tls-isolation".into();
        let verified = try_client_for_with_tls(Some(&valid), false).unwrap();
        let permissive = try_client_for_with_tls(Some(&valid), true).unwrap();
        assert!(!Arc::ptr_eq(&verified, &permissive));
        assert!(Arc::ptr_eq(&verified, &try_client_for_with_tls(Some(&valid), false).unwrap()));
        assert!(Arc::ptr_eq(&permissive, &try_client_for_with_tls(Some(&valid), true).unwrap()));
    }

    #[test]
    fn cache_identity_separates_credentials_and_temporary_generations() {
        let mut a=proxy(1234); let mut b=a.clone(); let settings=TimeoutSettings::default();
        b.password="different".into();
        assert_ne!(cache_key_with_tls(Some(&a),&settings,false),cache_key_with_tls(Some(&b),&settings,false));
        a.source="temporary:one".into(); b=a.clone(); b.source="temporary:two".into();
        assert_ne!(cache_key_with_tls(Some(&a),&settings,false),cache_key_with_tls(Some(&b),&settings,false));
    }
    #[test]
    fn full_route_identity_isolates_front_credentials_and_generations() {
        let back = proxy(1234);
        let front = proxy(1235);
        let mut changed = front.clone();
        changed.password = "different".into();
        assert_ne!(route_identity(Some(&back), Some(&front), false), route_identity(Some(&back), Some(&changed), false));
        changed = front.clone();
        changed.source = "temporary:new-instance".into();
        assert_ne!(route_identity(Some(&back), Some(&front), false), route_identity(Some(&back), Some(&changed), false));
        assert_ne!(route_identity(Some(&back), None, false), route_identity(Some(&back), Some(&front), false));
    }

    #[test]
    fn unknown_issuer_is_explained_without_changing_tls() {
        let detail = account_route_error("invalid peer certificate: UnknownIssuer".into());
        assert!(detail.contains("CA") && detail.contains("提供商") && detail.contains("不会自动"));
        assert_eq!(account_route_error("connection refused".into()), "connection refused");
        let settings = TimeoutSettings::default();
        assert_ne!(cache_key_with_tls(None, &settings, false), cache_key_with_tls(None, &settings, true));
    }

    #[tokio::test]
    async fn direct_http_response_does_not_follow_redirects_or_send_credentials() {
        let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect = format!("http://localhost:{}/secret", trap.local_addr().unwrap().port());
        let (url, request, _task) = origin(302, Some(redirect)).await;
        let result = test_account_route_with_tls(None, None, &format!("{url}private/token?key=hidden#secret"), false).await;
        assert_eq!(result["success"], true);
        assert_eq!(result["status"], 302);
        assert_eq!(result["targetUrl"], url);
        assert_eq!(result["tlsVerification"], "strict");
        assert_eq!(result["chained"], false);
        assert!(result.get("ip").is_none());
        let request = request.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get / http/1.1\r\n"));
        assert!(!request.contains("authorization:") && !request.contains("api-key:") && !request.contains("cookie:"));
        assert!(tokio::time::timeout(Duration::from_millis(100), trap.accept()).await.is_err());
    }

    #[tokio::test]
    async fn two_connect_hops_reach_http_origin_with_separate_proxy_auth() {
        let (url, request, _origin) = origin(401, None).await;
        let target = url.trim_start_matches("http://").trim_end_matches('/').to_string();
        let (mut back, back_request, _back) = connect_hop(target, false).await;
        back.username = "back".into(); back.password = "secret".into();
        let (mut front, front_request, _front) = connect_hop(format!("127.0.0.1:{}", back.port.unwrap()), false).await;
        front.username = "front".into(); front.password = "secret".into();
        let result = tokio::time::timeout(Duration::from_secs(3), test_account_route_with_tls(Some(&front), Some(&back), &url, false)).await.unwrap();
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(result["status"], 401);
        assert_eq!(result["chained"], true);
        assert_eq!(result["tlsVerification"], "strict");
        assert!(front_request.await.unwrap().contains("Proxy-Authorization: Basic ZnJvbnQ6c2VjcmV0"));
        assert!(back_request.await.unwrap().contains("Proxy-Authorization: Basic YmFjazpzZWNyZXQ="));
        let request = request.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get / http/1.1\r\n"));
        assert!(!request.contains("authorization:") && !request.contains("api-key:") && !request.contains("cookie:"));
        assert!(!result.to_string().contains("secret"));
    }

    #[tokio::test]
    async fn cached_clients_at_same_proxy_address_do_not_reuse_other_credentials() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut first = proxy(listener.local_addr().unwrap().port());
        first.username = "same".into();
        first.password = "one".into();
        let mut second = first.clone();
        second.password = "two".into();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let _server = Task(tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                requests.push(head(&mut stream).await);
                stream.write_all(b"HTTP/1.1 204 No Content
Content-Length: 0
Connection: close

").await.unwrap();
            }
            sender.send(requests).unwrap();
        }));
        for hop in [&first, &second] {
            let client = try_client_for_with_tls(Some(hop), false).unwrap();
            let response = client.get("http://authentication-test.invalid/")
                .timeout(Duration::from_secs(2)).send().await.unwrap();
            assert_eq!(response.status().as_u16(), 204);
        }
        let requests = receiver.await.unwrap();
        assert!(requests[0].to_ascii_lowercase().contains("proxy-authorization: basic c2ftztpvbmu="));
        assert!(requests[1].to_ascii_lowercase().contains("proxy-authorization: basic c2ftztp0d28="));
    }

    #[tokio::test]
    async fn failed_connect_never_falls_back_to_back_proxy_or_direct() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let back_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let back = proxy(back_listener.local_addr().unwrap().port());
        let (front, request, _front) = connect_hop(back_listener.local_addr().unwrap().to_string(), true).await;
        let url = format!("http://{}/", target.local_addr().unwrap());
        let result = tokio::time::timeout(Duration::from_secs(3), test_account_route_with_tls(Some(&front), Some(&back), &url, false)).await.unwrap();
        assert_eq!(result["success"], false, "{result}");
        assert_eq!(result["chained"], true);
        assert!(result.get("status").is_none());
        assert!(request.await.is_ok());
        assert!(tokio::time::timeout(Duration::from_millis(100), back_listener.accept()).await.is_err());
        assert!(tokio::time::timeout(Duration::from_millis(100), target.accept()).await.is_err());
    }

    /// 探针客户端每次新建连接，且完全不进共享的出口缓存。
    ///
    /// 订阅节点的统一测试口是**同一个** `127.0.0.1:<testPort>`，节点靠内核切组
    /// 区分。若探针沿用按地址缓存的 Client，上一条节点建立的 keep-alive 隧道会
    /// 被后续节点继续使用，切组根本没有生效 —— 批量测试里排在后面的节点就都从
    /// 第一个节点的 IP 出去。这里数一下假「测试口」收到的连接数：复用会只收到 1 条。
    #[tokio::test]
    async fn probe_client_opens_a_new_connection_and_stays_out_of_the_shared_pool() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let _server = Task(tokio::spawn(async move {
            let mut accepted = 0usize;
            let mut held = Vec::new();
            while let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_millis(400), listener.accept()).await
            {
                accepted += 1;
                let _ = head(&mut stream).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
                held.push(stream);
            }
            sender.send(accepted).ok();
        }));
        let mut hop = proxy(port);
        hop.source = "test:probe-pool-isolation".into();
        for _ in 0..2 {
            let client = Arc::new(test_client(Some(&hop)).unwrap());
            let response = client.get("http://probe-target.invalid/")
                .timeout(Duration::from_secs(2)).send().await.unwrap();
            assert_eq!(response.status().as_u16(), 200);
        }
        assert_eq!(receiver.await.unwrap(), 2, "每次探针都要新建连接，不能复用一个地址上留下的隧道");
        let key = cache_key_with_tls(Some(&hop), &crate::server::config::timeout_settings(), false);
        assert!(!lock_clients().as_ref().is_some_and(|cache| cache.entries.contains_key(&key)));
    }
}
