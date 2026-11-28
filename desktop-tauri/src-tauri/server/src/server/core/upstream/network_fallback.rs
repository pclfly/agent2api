//! 可选入口与地址容错只作用于可信 HTTPS origin，不改变账号选择和代理出口。

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use super::request::{self, TransportRequest, UpstreamRequestError};
use super::usage::RequestTelemetry;
use crate::server::core::{egress, providers::policy::NetworkPolicy};
use crate::server::logging;

struct Breaker {
    failures: Vec<i64>,
    until: i64,
    backoff: usize,
}

fn breakers() -> &'static Mutex<HashMap<String, Breaker>> {
    static BREAKERS: OnceLock<Mutex<HashMap<String, Breaker>>> = OnceLock::new();
    BREAKERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) struct Fallback {
    policy: Option<NetworkPolicy>,
    current: TransportRequest,
    origin_switched: bool,
    addresses: Vec<IpAddr>,
    used: HashSet<(String, IpAddr)>,
    pinned: Option<IpAddr>,
    attempts: usize,
}

impl Fallback {
    pub fn new(transport: &TransportRequest, policy: Option<&NetworkPolicy>) -> Self {
        let policy = policy
            .filter(|policy| trusted(&transport.url, policy))
            .cloned();
        let mut current = transport.clone();
        let mut origin_switched = false;
        if let Some(policy) = &policy {
            let origin = origin(&current.url);
            if origin != policy.backup_origin
                && open(&origin, &current)
                && !open(&policy.backup_origin, &current)
            {
                swap(&mut current, &policy.backup_origin);
                origin_switched = true;
            }
        }
        Self {
            policy,
            current,
            origin_switched,
            addresses: Vec::new(),
            used: HashSet::new(),
            pinned: None,
            attempts: 0,
        }
    }

    pub fn transport(&self) -> &TransportRequest {
        &self.current
    }

    pub async fn send(&mut self, telemetry: &RequestTelemetry) -> Result<reqwest::Response, UpstreamRequestError> {
        self.attempts += 1;
        if self.policy.is_none() {
            return request::send_chat_request_observed(&self.current, Some(telemetry)).await;
        }
        let host = url::Url::parse(&self.current.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_default();
        let addresses: Vec<SocketAddr> = self
            .pinned
            .into_iter()
            .map(|ip| SocketAddr::new(ip, 443))
            .collect();
        let client = egress::resolved_route_client(
            self.current.proxy.as_ref(),
            self.current.front_proxy.as_ref(),
            self.current.system_proxy_when_unset,
            &host,
            &addresses,
            self.current.accept_invalid_certs,
        )
        .map_err(|message| UpstreamRequestError {
            message,
            reason: "无法创建备用连接".into(),
            safe_to_retry: false,
            network_failure: false,
            local: true,
            capacity: false,
        })?;
        request::send_chat_with_client(&self.current, &client, Some(telemetry)).await
    }

    pub fn success(&self) {
        if self.policy.is_some() {
            if let Ok(mut breakers) = breakers().lock() {
                breakers.remove(&breaker_key(&origin(&self.current.url), &self.current));
            }
        }
    }

    pub async fn after_transport(&mut self, error: &UpstreamRequestError) -> Option<String> {
        if self.policy.is_none() || !error.network_failure {
            return None;
        }
        note_failure(&origin(&self.current.url), &self.current);
        if self.switch_origin() {
            return Some("官方入口连接失败，沿用同一代理改发备用入口".into());
        }
        self.next_address()
            .await
            .then(|| "官方入口连接失败，保留原域名改用候选地址".into())
    }

    pub async fn after_status(
        &mut self,
        status: u16,
        body: &Value,
        allowed: bool,
    ) -> Option<String> {
        let policy = self.policy.as_ref()?;
        if !allowed
            || retry_denied(body)
            || business_error(body)
            || !policy.retry_statuses.contains(&status)
            || !matches!(status, 408 | 502 | 503 | 504)
        {
            return None;
        }
        let address =
            policy.address_statuses.contains(&status) && matches!(status, 408 | 502 | 503);
        note_failure(&origin(&self.current.url), &self.current);
        if self.switch_origin() {
            return Some(format!(
                "官方入口返回 HTTP {status}，沿用同一代理改发备用入口"
            ));
        }
        (address && self.next_address().await)
            .then(|| format!("官方入口返回 HTTP {status}，保留原域名改用候选地址"))
    }

    fn available(&self) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|policy| self.attempts < policy.max_attempts.clamp(1, 4))
    }

    fn switch_origin(&mut self) -> bool {
        let Some(policy) = &self.policy else {
            return false;
        };
        if !self.available()
            || self.origin_switched
            || origin(&self.current.url) == policy.backup_origin
        {
            return false;
        }
        swap(&mut self.current, &policy.backup_origin);
        self.origin_switched = true;
        self.pinned = None;
        self.addresses.clear();
        true
    }

    async fn next_address(&mut self) -> bool {
        let Some(policy) = &self.policy else {
            return false;
        };
        // 指定 HTTP/SOCKS 代理的 DNS 由代理负责，不能绕过它去直连解析或连接。
        if !self.available() || self.current.proxy.is_some() || self.current.front_proxy.is_some() || self.current.system_proxy_when_unset
        {
            return false;
        }
        let host = url::Url::parse(&self.current.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_default();
        if self.addresses.is_empty() {
            self.addresses = super::http_dns::resolve(policy, &host).await;
            if origin(&self.current.url) == policy.backup_origin {
                self.addresses.extend(
                    policy
                        .fallback_addresses
                        .iter()
                        .filter_map(|ip| ip.parse::<IpAddr>().ok())
                        .filter(super::http_dns::public_ip),
                );
            }
        }
        for ip in &self.addresses {
            if self.used.insert((host.clone(), *ip)) {
                self.pinned = Some(*ip);
                return true;
            }
        }
        false
    }
}

