use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use futures::{stream, StreamExt};
use serde_json::json;

use crate::server::core::protocol::native::WireProtocol;
use crate::server::core::upstream::native::{NativeBody, NativeResponse};
use crate::server::core::upstream::usage::RequestTelemetry;
use crate::server::core::upstream::ForwardOutcome;

use super::*;

fn full_settings() -> PrivacySettings {
    let mut s = PrivacySettings {
        enabled: true,
        reversible: true,
        action: PrivacyAction::Mask,
        secrets: true,
        personal: true,
        ..PrivacySettings::default()
    };
    for (id, _, _) in PERSONAL_CATEGORIES {
        s.categories.insert((*id).to_string(), true);
    }
    s
}

#[test]
fn secret_detection_weak_passwords_and_deterministic_roundtrip() {
    let compiled = CompiledPrivacySettings::compile(full_settings()).unwrap();
    let vault = PrivacyVault::ephemeral();
    let input = "OPENAI_API_KEY=sk-proj-UNITFixtureOnly0000000000 \
                 postgres://fixture:FixtureDsnOnly7@db.invalid:5432/app \
                 password=qqqqqqqq passwd=07070707 \
                 密码：FixtureCjkOnly7 密钥为 2048 位 DB_PASS=${ENV_PASS} token=toBase64Url(x)";
    let MaskTextResult::Handled {
        text: Some(masked),
        hits,
        blocked_message: None,
    } = mask_text(input, &compiled, &vault)
    else {
        panic!("expected masked output");
    };
    assert!(!masked.contains("sk-proj-UNITFixtureOnly0000000000"));
    assert!(!masked.contains("FixtureDsnOnly7"));
    assert!(!masked.contains("qqqqqqqq"), "纯字母弱密码必须遮罩: {masked}");
    assert!(!masked.contains("07070707"), "纯数字弱密码必须遮罩: {masked}");
    assert!(!masked.contains("FixtureCjkOnly7"));
    // 数量词、环境变量与函数调用不误伤
    assert!(masked.contains("2048 位"));
    assert!(masked.contains("${ENV_PASS}"));
    assert!(masked.contains("toBase64Url(x)"));
    assert!(!hits.is_empty());

    // 同一进程/保险库多次铸造得到相同占位符，保护提示词缓存
    let MaskTextResult::Handled {
        text: Some(masked2),
        ..
    } = mask_text("key sk-proj-UNITFixtureOnly0000000000", &compiled, &vault)
    else {
        panic!("expected second masked output");
    };
    let ph1 = masked
        .split_whitespace()
        .next()
        .unwrap()
        .strip_prefix("OPENAI_API_KEY=")
        .unwrap();
    let ph2 = masked2.split_whitespace().nth(1).unwrap();
    assert_eq!(ph1, ph2);

    let (restored, restored_stats) = vault.restore_text(&masked, false);
    assert_eq!(restored, input);
    assert!(!restored_stats.is_empty());
}

#[test]
fn personal_pii_international_and_false_positive_guards() {
    let compiled = CompiledPrivacySettings::compile(full_settings()).unwrap();
    let vault = PrivacyVault::ephemeral();
    let input = "Mail qa-privacy+test@mail-fixture.internal, ignore bob@example.com or icon@2x.png, \
                 phone 16000000041, order_id=16000000052, \
                 id 110000209602290002, badid 110000209602290000, nonleap 110000209502290005, \
                 pub 192.88.99.2, dns 1.1.1.1, priv 10.0.0.17, \
                 path /Users/fixture_operator/src and /Users/root/tmp, \
                 mac 02:00:00:00:ab:02, iban DE36 0000 0000 0000 0000 00, \
                 bucket s3://offline-fixture-ledger/report.csv";
    let MaskTextResult::Handled {
        text: Some(masked),
        ..
    } = mask_text(input, &compiled, &vault)
    else {
        panic!("expected pii mask");
    };
    assert!(!masked.contains("qa-privacy+test@mail-fixture.internal"));
    assert!(masked.contains("bob@example.com"), "示例域名不应误遮");
    assert!(masked.contains("icon@2x.png"));
    assert!(!masked.contains("16000000041"));
    assert!(masked.contains("16000000052"));
    assert!(!masked.contains("110000209602290002"));
    assert!(masked.contains("110000209602290000"));
    assert!(masked.contains("110000209502290005"), "非闰年 2 月 29 日不应误判为身份证");
    assert!(!masked.contains("192.88.99.2"));
    assert!(masked.contains("1.1.1.1"), "公共 DNS 不应误遮");
    assert!(masked.contains("10.0.0.17"));
    assert!(!masked.contains("fixture_operator"));
    assert!(masked.contains("/Users/root/tmp"));
    assert!(!masked.contains("02:00:00:00:ab:02"));
    assert!(!masked.contains("DE36 0000 0000 0000 0000 00"));
    assert!(!masked.contains("offline-fixture-ledger"));

    let (restored, _) = vault.restore_text(&masked, false);
    assert_eq!(restored, input);
}

