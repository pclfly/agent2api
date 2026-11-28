//! 对话转发的**传输层**：请求发送、上游错误解析、追踪 id 生成。
//!
//! ── 本文件为什么只做传输（Agent2API 改造 W2b-T3）────────────
//! 改造前这里还有头集合、URL 拼接、system 注入与 11128/6004 的判定 ——
//! 那些全是 **workbuddy 专属知识**（X-IDE-* 头、`/v2/chat/completions`、
//! 首条消息必须是 system、11128 敏感词拦截码），已整体搬进
//! `core::providers::workbuddy`。改造后 provider 差异全部收在适配器里，
//! 本文件对「上游是哪一家」一无所知：它只认 `TransportRequest` 这个
//! **协议无关**的形态（URL + 头 + 已序列化的 body + 出口）。
//!
//! 只保留的三件事：
//!   1. `send_chat_request`：按出口取 reqwest Client 发一次请求，
//!      不读 body（SSE 需要 `bytes_stream()`）；
//!   2. `read_upstream_error`：把上游错误响应归一化成 `{code, message}`
//!      —— 「怎么读一个 HTTP 错误体」是协议层的事，与哪一家无关；
//!   3. `new_request_id`：一轮对话的追踪 id（适配器拼追踪头时用）。
//!
//! ── 出网 ────────────────────────────────────────────────────
//! 只走 `core::egress::client_for`：同一出口共用一个连接池，
//! 客户端上的 connect/read 超时也一并复用（见 egress 头部的旋钮映射）。

use std::time::Duration;

use serde_json::{json, Value};

use crate::server::core::egress;
use crate::server::core::proxies::ResolvedProxy;
use crate::server::core::proxy_rotate::{self, PreparedRoute};
use crate::server::errors::GatewayError;

use super::{cancellation, usage::RequestTelemetry};

/// 单次对话请求的总超时（除退避重试外的等待时间）。
///
/// 与 Node 版的差别：Node 的 proxyFetch 不设总超时（bodyTimeout: 0），
/// 完全靠客户端断开与上游主动结束。Rust 侧的 reqwest client 用
/// `read_timeout(600s)` 限制「两次数据之间」的间隔（见 core::egress 的说明），
/// 这里不再叠加总超时 —— 那会掐断长回答的 SSE 流。
pub const NO_TOTAL_TIMEOUT: Option<u64> = None;

/// 单次尝试**等待上游响应头**的上限（毫秒）。
///
/// 与 OmniProxy 的 `headers_timeout`（默认 300 秒）同义：连接建立之后、
/// 响应头到达之前的静默等待必须有个上限 —— `read_timeout` 管的是「两次数据
/// 之间」，虽然首包之前的等待也计入它，但分钟级的等待 × 重试链（同账号重发 ×
/// 换号）会把一条请求拖到几十分钟，而客户端早就等不及了。
///
/// 现在是**配置项**（设置页「请求超时 → 等待响应超时」，默认 300 秒，
/// 1–3600）：每次发送时从内存快照取一次，改完设置下一个请求就生效。
///
/// 为什么默认 300 秒是安全的：网关请求上游**恒带 `stream: true`**（见
/// `UpstreamService::forward` 的说明），响应头在 SSE 建立时就到达，
/// 与「模型思考多久」无关；非流式的长回答也走这条路径（本地聚合）。
/// 超时按传输层失败处理（502 + 既有退避重试），与连接失败同一档。
fn headers_timeout() -> Duration {
    Duration::from_millis(crate::server::config::timeout_settings().headers_ms())
}

/// 「连接中超时」的设定值（秒）：连接超时文案标注实际生效的秒数用，
/// 与设置页「请求超时 → 连接中超时」同一份配置。
fn connect_timeout_seconds() -> u64 {
    crate::server::config::timeout_settings().connect_ms() / 1000
}

/// 一次上游请求的全部素材（协议无关形态；provider 差异在构造阶段已消解）
#[derive(Clone)]
pub struct TransportRequest {
    /// 上游完整 URL（由适配器给出）
    pub url: String,
    /// 请求头（由适配器给出；不含出网代理相关）
    pub headers: Vec<(String, String)>,
    /// 已序列化的请求体（由编排层从适配器的 `plan.body` 序列化而来）
    pub payload: String,
    /// 出网代理（账号级；与 provider 无关，由编排层解析后带上）
    pub proxy: Option<ResolvedProxy>,
    /// 账号未配代理时本家是否**跟随系统代理**出网（编排层按适配器的能力位填，
    /// 默认 false = 直连）。为 true 的家见 `ProviderAdapter::system_proxy_when_unset`。
    pub system_proxy_when_unset: bool,
    /// 链式出网的前置代理（可选）：先经它出去，再由 `proxy` 做第二跳
    /// （典型形态：Clash 选地区 → Vault 注入凭据）。为 None 时 `proxy` 单独生效。
    ///
    /// ── 为什么不在 `proxy` 里表达两跳 ────────────────────────────
    /// `ResolvedProxy` 描述的是**一个**代理，而 HTTP 的 CONNECT 一次只能指定
    /// 一跳。两跳需要真实建两级隧道，由 `core::proxy_chain` 在本地开中转端口
    /// 来兑现（见该模块的模块头）。
    pub front_proxy: Option<ResolvedProxy>,
    /// 异步准备的真实出口；克隆请求（含网络容错）必须一起克隆以保留临时内核租约。
    pub prepared_route: Option<PreparedRoute>,
    /// 仅显式配置的提供商（如 Vertex 自定义端点）允许跳过证书校验。
    pub accept_invalid_certs: bool,
}

