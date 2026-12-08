use super::{
    terminal, RecordContext, RecordingStream, TerminalFrames, LAST_CHUNK, OLD_CHAT, UNSPACED_DONE,
};
use std::sync::Arc;

use axum::body::Bytes;
use futures::{Stream, StreamExt};
use serde_json::Value;

use crate::server::core::upstream::usage::RequestTelemetry;
use crate::server::db::Db;
use crate::server::request_stats::{RequestQuery, RequestStats, Retention};

fn temp_stats() -> (tempfile::TempDir, Arc<RequestStats>) {
    let dir = tempfile::tempdir().expect("应当能创建独立临时目录");
    let db = Db::open(&dir.path().join("agent2api.db")).expect("临时库应当能建起来");
    (
        dir,
        Arc::new(RequestStats::with_db(Some(db), Retention::default)),
    )
}

fn context_for(stats: Arc<RequestStats>) -> (RecordContext, Arc<RequestTelemetry>) {
    let telemetry = Arc::new(RequestTelemetry::new());
    telemetry.report_usage(&serde_json::json!({
        "prompt_tokens": 71476, "completion_tokens": 56, "total_tokens": 71532
    }));
    let context = RecordContext {
        stats,
        telemetry: telemetry.clone(),
        started_at: crate::server::logging::now_ms(),
        model: "test-model".to_string(),
        client_model: "test-model".to_string(),
        client_reasoning: String::new(),
        client_protocol: "chat_completions".to_string(),
        is_test: false,
        is_stream: true,
        source: Default::default(),
        status: 200,
        raw_request: None,
        raw_response: None,
    };
    (context, telemetry)
}

fn stream_ending_at(
    frames: Vec<&'static [u8]>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + Unpin {
    futures::stream::iter(
        frames
            .into_iter()
            .map(|frame| Ok(Bytes::from_static(frame))),
    )
    .chain(futures::stream::pending())
}

fn only_row(stats: &RequestStats) -> Value {
    let page = stats.query_requests(&RequestQuery {
        limit: Some(5),
        ..Default::default()
    });
    let entries = page["entries"].as_array().expect("查询应当返回明细数组");
    assert_eq!(page["total"], 1, "一次请求只能记录一次：{page}");
    assert_eq!(entries.len(), 1, "应当恰好落一条明细：{page}");
    entries[0].clone()
}

async fn record_after_hangup(frames: &[&'static [u8]], terminals: TerminalFrames) -> Value {
    let (_dir, stats) = temp_stats();
    let (context, _telemetry) = context_for(stats.clone());
    let mut stream = RecordingStream::with_terminals(
        Box::new(stream_ending_at(frames.to_vec())),
        context,
        terminals,
    );
    for frame in frames {
        assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), *frame);
    }
    let still_pending =
        futures::future::poll_fn(|cx| match std::pin::Pin::new(&mut stream).poll_next(cx) {
            std::task::Poll::Ready(_) => std::task::Poll::Ready(false),
            std::task::Poll::Pending => std::task::Poll::Ready(true),
        })
        .await;
    assert!(still_pending, "客户端挂断前上游流仍应当保持连接");
    drop(stream);
    only_row(&stats)
}

fn assert_success(row: &Value) {
    assert_eq!(row["status"], 200);
    assert!(row["error"].is_null(), "正常结束不该记成中断：{row}");
    assert_eq!(row["promptTokens"], 71476);
    assert_eq!(row["completionTokens"], 56);
    assert_eq!(row["totalTokens"], 71532);
}

#[tokio::test]
async fn hangup_right_after_unspaced_done_records_success_with_usage() {
    let row = record_after_hangup(
        &[LAST_CHUNK.as_bytes(), UNSPACED_DONE.as_bytes()],
        terminal::CHAT,
    )
    .await;
    assert_success(&row);
    assert!(row["firstResponseMs"].as_i64().is_some_and(|ms| ms >= 0));
}

#[tokio::test]
async fn the_old_needle_would_have_recorded_the_same_stream_as_an_abort() {
    let row =
        record_after_hangup(&[LAST_CHUNK.as_bytes(), UNSPACED_DONE.as_bytes()], OLD_CHAT).await;
    assert!(row["error"].as_str().unwrap().contains("未完整下发"));
    assert_eq!(row["promptTokens"], 0);
}

#[tokio::test]
async fn hangup_before_the_terminal_frame_stays_an_abort() {
    let row = record_after_hangup(&[LAST_CHUNK.as_bytes()], terminal::CHAT).await;
    assert!(row["error"].as_str().unwrap().contains("未完整下发"));
    assert_eq!(row["totalTokens"], 0);
}

