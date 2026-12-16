use super::super::{
    balance_scheme_of_record, item_of, validate_balance_scheme, BALANCE_SCHEMES,
    BALANCE_SCHEME_AUTO, BALANCE_SCHEME_OPENROUTER,
};
use crate::server::core::providers::custom::balance::Scheme;
use serde_json::json;

#[test]
fn infers_openrouter_balance_scheme_from_official_host() {
    let scheme_of = |base_url: &str| {
        let record = json!({ "baseUrl": base_url });
        balance_scheme_of_record(record.as_object().expect("record object"))
    };
    assert_eq!(
        scheme_of("https://openrouter.ai/api/v1"),
        BALANCE_SCHEME_OPENROUTER
    );
    assert_eq!(
        scheme_of("https://openrouter.ai"),
        BALANCE_SCHEME_OPENROUTER
    );
    assert_eq!(
        scheme_of("https://api.openrouter.ai"),
        BALANCE_SCHEME_OPENROUTER
    );
    assert_eq!(scheme_of("https://proxy.example/v1"), BALANCE_SCHEME_AUTO);
    assert_eq!(
        scheme_of("https://notopenrouter.ai/v1"),
        BALANCE_SCHEME_AUTO
    );
}

#[test]
fn accepts_openrouter_balance_scheme() {
    for id in ["openrouter", "auto", "new_api_key"] {
        assert_eq!(
            validate_balance_scheme(Some(&json!(id))),
            Ok(id.to_string())
        );
    }
    let record = json!({ "balanceScheme": "openrouter" });
    assert_eq!(
        item_of(record.as_object().unwrap())["presetKey"],
        "openrouter"
    );
}

#[test]
fn scheme_from_id_recognizes_openrouter_and_auto_schemes() {
    assert_eq!(Scheme::from_id("openrouter"), Some(Scheme::OpenRouter));
    assert_eq!(Scheme::from_id("OpenRouter"), None);
    assert_eq!(Scheme::from_id("auto"), Some(Scheme::Auto));
    assert_eq!(Scheme::from_id("new_api_key"), Some(Scheme::NewApiKey));
    for id in BALANCE_SCHEMES {
        assert!(Scheme::from_id(id).is_some(), "unhandled scheme: {id}");
    }
}

#[test]
fn auto_defaults_to_manual_providers_only() {
    for record in [
        json!({ "baseUrl": "https://token123.example.com/v1", "balanceScheme": "" }),
        json!({ "baseUrl": "https://token123.example.com/v1" }),
        json!({ "baseUrl": "https://token123.example.com/v1", "balanceScheme": null }),
    ] {
        assert_eq!(
            item_of(record.as_object().unwrap())["balanceScheme"],
            "auto"
        );
    }
    for record in [
        json!({ "baseUrl": "https://api.moonshot.cn/v1", "presetKey": "moonshot-cn", "balanceScheme": "" }),
        json!({ "baseUrl": "https://api.moonshot.cn/v1", "presetKey": "moonshot-cn" }),
        json!({ "baseUrl": "https://openrouter.ai/api/v1", "balanceScheme": "" }),
        json!({ "baseUrl": "https://relay.example/v1", "balanceScheme": "invalid" }),
    ] {
        assert_eq!(item_of(record.as_object().unwrap())["balanceScheme"], "");
    }
    let explicit = json!({ "baseUrl": "https://openrouter.ai", "balanceScheme": "new_api_key" });
    assert_eq!(
        item_of(explicit.as_object().unwrap())["balanceScheme"],
        "new_api_key"
    );
}