impl TransportRequest {
    /// 补上前置跳（构建期调用；`None` = 单跳或直连）。
    ///
    /// 自定义提供商的两条转发入口在**凭证解析之后**才会碰到账号记录，
    /// 而结构体是逐字段构造的 —— 用这个把「默认没有前置跳」显式写出来，
    /// 避免每个构造点都重复 `front_proxy: None` 而漏掉真正该接的那一处。
    pub fn with_front_proxy(mut self, front: Option<ResolvedProxy>) -> Self {
        self.front_proxy = front;
        self
    }
}

/// 归一化后的上游错误：`{code, message}`
///
/// 非调试请求的 `message` 兜底取响应前 500 个字符，调试请求保留完整文本。
/// 适配器的 `classify_error` 收的就是本结构的 JSON 形态（`to_value`）——
/// 于是「上游错误怎么读」与「这条错误属于哪一档」彻底分开：
/// 前者是本文件（协议层），后者是适配器（provider 层）。
pub struct UpstreamErrorDetail {
    pub code: Option<i64>,
    pub message: String,
    pub payload: Option<Value>,
}

impl UpstreamErrorDetail {
    /// 适配器入参形态：`{code, message}`（键名与上游 JSON 一致，
    /// 于是适配器可以直接用 `error_body.get("code")` 读，不需要中间结构体）
    pub fn to_value(&self) -> Value {
        let mut body = self.payload.clone().filter(Value::is_object).unwrap_or_else(|| json!({}));
        if let Some(object) = body.as_object_mut() {
            if let Some(code) = self.code { object.insert("code".into(), Value::from(code)); }
            object.insert("message".into(), Value::String(self.message.clone()));
        }
        body
    }
}

/// 上游错误响应 → `{code, message}`（对照 Node 的 readUpstreamError）。
///
/// `capture`：调试模式的采集器（None = 未开启）。**必须在这里采** —— 本函数
/// 用 `response.text()` 把响应体整个吃掉，调用方拿不到第二份；不在这里顺手
/// 旁路，错误响应体就永远进不了调试报文（而失败现场恰恰是最需要看的那一半）。
pub async fn read_upstream_error(
    response: reqwest::Response,
    capture: Option<&crate::server::core::debug_traffic::TrafficCapture>,
) -> UpstreamErrorDetail {
    if let Some(capture) = capture {
        capture.attach_response(response.status().as_u16(), response.headers());
    }
    let text = response.text().await.unwrap_or_default();
    if let Some(capture) = capture {
        capture.push(text.as_bytes());
    }
    let mut code = None;
    let mut parsed = None;
    let mut message = if capture.is_some() {
        text.clone()
    } else {
        text.chars().take(500).collect()
    };
    if let Ok(payload) = serde_json::from_str::<Value>(&text) {
        code = payload.get("code").and_then(Value::as_i64);
        // Node: `payload?.message || payload?.msg || payload?.error?.message || message`
        let candidate = payload
            .get("message")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .or_else(|| {
                payload
                    .get("msg")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
            })
            .or_else(|| {
                payload
                    .get("error")
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
            });
        if let Some(candidate) = candidate {
            message = candidate.to_string();
        }
        parsed = Some(payload);
    }
    UpstreamErrorDetail { code, message, payload: parsed }
}

/// 这一次发送**实际走出**的出口快照（落进请求日志的尝试明细）。
///
/// ── 与 `send_chat_request` 的客户端三选一必须同源 ────────────────
/// 上面那个函数才是真正决定出口的地方（`proxy` → 跟随系统代理 → 直连），
/// 所以判据原样照抄，不另立一套：分叉的后果是日志说的出口与实际发出去的不一致，
/// 那比不记还坏。观测只在下面的 `client.execute` 边界发生：客户端确定、请求
/// 构造和准入成功、取消检查通过之后才取快照，不在选路或上层调用时提前记账。
///
/// ── 池条目 id 只在轮询 / 池档拿得到 ────────────────────────────
/// `prepared_route` 存在时它的 `candidate_id` 就是池条目 id（那一档的节点**会
/// 在一条请求内换**，所以身份最有价值）。静态 `{source:'pool'}` 档的解析结果里
/// 没有 id（`ResolvedProxy` 不带），本函数就留空 —— 名字仍然看得到，而那一档的
/// 节点在一条请求内是固定的，缺 id 不影响排障。
pub fn egress_observation(plan: &TransportRequest) -> crate::server::core::egress::EgressNode {
    let id = plan
        .prepared_route
        .as_ref()
        .map(|route| route.candidate_id.as_str())
        .unwrap_or("");
    crate::server::core::egress::observation(
        plan.proxy.as_ref(),
        plan.front_proxy.as_ref(),
        plan.system_proxy_when_unset,
        id,
    )
}

/// 发一次上游请求（不读 body，保留原始响应给流式转发与错误解析）。
///
/// 与 `core::auth_http::send_raw` 的分工：那个把响应读成文本，用于管理接口；
/// 这个把 `reqwest::Response` 原样交给调用方，SSE 需要 `bytes_stream()`。
pub async fn send_chat_request(
    plan: &TransportRequest,
) -> Result<reqwest::Response, UpstreamRequestError> {
    send_chat_request_observed(plan, None).await
}

