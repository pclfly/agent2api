use super::*;

// Synchronous test: no Tokio runtime (no FX refresh), listener, user DB or real upstream.
#[test]
fn host_credit_from_usage_to_one_terminal_row_and_both_views() {
    use serde_json::json;
    crate::server::logging::process_started_at();
    let db = Db::open(std::path::Path::new(":memory:")).unwrap();
    let stats = Arc::new(RequestStats::with_db(Some(db.clone()), Retention::default));
    let cases = [
        (
            "native",
            "fixture",
            json!({"credits_used": "0.375"}),
            json!(0.375),
            "reported",
            true,
            200,
        ),
        (
            "usd",
            "cline",
            json!({"cost": 0.625}),
            json!(0.625),
            "cost",
            false,
            200,
        ),
        (
            "zero",
            "fixture",
            json!({"points_used": 0}),
            json!(0.0),
            "reported",
            false,
            200,
        ),
        (
            "usd-zero",
            "fixture",
            json!({"cost": 0, "currency":"USD"}),
            json!(0.0),
            "cost",
            true,
            200,
        ),
        (
            "unknown",
            "fixture",
            json!({"cost": 1.5}),
            json!(1.5),
            "",
            true,
            200,
        ),
        (
            "missing",
            "cline",
            json!({"costUsd": 13}),
            Value::Null,
            "",
            false,
            200,
        ),
        (
            "failed",
            "fixture",
            json!({"credit": 9}),
            Value::Null,
            "",
            true,
            503,
        ),
    ];
    for (id, provider, usage, expected, source, started, status) in &cases {
        let (mut ctx, t) = context_for(stats.clone());
        ctx.status = *status;
        ctx.model = "host-credit-unpriced-fixture".into();
        t.ensure_id(id);
        t.note_attempt(None, "", provider);
        if *started {
            stats.record_started(
                id,
                ctx.started_at,
                &ctx.model,
                "",
                "",
                "chat_completions",
                &ctx.source,
                false,
            );
            let pending = stats.request_detail(None, Some(id), None).unwrap();
            assert_eq!(
                (&pending["credit"], pending["creditSource"].as_str()),
                (&Value::Null, Some(""))
            );
        }
        t.report_usage(usage);
        crate::server::api::pipeline::record_entry(&ctx, None);
        // A late callback must not overwrite *either* column or add a second daily/request row.
        t.report_usage(&json!({"credit": 63}));
        crate::server::api::pipeline::record_entry(&ctx, None);
        let list = stats.query_requests(&RequestQuery {
            list_only: true,
            ..Default::default()
        });
        let row = list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"].as_str() == Some(*id))
            .unwrap();
        let row_id = row["rowId"].as_i64().unwrap();
        let by_row = stats.request_detail(Some(row_id), None, None).unwrap();
        let by_id = stats
            .request_detail(None, Some(id), Some(ctx.started_at))
            .unwrap();
        let full = stats.query_requests(&RequestQuery::default());
        let full_row = full["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"].as_str() == Some(*id))
            .unwrap();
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
    let counts = db
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*), (SELECT SUM(requests) FROM request_daily) FROM requests",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
        })
        .unwrap()
        .unwrap();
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
    parent.note_vision_call(VisionCall {
        snapshot: Box::new(child.snapshot()),
        started_at: ctx.started_at,
        finished_at: ctx.started_at + 1,
        status: 502,
        error: Some("synthetic incomplete image".into()),
    });
    crate::server::api::pipeline::record_entry(&ctx, None);
    let child = stats
        .request_detail(None, Some("credit-child"), None)
        .unwrap();
    assert_eq!(
        (child["credit"].as_f64(), child["creditSource"].as_str()),
        (Some(0.75), Some("cost"))
    );
    let parent = stats
        .request_detail(None, Some("credit-parent"), None)
        .unwrap();
    assert_eq!(
        (parent["credit"].as_f64(), parent["creditSource"].as_str()),
        (Some(2.0), Some("reported"))
    );
}