#[test]
fn wallet_seed_phrase_and_date_variants_and_overlap_merge() {
    let mut s = full_settings();
    s.words = vec!["1984-03-09".to_string(), "UNIT-overlap".to_string()];
    let compiled = CompiledPrivacySettings::compile(s).unwrap();
    let vault = PrivacyVault::ephemeral();

    let key = concat!("sk-", "UNIT-overlap", "FixtureTailOnly000");
    let mnemonic = "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo";
    let text = format!(
        "recovery phrase: {mnemonic}\nbirth: 1984年3月9日 and Mar 9, 1984 and 19840309\nkey: {key}"
    );
    let MaskTextResult::Handled {
        text: Some(masked),
        ..
    } = mask_text(&text, &compiled, &vault)
    else {
        panic!("expected wallet & date variants masked");
    };
    assert!(!masked.contains("zoo zoo"));
    assert!(!masked.contains("1984年3月9日"));
    assert!(!masked.contains("Mar 9, 1984"));
    assert!(!masked.contains("19840309"));
    // 重叠命中必须合并区间，不得暴露密钥剩余部分
    assert!(!masked.contains("FixtureTailOnly000"));
    assert!(!masked.contains("UNIT-overlap"));

    let (restored, _) = vault.restore_text(&masked, false);
    assert_eq!(restored, text);
}

#[test]
fn tool_json_secret_fields_and_structured_json_output_restore() {
    let mut s = full_settings();
    s.words = vec!["A\"B\nC".to_string()];
    let compiled = CompiledPrivacySettings::compile(s).unwrap();
    let vault = PrivacyVault::ephemeral();

    let req = json!({
        "model": "gpt-4.1",
        "response_format": { "type": "json_object" },
        "messages": [
            {
                "role": "assistant",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "login",
                        "arguments": "{\"password\":\"q7x\",\"max_tokens\":100,\"public_key\":\"pk_pub_visible\",\"note\":\"A\\\"B\\nC\"}"
                    }
                }]
            },
            {
                "role": "tool",
                "tool_call_id": "call_1",
                "content": "{\"api_key\":\"u8z0\",\"page_token\":\"00000000000000000000000000000000\"}"
            }
        ]
    });

    assert!(request_expects_json_output(&req, WireProtocol::Chat));
    let PrivacyBodyOutcome::Masked { body: masked, .. } = mask_chat_body(&req, &compiled, &vault)
    else {
        panic!("expected tool json masked");
    };
    let args_str = masked["messages"][0]["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .unwrap();
    let args_json: serde_json::Value = serde_json::from_str(args_str).unwrap();
    assert_ne!(args_json["password"], "q7x", "短密码字段必须整值遮罩");
    assert_eq!(args_json["max_tokens"], 100);
    assert_eq!(args_json["public_key"], "pk_pub_visible", "public_key 不应误遮");

    let tool_out = masked["messages"][1]["content"].as_str().unwrap();
    let tool_json: serde_json::Value = serde_json::from_str(tool_out).unwrap();
    assert_ne!(tool_json["api_key"], "u8z0", "短 api_key 字段必须整值遮罩");
    assert_eq!(
        tool_json["page_token"], "00000000000000000000000000000000",
        "分页游标不应误遮"
    );

    // 模拟模型在 JSON 输出模式下返回带占位符的 JSON，原值含双引号与换行，还原后仍须是合法 JSON
    let note_ph = args_json["note"].as_str().unwrap();
    let mut resp = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": format!("{{\"secret\":{}}}", serde_json::to_string(note_ph).unwrap())
            }
        }]
    });
    let restored_stats = unmask_json_response_with_mode(&mut resp, WireProtocol::Chat, &vault, true);
    assert!(!restored_stats.is_empty());
    let content = resp["choices"][0]["message"]["content"].as_str().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(content).expect("还原后必须仍是合法 JSON");
    assert_eq!(parsed["secret"], "A\"B\nC");
}