#[tokio::test]
async fn normal_eof_records_once_and_forwards_bytes_unchanged() {
    let (_dir, stats) = temp_stats();
    let (context, _telemetry) = context_for(stats.clone());
    let chunks = vec![Bytes::from_static(b"first"), Bytes::from_static(b"second")];
    let input = futures::stream::iter(chunks.clone().into_iter().map(Ok::<_, std::io::Error>));
    let mut stream = RecordingStream::with_terminals(Box::new(input), context, terminal::CHAT);
    for expected in chunks {
        assert_eq!(stream.next().await.unwrap().unwrap(), expected);
    }
    assert!(stream.next().await.is_none());
    assert!(stream.next().await.is_none());
    drop(stream);
    assert_success(&only_row(&stats));
}

#[tokio::test]
async fn response_and_anthropic_completion_allow_client_hangup() {
    for (terminals, frame) in [
        (
            terminal::RESPONSES,
            b"event: response.completed\n".as_slice(),
        ),
        (terminal::ANTHROPIC, b"event: message_stop\n".as_slice()),
    ] {
        assert_success(&record_after_hangup(&[frame], terminals).await);
    }
}

#[tokio::test]
async fn upstream_error_is_not_hidden_by_a_terminal_frame() {
    for (terminals, frame) in [
        (terminal::CHAT, UNSPACED_DONE.as_bytes()),
        (terminal::RESPONSES, b"event: response.failed\n".as_slice()),
        (terminal::ANTHROPIC, b"event: message_stop\n".as_slice()),
    ] {
        let (_dir, stats) = temp_stats();
        let (context, telemetry) = context_for(stats.clone());
        telemetry.note_error("上游额度不足");
        let mut stream = RecordingStream::with_terminals(
            Box::new(stream_ending_at(vec![frame])),
            context,
            terminals,
        );
        assert!(stream.next().await.unwrap().is_ok());
        drop(stream);
        let row = only_row(&stats);
        assert_eq!(row["error"], "上游额度不足");
        assert_eq!(row["totalTokens"], 0);
    }
}

#[tokio::test]
async fn dropping_before_first_frame_records_an_abort_without_first_response() {
    let (_dir, stats) = temp_stats();
    let (context, _telemetry) = context_for(stats.clone());
    drop(RecordingStream::with_terminals(
        Box::new(futures::stream::pending()),
        context,
        terminal::CHAT,
    ));
    let row = only_row(&stats);
    assert!(row["error"].as_str().unwrap().contains("未完整下发"));
    assert!(row["firstResponseMs"].is_null());
    assert_eq!(row["totalTokens"], 0);
}

#[tokio::test]
async fn io_error_is_forwarded_and_does_not_replace_the_recorded_cause() {
    let (_dir, stats) = temp_stats();
    let (context, telemetry) = context_for(stats.clone());
    telemetry.note_error("上游连接中断");
    let input = futures::stream::iter(vec![Err(std::io::Error::new(
        std::io::ErrorKind::ConnectionReset,
        "connection reset",
    ))]);
    let mut stream = RecordingStream::with_terminals(Box::new(input), context, terminal::CHAT);
    let error = stream.next().await.unwrap().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    assert_eq!(error.to_string(), "connection reset");
    drop(stream);
    let row = only_row(&stats);
    assert_eq!(row["error"], "上游连接中断");
    assert_eq!(row["totalTokens"], 0);
}

// Synchronous test: no Tokio runtime (no FX refresh), listener, user DB or real upstream.
#[test]
fn host_credit_from_usage_to_one_terminal_row_and_both_views() {
    use serde_json::json;
    crate::server::logging::process_started_at();
    let db = Db::open(std::path::Path::new(":memory:")).unwrap();
    let stats = Arc::new(RequestStats::with_db(Some(db.clone()), Retention::default));
    let cases = [
        ("native", "fixture", json!({"credits_used": "0.375"}), json!(0.375), "reported", true, 200),
        ("usd", "cline", json!({"cost": 0.625}), json!(0.625), "cost", false, 200),
        ("zero", "fixture", json!({"points_used": 0}), json!(0.0), "reported", false, 200),
        ("usd-zero", "fixture", json!({"cost": 0, "currency":"USD"}), json!(0.0), "cost", true, 200),
        ("unknown", "fixture", json!({"cost": 1.5}), json!(1.5), "", true, 200),
        ("missing", "cline", json!({"costUsd": 13}), Value::Null, "", false, 200),
        ("failed", "fixture", json!({"credit": 9}), Value::Null, "", true, 503),
    ];
    for (id, provider, usage, expected, source, started, status) in &cases {
        let (mut ctx, t) = context_for(stats.clone());
        ctx.status = *status;
        ctx.model = "host-credit-unpriced-fixture".into();
        t.ensure_id(id);
        t.note_attempt(None, "", provider);
        if *started {
            stats.record_started(id, ctx.started_at, &ctx.model, "", "", "chat_completions", &ctx.source, false);
            let pending = stats.request_detail(None, Some(id), None).unwrap();
            assert_eq!((&pending["credit"], pending["creditSource"].as_str()), (&Value::Null, Some("")));
        }
        t.report_usage(usage);
        crate::server::api::pipeline::record_entry(&ctx, None);
        // A late callback must not overwrite *either* column or add a second daily/request row.
        t.report_usage(&json!({"credit": 63}));
        crate::server::api::pipeline::record_entry(&ctx, None);
        let list = stats.query_requests(&RequestQuery { list_only: true, ..Default::default() });
        let row = list["entries"].as_array().unwrap().iter().find(|r| r["id"].as_str() == Some(*id)).unwrap();
        let row_id = row["rowId"].as_i64().unwrap();
        let by_row = stats.request_detail(Some(row_id), None, None).unwrap();
        let by_id = stats.request_detail(None, Some(id), Some(ctx.started_at)).unwrap();
        let full = stats.query_requests(&RequestQuery::default());
        let full_row = full["entries"].as_array().unwrap().iter().find(|r| r["id"].as_str() == Some(*id)).unwrap();
        for v in [row, full_row, &by_row, &by_id] {
            assert_eq!(&v["credit"], expected, "{id}");
            assert_eq!(v["creditSource"].as_str(), Some(*source), "{id}");
            assert_eq!(v["costUsd"], Value::Null); // no billable tokens, even if upstream charged USD
            assert_eq!(v["status"], *status);
        }
        assert_eq!(row["detailsLoaded"], false);
        assert_eq!(by_id["detailsLoaded"], true);
        assert_eq!(by_id["rowId"], row_id);
    }
    let counts = db.with(|conn| conn.query_row("SELECT COUNT(*), (SELECT SUM(requests) FROM request_daily) FROM requests", [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))).unwrap().unwrap();
    assert_eq!(counts, (cases.len() as i64, cases.len() as i64));
}