/// 显式携带本次请求的观测上下文；未接线的调用者继续使用 `send_chat_request`。
/// 取消会覆盖准入等待和响应头等待，节点仅在真正交给客户端执行时记录。
/// 不把上下文放进 `TransportRequest`，避免所有构造点被迫依赖遥测。
pub async fn send_chat_request_observed(
    plan: &TransportRequest,
    telemetry: Option<&RequestTelemetry>,
) -> Result<reqwest::Response, UpstreamRequestError> {
    if telemetry.is_some_and(RequestTelemetry::is_cancelled) {
        return Err(cancelled_request_error());
    }
    // 客户端三选一：账号级代理 → 跟随系统代理（本家能力位，见
    // `TransportRequest::system_proxy_when_unset`）→ 直连。
    //
    // 账号代理若同时带前置跳（`front_proxy`），先在本机起一个两跳中转，把出口
    // 指向它 —— reqwest 仍只看到「一个普通代理」，两跳由 `core::proxy_chain`
    // 内部兑现（Clash 选地区 → Vault 注入凭据）。
    let route_error = |message: String| UpstreamRequestError {
        local: true,
        capacity: false,
        message,
        reason: "本地出口构造失败".to_string(),
        safe_to_retry: false,
        network_failure: false,
    };
    if plan.front_proxy.is_some() {
        // 两跳有配置闸门：前置跳必须配第二跳、两跳都只能走 HTTP CONNECT。
        // 校验失败**不回退单跳** —— 那会从错误的地区发出去。
        egress::validate_account_route(plan.proxy.as_ref(), plan.front_proxy.as_ref())
            .map_err(route_error)?;
    }
    let client = if plan.proxy.is_none() && plan.front_proxy.is_none() && plan.system_proxy_when_unset {
        egress::client_for_system_proxy()
    } else {
        egress::client_for_route_tls(plan.proxy.as_ref(), plan.front_proxy.as_ref(), plan.accept_invalid_certs)
            .map(|(client, _)| client)
            .map_err(route_error)?
    };
    send_chat_with_client(plan, &client, telemetry).await
}

fn cancelled_request_error() -> UpstreamRequestError {
    UpstreamRequestError {
        local: true,
        capacity: false,
        message: cancellation::MANUAL_TERMINATED.into(),
        reason: cancellation::MANUAL_TERMINATED.into(),
        safe_to_retry: false,
        network_failure: false,
    }
}

pub(super) async fn send_chat_with_client(
    plan: &TransportRequest,
    client: &reqwest::Client,
    telemetry: Option<&RequestTelemetry>,
) -> Result<reqwest::Response, UpstreamRequestError> {
    let send = send_chat_with_client_inner(plan, client, telemetry);
    let Some(token) = telemetry.and_then(RequestTelemetry::cancel_token) else {
        return send.await;
    };
    tokio::select! {
        biased;
        _ = token.cancelled() => Err(cancelled_request_error()),
        result = send => result,
    }
}