#[test]
fn ephemeral_opaque_vault_isolates_requests_and_hides_kind() {
    let mut s = full_settings();
    s.ephemeral_placeholders = true;
    let compiled = CompiledPrivacySettings::compile(s).unwrap();
    let v1 = PrivacyVault::ephemeral_opaque();
    let v2 = PrivacyVault::ephemeral_opaque();

    let input = "mail qa-privacy+test@mail-fixture.internal";
    let MaskTextResult::Handled {
        text: Some(m1), ..
    } = mask_text(input, &compiled, &v1)
    else {
        panic!("expected m1");
    };
    let MaskTextResult::Handled {
        text: Some(m2), ..
    } = mask_text(input, &compiled, &v2)
    else {
        panic!("expected m2");
    };
    assert!(m1.contains("{{A2A_"));
    assert!(!m1.contains("EMAIL"), "不透明占位符不得暴露类型");
    assert_ne!(m1, m2, "不同请求占位符必须隔离");
    assert_eq!(v1.restore_text(&m1, false).0, input);
    assert_eq!(v2.restore_text(&m1, false).0, m1, "跨请求保险库不得还原旧请求占位符");
}

#[test]
fn words_custom_rules_allowlist_and_block_mode() {
    let mut s = PrivacySettings {
        enabled: true,
        reversible: true,
        action: PrivacyAction::Mask,
        secrets: true,
        personal: true,
        words: vec!["Nightjar".to_string(), "ABC".to_string()],
        words_ignore_case: true,
        words_whole_word: true,
        allowlist: vec!["listed@offline-fixture.internal".to_string()],
        custom_rules: vec![PrivacyCustomRule {
            id: "gw-key".to_string(),
            name: "网关密钥".to_string(),
            kind: "GW_KEY".to_string(),
            enabled: true,
            match_type: CustomRuleMatchType::Prefix,
            pattern: "oc_sk_".to_string(),
            action: Some(PrivacyAction::Block),
        }],
        ..PrivacySettings::default()
    };
    s.kind_actions
        .insert("API_KEY".to_string(), PrivacyAction::Mask);
    let compiled = CompiledPrivacySettings::compile(s).unwrap();
    let vault = PrivacyVault::ephemeral();

    let text = "deploy NIGHTJAR and ABC but keep XABCD and listed@offline-fixture.internal";
    let MaskTextResult::Handled {
        text: Some(masked),
        blocked_message: None,
        ..
    } = mask_text(text, &compiled, &vault)
    else {
        panic!("expected words masked");
    };
    assert!(!masked.contains("NIGHTJAR"));
    assert!(!masked.contains(" ABC "));
    assert!(masked.contains("XABCD"));
    assert!(masked.contains("listed@offline-fixture.internal"));

    let blocked = mask_text("secret oc_sk_FixtureBlock07", &compiled, &vault);
    let MaskTextResult::Handled {
        blocked_message: Some(msg),
        ..
    } = blocked
    else {
        panic!("expected block");
    };
    assert!(!msg.contains("FixtureBlock07"));
}

#[test]
fn native_anthropic_preserves_signed_thinking_blocks_and_debug_redaction() {
    let compiled = CompiledPrivacySettings::compile(full_settings()).unwrap();
    let vault = PrivacyVault::ephemeral();
    let body = json!({
        "model": "claude-sonnet-4-5",
        "system": "Key is sk-proj-UNITFixtureOnly0000000000",
        "messages": [
            {
                "role": "assistant",
                "content": [
                    { "type": "thinking", "thinking": "sk-proj-UNITFixtureOnly0000000000", "signature": "sig_123" },
                    { "type": "text", "text": "Use sk-proj-UNITFixtureOnly0000000000" }
                ]
            }
        ]
    });
    let PrivacyBodyOutcome::Masked { body: next, .. } =
        mask_native_body(&body, WireProtocol::Anthropic, &compiled, &vault)
    else {
        panic!("expected native body masked");
    };
    assert_eq!(
        next["messages"][0]["content"][0]["thinking"],
        "sk-proj-UNITFixtureOnly0000000000"
    );
    assert_ne!(
        next["messages"][0]["content"][1]["text"],
        "Use sk-proj-UNITFixtureOnly0000000000"
    );

    let raw_bytes = serde_json::to_vec(&json!({
        "messages": [{ "role": "user", "content": "password=FixtureDebug07" }]
    }))
    .unwrap();
    let safe_bytes = redact_debug_body(&raw_bytes, "/v1/chat/completions", &compiled);
    let safe_text = String::from_utf8(safe_bytes).unwrap();
    assert!(!safe_text.contains("FixtureDebug07"), "调试落盘不得保留明文密码");
}

