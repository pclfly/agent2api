//! 订阅 sidecar 的进程监管（宿主侧，仅 headless 启动路径启用）。
//!
//! 订阅的抓取/解析/导出在 `extensions/subscriptions`，本模块只负责：
//!   1. 启动时拉起 Node 管理进程（令牌随机生成，写 0600 文件）；
//!   2. 给管理面返回 `{base, token}`，页面据此自动连接；
//!   3. 支持管理面主动重启 sidecar（换端口与令牌，数据目录不变）；
//!   4. 进程退出时（Drop）终止子进程，避免残留。
//!
//! 关闭方式：`AGENT2API_SUBSCRIPTIONS_MANAGER=off`；自定义入口：
//! `AGENT2API_SUBSCRIPTIONS_MANAGER=<server.mjs 路径>`；Node 可执行文件可用
//! `AGENT2API_NODE` 覆盖。定位不到脚本时只记日志，不影响主服务启动。

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};

use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

struct Inner {
    base: String,
    token: String,
    child: Option<Child>,
}

struct Manager {
    inner: Mutex<Inner>,
    data_dir: PathBuf,
    script: PathBuf,
}

static MANAGER: OnceLock<Option<Manager>> = OnceLock::new();

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty())
}

fn script_path() -> Option<PathBuf> {
    if let Some(explicit) = env("AGENT2API_SUBSCRIPTIONS_MANAGER") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut roots = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        // target/release、target、仓库根……逐级向上找，兼容从任意 cwd 启动。
        let mut cursor = exe.parent();
        for _ in 0..5 {
            let Some(dir) = cursor else { break };
            roots.push(dir.to_path_buf());
            cursor = dir.parent();
        }
    }
    let found = roots.into_iter().map(|root| root.join("extensions/subscriptions/web/server.mjs"))
        .find(|path| path.is_file());
    if found.is_none() {
        log("未找到 extensions/subscriptions/web/server.mjs（可用 AGENT2API_SUBSCRIPTIONS_MANAGER 指定）");
    }
    found
}

fn token() -> String {
    let mut bytes = [0_u8; 24];
    if getrandom::getrandom(&mut bytes).is_err() {
        let seed = format!("{}-{}", std::process::id(), std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        let len = seed.len().min(bytes.len());
        bytes[..len].copy_from_slice(&seed.as_bytes()[..len]);
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn free_port() -> Option<u16> {
    TcpListener::bind(("127.0.0.1", 0)).ok()?.local_addr().ok().map(|addr| addr.port())
}

fn log(message: &str) {
    eprintln!("[Subscriptions] {message}");
}

/// 启动一个新进程并返回 (base, token, child)。调用方负责先停掉旧进程。
fn spawn_process(data_dir: &Path, script: &Path) -> Option<(String, String, Child)> {
    let data = data_dir.join("subscriptions");
    if let Err(error) = std::fs::create_dir_all(&data) {
        log(&format!("创建订阅数据目录失败：{error}"));
        return None;
    }
    let token = token();
    let token_file = data.join("manager.token");
    if std::fs::write(&token_file, &token).is_err() {
        log("写入订阅管理令牌失败，跳过 sidecar");
        return None;
    }
    let port = free_port()?;
    let node = env("AGENT2API_NODE").unwrap_or_else(|| "node".into());
    let mut command = Command::new(&node);
    command.arg(script)
        .arg("--data").arg(&data)
        .arg("--token-file").arg(&token_file)
        .arg("--port").arg(port.to_string())
        .arg("--parent-pid").arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    match command.spawn() {
        Ok(child) => {
            log(&format!("订阅管理 sidecar 已启动：http://127.0.0.1:{port}"));
            Some((format!("http://127.0.0.1:{port}"), token, child))
        }
        Err(error) => {
            log(&format!("启动订阅管理 sidecar 失败（{node}）：{error}"));
            None
        }
    }
}

fn start(data_dir: &Path) -> Option<Manager> {
    if env("AGENT2API_SUBSCRIPTIONS_MANAGER").as_deref() == Some("off") {
        return None;
    }
    let script = script_path()?;
    let (base, token, child) = spawn_process(data_dir, &script)?;
    Some(Manager {
        inner: Mutex::new(Inner { base, token, child: Some(child) }),
        data_dir: data_dir.to_path_buf(),
        script,
    })
}

impl Manager {
    fn info(&self) -> Option<(String, String)> {
        let guard = self.inner.lock().ok()?;
        Some((guard.base.clone(), guard.token.clone()))
    }

    fn restart(&self) -> Option<(String, String)> {
        let mut guard = self.inner.lock().ok()?;
        if let Some(mut child) = guard.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let (base, token, child) = spawn_process(&self.data_dir, &self.script)?;
        guard.base = base.clone();
        guard.token = token.clone();
        guard.child = Some(child);
        Some((base, token))
    }
}

/// 幂等初始化；返回是否可用。
pub fn ensure(data_dir: &Path) {
    MANAGER.get_or_init(|| start(data_dir));
}

pub async fn info() -> Response {
    match MANAGER.get().and_then(|entry| entry.as_ref()).and_then(|manager| manager.info()) {
        Some((base, token)) => Json(json!({ "ok": true, "base": base, "token": token })).into_response(),
        None => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "subscriptions_manager_unavailable" })),
        ).into_response(),
    }
}

