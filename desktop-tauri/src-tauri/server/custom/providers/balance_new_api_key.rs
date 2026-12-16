use serde_json::Value;

use crate::server::core::account_store::custom_accounts::CustomCredential;
use crate::server::core::providers::custom::balance_new_api::{
    new_api_display_amount, QuotaDisplay,
};
use crate::server::core::providers::custom::balance_parse::{document, map_of, number_at, wallet};
use crate::server::core::proxies::ResolvedProxy;
use crate::server::errors::GatewayError;

use super::{bearer, build_url, get_json, invalid_response, require_api_key, Api, Scheme};

pub(super) const USAGE_PATH: &[&str] = &["api", "usage", "token"];

pub(super) async fn query(
    base_url: &str,
    credential: &CustomCredential,
    proxy: Option<&ResolvedProxy>,
    system_proxy: bool,
    label: &str,
) -> Result<Value, GatewayError> {
    let key = require_api_key(credential, Scheme::NewApiKey, label)?;
    let url = build_url(base_url, Api::NewApiUsageToken)?;
    let what = format!("{label} 余额");
    let payload = get_json(&url, &bearer(&key), proxy, system_proxy, &what).await?;
    parse_new_api_key_document(&payload).ok_or_else(|| invalid_response(label))
}

/// NewAPI Key 用量查询（`/api/usage/token`）：账号自己的 API Key 直接返回
/// Key 的剩余配额；不限额 Key 若带 `user_quota`（新版支持“允许查询用户额度”的
/// Key），则改读账户额度（钱包 + 订阅额度相加，与 Magpie 同一口径）。
///
/// 配额单位按 NewAPI 约定 500000 = 1 USD 换算；读不出余额时返回 None，供
/// 自动探测继续尝试下一个候选接口。
pub(super) fn parse_new_api_key_document(payload: &Value) -> Option<Value> {
    let root = map_of(payload)?;
    if root.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    match root.get("code") {
        Some(Value::Bool(false)) => return None,
        Some(Value::Number(code)) if code.as_i64().is_some_and(|value| value != 0) => return None,
        _ => {}
    }
    let data = root
        .get("data")
        .and_then(map_of)
        .or_else(|| root.get("data").is_none().then_some(root))?;
    let unlimited = data.get("unlimited_quota").and_then(Value::as_bool) == Some(true);
    let (remaining_raw, used_raw, total_raw) = if unlimited {
        let quota = data.get("user_quota").and_then(map_of)?;
        let wallet = number_at(quota, "total_available");
        let subscription = number_at(quota, "subscription_available");
        let remaining = match (wallet, subscription) {
            (Some(wallet), Some(subscription)) => wallet + subscription,
            (Some(wallet), None) => wallet,
            (None, Some(subscription)) => subscription,
            (None, None) => return None,
        };
        let used = number_at(quota, "total_used").or_else(|| number_at(quota, "used"));
        (remaining, used, None)
    } else {
        let remaining = number_at(data, "total_available")?;
        (
            remaining,
            number_at(data, "total_used"),
            number_at(data, "total_granted"),
        )
    };
    if !remaining_raw.is_finite() {
        return None;
    }
    let display = QuotaDisplay {
        display_type: "USD".to_string(),
        quota_per_unit: 500_000.0,
        usd_exchange_rate: 1.0,
        custom_currency_symbol: String::new(),
        custom_currency_exchange_rate: 1.0,
    };
    let (remaining, unit) = new_api_display_amount(remaining_raw, Some(&display));
    let used = used_raw.map(|value| new_api_display_amount(value, Some(&display)).0);
    let total = total_raw.map(|value| new_api_display_amount(value, Some(&display)).0);
    let wallets = vec![
        wallet("remaining", "剩余额度", Some(remaining), &unit),
        wallet("used", "已用额度", used, &unit),
        wallet("total", "总额度", total, &unit),
    ]
    .into_iter()
    .flatten()
    .collect();
    Some(document(Some(remaining), &unit, wallets, payload))
}

#[cfg(test)]
#[path = "balance_new_api_key_tests.rs"]
mod tests;
