//! 本地新增：OpenRouter 余额查询（当前 Key 额度 + 可选的账户额度）。
//!
//! 由官方 `core/providers/custom/balance.rs` 以 `#[path]` 挂载成子模块，因此可以
//! 直接复用那边的 `build_url` / `get_json` / `bearer` / `require_api_key` /
//! `invalid_response` 与 `Api`，不需要把它们的可见性放宽。分派处只留一行臂。
//!
//! 官方 3.6.4 的余额方案里没有 `openrouter`，这是本地独有的一家；解析在同目录
//! `balance_openrouter_parse.rs`。

use serde_json::Value;

use sha2::{Digest, Sha256};

use crate::server::core::account_store::custom_accounts::{CustomBalanceQuery, CustomCredential};
use crate::server::core::proxies::ResolvedProxy;
use crate::server::errors::GatewayError;

use super::{
    bearer, build_url, ends_with, get_json, invalid_response, last_eq_ci, require_api_key, Api,
    Scheme,
};

#[path = "balance_openrouter_parse.rs"]
mod parse;

use parse::{parse_openrouter, parse_openrouter_with_pool};

/// 共享池身份：只存哈希，不把 Management Key 原值带进 usage 记录。
///
/// 同一把 Management Key 指向同一个 OpenRouter 上游账户（多把 Key 共用账户余额），
/// 必须归为同一共享池去重；不同 Management Key / 不同账号归为不同池，分组按
/// 各自余额累加。没配 Management Key 而兼容端点仍返回 `/credits` 时，用账号 id
/// 作为独立池标识（无法跨账号证明同源）。
fn shared_pool_id(management_key: &str, account_id: &str) -> String {
    let material = if management_key.is_empty() {
        format!("account\0{account_id}")
    } else {
        format!("management\0{management_key}")
    };
    let digest = format!("{:x}", Sha256::digest(material.as_bytes()));
    format!("openrouter:{}", &digest[..16])
}

/// OpenRouter：当前 Key 额度（`/key`）+ 可选的账户额度（`/credits`）。
///
/// `/key` 用账号自己的 API Key 就能读，返回这把 Key 的限额（`limit` /
/// `limit_remaining`）；`/credits` 是账户级共享池。未配 Management Key 时
/// 用账号 Key 并行尝试 `/credits`，若无权限则只展示 `/key` 和中性说明。
///
/// 配了 Management Key 时两个接口并行查：一个失败时保留另一个读数，
/// 把失败原因放进 `warnings`；两个都失败才返回错误（401/403 优先返回 Key
/// 接口那条 —— 它对用户最可操作）。
pub(super) async fn query(
    base_url: &str,
    credential: &CustomCredential,
    query: &CustomBalanceQuery,
    proxy: Option<&ResolvedProxy>,
    system_proxy: bool,
    label: &str,
) -> Result<Value, GatewayError> {
    let scheme = Scheme::OpenRouter;
    let key = require_api_key(credential, scheme, label)?;
    let key_url = build_url(base_url, Api::OpenRouterKey)?;
    let key_headers = bearer(&key);
    let key_what = format!("{label} Key 额度");
    let management_key = query.access_token.trim();
    let pool_id = shared_pool_id(management_key, &credential.account_id);
    if management_key.is_empty() {
        // 没配 Management Key：仍先用账号自己的 Key 试一次 `/credits` ——
        // OpenRouter 官方要求管理密钥，但兼容 OpenRouter 的自建/中转端点往往
        // 允许普通 Key 读账户余额，能读到就不必再让用户多配一把密钥。
        // 认不出来（401/403）时按「需要一份额外凭证」处理：只给中性说明，
        // 不放进 warnings（否则余额列会长期挂一个 ⚠）。
        let credits_url = build_url(base_url, Api::OpenRouterCredits)?;
        let credits_what = format!("{label} 账户余额");
        let (credits_try, key_info) = tokio::join!(
            get_json(&credits_url, &key_headers, proxy, system_proxy, &credits_what),
            get_json(&key_url, &key_headers, proxy, system_proxy, &key_what),
        );
        let key_info = key_info?;
        return match credits_try {
            Ok(credits) => parse_openrouter_with_pool(Some(&credits), Some(&key_info), Vec::new(), None, Some(&pool_id))
                .ok_or_else(|| invalid_response(label)),
            Err(error) if matches!(error.status_code, 401 | 403) => {
                let account_note = Some("账户余额需 Management Key".to_string());
                parse_openrouter(None, Some(&key_info), Vec::new(), account_note)
                    .ok_or_else(|| invalid_response(label))
            }
            Err(error) => {
                // 端点没说「没权限」而是别的错：如实记一条 warning，Key 读数照常给。
                let account_note = Some("账户余额未读取".to_string());
                let warnings = vec![format!("账户余额读取失败：{}", error.message)];
                parse_openrouter(None, Some(&key_info), warnings, account_note)
                    .ok_or_else(|| invalid_response(label))
            }
        };
    }

    let credits_url = build_url(base_url, Api::OpenRouterCredits)?;
    let credits_what = format!("{label} 账户余额");
    let management_headers = bearer(management_key);
    let (credits, key_info) = tokio::join!(
        get_json(&credits_url, &management_headers, proxy, system_proxy, &credits_what),
        get_json(&key_url, &key_headers, proxy, system_proxy, &key_what),
    );
    let mut warnings = Vec::new();
    match (&credits, &key_info) {
        (Err(credits_error), Err(key_error)) => {
            let (primary, other) = if matches!(key_error.status_code, 401 | 403) {
                (key_error, credits_error)
            } else {
                (credits_error, key_error)
            };
            let mut error = GatewayError::with_status(
                primary.status_code,
                format!("{}；另一条余额接口也失败：{}", primary.message, other.message),
            );
            error.code = primary.code.clone();
            return Err(error);
        }
        (Err(error), Ok(_)) => warnings.push(format!("账户余额读取失败：{}", error.message)),
        (Ok(_), Err(error)) => warnings.push(format!("Key 额度读取失败：{}", error.message)),
        (Ok(_), Ok(_)) => {}
    }
    parse_openrouter_with_pool(credits.as_ref().ok(), key_info.as_ref().ok(), warnings, None, Some(&pool_id))
        .ok_or_else(|| invalid_response(label))
}