fn trusted(url: &str, policy: &NetworkPolicy) -> bool {
    if policy.trusted_origins.is_empty() || policy.trusted_origins.len() > 8 {
        return false;
    }
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && policy
            .trusted_origins
            .iter()
            .any(|origin| origin == &url.origin().ascii_serialization())
        && policy.trusted_origins.contains(&policy.backup_origin)
        && url::Url::parse(&policy.backup_origin)
            .ok()
            .is_some_and(|url| {
                url.scheme() == "https"
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.port_or_known_default() == Some(443)
            })
}

fn swap(transport: &mut TransportRequest, backup: &str) {
    let Ok(mut url) = url::Url::parse(&transport.url) else {
        return;
    };
    let Ok(backup) = url::Url::parse(backup) else {
        return;
    };
    if url.set_host(backup.host_str()).is_err() {
        return;
    }
    let _ = url.set_port(backup.port());
    transport.url = url.to_string();
    transport.prepared_route = transport.prepared_route.as_ref().map(|route| {
        crate::server::core::proxy_rotate::rebind_route(route, &origin(&transport.url))
    });
    transport
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("host"));
}

fn origin(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default()
}

fn breaker_key(origin: &str, transport: &TransportRequest) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(origin.as_bytes());
    digest.update(egress::route_identity(
        transport.proxy.as_ref(), transport.front_proxy.as_ref(), transport.system_proxy_when_unset,
    ).as_bytes());
    format!("{:x}", digest.finalize())
}

fn open(origin: &str, transport: &TransportRequest) -> bool {
    breakers()
        .lock()
        .ok()
        .and_then(|breakers| {
            breakers
                .get(&breaker_key(origin, transport))
                .map(|entry| entry.until > logging::now_ms())
        })
        .unwrap_or(false)
}

fn note_failure(origin: &str, transport: &TransportRequest) {
    let Ok(mut breakers) = breakers().lock() else {
        return;
    };
    if breakers.len() >= 128 {
        breakers.clear();
    }
    let entry = breakers
        .entry(breaker_key(origin, transport))
        .or_insert(Breaker {
            failures: Vec::new(),
            until: 0,
            backoff: 0,
        });
    let now = logging::now_ms();
    entry.failures.retain(|at| *at > now.saturating_sub(60_000));
    entry.failures.push(now);
    if entry.until > now {
        let seconds = [30_i64, 60, 120][entry.backoff.min(2)];
        entry.backoff = entry.backoff.saturating_add(1);
        entry.until = now.saturating_add(seconds * 1000);
    } else if entry.failures.len() >= 3 {
        entry.until = now.saturating_add(15_000);
    }
}

fn retry_denied(body: &Value) -> bool {
    [
        "",
        "/data",
        "/error",
        "/error/data",
        "/error/error",
        "/error/error/data",
    ]
    .iter()
    .filter_map(|path| {
        if path.is_empty() {
            Some(body)
        } else {
            body.pointer(path)
        }
    })
    .find_map(|node| node.get("retry_policy"))
    .and_then(|policy| policy.get("retry"))
    .and_then(Value::as_bool)
        == Some(false)
}

fn business_error(body: &Value) -> bool {
    has_business_code(body, 6)
}

fn has_business_code(node: &Value, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    node.get("code").is_some_and(|code| {
        code.as_i64()
            .or_else(|| code.as_str().and_then(|text| text.parse().ok()))
            .is_some_and(|code| code >= 1000)
    }) || [
        node.get("data"),
        node.get("error"),
        node.pointer("/response/data"),
    ]
    .into_iter()
    .flatten()
    .any(|node| has_business_code(node, depth - 1))
}

#[cfg(test)]
mod route_tests {
    use super::*;
    use crate::server::core::proxies::ResolvedProxy;

