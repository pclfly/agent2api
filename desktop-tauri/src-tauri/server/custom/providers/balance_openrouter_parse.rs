//! 本地新增：OpenRouter 余额响应解析（`/credits` 与 `/key` 两份 JSON → 归一化读数）。
//!
//! 由 `custom/providers/balance_openrouter.rs` 以 `#[path]` 挂载；解析用到的
//! `document` / `map_of` / `number_at` 仍复用官方 `balance_parse.rs` 里的
//! `pub(super)` 版本，不复制实现。

use serde_json::{json, Map, Value};

use crate::server::core::providers::custom::balance_parse::{document, map_of, number_at};

/// OpenRouter 账户额度（`/credits`）：`{data: {total_credits, total_usage}}`。
///
/// 账户额度是**共享池**：同一账户下的所有 Key 共用这一份余额。
struct OpenRouterAccount {
    remaining: Option<f64>,
    total: Option<f64>,
    used: Option<f64>,
}

/// OpenRouter 当前 Key 额度（`/key`）：`{data: {limit, usage, limit_remaining, is_free_tier}}`。
///
/// `limit` / `limit_remaining` 为 null = 这把 Key 没设限额（只受账户余额约束）。
struct OpenRouterKey {
    remaining: Option<f64>,
    limit: Option<f64>,
    usage: Option<f64>,
    unlimited: bool,
    free_tier: bool,
}

/// OpenRouter 的响应通常包在 `data` 里；也兼容直接把字段放根上的写法。
fn openrouter_data(payload: &Value) -> Option<&Map<String, Value>> {
    payload.get("data").and_then(map_of).or_else(|| map_of(payload))
}

fn parse_openrouter_account(payload: &Value) -> Option<OpenRouterAccount> {
    let data = openrouter_data(payload)?;
    let total = number_at(data, "total_credits");
    let used = number_at(data, "total_usage");
    let remaining = number_at(data, "remaining")
        .or_else(|| number_at(data, "balance"))
        .or_else(|| match (total, used) {
            (Some(total), Some(used)) => Some(total - used),
            _ => None,
        });
    if remaining.is_none() && total.is_none() && used.is_none() {
        return None;
    }
    Some(OpenRouterAccount { remaining, total, used })
}

fn parse_openrouter_key(payload: &Value) -> Option<OpenRouterKey> {
    let data = openrouter_data(payload)?;
    let limit = number_at(data, "limit");
    let usage = number_at(data, "usage");
    let limit_remaining = number_at(data, "limit_remaining");
    let reset = data
        .get("limit_reset")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let unlimited = limit.is_none() && limit_remaining.is_none();
    // 上游的 limit_remaining 已是当前窗口的剩余量（Key 限额可能带重置周期），
    // 优先用它；只有它缺失且没有重置周期时才回退到 limit - usage。
    let remaining = limit_remaining.or_else(|| match (limit, usage) {
        (Some(limit), Some(usage)) if reset.is_none() => Some(limit - usage),
        _ => None,
    });
    let free_tier = data.get("is_free_tier").and_then(Value::as_bool) == Some(true);
    Some(OpenRouterKey { remaining, limit, usage, unlimited, free_tier })
}

/// 剩余量 / 总量 → 百分比（总量为 0 时给 0；缺值给 None）
fn ratio_percent(remaining: Option<f64>, total: Option<f64>) -> Option<f64> {
    let remaining = remaining?;
    let total = total?;
    if total <= 0.0 {
        return Some(0.0);
    }
    Some((remaining / total * 100.0).clamp(0.0, 100.0))
}