pub async fn restart() -> Response {
    match MANAGER.get().and_then(|entry| entry.as_ref()).and_then(|manager| manager.restart()) {
        Some((base, token)) => Json(json!({ "ok": true, "base": base, "token": token })).into_response(),
        None => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "subscriptions_restart_failed" })),
        ).into_response(),
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(mut child) = guard.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn sidecar_info() -> Option<(String, String)> {
    MANAGER.get().and_then(|entry| entry.as_ref()).and_then(|manager| manager.info())
}

async fn sync_pool_inner(timeout_secs: u64) -> Result<(usize, usize, usize), (StatusCode, String)> {
    let Some((base, token)) = sidecar_info() else {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "subscriptions_manager_unavailable".to_string()));
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    let response = client
        .get(format!("{base}/api/pool"))
        .bearer_auth(&token)
        .send()
        .await
        .and_then(|res| res.error_for_status())
        .map_err(|error| (StatusCode::BAD_GATEWAY, error.to_string()))?;
    let pool: Value = response
        .json()
        .await
        .map_err(|error| (StatusCode::BAD_GATEWAY, error.to_string()))?;
    let rows = pool.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
    crate::server::core::proxy_pool::sync_subscription_items(&rows)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error))
}

/// 静默把 sidecar 全部订阅节点同步进宿主代理池，供 `GET /api/proxies/pool` 调用。
pub async fn sync_pool_quiet() {
    let _ = sync_pool_inner(3).await;
}

/// 把 sidecar 里的全部订阅节点（含未监听节点）镜像进宿主代理池。
pub async fn sync_pool() -> Response {
    match sync_pool_inner(10).await {
        Ok((added, updated, removed)) => Json(json!({
            "ok": true,
            "added": added,
            "updated": updated,
            "removed": removed,
        })).into_response(),
        Err((status, error)) => (status, Json(json!({ "ok": false, "error": error }))).into_response(),
    }
}

async fn ensure_listen_node(sub_id: &str, name: &str) -> Result<(u16, bool), String> {
    let Some((base, token)) = sidecar_info() else {
        return Err("订阅管理服务不可用，请重启服务或检查 Node.js".to_string());
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .post(format!("{base}/api/pool/ensure-listen"))
        .bearer_auth(&token)
        .json(&json!({ "subId": sub_id, "name": name }))
        .send()
        .await
        .map_err(|error| format!("开启节点监听失败: {error}"))?;
    let status = response.status();
    let payload: Value = response
        .json()
        .await
        .map_err(|error| format!("解析监听响应失败: {error}"))?;
    if !status.is_success() || !payload.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let message = payload
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("开启节点监听失败");
        return Err(message.to_string());
    }
    let port = payload
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| "内核未返回有效监听端口".to_string())?;
    let already = payload.get("alreadyListening").and_then(Value::as_bool).unwrap_or(false);
    let _ = sync_pool_inner(10).await;
    Ok((port, already))
}

/// 若给定 `proxyId` 指向一个未开启监听的订阅节点，自动开启监听并同步端口回宿主池。
pub async fn ensure_listen_for_proxy(proxy_id: &str) -> Result<Option<(u16, bool)>, String> {
    let mut found = crate::server::core::proxy_pool::find_subscription_ref(proxy_id);
    if found.is_none() {
        let _ = sync_pool_inner(3).await;
        found = crate::server::core::proxy_pool::find_subscription_ref(proxy_id);
    }
    let Some((sub_id, node_name, _port)) = found else {
        return Ok(None);
    };
    ensure_listen_node(&sub_id, &node_name).await.map(Some)
}

/// 从账号 `proxy` 字段中识别 `{ source: "pool", proxyId }` 并按需开启订阅监听。
pub async fn ensure_listen_for_proxy_value(proxy: Option<&Value>) -> Result<Option<(u16, bool)>, String> {
    let Some(object) = proxy.and_then(Value::as_object) else {
        return Ok(None);
    };
    if object.get("source").and_then(Value::as_str) != Some("pool") {
        return Ok(None);
    }
    let Some(proxy_id) = object.get("proxyId").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    ensure_listen_for_proxy(proxy_id.trim()).await
}

pub(crate) async fn ensure_route_listeners(proxy: Option<&Value>, front: Option<&Value>) -> Result<(), String> {
    ensure_listen_for_proxy_value(proxy).await?;
    ensure_listen_for_proxy_value(front).await?;
    Ok(())
}

/// `POST /api/subscriptions/ensure-listen`：按 `proxyId` 或 `{ subId, name }` 按需开启节点监听。
pub async fn ensure_listen(body: Bytes) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "请求体不是有效 JSON" })),
            )
                .into_response();
        }
    };
    let result = if let Some(proxy_id) = payload.get("proxyId").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        match ensure_listen_for_proxy(proxy_id.trim()).await {
            Ok(Some(res)) => Ok(res),
            Ok(None) => return Json(json!({ "ok": true, "subscription": false })).into_response(),
            Err(error) => Err(error),
        }
    } else {
        let sub_id = payload.get("subId").and_then(Value::as_str).unwrap_or("").trim();
        let name = payload.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if sub_id.is_empty() || name.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "请提供 proxyId 或 subId 与 name" })),
            )
                .into_response();
        }
        ensure_listen_node(sub_id, name).await
    };
    match result {
        Ok((port, already)) => Json(json!({
            "ok": true,
            "subscription": true,
            "port": port,
            "alreadyListening": already,
            "items": crate::server::core::proxy_pool::list(),
        }))
        .into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}
