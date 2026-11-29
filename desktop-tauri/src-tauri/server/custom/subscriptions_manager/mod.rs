//! 订阅 sidecar 的进程监管（宿主侧，仅 headless 启动路径启用）。
//!
//! 订阅的抓取/解析/导出在 `extensions/subscriptions`，本模块只负责：
//!   1. 启动时拉起 Node 管理进程（令牌随机生成，写 0600 文件）；
//!   2. 给管理面返回 `{base, token}`，页面据此自动连接，用户不用手填；
//!   3. 进程退出时（Drop）终止子进程，避免残留。
//!
//! 关闭方式：`AGENT2API_SUBSCRIPTIONS_MANAGER=off`；自定义入口：
//! `AGENT2API_SUBSCRIPTIONS_MANAGER=<server.mjs 路径>`；Node 可执行文件可用
//! `AGENT2API_NODE` 覆盖。定位不到脚本时只记日志，不影响主服务启动。

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};

use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

struct Manager {
    base: String,
    token: String,
    child: Mutex<Option<Child>>,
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
        // 退回时间 + 进程号；只用于本机回环鉴权，不用于对外密钥。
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

fn start(data_dir: &Path) -> Option<Manager> {
    if env("AGENT2API_SUBSCRIPTIONS_MANAGER").as_deref() == Some("off") {
        return None;
    }
    let script = script_path()?;
    let data = data_dir.join("subscriptions");
    if let Err(error) = std::fs::create_dir_all(&data) {
        log(&format!("创建订阅数据目录失败：{error}"));
        return None;
    }
    let token = token();
    let token_file = data.join("manager.token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new().write(true).create(true).truncate(true)
            .mode(0o600).open(&token_file).and_then(|mut file| std::io::Write::write_all(&mut file, token.as_bytes()));
    }
    #[cfg(not(unix))]
    if std::fs::write(&token_file, &token).is_err() {
        log("写入订阅管理令牌失败，跳过 sidecar");
        return None;
    }
    let port = free_port()?;
    let node = env("AGENT2API_NODE").unwrap_or_else(|| "node".into());
    let mut command = Command::new(&node);
    command.arg(&script)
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
            Some(Manager { base: format!("http://127.0.0.1:{port}"), token, child: Mutex::new(Some(child)) })
        }
        Err(error) => {
            log(&format!("启动订阅管理 sidecar 失败（{node}）：{error}"));
            None
        }
    }
}

fn log(message: &str) {
    // 启动期日志系统可能尚未就绪，失败也不影响主流程。
    eprintln!("[Subscriptions] {message}");
}

/// 幂等初始化；返回是否可用。
pub fn ensure(data_dir: &Path) {
    MANAGER.get_or_init(|| start(data_dir));
}

pub async fn info() -> Response {
    match MANAGER.get().and_then(|entry| entry.as_ref()) {
        Some(manager) => Json(json!({ "ok": true, "base": manager.base, "token": manager.token })).into_response(),
        None => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "subscriptions_manager_unavailable" })),
        ).into_response(),
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}
