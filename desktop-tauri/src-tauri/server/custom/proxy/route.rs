use serde_json::Value;

use super::{
    chain, is_rotate_config, resolve_account_proxy, resolve_account_proxy_rotating, ProxyResolution,
};

/// 账号完整出网链路解析：
/// - `front_proxy` 未配置或为 `direct` 时，按单跳 `proxy` 解析；
/// - `front_proxy` 已配置时，严格按 `front_proxy`（第一跳）→ `proxy`（第二跳）建链，
///   任一跳缺失或不可用都显式失败，绝不回退单跳或直连。
pub fn resolve_account_route(
    proxy: Option<&Value>,
    front_proxy: Option<&Value>,
    rotate_key: Option<&str>,
) -> Option<ProxyResolution> {
    let front_cfg = front_proxy.filter(|value| {
        !value.is_null() && value.get("source").and_then(Value::as_str) != Some("direct")
    });
    let resolve_back = || match rotate_key {
        Some(key) => resolve_account_proxy_rotating(proxy, key),
        None => resolve_account_proxy(proxy),
    };
    let Some(front_cfg) = front_cfg else {
        return resolve_back();
    };
    if is_rotate_config(front_cfg) {
        return Some(ProxyResolution::Failed(
            "链式代理的第一跳请选择固定代理，不能使用轮询".to_string(),
        ));
    }
    let front_resolved = match resolve_account_proxy(Some(front_cfg)) {
        Some(ProxyResolution::Resolved(resolved)) => resolved,
        Some(ProxyResolution::Failed(err)) => {
            return Some(ProxyResolution::Failed(format!("第一跳代理不可用：{err}")));
        }
        None => {
            return Some(ProxyResolution::Failed(
                "第一跳代理未解析出有效出口".to_string(),
            ));
        }
    };
    let back_resolved = match resolve_back() {
        Some(ProxyResolution::Resolved(resolved)) => resolved,
        Some(ProxyResolution::Failed(err)) => {
            return Some(ProxyResolution::Failed(format!("第二跳代理不可用：{err}")));
        }
        None => {
            return Some(ProxyResolution::Failed(
                "已配置第一跳代理，但缺少第二跳代理；未回退单跳".to_string(),
            ));
        }
    };
    match chain::chain_pair(&front_resolved, &back_resolved) {
        Ok(chained) => Some(ProxyResolution::Resolved(chained)),
        Err(err) => Some(ProxyResolution::Failed(err)),
    }
}

pub fn describe_account_proxy_for(config: Option<&Value>, key: Option<&str>) -> Value {
    match key.filter(|_| config.is_some_and(is_rotate_config)) {
        Some(id) => crate::server::core::proxy_rotate::with_preview_key(id, || {
            super::describe_account_proxy(config)
        }),
        None => super::describe_account_proxy(config),
    }
}

pub(crate) fn account_pool_ids(account: &Value) -> std::collections::HashSet<String> {
    let mut ids = std::collections::HashSet::new();
    for key in ["proxy", "frontProxy"] {
        let Some(config) = account.get(key).and_then(|proxy| proxy.get("config")) else {
            continue;
        };
        if is_rotate_config(config) {
            ids.extend(crate::server::core::proxy_rotate::candidate_ids(config));
        } else if let Some(id) = crate::server::core::proxy_pool::usage::pool_reference_id(config) {
            ids.insert(id.to_owned());
        }
    }
    ids
}

pub(crate) fn apply_management_egress(
    params: &mut Value,
) -> Result<(), crate::server::errors::GatewayError> {
    let Some(account) = params
        .get("account")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Ok(());
    };
    if params.get("proxy").is_some() {
        return Ok(());
    }
    let Some((back, front)) = crate::server::core::account_store::plugin_accounts::shared()
        .and_then(|store| store.account_route_config(account))
    else {
        return Ok(());
    };
    apply_route(params, &back, &front)
}

fn apply_route(
    params: &mut Value,
    back: &Value,
    front: &Value,
) -> Result<(), crate::server::errors::GatewayError> {
    use crate::server::errors::GatewayError;

    if back.is_null()
        && (front.is_null() || front.get("source").and_then(Value::as_str) == Some("direct"))
    {
        return Ok(());
    }
    // 管理动作使用静态解析；显式直连也要覆盖插件的系统代理默认值。
    let wire = match resolve_account_route(Some(back), Some(front), None) {
        Some(ProxyResolution::Resolved(proxy)) => {
            chain::wire_json(&proxy).map_err(|message| GatewayError::with_status(502, message))?
        }
        Some(ProxyResolution::Failed(message)) => {
            return Err(GatewayError::with_status(502, message))
        }
        None => Value::Null,
    };
    if let Some(fields) = params.as_object_mut() {
        fields.insert("proxy".into(), wire);
        fields.insert("proxy_override".into(), Value::Bool(true));
    }
    Ok(())
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod route_tests;
