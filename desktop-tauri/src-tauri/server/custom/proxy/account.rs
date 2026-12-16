use serde_json::{Map, Value};

use super::{AccountStore, AccountStoreError, StoredAccount};
use crate::server::core::proxies::{
    chain, describe_account_proxy, is_rotate_config, normalize_account_proxy,
    resolve_account_proxy, resolve_account_route, ProxyResolution, ResolvedProxy,
};
use crate::server::core::proxy_rotate;

fn configured(proxy: &Value) -> bool {
    !proxy.is_null() && proxy.get("source").and_then(Value::as_str) != Some("direct")
}

impl StoredAccount {
    pub fn front_proxy(&self) -> Value {
        self.get("frontProxy").cloned().unwrap_or(Value::Null)
    }

    pub fn set_front_proxy(&mut self, proxy: Value) {
        if proxy.is_null() {
            self.remove("frontProxy");
        } else {
            self.set("frontProxy", proxy);
        }
    }

    pub(in crate::server::core::account_store) fn normalize_front_proxy(
        value: &Value,
    ) -> Result<Value, AccountStoreError> {
        let front = normalize_account_proxy(value)
            .map_err(|error| AccountStoreError::new(error.message, error.status_code))?
            .filter(configured)
            .unwrap_or(Value::Null);
        if is_rotate_config(&front) {
            return Err(AccountStoreError::bad_request(
                "链式代理的第一跳请选择固定代理，不能使用轮询",
            ));
        }
        Ok(front)
    }

    pub(in crate::server::core::account_store) fn apply_front_proxy(
        &mut self,
        patch: &Map<String, Value>,
        changes: &mut Vec<String>,
    ) -> Result<(), AccountStoreError> {
        if let Some(value) = patch.get("frontProxy") {
            let next = Self::normalize_front_proxy(value)?;
            if next != self.front_proxy() {
                let description = describe_account_proxy(Some(&next));
                let label = if next.is_null() {
                    "关闭"
                } else {
                    description["label"].as_str().unwrap_or("已设置")
                };
                changes.push(format!("第一跳代理 → {label}"));
                self.set_front_proxy(next);
            }
        }
        if (patch.contains_key("frontProxy") || patch.contains_key("proxy"))
            && self.get("frontProxy").is_some_and(configured)
            && !self.get("proxy").is_some_and(configured)
        {
            return Err(AccountStoreError::bad_request(
                "启用第二跳时必须同时配置第一跳和第二跳代理",
            ));
        }
        Ok(())
    }

    pub(in crate::server::core::account_store) fn decorate_route(
        &self,
        fields: &mut Map<String, Value>,
    ) {
        fields.insert(
            "frontProxy".into(),
            describe_account_proxy(self.get("frontProxy")),
        );
    }

    pub(in crate::server::core::account_store) fn static_route(
        &self,
        proxy: &Value,
    ) -> Option<ProxyResolution> {
        resolve_account_route(Some(proxy), self.get("frontProxy"), None)
    }

    pub(in crate::server::core::account_store) fn forwarding_route(
        &self,
        proxy: &Value,
    ) -> Option<ProxyResolution> {
        resolve_account_route(Some(proxy), self.get("frontProxy"), Some(self.id()))
    }
}

impl AccountStore {
    pub fn account_route_config(&self, id: &str) -> Option<(Value, Value)> {
        let record = self.read_record(id)?;
        Some((record.proxy(), record.front_proxy()))
    }

    pub fn retry_rotate_proxy(&self, id: &str) -> Result<Option<ResolvedProxy>, String> {
        let Some(record) = self.read_record(id) else {
            return Ok(None);
        };
        let config = record.proxy();
        if !is_rotate_config(&config) {
            return Ok(None);
        }
        proxy_rotate::cool_last(record.id());
        self.take_rotate_proxy(&record, &config)
    }

    pub(super) fn take_rotate_proxy(
        &self,
        record: &StoredAccount,
        config: &Value,
    ) -> Result<Option<ResolvedProxy>, String> {
        let next = proxy_rotate::next(config, record.id())?;
        let Some(front) = record.get("frontProxy").filter(|value| configured(value)) else {
            return Ok(Some(next));
        };
        match resolve_account_proxy(Some(front)) {
            Some(ProxyResolution::Resolved(first)) => chain::chain_pair(&first, &next).map(Some),
            Some(ProxyResolution::Failed(err)) => Err(format!("第一跳代理不可用：{err}")),
            None => Err("第一跳代理未解析出有效出口".to_string()),
        }
    }
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