/// OpenRouter 的余额接口路径追加。
///
/// 官方 base 是 `https://openrouter.ai/api/v1`，两个接口分别是 `/credits`
/// 与 `/key`；用户也可能只填站点根、或把推理端点整条粘进来。判定顺序：
/// - 末尾已经是本次要的接口（`credits` / `key`）→ 不动；
/// - 末尾是另一条余额接口或常见推理端点 → 先退掉，再按下面的规则拼；
/// - 末尾是 `/v1` → 直接追加接口名；
/// - 末尾是 `/api` → 追加 `/v1/{endpoint}`；
/// - 其余 → 追加 `/api/v1/{endpoint}`。
pub(super) fn append_openrouter_path(parts: &mut Vec<String>, endpoint: &str) {
    if last_eq_ci(parts, endpoint) {
        return;
    }
    for sibling in [
        &["chat", "completions"][..],
        &["completions"][..],
        &["responses"][..],
        &["messages"][..],
        &["models"][..],
        &["embeddings"][..],
        &["credits"][..],
        &["key"][..],
        &["keys"][..],
    ] {
        if ends_with(parts, sibling) {
            let keep = parts.len().saturating_sub(sibling.len());
            parts.truncate(keep);
            break;
        }
    }
    if last_eq_ci(parts, "v1") {
        parts.push(endpoint.to_string());
    } else if last_eq_ci(parts, "api") {
        parts.push("v1".to_string());
        parts.push(endpoint.to_string());
    } else {
        parts.push("api".to_string());
        parts.push("v1".to_string());
        parts.push(endpoint.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_pool_id_groups_by_management_key_and_account() {
        let same_management = shared_pool_id("mgmt-key-1", "account-a");
        assert_eq!(same_management, shared_pool_id("mgmt-key-1", "account-b"));
        assert_ne!(same_management, shared_pool_id("mgmt-key-2", "account-a"));
        assert!(!same_management.contains("mgmt-key-1"));

        let account_only = shared_pool_id("", "account-a");
        assert_ne!(account_only, shared_pool_id("", "account-b"));
        assert_ne!(account_only, same_management);
    }

    #[test]
    fn build_url_maps_openrouter_balance_endpoints() {
        assert_eq!(
            build_url("https://openrouter.ai/api/v1", Api::OpenRouterCredits).unwrap(),
            "https://openrouter.ai/api/v1/credits"
        );
        assert_eq!(
            build_url("https://openrouter.ai", Api::OpenRouterKey).unwrap(),
            "https://openrouter.ai/api/v1/key"
        );
        assert_eq!(
            build_url("https://openrouter.ai/api", Api::OpenRouterKey).unwrap(),
            "https://openrouter.ai/api/v1/key"
        );
        assert_eq!(
            build_url("https://openrouter.ai/api/v1/chat/completions", Api::OpenRouterCredits).unwrap(),
            "https://openrouter.ai/api/v1/credits"
        );
        assert_eq!(
            build_url("https://openrouter.ai/api/v1/key", Api::OpenRouterCredits).unwrap(),
            "https://openrouter.ai/api/v1/credits"
        );
    }
}
