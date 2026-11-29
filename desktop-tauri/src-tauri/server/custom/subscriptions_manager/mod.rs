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
use std::collections::HashSet;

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

/// 把 sidecar 里已分配端口的订阅节点注册进宿主代理池（manual 条目），
/// 账号设置里的“已保存的代理”才能选到它们。
pub async fn sync_pool() -> Response {
    let Some((base, token)) = MANAGER.get().and_then(|entry| entry.as_ref()).and_then(|manager| manager.info()) else {
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "subscriptions_manager_unavailable" }))).into_response();
    };
    let client = match reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(10)).build() {
        Ok(client) => client,
        Err(error) => return (axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": error.to_string() }))).into_response(),
    };
    let pool: Value = match client.get(format!("{base}/api/pool"))
        .bearer_auth(&token).send().await
        .and_then(|response| response.error_for_status())
    {
        Ok(response) => match response.json().await {
            Ok(value) => value,
            Err(error) => return (axum::http::StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": error.to_string() }))).into_response(),
        },
        Err(error) => return (axum::http::StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": error.to_string() }))).into_response(),
    };
    let rows = pool.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
    let existing = crate::server::core::proxy_pool::list();
    let mut keep = HashSet::new();
    let mut added = 0usize;
    let mut updated = 0usize;
    for row in rows {
        let Some(port) = row.get("port").and_then(Value::as_u64) else { continue };
        if port == 0 || port > 65535 { continue; }
        let node = row.get("name").and_then(Value::as_str).unwrap_or("");
        let sub_name = row.get("subName").and_then(Value::as_str).unwrap_or("");
        let name = format!("订阅·{sub_name}·{node}");
        keep.insert(name.clone());
        let found = existing.iter().find(|item| item.get("name").and_then(Value::as_str) == Some(name.as_str()));
        let payload = json!({
            "name": name,
            "protocol": "http",
            "host": "127.0.0.1",
            "port": port,
            "username": "",
            "password": "",
            "enabled": true,
        });
        if let Some(item) = found {
            let id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            if !id.is_empty() {
                let mut body = payload.clone();
                body["id"] = Value::String(id);
                if crate::server::core::proxy_pool::update(&body).is_ok() { updated += 1; }
            }
        } else if crate::server::core::proxy_pool::create(&payload).is_ok() {
            added += 1;
        }
    }
    // 清掉已经不存在/端口被收回的订阅条目（只处理带固定前缀的自动条目）。
    let mut removed = 0usize;
    for item in existing {
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        if !name.starts_with("订阅·") || keep.contains(name) { continue; }
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            if crate::server::core::proxy_pool::remove(id).is_ok() { removed += 1; }
        }
    }
    Json(json!({ "ok": true, "added": added, "updated": updated, "removed": removed })).into_response()
}
