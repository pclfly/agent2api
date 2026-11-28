use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::{read_rows, AccountStore};

#[derive(Default)]
pub(super) struct SnapshotCache {
    build: Mutex<()>,
    state: RwLock<Option<CachedSnapshot>>,
}

struct CachedSnapshot {
    revision: u64,
    metadata: u64,
    data_version: i64,
    checked_at: Instant,
    rows: Arc<BTreeMap<i64, Arc<Value>>>,
    snapshot: Arc<RoutingSnapshot>,
}

pub(crate) struct RoutingSnapshot {
    pub accounts: Vec<Arc<Value>>,
    pub by_id: HashMap<String, Arc<Value>>,
    pub available_providers: HashSet<String>,
    pub forwarding_providers: HashSet<String>,
}

impl RoutingSnapshot {
    fn from_rows(rows: &BTreeMap<i64, Arc<Value>>) -> Self {
        let accounts: Vec<_> = rows.values().cloned().collect();
        let by_id = accounts.iter().filter_map(|account| {
            Some((account.get("id")?.as_str()?.to_string(), account.clone()))
        }).collect();
        let available_providers = accounts.iter().filter(|account| {
            account.get("enabled").and_then(Value::as_bool) != Some(false)
                && account.get("hasCredentials").and_then(Value::as_bool) == Some(true)
        }).filter_map(|account| account.get("provider")?.as_str().map(str::to_string)).collect();
        let forwarding_providers = accounts.iter().filter_map(|account| {
            account.get("provider")?.as_str().map(str::to_string)
        }).collect::<HashSet<_>>().into_iter()
            .filter(|provider| super::store::provider_forwards_requests(provider)).collect();
        Self { accounts, by_id, available_providers, forwarding_providers }
    }
}

impl AccountStore {
    pub(crate) fn routing_snapshot(&self) -> Arc<RoutingSnapshot> {
        let Some(db) = self.database() else { return empty() };
        let cache = self.snapshot_cache();
        let metadata = crate::server::core::providers::catalog::generation();
        if let Some(snapshot) = fresh(cache, db.account_revision(), metadata) { return snapshot; }
        crate::server::core::blocking::in_place(|| self.build_routing_snapshot(db))
    }

    fn build_routing_snapshot(&self, db: &crate::server::db::Db) -> Arc<RoutingSnapshot> {
        let cache = self.snapshot_cache();
        let _build = cache.build.lock().unwrap_or_else(|error| error.into_inner());
        let metadata = crate::server::core::providers::catalog::generation();
        if let Some(snapshot) = fresh(cache, db.account_revision(), metadata) { return snapshot; }
        let previous = cache.state.read().ok().and_then(|state| state.as_ref().map(|cached| {
            (cached.revision, cached.metadata, cached.data_version, cached.rows.clone())
        }));
        // 连接锁只复制密文行；解密、规则推导和轻量投影全部在锁外执行。
        let batch = db.with(|conn| -> rusqlite::Result<_> {
            let data_version: i64 = conn.pragma_query_value(None, "data_version", |row| row.get(0))?;
            let since = previous.as_ref().filter(|(_, old_metadata, old_version, _)| {
                *old_metadata == metadata && *old_version == data_version
            }).map(|(revision, _, _, _)| *revision);
            let changes = db.account_changes(since);
            let (replace, rows, unchanged) = match changes.rows {
                Some(ids) => {
                    let unchanged = ids.is_empty();
                    (false, read_rows::changed(conn, &ids)?, unchanged)
                }
                None => (true, read_rows::all(conn)?.into_iter().map(|row| (row.rowid, Some(row))).collect(), false),
            };
            Ok((changes.revision, data_version, replace, rows, unchanged))
        }).and_then(Result::ok);
        let Some((revision, data_version, replace, changes, unchanged)) = batch else { return empty() };
        if unchanged && db.account_revision() == revision
            && crate::server::core::providers::catalog::generation() == metadata {
            if let Ok(mut state) = cache.state.write() {
                if let Some(cached) = state.as_mut() {
                    cached.checked_at = Instant::now();
                    return cached.snapshot.clone();
                }
            }
        }
        let mut rows = if replace { BTreeMap::new() } else {
            previous.map(|(_, _, _, rows)| (*rows).clone()).unwrap_or_default()
        };
        let mut failed = 0;
        for (rowid, raw) in changes {
            rows.remove(&rowid);
            if let Some(raw) = raw {
                match read_rows::decode(raw) {
                    Ok((_, record)) => {
                        let mut account = route_account(&self.public_account(&record));
                        // 自定义公开DTO不含rateLimits；选路仍需读取真实存量冷却。
                        // 只补内部投影，不改UI形态、不迁移或重写账号数据。
                        if record.provider().starts_with(crate::server::core::custom_providers::ID_PREFIX) {
                            if let Some(limits) = record.get("rateLimits") { account["rateLimits"] = limits.clone(); }
                        }
                        rows.insert(rowid, Arc::new(account));
                    }
                    Err(_) => failed += 1,
                }
            }
        }
        if failed > 0 {
            super::sql::warn_load_failure("读取选路账号", &format!("{failed} 条账号记录解密或解析失败，已跳过；原始数据未修改"));
        }
        let snapshot = Arc::new(RoutingSnapshot::from_rows(&rows));
        if db.account_revision() == revision && crate::server::core::providers::catalog::generation() == metadata {
            if let Ok(mut state) = cache.state.write() {
                *state = Some(CachedSnapshot { revision, metadata, data_version,
                    checked_at: Instant::now(), rows: Arc::new(rows), snapshot: snapshot.clone() });
            }
        }
        snapshot
    }

