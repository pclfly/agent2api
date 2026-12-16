//! 本地新增：手工自定义提供商的余额接口自动探测。
//!
//! 由官方 `core/providers/custom/balance.rs` 用 `#[path]` 挂载。手工新建的
//! 提供商没有预置卡写入的 `balanceScheme`，此前一律被判成“不支持余额查询”；
//! 这里按 Magpie 的探测口径，用账号自己的 API Key 依次尝试中转站常见的两条
//! Key 用量接口：
//!   1. Sub2API：`{base}/v1/usage`（`{base}` 已含 `/v1` 时直接追加 `/usage`）
//!   2. NewAPI：`{base}/api/usage/token`
//!
//! 命中后缓存 24 小时，未命中缓存 6 小时（只在内存中，重启后重新探测）。
//! 缓存键包含 provider id、base URL 与 API Key 哈希，不保存 Key 原值。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::server::core::account_store::custom_accounts::CustomCredential;
use crate::server::core::auth_http::{looks_like_html, send_raw_with_policy};
use crate::server::core::egress;
use crate::server::core::proxies::ResolvedProxy;
use crate::server::errors::GatewayError;

use super::{
    balance_new_api_key, build_url, describe_response_error, display_url, parse, require_api_key,
    Api, Scheme,
};

const REQUEST_TIMEOUT_MS: u64 = 20_000;
const HIT_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const MISS_TTL_MS: i64 = 6 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Detected {
    Sub2api,
    NewApiKey,
}

struct Cached {
    detected: Option<Detected>,
    until_ms: i64,
}

