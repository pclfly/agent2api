use super::*;
use serde_json::json;

fn credits(total: f64, used: f64) -> Value {
    json!({ "data": { "total_credits": total, "total_usage": used } })
}

fn key(limit: Option<f64>, usage: Option<f64>, remaining: Option<f64>) -> Value {
    json!({
        "data": {
            "limit": limit,
            "usage": usage,
            "limit_remaining": remaining,
        }
    })
}

#[test]
fn min_uses_key_limit_when_key_is_binding() {
    let credits = credits(10.0, 4.0);
    let key = key(Some(5.0), Some(4.0), Some(1.0));
    let doc = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");

    assert_eq!(doc["available"].as_f64(), Some(1.0));
    assert_eq!(doc["unit"].as_str(), Some("USD"));
    assert_eq!(doc["sharedPool"].as_bool(), Some(true));
    // 瓶颈是 Key：1 / 5 = 20%
    assert_eq!(doc["groupPercent"].as_f64(), Some(20.0));
    assert!(doc["warnings"].as_array().is_none());

    let wallets = doc["wallets"].as_array().expect("wallets");
    assert_eq!(wallets.len(), 2);
    assert_eq!(wallets[0]["type"].as_str(), Some("account"));
    assert_eq!(wallets[0]["balance"].as_f64(), Some(6.0));
    assert_eq!(wallets[0]["total"].as_f64(), Some(10.0));
    assert_eq!(wallets[1]["type"].as_str(), Some("key"));
    assert_eq!(wallets[1]["balance"].as_f64(), Some(1.0));
    assert_eq!(wallets[1]["total"].as_f64(), Some(5.0));
    assert_eq!(wallets[1]["balanceView"].as_str(), Some("剩 1 / 5 USD"));
}

#[test]
fn account_governs_when_key_has_no_limit() {
    let credits = credits(10.0, 4.0);
    let key = key(None, Some(4.0), None);
    let doc = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");

    assert_eq!(doc["available"].as_f64(), Some(6.0));
    assert_eq!(doc["groupPercent"].as_f64(), Some(60.0));
    let wallets = doc["wallets"].as_array().expect("wallets");
    assert_eq!(wallets.len(), 2);
    assert_eq!(wallets[1]["type"].as_str(), Some("key"));
    assert_eq!(wallets[1]["unlimited"].as_bool(), Some(true));
    assert_eq!(wallets[1]["balanceView"].as_str(), Some("不限"));
}

#[test]
fn prefers_upstream_limit_remaining_over_limit_minus_usage() {
    let credits = credits(10.0, 4.0);
    let key = json!({
        "data": {
            "limit": 10.0,
            "usage": 9.0,
            "limit_remaining": 3.0,
            "limit_reset": "daily",
        }
    });
    let doc = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");

    // 若用 limit - usage 会得到 1；上游给的 limit_remaining 是 3。
    assert_eq!(doc["available"].as_f64(), Some(3.0));
    assert_eq!(doc["groupPercent"].as_f64(), Some(30.0));
}

#[test]
fn computes_key_remaining_when_limit_remaining_missing_without_reset() {
    let credits = credits(10.0, 4.0);
    let key = key(Some(5.0), Some(4.0), None);
    let doc = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");

    assert_eq!(doc["available"].as_f64(), Some(1.0));
    assert_eq!(doc["groupPercent"].as_f64(), Some(20.0));
    assert!(doc["warnings"].as_array().is_none());
}

#[test]
fn does_not_compute_key_remaining_across_reset_without_limit_remaining() {
    let credits = credits(10.0, 4.0);
    let key = json!({
        "data": {
            "limit": 5.0,
            "usage": 4.0,
            "limit_reset": "daily",
        }
    });
    let doc = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");

    // Key 有重置周期时 usage 与 limit 不是同一窗口，不能自己相减；未知就按
    // 账户余额显示，同时给一条警告。
    assert_eq!(doc["available"].as_f64(), Some(6.0));
    assert_eq!(doc["groupPercent"].as_f64(), Some(60.0));
    let warnings = doc["warnings"].as_array().expect("warnings");
    assert!(warnings.iter().any(|item| {
        item.as_str()
            .is_some_and(|text| text.contains("limit_remaining"))
    }));
    let wallets = doc["wallets"].as_array().expect("wallets");
    assert_eq!(wallets.len(), 1);
    assert_eq!(wallets[0]["type"].as_str(), Some("account"));
}