    fn transport() -> TransportRequest {
        let hop = |port| ResolvedProxy {
            source: "temporary:instance-generation-7".into(), protocol: "http".into(),
            host: "127.0.0.1".into(), port: Some(port), username: "user".into(),
            password: "secret".into(), label: "test".into(),
        };
        TransportRequest {
            url: "https://primary.invalid/v1/chat?stream=true".into(),
            headers: vec![("Host".into(), "primary.invalid".into())], payload: "{}".into(),
            proxy: Some(hop(1234)), front_proxy: Some(hop(1235)),
            system_proxy_when_unset: false, prepared_route: None, accept_invalid_certs: false,
        }
    }

    #[tokio::test]
    async fn fallback_observes_each_real_send_with_and_without_policy_clients() {
        use crate::server::core::upstream::usage::RequestTelemetry;
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let app = axum::Router::new().fallback(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async { "local fallback response" }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for policy_client in [false, true] {
            let mut plan = transport();
            plan.url = "http://primary.invalid/v1/chat".into();
            plan.headers.clear();
            plan.front_proxy = None;
            let proxy = plan.proxy.as_mut().unwrap();
            proxy.port = Some(port);
            proxy.username.clear(); proxy.password.clear();
            let mut fallback = Fallback::new(&plan, None);
            if policy_client {
                // Only replace the private test fixture: production trusted() still
                // requires HTTPS. Plain local HTTP exercises resolved_route_client
                // without certificates, DNS, or any real upstream connection.
                fallback.policy = Some(NetworkPolicy {
                    backup_origin: "http://backup.invalid".into(), max_attempts: 3,
                    ..Default::default()
                });
            }
            let telemetry = RequestTelemetry::new();
            for index in 0..2 {
                telemetry.note_attempt_started("test", &format!("fallback-{index}"));
                let response = fallback.send(&telemetry).await.unwrap();
                assert_eq!(response.text().await.unwrap(), "local fallback response");
                assert_eq!(telemetry.snapshot().attempts_detail[index].egress_nodes.len(), 1,
                    "every send must carry telemetry through its selected client");
                if index == 0 && policy_client { assert!(fallback.switch_origin()); }
            }
            let attempts = telemetry.snapshot().attempts_detail;
            assert_eq!(attempts[0].egress_nodes, attempts[1].egress_nodes,
                "changing upstream origin does not change the proxy exit");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 4);
        task.abort();
    }

    #[tokio::test]
    async fn fallback_client_construction_failure_is_not_observed() {
        let mut plan = transport();
        plan.proxy = None; // Front proxy without backend is an invalid local route.
        let mut fallback = Fallback::new(&plan, None);
        fallback.policy = Some(NetworkPolicy::default());
        let telemetry = RequestTelemetry::new();
        telemetry.note_attempt_started("test", "fallback-invalid-client");
        let error = fallback.send(&telemetry).await.unwrap_err();
        assert!(error.local && !error.network_failure);
        assert!(telemetry.snapshot().attempts_detail[0].egress_nodes.is_empty());
    }

    #[test]
    fn switching_origin_preserves_front_credentials_and_instance_generation() {
        let mut request = transport();
        let before = egress::route_identity(request.proxy.as_ref(), request.front_proxy.as_ref(), false);
        let mut route = crate::server::core::proxy_rotate::PreparedRoute::for_test(
            request.proxy.clone().unwrap(), "stable-route-identity",
        );
        route.front = request.front_proxy.clone();
        let old_identity = route.identity.clone();
        let old_source = route.proxy.source.clone();
        request.prepared_route = Some(route);
        swap(&mut request, "https://backup.invalid");
        assert_eq!(request.url, "https://backup.invalid/v1/chat?stream=true");
        assert!(request.headers.is_empty());
        assert_eq!(before, egress::route_identity(request.proxy.as_ref(), request.front_proxy.as_ref(), false));
        assert_eq!(request.proxy.as_ref().unwrap().source, "temporary:instance-generation-7");
        assert_eq!(request.front_proxy.as_ref().unwrap().password, "secret");
        let prepared = request.prepared_route.as_ref().unwrap();
        assert_eq!(prepared.origin(), "https://backup.invalid");
        assert_eq!(prepared.identity, old_identity);
        assert_eq!(prepared.proxy.source, old_source);
        assert_eq!(prepared.front.as_ref().unwrap().password, "secret");
    }

    #[test]
    fn breakers_never_share_front_credentials_or_temporary_generations() {
        let request = transport();
        let key = breaker_key("https://primary.invalid", &request);
        let mut other = request.clone();
        other.front_proxy.as_mut().unwrap().password = "different".into();
        assert_ne!(key, breaker_key("https://primary.invalid", &other));
        other = request.clone();
        other.proxy.as_mut().unwrap().source = "temporary:instance-generation-8".into();
        assert_ne!(key, breaker_key("https://primary.invalid", &other));
        other = request.clone();
        other.front_proxy = None;
        assert_ne!(key, breaker_key("https://primary.invalid", &other));
    }
}