enum Attempt {
    Found(Value, Detected),
    Unusable,
    Upstream(GatewayError),
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn cache() -> &'static Mutex<HashMap<String, Cached>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Cached>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(provider_id: &str, base_url: &str, api_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(provider_id.as_bytes());
    hasher.update([0]);
    hasher.update(base_url.trim().as_bytes());
    hasher.update([0]);
    hasher.update(api_key.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn cache_get(key: &str) -> Option<Option<Detected>> {
    let now = now_ms();
    let mut map = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match map.get(key) {
        Some(entry) if entry.until_ms > now => Some(entry.detected),
        Some(_) => {
            map.remove(key);
            None
        }
        None => None,
    }
}

fn cache_set(key: &str, detected: Option<Detected>, ttl_ms: i64) {
    let mut map = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.insert(
        key.to_string(),
        Cached {
            detected,
            until_ms: now_ms() + ttl_ms,
        },
    );
}

fn cache_clear(key: &str) {
    let mut map = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.remove(key);
}

fn undetected(label: &str) -> GatewayError {
    GatewayError::with_status(
        400,
        format!("{label} 未检测到可用的余额接口（已尝试 Sub2API 与 NewAPI Key 用量接口）"),
    )
    .with_code("usage_unavailable")
}

async fn fetch(
    url: &str,
    api_key: &str,
    proxy: Option<&ResolvedProxy>,
    system_proxy: bool,
    what: &str,
    parser: fn(&Value) -> Option<Value>,
    detected: Detected,
) -> Attempt {
    let headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
    let safe_url = display_url(url);
    let response = match send_raw_with_policy(
        "GET",
        url,
        None,
        &headers,
        proxy,
        system_proxy,
        Some(REQUEST_TIMEOUT_MS),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            return Attempt::Upstream(GatewayError::with_status(
                502,
                format!(
                    "{what}请求失败（请求地址：{safe_url}）：{}",
                    egress::describe_error_detail(&error)
                ),
            ));
        }
    };
    if response.status == 200 {
        return match response.payload.as_ref().and_then(parser) {
            Some(document) => Attempt::Found(document, detected),
            None => Attempt::Unusable,
        };
    }
    if matches!(response.status, 400 | 401 | 403 | 404 | 405 | 406) {
        return Attempt::Unusable;
    }
    let is_html = looks_like_html(&response.content_type, &response.raw_preview);
    let detail = describe_response_error(&response, is_html);
    let status = if (400..500).contains(&response.status) {
        response.status as i32
    } else {
        502
    };
    Attempt::Upstream(GatewayError::with_status(
        status,
        format!(
            "{what}被上游拒绝（HTTP {}，请求地址：{safe_url}）{detail}",
            response.status
        ),
    ))
}

async fn candidate(
    detected: Detected,
    base_url: &str,
    api_key: &str,
    proxy: Option<&ResolvedProxy>,
    system_proxy: bool,
    label: &str,
) -> Result<Attempt, GatewayError> {
    let what = format!("{label} 余额");
    match detected {
        Detected::Sub2api => {
            let url = build_url(base_url, Api::Usage)?;
            Ok(fetch(
                &url,
                api_key,
                proxy,
                system_proxy,
                &what,
                parse::parse_sub2api,
                detected,
            )
            .await)
        }
        Detected::NewApiKey => {
            let url = build_url(base_url, Api::NewApiUsageToken)?;
            Ok(fetch(
                &url,
                api_key,
                proxy,
                system_proxy,
                &what,
                balance_new_api_key::parse_new_api_key_document,
                detected,
            )
            .await)
        }
    }
}

pub(super) async fn query(
    provider_id: &str,
    base_url: &str,
    credential: &CustomCredential,
    proxy: Option<&ResolvedProxy>,
    system_proxy: bool,
    label: &str,
) -> Result<Value, GatewayError> {
    let api_key = require_api_key(credential, Scheme::Auto, label)?;
    let key = cache_key(provider_id, base_url, &api_key);
    if let Some(cached) = cache_get(&key) {
        match cached {
            Some(detected) => {
                match candidate(detected, base_url, &api_key, proxy, system_proxy, label).await? {
                    Attempt::Found(document, _) => return Ok(document),
                    Attempt::Unusable => cache_clear(&key),
                    Attempt::Upstream(error) => return Err(error),
                }
            }
            None => return Err(undetected(label)),
        }
    }
    let mut upstream_error: Option<GatewayError> = None;
    for detected in [Detected::Sub2api, Detected::NewApiKey] {
        match candidate(detected, base_url, &api_key, proxy, system_proxy, label).await? {
            Attempt::Found(document, detected) => {
                cache_set(&key, Some(detected), HIT_TTL_MS);
                return Ok(document);
            }
            Attempt::Unusable => {}
            Attempt::Upstream(error) => {
                if upstream_error.is_none() {
                    upstream_error = Some(error);
                }
            }
        }
    }
    if let Some(error) = upstream_error {
        return Err(error);
    }
    cache_set(&key, None, MISS_TTL_MS);
    Err(undetected(label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::core::account_store::custom_accounts::CustomCredential;
    use axum::{http::StatusCode, routing::get, Json, Router};
    use serde_json::json;

    fn credential(key: &str) -> CustomCredential {
        CustomCredential {
            account_id: "account-test".to_string(),
            account_name: "test".to_string(),
            api_key: key.to_string(),
            no_auth: false,
            base_url_override: None,
            proxy: None,
            proxy_direct: true,
            proxy_error: None,
            user_agent: String::new(),
        }
    }

    #[test]
    fn auto_through_usage_queue_persists_new_api_balance() {
        use crate::server::core::{
            account_store::AccountStore, custom_providers, usage_query, usage_records,
        };
        use crate::server::{config, db};
        use crate::test_support;

        test_support::isolated(
            concat!(
                module_path!(),
                "::auto_through_usage_queue_persists_new_api_balance"
            ),
            || {
                test_support::runtime().block_on(async {
                    let db = db::Db::open(&test_support::config_dir().join(db::FILE_NAME)).unwrap();
                    config::init(Some(db.clone()));
                    usage_records::install(Some(db.clone()));
                    let store = AccountStore::with_db(Some(db));
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let base = format!("http://{}/v1", listener.local_addr().unwrap());
                    let app = Router::new().route(
                        "/api/usage/token",
                        get(|| async { Json(json!({"data": {"total_available": 1_500_000}})) }),
                    );
                    let server =
                        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                    let provider = "custom-queued-auto";
                    config::update_raw_field(
                        custom_providers::KEY_CUSTOM_PROVIDERS,
                        json!([{
                            "id": provider, "name": "Queued", "baseUrl": base,
                            "enabled": true, "protocol": "chat_completions"
                        }]),
                    );
                    let created = store
                        .add_custom_account(
                            provider,
                            &json!({
                                "apiKey": "synthetic-queued", "proxy": {"source": "direct"}
                            }),
                            None,
                        )
                        .unwrap();
                    let id = created.account["id"].as_str().unwrap();
                    let result = usage_query::query_all(&store, Some(id)).await.unwrap();
                    assert_eq!(result["results"][0]["queryStatus"], "success");
                    let saved = usage_records::load(id).usage.unwrap();
                    assert_eq!(saved["available"], 3.0);
                    assert_eq!(saved["unit"], "USD");
                    server.abort();
                });
            },
        );
    }

    #[tokio::test]
    async fn auto_detects_new_api_key_usage_after_sub2api_misses() {
        let app = Router::new().route(
            "/api/usage/token",
            get(|| async {
                Json(json!({
                    "code": true,
                    "data": {
                        "total_granted": 2_000_000,
                        "total_used": 500_000,
                        "total_available": 1_500_000,
                        "unlimited_quota": false
                    }
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let provider = "custom-auto-newapi";
        let base = format!("http://{addr}/v1");
        let credential = credential("sk-auto-newapi");
        let doc = query(provider, &base, &credential, None, false, "Token123")
            .await
            .expect("detect new api key usage");
        assert!((doc["available"].as_f64().unwrap() - 3.0).abs() < 1e-9);
        assert_eq!(doc["unit"].as_str(), Some("USD"));
        let key = cache_key(provider, &base, &credential.api_key);
        assert_eq!(cache_get(&key), Some(Some(Detected::NewApiKey)));
        let explicit = balance_new_api_key::query(&base, &credential, None, false, "Token123")
            .await
            .expect("explicit new api key usage");
        assert_eq!(doc, explicit);
        cache_clear(&key);
        server.abort();
    }

    #[tokio::test]
    async fn auto_prefers_sub2api_key_usage_when_available() {
        let app = Router::new().route(
            "/v1/usage",
            get(|| async {
                Json(json!({
                    "mode": "unrestricted",
                    "isValid": true,
                    "planName": "钱包余额",
                    "remaining": 7.25,
                    "unit": "USD"
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let doc = query(
            "custom-auto-sub2api",
            &format!("http://{addr}/v1"),
            &credential("sk-auto-sub2api"),
            None,
            false,
            "Token123",
        )
        .await
        .expect("detect sub2api key usage");
        assert!((doc["available"].as_f64().unwrap() - 7.25).abs() < 1e-9);
        server.abort();
    }

    #[tokio::test]
    async fn auto_reports_undetected_neutral_notice_and_caches_miss() {
        let app = Router::new().route("/api/usage/token", get(|| async { StatusCode::NOT_FOUND }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{addr}/v1");
        let credential = credential("sk-auto-miss");
        let error = query(
            "custom-auto-miss",
            &base,
            &credential,
            None,
            false,
            "Token123",
        )
        .await
        .expect_err("no balance endpoint");
        assert_eq!(error.status_code, 400);
        assert_eq!(error.code.as_deref(), Some("usage_unavailable"));

        server.abort();
        let cached = query(
            "custom-auto-miss",
            &base,
            &credential,
            None,
            false,
            "Token123",
        )
        .await
        .expect_err("cached miss");
        assert_eq!(cached.code.as_deref(), Some("usage_unavailable"));
    }
}
