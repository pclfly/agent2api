use super::*;
use serde_json::json;

#[test]
fn parses_new_api_key_usage_regular_unlimited_and_user_quota() {
    let regular = json!({
        "code": true,
        "message": "ok",
        "data": {
            "object": "token_usage",
            "total_granted": 2_000_000.0,
            "total_used": 500_000.0,
            "total_available": 1_500_000.0,
            "unlimited_quota": false
        }
    });
    let doc = parse_new_api_key_document(&regular).expect("regular key usage");
    assert!((doc["available"].as_f64().unwrap() - 3.0).abs() < 1e-9);
    assert_eq!(doc["unit"].as_str(), Some("USD"));
    assert_eq!(doc["wallets"].as_array().unwrap().len(), 3);
    assert_eq!(doc["wallets"][1]["balance"], json!(1.0));
    assert_eq!(doc["wallets"][2]["balance"], json!(4.0));
    assert_eq!(doc["raw"], regular);

    let unlimited = json!({
        "success": true,
        "data": {
            "unlimited_quota": true,
            "user_quota": { "total_available": 2_500_000.0, "subscription_available": 500_000.0 }
        }
    });
    let doc = parse_new_api_key_document(&unlimited).expect("unlimited key user quota");
    assert!((doc["available"].as_f64().unwrap() - 6.0).abs() < 1e-9);

    assert!(parse_new_api_key_document(&json!({
        "success": true,
        "data": { "unlimited_quota": true }
    }))
    .is_none());
    assert!(parse_new_api_key_document(&json!({ "code": false, "message": "bad key" })).is_none());
}

#[test]
fn new_api_key_accepts_flat_quota_but_rejects_error_envelopes() {
    let flat = json!({
        "code": 0,
        "unlimited_quota": true,
        "user_quota": { "subscription_available": "750000", "used": 250000 }
    });
    let doc = parse_new_api_key_document(&flat).unwrap();
    assert_eq!(doc["available"], json!(1.5));
    assert_eq!(doc["wallets"][1]["balance"], json!(0.5));
    assert_eq!(doc["wallets"].as_array().unwrap().len(), 2);

    for payload in [
        json!({ "success": false, "data": { "total_available": 500000 } }),
        json!({ "code": 1, "data": { "total_available": 500000 } }),
        json!({ "data": null, "total_available": 500000 }),
    ] {
        assert!(parse_new_api_key_document(&payload).is_none());
    }
}

#[test]
fn build_url_maps_new_api_usage_token_endpoint() {
    for base in [
        "https://relay.example/v1",
        "https://relay.example/api/v1",
        "https://relay.example/api/usage/token",
        "https://relay.example/api/subscription/self",
    ] {
        assert_eq!(
            build_url(base, Api::NewApiUsageToken).unwrap(),
            "https://relay.example/api/usage/token"
        );
    }
    assert_eq!(
        build_url("https://relay.example/api/usage/token", Api::NewApiSelf).unwrap(),
        "https://relay.example/api/user/self"
    );
}