async fn send_chat_with_client_inner(
    plan: &TransportRequest,
    client: &reqwest::Client,
    telemetry: Option<&RequestTelemetry>,
) -> Result<reqwest::Response, UpstreamRequestError> {
    let multipart = plan.headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("content-type") && value.eq_ignore_ascii_case("multipart/form-data")
    });
    let mut builder = client.post(&plan.url);
    if multipart {
        let form = super::multipart::request_form(&plan.payload).map_err(|message| {
            UpstreamRequestError {
                local: true,
                capacity: false,
                message,
                reason: "上传请求构造失败".to_string(),
                safe_to_retry: false,
                network_failure: false,
            }
        })?;
        builder = builder.multipart(form);
    } else {
        builder = builder.body(plan.payload.clone());
    }
    for (key, value) in &plan.headers {
        if multipart && key.eq_ignore_ascii_case("content-type") {
            continue;
        }
        builder = builder.header(key, value);
    }
    if let Some(timeout) = NO_TOTAL_TIMEOUT {
        builder = builder.timeout(Duration::from_millis(timeout));
    }
    // `send()` 会把非法 URL/请求头延迟到执行时才报错。先 build，不能把本地
    // 构造失败记成一次发出，也不能为它占准入槽或退役仍有效的临时出口。
    let build_error = |message| UpstreamRequestError {
        local: true, capacity: false, message, reason: "上游请求构造失败".into(),
        safe_to_retry: false, network_failure: false,
    };
    let request = builder.build().map_err(|error| build_error(format!(
        "上游请求构造失败: {}", egress::describe_error_detail(&error),
    )))?;
    // reqwest 在 execute 内才检查 scheme / HTTP URI；这里同样前置验证，
    // 否则 ftp:// 或含非法 authority 的 URL 虽然 build 成功，仍没有真实发送。
    if !matches!(request.url().scheme(), "http" | "https")
        || request.url().as_str().parse::<axum::http::Uri>().is_err()
    {
        return Err(build_error("上游请求地址不是有效的 HTTP(S) URI".into()));
    }
    // 出口说明（失败文案用）：文案照抄 Node 的 fetchViaProxy
    let via = match &plan.proxy {
        Some(proxy) if !proxy.label.is_empty() => format!("经代理 {}", proxy.label),
        Some(proxy) => format!("经代理 {}", proxy.host),
        // 跟随系统代理的家（Antigravity）在账号未配代理时走的是系统代理，
        // 文案不能再说「直连」—— 诊断时要能一眼看出流量从哪出去（见
        // `ProviderAdapter::system_proxy_when_unset`）
        None if plan.system_proxy_when_unset => "跟随系统代理".to_string(),
        None => "直连".to_string(),
    };
    // 等待响应头有上限（见 headers_timeout 的说明）：超时后 future 被丢弃，
    // 上游连接随之关闭（与客户端断开时的取消是同一机制）
    let headers_budget = headers_timeout();
    let permit = if let Some(route) = plan.prepared_route.as_ref() {
        let origin = proxy_rotate::health::canonical_origin(&plan.url);
        Some(proxy_rotate::admit_route(
            origin.as_deref(), route,
            crate::server::core::proxy_settings::rotate_balance(),
            tokio::time::Instant::now() + headers_budget,
        ).await.map_err(|error| UpstreamRequestError {
            local: true, capacity: true, message: error.message(),
            reason: "等待空闲出口失败".into(), safe_to_retry: false, network_failure: false,
        })?)
    } else { None };
    // 准入可能挂起；醒来之后必须复核取消。此后到 execute 之间不再 await：
    // 真连接失败也保留这一笔，但本地构造失败、准入拒绝和已取消均不会记节点。
    if let Some(telemetry) = telemetry {
        if telemetry.is_cancelled() { return Err(cancelled_request_error()); }
        telemetry.note_egress_node(egress_observation(plan));
    }
    match tokio::time::timeout(headers_budget, client.execute(request)).await {
        Ok(Ok(response)) => Ok(hold_response_lifetime(response, plan.prepared_route.clone(), permit)),
        Ok(Err(error)) => {
            if let Some(lease) = plan.prepared_route.as_ref().and_then(|route| route.lease.as_ref()) { lease.retire(); }
            // `send()` 阶段的超时只可能来自连接（等待响应头由外层计时器管，
            // 它的预算 ≤ 客户端 read_timeout，见 egress 的说明）：此时错误链
            // 对用户没有信息量（就是「没连上」），文案直接给设置页的旋钮名
            // 与实际生效的秒数；其余（ECONNREFUSED、代理鉴权失败、DNS…）
            // 保留根因与出口说明，便于判断是不是代理配错了
            let reason = if error.is_timeout() {
                format!("连接中超时({}秒)", connect_timeout_seconds())
            } else {
                "上游连接失败".to_string()
            };
            let message = if error.is_timeout() {
                format!("连接中超时({}秒，出口 {via})", connect_timeout_seconds())
            } else {
                format!(
                    "上游请求失败（{via}）: {}",
                    egress::describe_error_detail(&error)
                )
            };
            let safe_to_retry = error.is_connect() || error.is_builder();
            let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&error);
            let mut certificate_error = false;
            while let Some(error) = cause {
                let message = error.to_string().to_ascii_lowercase();
                certificate_error |= message.contains("certificate") || message.contains("invalid peer")
                    || message.contains("unknownissuer") || message.contains("certnotvalid");
                cause = error.source();
            }
            let network_failure = !certificate_error && !error.is_builder() && (error.is_connect() || error.is_timeout());
            Err(UpstreamRequestError { local: false, capacity: false, message, reason, safe_to_retry, network_failure })
        }
        Err(_elapsed) => {
            if let Some(lease) = plan.prepared_route.as_ref().and_then(|route| route.lease.as_ref()) { lease.retire(); }
            let seconds = headers_budget.as_secs();
            Err(UpstreamRequestError {
                local: false,
                capacity: false,
                reason: format!("等待响应超时({seconds}秒)"),
                message: format!("等待响应超时({seconds}秒，出口 {via})"),
                safe_to_retry: false,
                network_failure: true,
            })
        }
    }
}

/// 把准入和临时出口租约交给响应体，而不是只活到响应头到达。
/// 消费到 EOF、body 错误或调用方丢弃响应时立即释放；流失败只更新后续健康，不重放。
fn hold_response_lifetime(
    response: reqwest::Response,
    route: Option<PreparedRoute>,
    permit: Option<proxy_rotate::Permit>,
) -> reqwest::Response {
    if route.is_none() && permit.is_none() { return response; }
    let raw: axum::http::Response<reqwest::Body> = response.into();
    let (parts, body) = raw.into_parts();
    let source = reqwest::Response::from(axum::http::Response::new(body)).bytes_stream();
    let held = ResponseLifetimeStream { source: Box::pin(source), route, permit, finished: false };
    reqwest::Response::from(axum::http::Response::from_parts(parts, reqwest::Body::wrap_stream(held)))
}

struct ResponseLifetimeStream<S> {
    source: std::pin::Pin<Box<S>>,
    route: Option<PreparedRoute>,
    permit: Option<proxy_rotate::Permit>,
    finished: bool,
}

impl<S, T, E> futures::Stream for ResponseLifetimeStream<S>
where S: futures::Stream<Item = Result<T, E>> {
    type Item = Result<T, E>;
    fn poll_next(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>)
        -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.finished { return std::task::Poll::Ready(None); }
        let next = this.source.as_mut().poll_next(cx);
        if matches!(&next, std::task::Poll::Ready(Some(Err(_)))) {
            if let Some(route) = this.route.as_ref() {
                if let Some(lease) = route.lease.as_ref() { lease.retire(); }
                proxy_rotate::note_failure(route, Duration::ZERO);
            }
        }
        if matches!(&next, std::task::Poll::Ready(None | Some(Err(_)))) {
            this.finished = true;
            this.permit.take();
            this.route.take();
        }
        next
    }
}