/// 金额展示串（与 NewAPI 的 `amount_text` 同一取舍：小额保留 4 位，其余 2 位，
/// 去掉尾随 0；`wallet.balanceView` 用）
fn money_text(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let abs = value.abs();
    let formatted = if abs > 0.0 && abs < 0.01 {
        format!("{value:.4}")
    } else {
        format!("{value:.2}")
    };
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// OpenRouter：账户额度与 Key 额度取**较小值**（配了 Management Key 时）。
///
/// ── 为什么是 min 而不是相加或只取一层 ──────────────────────
/// 两层额度是 AND：账户余额是所有 Key 共享的总池，Key 限额是这把 Key 自己的
/// 上限。只取账户会高估单把 Key 能花多少，只取 Key 会在账户没钱时高估；
/// 两者取 min 才是「这把 Key 现在实际能花多少」。Key 的 `limit` /
/// `limit_remaining` 为 null 表示没设限额（视为 +∞），此时只受账户余额约束。
///
/// ── Management Key 是可选凭证 ───────────────────────────────
/// `/credits` 要求 OpenRouter 的 **Management Key**，普通转发 Key 读不了；
/// `/key` 用普通 Key 就能读。没配 Management Key 时 `credits` 为 None，只读
/// Key 限额（`account_note` 给一行中性说明），不把它当成查询失败。
///
/// ── 明细与分组口径 ─────────────────────────────────────────
/// 读到账户额度时 `wallets` 给账户余额与 Key 剩余两行（Key 无限额时给「不限」），
/// 让用户看得出瓶颈在哪；`sharedPool` + `groupPercent` 供分组汇总使用 ——
/// 账户余额是共享池，同一账户下多把 Key 的余额**不能按行相加**，分组只能按
/// 最低剩余比例概览（见 `accounts_list::balance::summary` 与前端
/// `groupBalanceOf`）。没配 Management Key 时只有 Key 限额，`sharedPool`
/// 不置位，分组仍可按 Key 相加。
pub(super) fn parse_openrouter(
    credits: Option<&Value>,
    key_info: Option<&Value>,
    mut warnings: Vec<String>,
    account_note: Option<String>,
) -> Option<Value> {
    let account = credits.and_then(parse_openrouter_account);
    if credits.is_some() && account.is_none() {
        warnings.push("账户余额响应结构异常，读不出 total_credits / total_usage".to_string());
    }
    let key = key_info.and_then(parse_openrouter_key);
    if key_info.is_some() && key.is_none() {
        warnings.push("Key 额度响应结构异常，读不出 limit / limit_remaining".to_string());
    }
    if account.is_none() && key.is_none() {
        return None;
    }

    let account_remaining = account.as_ref().and_then(|item| item.remaining);
    let key_remaining = key.as_ref().and_then(|item| item.remaining);
    if key.as_ref().is_some_and(|item| item.limit.is_some() && item.remaining.is_none()) {
        warnings.push("Key 已设限额，但响应里没有 limit_remaining，Key 剩余未读取".to_string());
    }
    let account_percent = account.as_ref().and_then(|item| ratio_percent(item.remaining, item.total));
    let key_percent = key.as_ref().and_then(|item| ratio_percent(item.remaining, item.limit));
    let shared_pool = account.is_some();
    let (available, group_percent) = if shared_pool {
        // 账户级共享池：实际可用 = min(账户剩余, Key 剩余)；Key 没限额时只受账户约束。
        match (account_remaining, key_remaining) {
            (Some(account), Some(key)) if account <= key => (Some(account), account_percent),
            (Some(_), Some(key)) => (Some(key), key_percent),
            (Some(account), None) => (Some(account), account_percent),
            (None, Some(key)) => (Some(key), key_percent),
            (None, None) => (None, None),
        }
    } else {
        // 没配 Management Key：只有 Key 限额，不是共享池；分组可以按行相加。
        (key_remaining, key_percent)
    };

    let mut wallets: Vec<Value> = Vec::new();
    if let Some(account) = account.as_ref() {
        if let Some(remaining) = account.remaining {
            let mut row = json!({
                "type": "account",
                "displayName": "账户余额（共享）",
                "balance": remaining,
                "unit": "USD",
                "balanceView": format!("{} USD", money_text(remaining)),
            });
            if let Some(total) = account.total {
                row["total"] = json!(total);
            }
            if let Some(used) = account.used {
                row["used"] = json!(used);
            }
            if let Some(percent) = account_percent {
                row["remainingPercent"] = json!(percent);
            }
            wallets.push(row);
        }
    }
    if let Some(key) = key.as_ref() {
        if key.unlimited {
            wallets.push(json!({
                "type": "key",
                "displayName": "Key 剩余",
                "unit": "USD",
                "unlimited": true,
                "balanceView": "不限",
            }));
        } else if let Some(remaining) = key.remaining {
            let mut row = json!({
                "type": "key",
                "displayName": "Key 剩余",
                "balance": remaining,
                "unit": "USD",
            });
            if let Some(limit) = key.limit {
                row["total"] = json!(limit);
                if limit > 0.0 {
                    row["remainingPercent"] = json!((remaining / limit * 100.0).clamp(0.0, 100.0));
                }
            }
            if let Some(usage) = key.usage {
                row["used"] = json!(usage);
            }
            let view = match key.limit {
                Some(limit) if limit > 0.0 => {
                    format!("剩 {} / {} USD", money_text(remaining), money_text(limit))
                }
                _ => format!("剩 {} USD", money_text(remaining)),
            };
            row["balanceView"] = json!(view);
            wallets.push(row);
        }
    }
    if let Some(note) = account_note.as_deref() {
        wallets.push(json!({
            "type": "management_key",
            "displayName": "账户余额",
            "unit": "USD",
            "balanceView": note,
        }));
    }
    if key.as_ref().is_some_and(|item| item.free_tier) {
        wallets.push(json!({
            "type": "free_tier",
            "displayName": "免费层",
            "unit": "USD",
            "balanceView": "免费模型可用；付费模型需要账户余额",
        }));
    }

    let raw = json!({ "credits": credits, "key": key_info });
    let mut doc = document(available, "USD", wallets, &raw);
    if let Some(object) = doc.as_object_mut() {
        if shared_pool {
            object.insert("sharedPool".to_string(), json!(true));
        }
        if let Some(percent) = group_percent {
            object.insert("groupPercent".to_string(), json!(percent));
        }
        if let Some(note) = account_note.as_deref() {
            object.insert("balanceView".to_string(), json!(note));
        }
        if !warnings.is_empty() {
            object.insert("warnings".to_string(), json!(warnings));
        }
        if key.as_ref().is_some_and(|item| item.free_tier) {
            object.insert("freeTier".to_string(), json!(true));
        }
    }
    Some(doc)
}

#[cfg(test)]
#[path = "balance_openrouter_parse_tests.rs"]
mod tests;