#[test]
fn host_credit_vision_assist_keeps_its_own_report_even_on_failure() {
    use crate::server::core::upstream::vision_compat::VisionCall;
    use serde_json::json;
    let db = Db::open(std::path::Path::new(":memory:")).unwrap();
    let stats = Arc::new(RequestStats::with_db(Some(db), Retention::default));
    let (ctx, parent) = context_for(stats.clone());
    parent.ensure_id("credit-parent");
    parent.report_usage(&json!({"credit": 2}));
    let child = RequestTelemetry::new();
    child.ensure_id("credit-child");
    child.report_usage(&json!({"cost": 0.75, "currency": "USD"}));
    parent.note_vision_call(VisionCall { snapshot: Box::new(child.snapshot()), started_at: ctx.started_at,
        finished_at: ctx.started_at + 1, status: 502, error: Some("synthetic incomplete image".into()) });
    crate::server::api::pipeline::record_entry(&ctx, None);
    let child = stats.request_detail(None, Some("credit-child"), None).unwrap();
    assert_eq!((child["credit"].as_f64(), child["creditSource"].as_str()), (Some(0.75), Some("cost")));
    let parent = stats.request_detail(None, Some("credit-parent"), None).unwrap();
    assert_eq!((parent["credit"].as_f64(), parent["creditSource"].as_str()), (Some(2.0), Some("reported")));
}

#[tokio::test]
async fn streaming_records_semantic_ttft_and_precision_decode_metrics() {
    let (_dir, stats) = temp_stats();
    let (context, telemetry) = context_for(stats.clone());
    telemetry.report_usage(&serde_json::json!({
        "prompt_tokens": 200, "completion_tokens": 60, "total_tokens": 260
    }));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Bytes, std::io::Error>>();
    let producer = tokio::spawn(async move {
        let _ = tx.send(Ok(Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n",
        )));
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        for _ in 0..6 {
            let _ = tx.send(Ok(Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"token \"}}]}\n\n",
            )));
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n")));
    });
    let input = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let mut stream = RecordingStream::with_terminals(Box::new(Box::pin(input)), context, terminal::CHAT);
    while let Some(chunk) = stream.next().await {
        assert!(chunk.is_ok());
    }
    let _ = producer.await;
    drop(stream);

    let list_row = only_row(&stats);
    assert_eq!(list_row["isStream"], true);
    assert_eq!(list_row["decodeTokens"], 60);
    assert_eq!(list_row["decodeStatus"], "exact");
    let decode_ms = list_row["decodeMs"].as_i64().expect("应当记录有效生成时长");
    assert!(decode_ms >= 200, "decodeMs={decode_ms}");
    let first_ms = list_row["firstResponseMs"].as_i64().expect("应当记录语义首字");
    assert!(first_ms >= 60, "首字应跳过空 role 帧，firstResponseMs={first_ms}");

    let list_page = stats.query_requests(&RequestQuery {
        limit: Some(5),
        list_only: true,
        ..Default::default()
    });
    let light_row = &list_page["entries"][0];
    assert_eq!(light_row["isStream"], true);
    assert_eq!(light_row["decodeTokens"], 60);
    assert_eq!(light_row["decodeMs"], decode_ms);
    assert_eq!(light_row["decodeStatus"], "exact");
}
