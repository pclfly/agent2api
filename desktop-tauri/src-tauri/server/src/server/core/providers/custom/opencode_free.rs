//! OpenCode 官方匿名免费面的出口限额身份。真实发送与历史限额读兼容共用判据；
//! 不能仅凭 provider 名、伪装开关或 rotate 就把私人 Key 的 429 当成 IP 限额。
use serde_json::Value;
use crate::server::core::{custom_providers, proxies};
use super::ProviderQuirks;

pub(crate) fn is_anonymous_request(
    url: &str, no_auth: bool, has_api_key: bool, rotate: bool,
    emulate_opencode: bool, headers: &[(String, String)],
) -> bool {
    if !no_auth || has_api_key || !rotate || !emulate_opencode { return false; }
    let Ok(url) = url::Url::parse(url) else { return false };
    if url.scheme() != "https" || url.host_str() != Some("opencode.ai")
        || url.port_or_known_default() != Some(443) || !url.username().is_empty()
        || url.password().is_some() || url.fragment().is_some() || url.query().is_some()
        || !matches!(url.path(), "/inference/v1/chat/completions" | "/inference/v1/responses" | "/inference/v1/messages") {
        return false;
    }
    let mut public = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("authorization") {
            // 同名但大小写不同的静态头也不能混入私人凭证。
            let mut words = value.split_whitespace();
            if !words.next().is_some_and(|v| v.eq_ignore_ascii_case("bearer"))
                || words.next() != Some(super::emulation::ANONYMOUS_KEY) || words.next().is_some() {
                return false;
            }
            public = true;
        } else if ["x-api-key", "api-key", "x-goog-api-key", "cookie", "x-auth-token"]
            .iter().any(|key| name.eq_ignore_ascii_case(key)) && !value.trim().is_empty() {
            return false;
        }
    }
    public
}

/// 只读兼容旧版误写的账号限额。快照必须明确保存两个凭证布尔值，缺失时不猜。
/// 不删库记录；非 Free usage limit reached 的其他限额继续按账号冷却处理。
pub(crate) fn ignores_legacy_limit(account: &Value, limit: &Value) -> bool {
    if limit.get("status").and_then(Value::as_i64) != Some(429)
        || !limit.get("message").and_then(Value::as_str)
            .is_some_and(|text| text.to_ascii_lowercase().contains("free usage limit reached"))
        || account.get("noAuth").and_then(Value::as_bool) != Some(true)
        || account.get("hasApiKey").and_then(Value::as_bool) != Some(false) { return false; }
    let Some(provider) = account.get("provider").and_then(Value::as_str).and_then(custom_providers::get) else { return false };
    let quirks = ProviderQuirks::from_provider(&provider);
    let base = account.get("baseUrl").and_then(Value::as_str).filter(|v| !v.trim().is_empty())
        .or_else(|| provider.get("baseUrl").and_then(Value::as_str)).unwrap_or("");
    let base = custom_providers::migrate_base_url(base, quirks.emulate_opencode);
    let suffix = match provider.get("protocol").and_then(Value::as_str).unwrap_or(custom_providers::PROTOCOL_CHAT_COMPLETIONS) {
        custom_providers::PROTOCOL_CHAT_COMPLETIONS => "chat/completions",
        custom_providers::PROTOCOL_RESPONSES => "responses",
        custom_providers::PROTOCOL_ANTHROPIC => "messages",
        _ => return false,
    };
    let url = format!("{}/{suffix}{}", base.trim_end_matches('/'), quirks.url_suffix);
    let proxy = account.get("proxy").unwrap_or(&Value::Null);
    let rotate = proxies::is_rotate_config(proxy.get("config").unwrap_or(proxy));
    let mut headers = Vec::new();
    quirks.apply_emulation_headers(&mut headers, "", &Value::Null, &base);
    quirks.apply_to(&mut headers);
    is_anonymous_request(&url, true, false, rotate, quirks.emulate_opencode, &headers)
}

// 本地 fixture 只改测试传输的 scheme：身份判定已在映射前用真实 https URL 完成。
// 每账号显式登记，生产编译完全没有映射路径，不会把自建中转认作官方端点。
#[cfg(test)]
pub(crate) mod fixture {
    use std::{collections::HashSet, sync::{Mutex, OnceLock}};
    fn accounts() -> &'static Mutex<HashSet<String>> {
        static ACCOUNTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        ACCOUNTS.get_or_init(Default::default)
    }
    pub(crate) struct Guard(String);
    pub(crate) fn register(account: &str) -> Guard {
        accounts().lock().unwrap().insert(account.into()); Guard(account.into())
    }
    impl Drop for Guard {
        fn drop(&mut self) { accounts().lock().unwrap().remove(&self.0); }
    }
    pub(crate) fn url(account: &str, url: String) -> String {
        if accounts().lock().unwrap().contains(account) {
            assert!(url.starts_with("https://opencode.ai/"));
            url.replacen("https://", "http://", 1)
        } else { url }
    }
}
