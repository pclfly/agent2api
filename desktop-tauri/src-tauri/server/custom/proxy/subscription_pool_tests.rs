use super::*;
use crate::server::core::proxy_pool::{is_enabled, resolve_item};

#[test]
fn subscription_mirror_keeps_identity_and_last_test_across_listener_changes() {
    let manual = json!({"id": "mine", "source": "manual", "name": "HTTP"});
    let mut items = vec![manual.clone()];
    let mut a =
        json!({"subId": "alpha", "name": "shared", "lastTest": {"ok": true, "ms": 42, "at": 50}});
    let b = json!({"subId": "beta", "name": "shared", "enabled": false, "port": 19110});
    assert_eq!(
        reconcile(&mut items, &[a.clone(), b.clone()], 100),
        (2, 0, 0)
    );
    let id = items[1]["id"].clone();
    assert_ne!(id, items[2]["id"]);
    assert!(!is_enabled(&items[2]));
    assert!(matches!(
        resolve_item(&items[1]),
        Some(ProxyResolution::Failed(_))
    ));
    a["port"] = json!(19101);
    a["lastTest"] = Value::Null;
    assert_eq!(
        reconcile(&mut items, &[a.clone(), b.clone()], 200),
        (0, 1, 0)
    );
    assert_eq!(items[1]["id"], id);
    assert_eq!(items[1]["createdAt"], 100);
    assert_eq!(items[1]["lastTest"]["durationMs"], 42);
    let Some(ProxyResolution::Resolved(proxy)) = resolve_item(&items[1]) else {
        panic!("missing listener")
    };
    assert_eq!(
        (proxy.host.as_str(), proxy.port),
        ("127.0.0.1", Some(19101))
    );
    assert_eq!(reconcile(&mut items, &[a.clone(), b], 300), (0, 0, 0));
    a["subEnabled"] = json!(false);
    assert_eq!(reconcile(&mut items, &[a], 400), (0, 0, 2));
    assert_eq!(items, [manual]);
}