#[test]
fn stream_channel_restorer_handles_split_chunks_and_json_escape() {
    let vault = PrivacyVault::ephemeral();
    let ph = vault.mint("PASSWORD", "Unit0\"Unit2\nUnit4");
    let mut restorer = StreamChannelRestorer::new(true);
    let mut stats = HashMap::new();

    let mid = ph.len() / 2;
    let p1 = format!(r#"{{"pw":"{}"#, &ph[..mid]);
    let p2 = format!(r#"{}"}}"#, &ph[mid..]);
    let out1 = restorer.push(&p1, &vault, &mut stats);
    let out2 = restorer.push(&p2, &vault, &mut stats);
    let tail = restorer.flush();
    let combined = format!("{out1}{out2}{tail}");
    let parsed: serde_json::Value = serde_json::from_str(&combined).unwrap();
    assert_eq!(parsed["pw"], "Unit0\"Unit2\nUnit4");
    assert_eq!(stats.get("PASSWORD"), Some(&1));
}

#[tokio::test]
async fn unmask_outcome_restores_bom_cr_opaque_and_anthropic_sse() {
    // 1. 单次随机隐藏类型占位符 + 首帧 UTF-8 BOM + 单独 \r 换行 + JSON 输出模式转义
    let vault = RequestVault::ephemeral_opaque();
    let ph = vault.mint("TERM", "A\"B\nC");
    let mid = ph.len() / 2;
    let c1 = format!(
        "\u{feff}: keepalive\r\rdata: {{\"id\":\"1\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{{\\\"v\\\":\\\"{}\"}}}}]}}\r\r",
        &ph[..mid]
    );
    let c2 = format!(
        "data: {{\"id\":\"1\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{}\\\"}}\"}}}}]}}\r\rdata: [DONE]\r\r",
        &ph[mid..]
    );
    let telemetry = Arc::new(RequestTelemetry::new());
    let s = stream::iter(vec![Ok(Bytes::from(c1)), Ok(Bytes::from(c2))]);
    let outcome = unmask_outcome_with_options(
        ForwardOutcome::Stream {
            status: 200,
            stream: Box::new(s),
        },
        telemetry.clone(),
        vault,
        true,
    );
    let ForwardOutcome::Stream { mut stream, .. } = outcome else {
        panic!("expected stream");
    };
    let mut joined = String::new();
    while let Some(item) = stream.next().await {
        joined.push_str(std::str::from_utf8(&item.unwrap()).unwrap());
    }
    assert!(joined.starts_with('\u{feff}'));
    assert!(joined.contains(": keepalive"));
    assert!(!joined.contains(&ph));
    // 把两个 delta.content 拼起来，验证还原后仍是合法 JSON
    let mut content_joined = String::new();
    for line in joined.split('\r') {
        if let Some(payload) = line.strip_prefix("data: ") {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
                if let Some(piece) = v.pointer("/choices/0/delta/content").and_then(|x| x.as_str()) {
                    content_joined.push_str(piece);
                }
            }
        }
    }
    let parsed: serde_json::Value = serde_json::from_str(&content_joined).expect("流式 JSON 输出必须合法");
    assert_eq!(parsed["v"], "A\"B\nC");
    assert_eq!(telemetry.snapshot().privacy_hits.first().map(|h| h.restored), Some(1));

    // 2. Anthropic 原生 SSE 流（含 input_json_delta 转义与 content_block_stop 冲刷）
    let global_vault = RequestVault::global();
    let ph2 = global_vault.mint("API_KEY", "offline-stream-fixture\"value");
    let cut = ph2.len() / 2;
    let a1 = format!(
        "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":\"{{\\\"k\\\":\\\"{}\"}}}}\n\n",
        &ph2[..cut]
    );
    let a2 = format!(
        "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":\"{}\\\"}}\"}}}}\n\nevent: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n",
        &ph2[cut..]
    );
    let telemetry2 = Arc::new(RequestTelemetry::new());
    let native = ForwardOutcome::Native(NativeResponse {
        protocol: WireProtocol::Anthropic,
        status: 200,
        headers: axum::http::HeaderMap::new(),
        body: NativeBody::Stream(Box::new(stream::iter(vec![
            Ok(Bytes::from(a1)),
            Ok(Bytes::from(a2)),
        ]))),
    });
    let ForwardOutcome::Native(NativeResponse {
        body: NativeBody::Stream(mut nstream),
        ..
    }) = unmask_outcome_with_options(native, telemetry2.clone(), global_vault, false)
    else {
        panic!("expected native stream");
    };
    let mut njoined = String::new();
    while let Some(item) = nstream.next().await {
        njoined.push_str(std::str::from_utf8(&item.unwrap()).unwrap());
    }
    assert!(njoined.contains("offline-stream-fixture"));
    assert!(!njoined.contains(&ph2));
}

#[tokio::test]
async fn gemini_privacy_masks_and_unmasks_without_touching_thought_or_signature() {
    let compiled = CompiledPrivacySettings::compile(full_settings()).unwrap();
    let req_vault = RequestVault::ephemeral_opaque();
    let secret = "sk-proj-UNITFixtureOnly0000000000";
    let body = json!({
        "systemInstruction": { "parts": [{ "text": format!("sys {secret}") }] },
        "contents": [
            { "role": "user", "parts": [{ "text": format!("my key is {secret}") }] },
            {
                "role": "model",
                "parts": [
                    { "text": format!("thought {secret}"), "thought": true },
                    {
                        "functionCall": { "name": "run", "args": { "token": secret } },
                        "thoughtSignature": "opaque_sig_must_not_change"
                    },
                    {
                        "functionCall": { "name": "run_unsigned", "args": { "token": secret } }
                    }
                ]
            },
            {
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "name": "run_unsigned",
                        "response": { "out": secret },
                        "parts": [{ "text": format!("part {secret}") }]
                    }
                }]
            }
        ],
        "generationConfig": { "responseMimeType": "application/json" }
    });
    assert!(request_expects_json_output(&body, WireProtocol::Gemini));

    let PrivacyBodyOutcome::Masked { body: masked, .. } =
        mask_native_body(&body, WireProtocol::Gemini, &compiled, &req_vault)
    else {
        panic!("expected Gemini body to be masked");
    };
    assert!(!masked["systemInstruction"]["parts"][0]["text"].as_str().unwrap().contains(secret));
    assert!(!masked["contents"][0]["parts"][0]["text"].as_str().unwrap().contains(secret));
    // thought: true 与带 thoughtSignature 的 part 绝不可改写
    assert!(masked["contents"][1]["parts"][0]["text"].as_str().unwrap().contains(secret));
    assert_eq!(masked["contents"][1]["parts"][1]["functionCall"]["args"]["token"], secret);
    assert_eq!(masked["contents"][1]["parts"][1]["thoughtSignature"], "opaque_sig_must_not_change");
    // 无签名的 functionCall 与 functionResponse 正常遮罩
    assert_ne!(masked["contents"][1]["parts"][2]["functionCall"]["args"]["token"], secret);
    assert_ne!(masked["contents"][2]["parts"][0]["functionResponse"]["response"]["out"], secret);
    assert!(!masked["contents"][2]["parts"][0]["functionResponse"]["parts"][0]["text"].as_str().unwrap().contains(secret));

    // 原生 Gemini SSE 流式还原：不含 event: 行，且不碰 thought: true 与 thoughtSignature
    let ph = masked["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap()
        .strip_prefix("my key is ")
        .unwrap()
        .to_string();
    let cut = ph.len() / 2;
    let g1 = format!(
        "data: {{\"candidates\":[{{\"index\":0,\"content\":{{\"role\":\"model\",\"parts\":[{{\"text\":\"{ph}\",\"thought\":true}},{{\"text\":\"val:{}\"}}]}}}}]}}\n\n",
        &ph[..cut]
    );
    let g2 = format!(
        "data: {{\"candidates\":[{{\"index\":0,\"content\":{{\"role\":\"model\",\"parts\":[{{\"text\":\"{}\"}}]}},\"finishReason\":\"STOP\"}}]}}\n\n",
        &ph[cut..]
    );
    let telemetry = Arc::new(RequestTelemetry::new());
    let outcome = ForwardOutcome::Native(NativeResponse {
        protocol: WireProtocol::Gemini,
        status: 200,
        headers: axum::http::HeaderMap::new(),
        body: NativeBody::Stream(Box::new(stream::iter(vec![
            Ok(Bytes::from(g1)),
            Ok(Bytes::from(g2)),
        ]))),
    });
    let ForwardOutcome::Native(NativeResponse {
        body: NativeBody::Stream(mut gstream),
        ..
    }) = unmask_outcome_with_options(outcome, telemetry, req_vault, false)
    else {
        panic!("expected gemini native stream");
    };
    let mut joined = String::new();
    while let Some(item) = gstream.next().await {
        joined.push_str(std::str::from_utf8(&item.unwrap()).unwrap());
    }
    assert!(!joined.contains("event:"), "Gemini SSE 还原帧不得包含 event: 行");
    assert!(joined.contains(secret), "非 thought 文本必须还原出明文");
    assert!(joined.contains(&format!("\"text\":\"{ph}\",\"thought\":true")), "thought 块不得被还原改写");
}