/// 传输层失败（统一收敛成 502，与 Node 的 fetchViaProxy 一致）
#[derive(Clone, Debug)]
pub struct UpstreamRequestError {
    /// 本机构造/准入失败，没有上游请求，不可归罪出口或轮换账号。
    pub local: bool,
    pub capacity: bool,
    pub message: String,
    /// 简短原因（重试链里「这次为什么重试」的展示文案）：
    /// 「连接中超时(N秒)」/「等待响应超时(N秒)」/「上游连接失败」。
    /// `message` 是最终失败的详细文案（带出口说明），这里是它的简短形态。
    pub reason: String,
    /// 只有请求尚未写出（建连或构造失败）才允许非幂等的生图自动重试。
    pub safe_to_retry: bool,
    pub network_failure: bool,
}

impl UpstreamRequestError {
    pub fn to_gateway_error(&self) -> GatewayError {
        if self.local && self.message == cancellation::MANUAL_TERMINATED {
            GatewayError::with_status(499, self.message.clone()).with_code("request_cancelled")
        } else if self.capacity {
            GatewayError::with_status(503, self.message.clone()).with_code("proxy_capacity_exhausted")
        } else if self.local {
            GatewayError::with_status(502, self.message.clone()).with_code("proxy_route_unavailable")
        } else {
            GatewayError::with_status(502, self.message.clone()).with_code("upstream_transport_error")
        }
    }
}

/// 生成一轮对话的追踪 id（对应 Node 的 `randomUUID()`）。
///
/// 用 RFC 4122 v4 形态：上游会把 X-Request-ID 记进服务端日志，
/// 保持标准 UUID 形态便于与官方客户端的行为对齐（也便于下游按 UUID 解析）。
/// 随机源取自 `RandomState`（由 OS 随机种子初始化）+ 进程内计数器 + 纳秒时钟，
/// 三者拼出的 id 在单机排障场景足够唯一 —— 它不是安全凭证，不用引 rand 依赖。
pub fn new_request_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let mut bytes = [0u8; 16];
    let mix = |label: &[u8], salt: u64| -> u64 {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write(label);
        hasher.write_u64(salt);
        hasher.finish()
    };
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let first = mix(b"wb-request-id-a", nanos ^ pid);
    let second = mix(b"wb-request-id-b", counter.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    bytes[..8].copy_from_slice(&first.to_be_bytes());
    bytes[8..].copy_from_slice(&second.to_be_bytes());
    // 版本位 4 + 变体位 10xx（RFC 4122）
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    )
}

// ─── UUIDv7 家族（WorkBuddy 对话链路的会话/消息/链路 id）──────
//
// 2026-10-16 对国际版桌面客户端 5.8.4 的抓包结论（参考实现
// workbuddy2api-hub #381，本仓与之对齐）：官方客户端的请求 / 消息 id 是
// 32 位无连字符 hex、会话 id 是带连字符的 UUID，都是 UUIDv7 家族
// （48 位毫秒时间戳打头，时间有序）。上游不校验版本位 —— 抓包里主对话的
// X-Conversation-ID 实际是 v4、辅助请求是 v7，两种都被正常接受 —— 所以
// 形态只求贴近，不承担语义。上游也不拿这些 id 存对话历史（同一 id 连发两轮、
// 第二轮只带 system+user，模型仍答不出上一轮），因此**每次请求现生成**，
// 不按会话维护映射；缺了整个头族才会触发渠道校验（400 / code 11-128，
// `conversation id missing`）。

/// 生成 16 字节的 UUIDv7（RFC 9562）：毫秒时间戳 + 版本位 7 + 变体位 10。
///
/// 随机源与 [`new_request_id`] 同款（`RandomState` 种子 + 进程内计数器），
/// 不为此引入新的随机依赖。
fn uuid7_bytes() -> [u8; 16] {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let mix = |label: &[u8], salt: u64| -> u64 {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write(label);
        hasher.write_u64(salt);
        hasher.finish()
    };
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
        & ((1 << 48) - 1);
    let rand_a = mix(b"wb-uuid7-a", counter) & 0x0fff;
    let rand_b = mix(b"wb-uuid7-b", counter.wrapping_mul(0x9E37_79B9_7F4A_7C15)) & ((1 << 62) - 1);
    let int = ((millis as u128) << 80)
        | (0x7u128 << 76)
        | ((rand_a as u128) << 64)
        | (0b10u128 << 62)
        | (rand_b as u128);
    int.to_be_bytes()
}

