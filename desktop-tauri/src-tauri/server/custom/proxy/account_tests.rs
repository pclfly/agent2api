use super::*;
use crate::server::core::account_store::refresh_public_account;
use crate::server::db::Db;
use serde_json::json;

#[test]
fn public_and_cached_routes_include_the_two_hops_for_each_provider() {
    let store = AccountStore::with_db(Some(Db::open(std::path::Path::new(":memory:")).unwrap()));
    let front = json!({"source":"custom", "host":"127.0.0.1", "protocol":"http", "port":19121});
    let back = json!({"source":"rotate", "all":false, "proxyIds":["test-missing"]});
    for provider in ["workbuddy", "raccoon", "cline", "qoder", "custom-synthetic"] {
        let record = StoredAccount::from_value(json!({
            "id":format!("projection-{provider}"), "provider":provider, "proxy":back, "frontProxy":front,
        })).unwrap();
        let view = store.public_account(&record);
        assert_eq!(view["proxy"]["config"], back, "{provider}");
        assert!(view["proxy"]["rotate"].get("current").is_some());
        assert!(view["proxy"]["rotate"].get("standby").is_some());
        assert_eq!(view["frontProxy"]["config"], front, "{provider}");
        let fresh = refresh_public_account(&view);
        assert_eq!(fresh["proxy"]["config"], view["proxy"]["config"]);
        assert_eq!(
            fresh["proxy"]["rotate"]["current"],
            view["proxy"]["rotate"]["current"]
        );
        assert_eq!(fresh["frontProxy"], view["frontProxy"]);
    }
}

#[test]
fn front_proxy_validation_and_removal_are_shared_by_patches() {
    let mut record = StoredAccount::from_value(json!({"id":"account-patch"})).unwrap();
    let front = json!({"source":"custom", "host":"127.0.0.1", "protocol":"http", "port":19123});
    let apply = |record: &mut StoredAccount, patch: Value| {
        AccountStore::apply_patch(record, patch.as_object().unwrap(), |_| Ok(None))
    };
    assert!(apply(
        &mut record,
        json!({"frontProxy":{"source":"rotate","all":true}})
    )
    .is_err());
    assert!(apply(
        &mut record,
        json!({"proxy":{"source":"pool","proxyId":"px_back"},"frontProxy":front})
    )
    .is_ok());
    assert_eq!(record.front_proxy()["port"], 19123);
    assert!(apply(&mut record, json!({"proxy":null})).is_err());
    assert!(apply(
        &mut record,
        json!({"proxy":null,"frontProxy":{"source":"direct"}})
    )
    .is_ok());
    assert!(record.fields().get("frontProxy").is_none());
}
