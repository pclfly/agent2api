use super::super::summary;
use crate::server::core::usage_records::UsageRecord;
use serde_json::{json, Value};
use std::collections::HashMap;

fn summarize(usages: impl IntoIterator<Item = Value>) -> Value {
    let mut accounts = Vec::new();
    let mut records = HashMap::new();
    for (index, usage) in usages.into_iter().enumerate() {
        let id = format!("a{index}");
        accounts.push(json!({ "id": id, "provider": "custom-test" }));
        records.insert(
            id,
            UsageRecord {
                usage: Some(usage),
                error: None,
                diagnostics: None,
                code: None,
                remaining: None,
                unlimited: false,
                last_success_at: 0,
                last_attempt_at: 0,
                query_config: String::new(),
                query_request_id: String::new(),
            },
        );
    }
    summary(accounts.iter(), &records, false, 0, 0)
}

#[test]
fn shared_pool_accounts_are_not_summed_in_group_totals() {
    let value = summarize([
        json!({ "available": 1.0, "unit": "USD", "sharedPool": true, "groupPercent": 20.0 }),
        json!({ "available": 6.0, "unit": "USD", "sharedPool": true, "groupPercent": 60.0 }),
    ]);
    assert_eq!(value["additive"], json!(false));
    assert_eq!(value["sharedPool"], json!(2));
    assert_eq!(value["sum"], Value::Null);
    assert_eq!(value["ratio"]["percent"], json!(20.0));
}

#[test]
fn shared_pools_with_ids_are_summed_once_per_pool() {
    let value = summarize([
        json!({ "available": 140.73, "unit": "USD", "sharedPool": true, "sharedPoolId": "openrouter:pool-a", "groupPercent": 1.87 }),
        json!({ "available": 2662.21, "unit": "USD", "sharedPool": true, "sharedPoolId": "openrouter:pool-b", "groupPercent": 2.0 }),
        json!({ "available": 100.0, "unit": "USD", "sharedPool": true, "sharedPoolId": "openrouter:pool-a", "groupPercent": 1.0 }),
    ]);
    assert_eq!(value["additive"], json!(true));
    assert_eq!(value["sharedPool"], json!(3));
    assert_eq!(value["counted"], json!(3));
    assert_eq!(value["unit"], json!("USD"));
    assert_eq!(value["sum"], json!(2802.94));
}

#[test]
fn shared_pool_deduplicates_same_id_by_max_balance() {
    let value = summarize([
        json!({ "available": 140.73, "unit": "USD", "sharedPool": true, "sharedPoolId": "openrouter:same" }),
        json!({ "available": 2662.21, "unit": "USD", "sharedPool": true, "sharedPoolId": "openrouter:same" }),
    ]);
    assert_eq!(value["additive"], json!(true));
    assert_eq!(value["sum"], json!(2662.21));
}

#[test]
fn shared_pool_uses_only_accepted_amounts_and_counts_unlimited_rows() {
    let value = summarize([
        json!({ "available": 2, "unit": "USD", "sharedPoolId": "a" }),
        json!({ "available": 3, "unit": "USD", "sharedPool": true, "sharedPoolId": " a " }),
        json!({ "totalLeft": "4", "available": 1, "unit": "USD", "sharedPool": true, "sharedPoolId": "a" }),
        json!({ "available": 100, "unit": "CNY", "sharedPool": true, "sharedPoolId": "a" }),
        json!({ "available": 50, "unit": "USD", "sharedPool": true, "sharedPoolId": "a", "unlimited": true }),
    ]);
    assert_eq!(value["sharedPool"], json!(4));
    assert_eq!(value["unlimited"], json!(1));
    assert_eq!(value["uncountable"], json!(1));
    assert_eq!(value["counted"], json!(3));
    assert_eq!(value["sum"], json!(6.0));
}

#[test]
fn shared_pool_requires_group_percent_when_amount_cannot_be_summed() {
    let value = summarize([
        json!({ "available": 2, "unit": "USD", "sharedPool": true, "sharedPoolId": " " }),
        json!({ "available": 3, "unit": "%", "sharedPool": true, "sharedPoolId": "a", "groupPercent": 60 }),
        json!({ "unit": "USD", "sharedPool": true, "sharedPoolId": "b", "groupPercent": "15" }),
        json!({ "available": 50, "unit": "USD", "sharedPool": true, "sharedPoolId": "c" }),
    ]);
    assert_eq!(value["uncountable"], json!(2));
    assert_eq!(value["counted"], json!(2));
    assert_eq!(value["sum"], Value::Null);
    assert_eq!(value["ratio"]["percent"], json!(15.0));
}