/// 请求 / 消息 id（`X-Request-ID` / `X-Conversation-Message-ID` /
/// `X-Conversation-Request-ID` / `X-Root-Request-ID`）：32 位无连字符 hex。
pub fn new_message_id() -> String {
    let bytes = uuid7_bytes();
    let mut id = String::with_capacity(32);
    for byte in bytes {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// 会话 id（`X-Conversation-ID`）：带连字符的 UUID 形态。
pub fn new_conversation_id() -> String {
    let bytes = uuid7_bytes();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    )
}

/// 链路追踪的 span id（`traceparent` / b3 / `X-B3-SpanId`）：16 位 hex。
pub fn new_span_id() -> String {
    let bytes = uuid7_bytes();
    let mut id = String::with_capacity(16);
    for byte in &bytes[..8] {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

#[cfg(test)]
mod send_observation_tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    fn transport(url: &str) -> TransportRequest {
        TransportRequest {
            url: url.into(), headers: Vec::new(), payload: "{}".into(),
            proxy: None, front_proxy: None, system_proxy_when_unset: false,
            prepared_route: None, accept_invalid_certs: false,
        }
    }

    fn proxy(port: u16) -> ResolvedProxy {
        ResolvedProxy {
            source: "temporary:send-observation".into(), protocol: "http".into(),
            host: "127.0.0.1".into(), port: Some(port), username: String::new(),
            password: String::new(), label: "local test proxy".into(),
        }
    }

    fn telemetry() -> RequestTelemetry {
        let telemetry = RequestTelemetry::new();
        telemetry.note_attempt_started("test", "local-observation");
        telemetry
    }

    fn nodes(telemetry: &RequestTelemetry) -> Vec<egress::EgressNode> {
        telemetry.snapshot().attempts_detail[0].egress_nodes.clone()
    }

    async fn local_proxy() -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let app = axum::Router::new().fallback(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async { "local response" }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (port, hits, task)
    }

    struct Cancellation {
        id: String,
        token: Arc<cancellation::CancelToken>,
    }
    impl Cancellation {
        fn install(telemetry: &RequestTelemetry) -> Self {
            let id = new_request_id();
            let token = cancellation::register(&id).unwrap();
            telemetry.set_cancel_token(token.clone());
            Self { id, token }
        }
    }
    impl Drop for Cancellation {
        fn drop(&mut self) { cancellation::unregister(&self.id); }
    }

    #[tokio::test]
    async fn local_build_failures_do_not_observe_or_retire_the_prepared_route() {
        let (port, hits, task) = local_proxy().await;
        let base = transport(&format!("http://127.0.0.1:{port}/chat"));
        let mut cases = Vec::new();
        for url in ["not a URL", "ftp://127.0.0.1/upload", "https://{{hostname}}/"] {
            let mut plan = base.clone(); plan.url = url.into(); cases.push(plan);
        }
        for header in [("invalid\nname", "value"), ("x-test", "invalid\nvalue")] {
            let mut plan = base.clone();
            plan.headers.push((header.0.into(), header.1.into())); cases.push(plan);
        }
        let mut multipart = base.clone();
        multipart.headers.push(("Content-Type".into(), "multipart/form-data".into()));
        cases.push(multipart);
        for mut plan in cases {
            let telemetry = telemetry();
            let lease = crate::server::core::sub_kernel::runtime::mock_temporary_lease();
            let mut route = PreparedRoute::for_test(proxy(port), &new_request_id());
            route.lease = Some(lease.clone());
            plan.prepared_route = Some(route);
            let error = send_chat_request_observed(&plan, Some(&telemetry)).await.unwrap_err();
            assert!(error.local && !error.capacity && !error.network_failure, "{error:?}");
            assert!(nodes(&telemetry).is_empty(), "local failure must not claim a send");
            assert!(!lease.retired(), "invalid requests must not retire a usable route");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        task.abort();
    }

    #[tokio::test]
    async fn invalid_client_route_is_not_observed() {
        let telemetry = telemetry();
        let mut plan = transport("http://127.0.0.1:1/chat");
        plan.front_proxy = Some(proxy(1)); // No backend: rejected before client selection.
        let error = send_chat_request_observed(&plan, Some(&telemetry)).await.unwrap_err();
        assert!(error.local && !error.network_failure);
        assert!(nodes(&telemetry).is_empty());
    }

    #[tokio::test]
    async fn rejected_admission_is_not_observed_and_releases_no_request() {
        let (port, hits, task) = local_proxy().await;
        let telemetry = telemetry();
        let mut plan = transport(&format!("http://127.0.0.1:{port}/chat"));
        let route = PreparedRoute::for_test(proxy(port), &new_request_id());
        // Rebind once to a valid origin first: an empty test origin otherwise
        // takes rebind_route's unchanged-origin fast path.
        let route = proxy_rotate::rebind_route(&route, &plan.url);
        plan.prepared_route = Some(proxy_rotate::rebind_route(&route, "not an origin"));
        let error = send_chat_request_observed(&plan, Some(&telemetry)).await.unwrap_err();
        assert!(error.local && error.capacity && !error.network_failure, "{error:?}");
        assert!(nodes(&telemetry).is_empty());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        task.abort();
    }

    #[tokio::test]
    async fn already_cancelled_send_is_not_observed_or_classified_as_transport_failure() {
        let (port, hits, task) = local_proxy().await;
        let telemetry = telemetry();
        let cancel = Cancellation::install(&telemetry);
        cancel.token.cancel();
        let plan = transport(&format!("http://127.0.0.1:{port}/chat"));
        let error = send_chat_request_observed(&plan, Some(&telemetry)).await.unwrap_err();
        let gateway = error.to_gateway_error();
        assert_eq!(gateway.status_code, 499);
        assert_eq!(gateway.code.as_deref(), Some("request_cancelled"));
        assert!(!error.network_failure && !error.safe_to_retry);
        assert!(nodes(&telemetry).is_empty());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        task.abort();
    }

    #[tokio::test]
    async fn cancellation_wins_when_queued_admission_becomes_ready() {
        let (port, hits, task) = local_proxy().await;
        let telemetry = telemetry();
        let cancel = Cancellation::install(&telemetry);
        let mut plan = transport(&format!("http://127.0.0.1:{port}/chat"));
        let route = PreparedRoute::for_test(proxy(port), &new_request_id());
        let origin = proxy_rotate::health::canonical_origin(&plan.url).unwrap();
        let settings = crate::server::core::proxy_settings::rotate_balance();
        let mut held = Vec::new();
        for _ in 0..settings.max_concurrent_per_ip {
            match proxy_rotate::try_admit_route(Some(&origin), &route, settings) {
                proxy_rotate::AdmissionOutcome::Admitted(permit) => held.push(permit),
                proxy_rotate::AdmissionOutcome::Busy => panic!("fresh test route must admit"),
            }
        }
        plan.prepared_route = Some(route.clone());
        let send = send_chat_request_observed(&plan, Some(&telemetry));
        tokio::pin!(send);
        assert!(futures::poll!(&mut send).is_pending());
        assert!(nodes(&telemetry).is_empty(), "waiting for a permit is not a send");
        cancel.token.cancel();
        drop(held); // Cancellation and admission are both ready in the next poll.
        let error = send.await.unwrap_err();
        assert_eq!(error.to_gateway_error().status_code, 499);
        assert!(nodes(&telemetry).is_empty());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(matches!(proxy_rotate::try_admit_route(Some(&origin), &route, settings),
            proxy_rotate::AdmissionOutcome::Admitted(_)));
        task.abort();
    }

    #[tokio::test]
    async fn real_connection_failure_is_observed_and_retires_only_the_sent_lease() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let telemetry = telemetry();
        let mut plan = transport("http://local-proxy-test.invalid/chat");
        let lease = crate::server::core::sub_kernel::runtime::mock_temporary_lease();
        let mut route = PreparedRoute::for_test(proxy(port), "failed-send-node");
        route.lease = Some(lease.clone());
        plan.proxy = Some(route.proxy.clone());
        plan.prepared_route = Some(route);
        let error = send_chat_request_observed(&plan, Some(&telemetry)).await.unwrap_err();
        assert!(!error.local && error.network_failure, "{error:?}");
        let observed = nodes(&telemetry);
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].id, "failed-send-node");
        assert!(observed[0].temporary);
        assert!(lease.retired());
    }

    #[tokio::test]
    async fn observed_send_keeps_lease_and_admission_until_response_body_drop() {
        let (port, _, task) = local_proxy().await;
        let telemetry = telemetry();
        let mut plan = transport("http://local-proxy-test.invalid/chat");
        let lease = crate::server::core::sub_kernel::runtime::mock_temporary_lease();
        let weak = Arc::downgrade(&lease);
        let mut route = PreparedRoute::for_test(proxy(port), &new_request_id());
        route.lease = Some(lease);
        plan.proxy = Some(route.proxy.clone());
        plan.prepared_route = Some(route.clone());
        let origin = proxy_rotate::health::canonical_origin(&plan.url).unwrap();
        let settings = crate::server::core::proxy_settings::rotate_balance();
        let mut other_permits = Vec::new();
        for _ in 1..settings.max_concurrent_per_ip {
            match proxy_rotate::try_admit_route(Some(&origin), &route, settings) {
                proxy_rotate::AdmissionOutcome::Admitted(permit) => other_permits.push(permit),
                proxy_rotate::AdmissionOutcome::Busy => panic!("fresh test route must admit"),
            }
        }
        let response = send_chat_request_observed(&plan, Some(&telemetry)).await.unwrap();
        assert_eq!(nodes(&telemetry).len(), 1);
        assert!(matches!(proxy_rotate::try_admit_route(Some(&origin), &route, settings),
            proxy_rotate::AdmissionOutcome::Busy), "response headers must not release admission");
        let mut probe = route;
        probe.lease = None;
        drop(plan);
        assert!(weak.upgrade().is_some(), "response body owns the final temporary route lease");
        drop(response);
        assert!(weak.upgrade().is_none());
        assert!(matches!(proxy_rotate::try_admit_route(Some(&origin), &probe, settings),
            proxy_rotate::AdmissionOutcome::Admitted(_)));
        task.abort();
    }

    #[tokio::test]
    async fn actual_sends_keep_adjacent_dedup_and_a_b_a_order() {
        let (a, hits_a, task_a) = local_proxy().await;
        let (b, hits_b, task_b) = local_proxy().await;
        let telemetry = telemetry();
        for (port, id) in [(a, "a"), (a, "a"), (b, "b"), (a, "a")] {
            let mut plan = transport("http://local-proxy-test.invalid/chat");
            let route = PreparedRoute::for_test(proxy(port), id);
            plan.proxy = Some(route.proxy.clone());
            plan.prepared_route = Some(route);
            let response = send_chat_request_observed(&plan, Some(&telemetry)).await.unwrap();
            assert_eq!(response.text().await.unwrap(), "local response");
        }
        let observed = nodes(&telemetry);
        assert_eq!(observed.iter().map(|node| node.id.as_str()).collect::<Vec<_>>(), ["a", "b", "a"]);
        assert!(observed.iter().all(|node| node.temporary));
        assert_eq!(hits_a.load(Ordering::SeqCst), 3);
        assert_eq!(hits_b.load(Ordering::SeqCst), 1);
        task_a.abort(); task_b.abort();
    }
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;
    use futures::StreamExt;
    use crate::server::core::proxy_settings::RotateBalanceSettings;

    fn proxy(port: u16) -> ResolvedProxy {
        ResolvedProxy { source: "test".into(), protocol: "http".into(), host: "127.0.0.1".into(),
            port: Some(port), username: String::new(), password: String::new(), label: String::new() }
    }
    fn settings() -> RotateBalanceSettings {
        RotateBalanceSettings { max_concurrent_per_ip: 1, max_queue_size: 0, queue_timeout_seconds: 1 }
    }
    fn take(port: u16) -> proxy_rotate::Permit {
        match proxy_rotate::try_admit(Some("https://lifetime.invalid"), &proxy(port), settings()) {
            proxy_rotate::AdmissionOutcome::Admitted(permit) => permit,
            proxy_rotate::AdmissionOutcome::Busy => panic!("fresh lifetime test slot is busy"),
        }
    }
    fn busy(port: u16) -> bool {
        matches!(proxy_rotate::try_admit(Some("https://lifetime.invalid"), &proxy(port), settings()),
            proxy_rotate::AdmissionOutcome::Busy)
    }

    #[tokio::test]
    async fn body_eof_releases_admission_even_when_stream_is_retained() {
        let mut stream = ResponseLifetimeStream {
            source: Box::pin(futures::stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"one"))])),
            route: None, permit: Some(take(23041)), finished: false,
        };
        assert!(busy(23041));
        assert_eq!(stream.next().await.unwrap().unwrap(), "one");
        assert!(busy(23041), "receiving a chunk is not EOF");
        assert!(stream.next().await.is_none());
        assert!(!busy(23041), "the retained EOF stream must not keep the permit");
    }

    #[tokio::test]
    async fn body_error_releases_admission_without_an_extra_poll() {
        let mut stream = ResponseLifetimeStream {
            source: Box::pin(futures::stream::iter(vec![Err::<bytes::Bytes, _>(
                std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated upstream body"))])),
            route: None, permit: Some(take(23042)), finished: false,
        };
        assert!(busy(23042));
        assert!(stream.next().await.unwrap().is_err());
        assert!(!busy(23042));
        assert!(stream.next().await.is_none(), "failed bodies are fused, never replayed");
    }

    #[test]
    fn unconsumed_response_drop_releases_admission() {
        let response = reqwest::Response::from(axum::http::Response::new(reqwest::Body::from("unread")));
        let response = hold_response_lifetime(response, None, Some(take(23043)));
        assert!(busy(23043));
        drop(response);
        assert!(!busy(23043));
    }

    #[tokio::test]
    async fn route_lease_is_released_at_eof_error_and_drop() {
        for ending in ["eof", "error", "drop"] {
            let lease = crate::server::core::sub_kernel::runtime::mock_temporary_lease();
            let weak = std::sync::Arc::downgrade(&lease);
            let mut route = PreparedRoute::for_test(proxy(23045), &format!("lifetime-{ending}"));
            route.lease = Some(lease);
            let chunks = if ending == "error" {
                vec![Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "mock truncated body"))]
            } else { vec![Ok(bytes::Bytes::from_static(b"body"))] };
            let mut stream = ResponseLifetimeStream { source: Box::pin(futures::stream::iter(chunks)),
                route: Some(route), permit: None, finished: false };
            assert!(weak.upgrade().is_some());
            if ending == "drop" { drop(stream); } else {
                let first = stream.next().await.unwrap();
                if ending == "error" { assert!(first.is_err()); } else {
                    assert!(first.is_ok()); assert!(weak.upgrade().is_some());
                    assert!(stream.next().await.is_none());
                }
                assert!(stream.route.is_none(), "the retained finished body must release its lease");
            }
            assert!(weak.upgrade().is_none(), "{ending} must release the final lease owner");
        }
    }

    #[tokio::test]
    async fn prepared_route_admission_uses_stable_identity_across_endpoints() {
        let first = PreparedRoute::for_test(proxy(23046), "same-stable-request-route");
        let second = PreparedRoute::for_test(proxy(23047), "same-stable-request-route");
        let origin = Some("https://stable-route-lifetime.invalid");
        let permit = proxy_rotate::admit_route(origin, &first, settings(),
            tokio::time::Instant::now() + Duration::from_secs(1)).await.unwrap();
        assert!(matches!(proxy_rotate::try_admit_route(origin, &second, settings()), proxy_rotate::AdmissionOutcome::Busy));
        let response = reqwest::Response::from(axum::http::Response::new(reqwest::Body::from("body")));
        let response = hold_response_lifetime(response, Some(first), Some(permit));
        assert!(matches!(proxy_rotate::try_admit_route(origin, &second, settings()), proxy_rotate::AdmissionOutcome::Busy));
        drop(response);
        assert!(matches!(proxy_rotate::try_admit_route(origin, &second, settings()), proxy_rotate::AdmissionOutcome::Admitted(_)));
    }

    #[tokio::test]
    async fn local_http_headers_do_not_release_the_body_permit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat", listener.local_addr().unwrap());
        let (release, released) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1]; socket.read_exact(&mut byte).await.unwrap(); head.push(byte[0]);
            }
            socket.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 6\r\nContent-Type: text/event-stream\r\nX-Mock: preserved\r\nConnection: close\r\n\r\n").await.unwrap();
            released.await.unwrap();
            socket.write_all(b"abcdef").await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client.get(url).send().await.unwrap();
        let response = hold_response_lifetime(response, None, Some(take(23044)));
        assert_eq!(response.status().as_u16(), 201);
        assert_eq!(response.headers()["x-mock"], "preserved");
        assert!(busy(23044));
        release.send(()).unwrap();
        assert_eq!(response.bytes().await.unwrap(), "abcdef");
        assert!(!busy(23044));
        task.await.unwrap();
    }
}