    pub(crate) fn route_account_ids_for_provider(&self, provider: &str) -> Vec<String> {
        let snapshot = self.routing_snapshot();
        let mut accounts: Vec<_> = snapshot.accounts.iter().filter(|account| {
            account.get("provider").and_then(Value::as_str) == Some(provider)
                && account.get("enabled").and_then(Value::as_bool) != Some(false)
                && account.get("hasCredentials").and_then(Value::as_bool) == Some(true)
        }).collect();
        accounts.sort_by_key(|account| super::store::route_order_key(account));
        accounts.into_iter().filter_map(|account| account.get("id")?.as_str().map(str::to_string)).collect()
    }

    pub(crate) fn route_account(&self, id: &str) -> Option<Arc<Value>> {
        self.routing_snapshot().by_id.get(id).cloned()
    }
}

fn fresh(cache: &SnapshotCache, revision: u64, metadata: u64) -> Option<Arc<RoutingSnapshot>> {
    let state = cache.state.read().ok()?;
    let cached = state.as_ref()?;
    (cached.revision == revision && cached.metadata == metadata
        && cached.checked_at.elapsed() < Duration::from_secs(1)).then(|| cached.snapshot.clone())
}

fn empty() -> Arc<RoutingSnapshot> {
    Arc::new(RoutingSnapshot::from_rows(&BTreeMap::new()))
}

// 复用各家公开投影的字段口径，只缓存选路和发送编排需要的部分。
//
// ── 为什么 `frontProxy` 必须整份带过来（不是只带 source）─────────
// 转发层的两跳读的就是这份快照里的账号：
// `resolve_front_proxy(target.account)` → `.pointer("/frontProxy/config")`。
// 原先它只把 `proxy` 压成 `{config:{source}}`（选路只需要 source），而
// `frontProxy` **根本不在白名单里** —— 于是两跳在快照这一层就断了：存储里有
// 前置跳、账号列表也显示正常，转发却永远走单跳（日志里只有第二跳的 CONNECT）。
// 实测在 MiniMax 账号上踩到，排查横跨「公开投影 / 记录 / 建链」三处才落到这里。
// 这里带整份（含原始 `config`）而不是只带 source：建链要用端口与凭据。
fn route_account(account: &Value) -> Value {
    let mut public = Map::new();
    for key in [
        "id", "provider", "name", "nickname", "email", "userId", "uid", "account",
        "displayName", "priority", "addedAt", "enabled", "hasCredentials", "nameCustom",
        "needsRelogin", "allowRouteSkip", "maxConcurrent", "rateLimits", "limiterGroups",
        "upstreamCooldownUntil", "zcodePlan", "pool", "quotaChannel", "baseUrl",
        // 仅凭证形态布尔值；历史免费出口429读兼容不能靠hasCredentials猜匿名。
        "noAuth", "hasApiKey",
    ] {
        if let Some(value) = account.get(key) { public.insert(key.to_string(), value.clone()); }
    }
    // 保留完整配置：rotate 的 all/proxyIds/failureMode 与固定出口的认证信息
    // 都由异步出网准备消费；不能只留 source，否则请求会悄悄扩大到整个池。
    public.insert("proxy".to_string(), account.get("proxy").cloned().unwrap_or(Value::Null));
    // 前置跳：键恒在（null = 没配），与公开投影同一口径
    public.insert(
        "frontProxy".to_string(),
        account.get("frontProxy").cloned().unwrap_or(Value::Null),
    );
    Value::Object(public)
}

#[cfg(test)]
mod proxy_snapshot_tests {
    use super::*;

    #[test]
    fn route_snapshot_keeps_both_complete_proxy_configs() {
        for config in [
            json!({"source":"rotate","all":false,"proxyIds":["a","b"],"failureMode":"all_errors"}),
            json!({"source":"rotate","all":true,"failureMode":"smart"}),
        ] {
            let account = json!({"id":"a", "baseUrl":"https://account.invalid/v1", "accessToken":"must-not-copy", "proxy":{"config":config},
                "frontProxy":{"config":{"source":"pool","proxyId":"front"}}});
            let route = route_account(&account);
            assert_eq!(route["baseUrl"], account["baseUrl"]);
            assert_eq!(route["proxy"], account["proxy"]);
            assert_eq!(route["frontProxy"], account["frontProxy"]);
            assert!(route.get("accessToken").is_none());
        }
    }
}
