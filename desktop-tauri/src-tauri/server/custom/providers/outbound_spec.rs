//! 本地新增：Bedrock / Vertex 的出站请求构造（URL、鉴权头、请求体）。
//!
//! 由官方 `forward.rs` 以 `#[path]` 挂载成子模块，因此可直接使用父模块的
//! `OutboundKind`、`ProviderQuirks` 与 `apply_user_agent_override`，不需要放宽
//! 它们的可见性。分派处只剩一行臂，上游改动同一条 match 里自己的协议时不会
//! 与这段逻辑挤在一起。

use serde_json::Value;

use crate::server::errors::GatewayError;

use super::{OutboundKind, ProviderQuirks};

/// 一次出站请求的三件套：完整 URL、请求头、请求体。
pub(super) type Spec = (String, Vec<(String, String)>, Value);

/// 按协议构造请求（只处理本地新增的 Bedrock / Vertex）。
pub(super) fn build(
    kind: OutboundKind,
    api_key: &str,
    base_url: &str,
    quirks: &ProviderQuirks,
    outbound_chat: &Value,
    wire_model: &str,
) -> Result<Spec, GatewayError> {
    match kind {
        OutboundKind::Bedrock => bedrock(api_key, base_url, outbound_chat, wire_model),
        OutboundKind::Vertex => vertex(api_key, base_url, quirks, outbound_chat, wire_model),
        _ => Err(GatewayError::with_status(
            400,
            "该自定义提供商的出站协议尚不在本地实现范围内",
        )),
    }
}

/// AWS Bedrock Converse（SigV4 + EventStream 二进制帧）。
fn bedrock(
    api_key: &str,
    base_url: &str,
    outbound_chat: &Value,
    wire_model: &str,
) -> Result<Spec, GatewayError> {
    // ① 模型名进 URL 路径；② SigV4 覆盖 method/path/头/body 哈希，
    // 必须在 payload 定稿后签名；③ region 取凭证第三段。
    let (access_key, secret_key, region) =
        crate::server::core::protocol::bedrock_outbound::split_credentials(api_key)
            .map_err(|message| GatewayError::with_status(400, message))?;
    let base = base_url.trim_end_matches('/');
    let endpoint = if base.is_empty() {
        format!("https://bedrock-runtime.{region}.amazonaws.com")
    } else {
        base.to_string()
    };
    let payload = crate::server::core::protocol::bedrock_outbound::bedrock_request_from_chat(
        outbound_chat,
        wire_model,
    )
    .map_err(|message| GatewayError::with_status(400, message))?;
    let payload_text = serde_json::to_string(&payload).map_err(|error| {
        GatewayError::with_status(500, format!("请求体序列化失败: {error}"))
    })?;
    let (request_segment, canonical_segment) =
        crate::server::core::protocol::bedrock_outbound::model_path_segments(wire_model);
    let host = endpoint
        .split("://")
        .nth(1)
        .unwrap_or(&endpoint)
        .split('/')
        .next()
        .unwrap_or("")
        .to_string();
    let (amz_date, date_stamp) =
        crate::server::core::protocol::bedrock_outbound::amz_timestamps();
    let signed = crate::server::core::protocol::bedrock_outbound::sign_request(
        "POST",
        &host,
        &format!("/model/{canonical_segment}/converse-stream"),
        "",
        &payload_text,
        Some("application/json"),
        &access_key,
        &secret_key,
        &region,
        &amz_date,
        &date_stamp,
    );
    let url = format!("{endpoint}/model/{request_segment}/converse-stream");
    let headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("X-Amz-Date".to_string(), signed.amz_date),
        ("Authorization".to_string(), signed.authorization),
    ];
    Ok((url, headers, payload))
}

/// Google Vertex（Gemini envelope + SSE）。
fn vertex(
    api_key: &str,
    base_url: &str,
    quirks: &ProviderQuirks,
    outbound_chat: &Value,
    wire_model: &str,
) -> Result<Spec, GatewayError> {
    // 模型名进 URL 路径；Key 可空表示交由出网代理注入，此时不发凭证头。
    let upstream_key = {
        let trimmed = api_key.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            quirks
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("x-goog-api-key"))
                .map(|(_, value)| value.trim().to_string())
                .unwrap_or_default()
        }
    };
    let (url, _action) = crate::server::core::protocol::vertex_outbound::vertex_endpoint(
        base_url,
        wire_model,
        true,
    );
    let headers = crate::server::core::protocol::vertex_outbound::vertex_headers(
        &upstream_key,
        &quirks.headers,
    );
    let payload = crate::server::core::protocol::vertex_outbound::vertex_request_from_chat(
        outbound_chat,
        wire_model,
    )
    .map_err(|message| GatewayError::with_status(400, message))?;
    Ok((url, headers, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn quirks() -> ProviderQuirks {
        ProviderQuirks::from_provider(&json!({}))
    }

    #[test]
    fn bedrock_signs_converse_stream_request() {
        let (url, headers, payload) = build(
            OutboundKind::Bedrock,
            "AKIDEXAMPLE:secretkey:us-east-1",
            "",
            &quirks(),
            &json!({ "model": "claude", "messages": [{ "role": "user", "content": "hi" }] }),
            "claude",
        )
        .expect("bedrock spec");
        assert!(url.starts_with("https://bedrock-runtime.us-east-1.amazonaws.com/model/"));
        assert!(url.ends_with("/converse-stream"));
        assert!(headers.iter().any(|(name, _)| name == "Authorization"));
        assert!(headers.iter().any(|(name, _)| name == "X-Amz-Date"));
        assert!(payload.get("messages").is_some());
    }

    #[test]
    fn bedrock_requires_access_key_and_secret() {
        let error = build(OutboundKind::Bedrock, "", "", &quirks(), &json!({}), "m").unwrap_err();
        assert_eq!(error.status_code, 400);
    }

    #[test]
    fn vertex_uses_api_key_header_and_stream_endpoint() {
        let (url, headers, _payload) = build(
            OutboundKind::Vertex,
            "vertex-key",
            "https://us-central1-aiplatform.googleapis.com/v1/projects/p/locations/l/models",
            &quirks(),
            &json!({ "model": "gemini", "messages": [{ "role": "user", "content": "hi" }] }),
            "gemini-2.0-flash",
        )
        .expect("vertex spec");
        assert!(url.contains(":streamGenerateContent"));
        assert!(headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("x-goog-api-key")));
    }

    #[test]
    fn upstream_kinds_are_rejected_instead_of_panicking() {
        let error = build(
            OutboundKind::Gemini,
            "key",
            "https://example.com",
            &quirks(),
            &json!({}),
            "m",
        )
        .unwrap_err();
        assert_eq!(error.status_code, 400);
    }
}