#[test]
fn free_tier_is_marked_without_turning_zero_into_unlimited() {
    let credits = credits(0.0, 0.0);
    let key = json!({
        "data": {
            "limit": null,
            "usage": 0.0,
            "limit_remaining": null,
            "is_free_tier": true,
        }
    });
    let doc = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");

    assert_eq!(doc["available"].as_f64(), Some(0.0));
    assert_eq!(doc["groupPercent"].as_f64(), Some(0.0));
    assert_eq!(doc["freeTier"].as_bool(), Some(true));
    let wallets = doc["wallets"].as_array().expect("wallets");
    assert!(wallets
        .iter()
        .any(|row| row["type"].as_str() == Some("free_tier")));
}

#[test]
fn keeps_partial_reading_and_warning_when_one_endpoint_failed() {
    let key = key(Some(5.0), Some(4.0), Some(1.0));
    let doc = parse_openrouter(
        None,
        Some(&key),
        vec!["账户余额读取失败：HTTP 502".to_string()],
        None,
    )
    .expect("openrouter doc");

    assert_eq!(doc["available"].as_f64(), Some(1.0));
    assert_eq!(doc["groupPercent"].as_f64(), Some(20.0));
    let warnings = doc["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().is_some_and(|text| text.contains("账户余额读取失败")));
    let wallets = doc["wallets"].as_array().expect("wallets");
    assert_eq!(wallets.len(), 1);
    assert_eq!(wallets[0]["type"].as_str(), Some("key"));
}

#[test]
fn both_missing_returns_none() {
    assert!(parse_openrouter(None, None, vec![], None).is_none());
}

#[test]
fn key_only_without_management_key_is_not_shared_pool() {
    let key = key(Some(5.0), Some(4.0), Some(1.0));
    let doc = parse_openrouter(
        None,
        Some(&key),
        vec![],
        Some("账户余额需 Management Key".to_string()),
    )
    .expect("openrouter doc");

    assert_eq!(doc["available"].as_f64(), Some(1.0));
    assert!(doc["sharedPool"].as_bool().is_none());
    assert_eq!(doc["groupPercent"].as_f64(), Some(20.0));
    assert_eq!(doc["balanceView"].as_str(), Some("账户余额需 Management Key"));
    assert!(doc["warnings"].as_array().is_none());

    let wallets = doc["wallets"].as_array().expect("wallets");
    assert_eq!(wallets.len(), 2);
    assert_eq!(wallets[0]["type"].as_str(), Some("key"));
    assert_eq!(wallets[0]["balance"].as_f64(), Some(1.0));
    assert_eq!(wallets[1]["type"].as_str(), Some("management_key"));
    assert_eq!(wallets[1]["balanceView"].as_str(), Some("账户余额需 Management Key"));
}

#[test]
fn key_only_unlimited_has_no_available_number() {
    let key = key(None, Some(0.0), None);
    let doc = parse_openrouter(
        None,
        Some(&key),
        vec![],
        Some("账户余额需 Management Key".to_string()),
    )
    .expect("openrouter doc");

    assert!(doc["available"].is_null());
    assert!(doc["sharedPool"].as_bool().is_none());
    assert_eq!(doc["balanceView"].as_str(), Some("账户余额需 Management Key"));
    let wallets = doc["wallets"].as_array().expect("wallets");
    assert_eq!(wallets[0]["type"].as_str(), Some("key"));
    assert_eq!(wallets[0]["unlimited"].as_bool(), Some(true));
    assert_eq!(wallets[1]["type"].as_str(), Some("management_key"));
}

#[test]
fn root_level_fields_are_supported() {
    let credits = json!({ "total_credits": 8.0, "total_usage": 2.0 });
    let key = json!({ "limit": 3.0, "usage": 1.0, "limit_remaining": 2.0 });
    let doc = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");

    assert_eq!(doc["available"].as_f64(), Some(2.0));
    let percent = doc["groupPercent"].as_f64().expect("group percent");
    assert!((percent - 66.666_666_666_666_66).abs() < 1e-9);
}

#[test]
fn shared_pool_id_marks_distinct_upstream_pools() {
    let credits = credits(10.0, 4.0);
    let key = key(None, Some(4.0), None);
    let first = parse_openrouter_with_pool(Some(&credits), Some(&key), vec![], None, Some("openrouter:pool-a"))
        .expect("openrouter doc");
    let second = parse_openrouter_with_pool(Some(&credits), Some(&key), vec![], None, Some("openrouter:pool-b"))
        .expect("openrouter doc");
    assert_eq!(first["sharedPoolId"].as_str(), Some("openrouter:pool-a"));
    assert_eq!(second["sharedPoolId"].as_str(), Some("openrouter:pool-b"));
    assert_ne!(first["sharedPoolId"], second["sharedPoolId"]);

    let legacy = parse_openrouter(Some(&credits), Some(&key), vec![], None).expect("openrouter doc");
    assert!(legacy.get("sharedPoolId").is_none());
}
