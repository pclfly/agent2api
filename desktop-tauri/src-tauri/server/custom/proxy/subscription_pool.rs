use serde_json::{json, Value};

use super::{
    is_manual, mutation_lock, read_items, resolve_account_proxy, text_of, valid_port, write_items,
    ProxyResolution,
};
use crate::server::logging;

pub(super) const SUBSCRIPTION_READONLY_HINT: &str = "该节点来自订阅，请在「订阅管理」页操作";

pub(super) fn is_subscription(item: &Value) -> bool {
    item.get("source").and_then(Value::as_str) == Some("subscription")
}

pub(super) fn resolve(item: &Value) -> Option<ProxyResolution> {
    let Some(port) = valid_port(item.get("port")) else {
        return Some(ProxyResolution::Failed("订阅节点尚未开启监听".to_string()));
    };
    resolve_account_proxy(Some(&json!({
        "source": "custom",
        "protocol": "http",
        "host": "127.0.0.1",
        "port": port,
        "username": "",
        "password": "",
        "nonDirect": false,
    })))
}

/// 稳定的订阅节点池 ID（同订阅 + 同节点名跨重启/开关监听不变）。
pub fn subscription_item_id(sub_id: &str, node_name: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in sub_id
        .as_bytes()
        .iter()
        .chain([0xff_u8].iter())
        .chain(node_name.as_bytes())
    {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("sub_{sub_id}_{hash:016x}")
}

/// 查询一条订阅镜像的 `(subId, nodeName, port)`；非订阅条目返回 `None`。
pub fn find_subscription_ref(id: &str) -> Option<(String, String, Option<u16>)> {
    let item = read_items()
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))?;
    if !is_subscription(&item) {
        return None;
    }
    let sub_id = text_of(&item, "subId");
    let sub_node = text_of(&item, "subNode");
    if sub_id.is_empty() || sub_node.is_empty() {
        return None;
    }
    Some((sub_id, sub_node, valid_port(item.get("port"))))
}

fn map_sidecar_test(raw: Option<&Value>) -> Value {
    let Some(object) = raw.and_then(Value::as_object) else {
        return Value::Null;
    };
    let Some(at) = object.get("at").and_then(Value::as_i64) else {
        return Value::Null;
    };
    let ok = object.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let ms = object.get("ms").and_then(Value::as_i64).unwrap_or(0);
    let error = object
        .get("error")
        .and_then(Value::as_str)
        .map(|s| Value::String(s.to_string()))
        .unwrap_or(Value::Null);
    json!({
        "success": ok,
        "ip": "",
        "durationMs": ms,
        "at": at,
        "error": error,
    })
}

/// 将 sidecar `/api/pool` 的全部订阅节点镜像进宿主代理池（含未监听节点）。
/// 账号下拉可看见所有启用节点，选中未监听节点时再按需开启监听。
pub fn sync_subscription_items(rows: &[Value]) -> Result<(usize, usize, usize), String> {
    let _guard = mutation_lock();
    let mut items = read_items();
    let counts = reconcile(&mut items, rows, logging::now_ms());
    if counts != (0, 0, 0) {
        write_items(&items)?;
    }
    Ok(counts)
}

fn reconcile(items: &mut Vec<Value>, rows: &[Value], now: i64) -> (usize, usize, usize) {
    let mut keep = std::collections::HashSet::new();
    let mut added = 0usize;
    let mut updated = 0usize;

    for row in rows {
        if matches!(row.get("subEnabled"), Some(Value::Bool(false))) {
            continue;
        }
        let sub_id = text_of(row, "subId");
        let node = text_of(row, "name");
        if sub_id.is_empty() || node.is_empty() {
            continue;
        }
        let sub_name = text_of(row, "subName");
        let display_sub = if sub_name.is_empty() {
            sub_id.as_str()
        } else {
            sub_name.as_str()
        };
        let id = subscription_item_id(&sub_id, &node);
        let name = format!("订阅·{display_sub}·{node}");
        let enabled = !matches!(row.get("enabled"), Some(Value::Bool(false)));
        let port = valid_port(row.get("port"))
            .map(Value::from)
            .unwrap_or(Value::Null);
        let mapped_test = map_sidecar_test(row.get("lastTest"));
        keep.insert(id.clone());

        let current = items
            .iter()
            .position(|item| item.get("id").and_then(Value::as_str) == Some(id.as_str()));
        let mut last_test = mapped_test;
        let mut created_at = now;
        if let Some(index) = current {
            let item = &items[index];
            if last_test.is_null() {
                last_test = item["lastTest"].clone();
            }
            if text_of(item, "name") == name
                && is_subscription(item)
                && !matches!(item.get("enabled"), Some(Value::Bool(false))) == enabled
                && item["port"] == port
                && text_of(item, "subId") == sub_id
                && text_of(item, "subNode") == node
                && item["lastTest"] == last_test
            {
                continue;
            }
            created_at = item["createdAt"].as_i64().unwrap_or(now);
        }
        let next = json!({
            "id": id, "name": name, "source": "subscription", "subId": sub_id, "subNode": node,
            "enabled": enabled, "protocol": "http", "host": "127.0.0.1", "port": port,
            "username": "", "password": "", "nonDirect": false,
            "createdAt": created_at, "updatedAt": now, "lastTest": last_test,
        });
        if let Some(index) = current {
            items[index] = next;
            updated += 1;
        } else {
            items.push(next);
            added += 1;
        }
    }

    // 清理已消失的订阅镜像，以及旧版本以 manual 方式创建的重复 `订阅·` 条目。
    let before = items.len();
    items.retain(|item| {
        if is_subscription(item) {
            return item
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| keep.contains(id));
        }
        if is_manual(item) && text_of(item, "name").starts_with("订阅·") {
            return false;
        }
        true
    });
    (added, updated, before - items.len())
}

#[cfg(test)]
#[path = "subscription_pool_tests.rs"]
mod tests;
