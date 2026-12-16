use serde_json::{Map, Value};

use super::{infer_balance_scheme, presets};

/// OpenRouter：取 Key 额度与账户共享额度中可读的较小值，币种美元。
pub const BALANCE_SCHEME_OPENROUTER: &str = "openrouter";
/// NewAPI 的 Key 用量查询（`{base}/api/usage/token`），只用账号自己的 API Key。
pub const BALANCE_SCHEME_NEW_API_KEY: &str = "new_api_key";
/// 手工自建提供商按顺序探测 Sub2API 与 NewAPI Key 用量接口，缓存探测结果。
pub const BALANCE_SCHEME_AUTO: &str = "auto";

/// 旧手工记录可能显式存了空串；预置卡和已知域仍尊重显式清空。
pub(super) fn fallback(object: &Map<String, Value>, base_url: &str) -> String {
    match infer_balance_scheme(base_url) {
        Some(scheme) if object.get("balanceScheme").is_none_or(Value::is_null) => {
            scheme.to_string()
        }
        None if presets::key_of_record(object).is_empty() => BALANCE_SCHEME_AUTO.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
#[path = "balance_schemes_tests.rs"]
mod tests;
