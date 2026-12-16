use super::*;
use serde_json::json;

#[test]
fn host_credit_top_level_and_retry_do_not_relabel_ambiguous_cost() {
    let t = RequestTelemetry::new();
    let reading = || t.snapshot().credit.map(|r| (r.amount, r.source.as_str()));
    t.note_attempt(None, "", "cline");
    t.report_usage(&json!({"cost": 2, "input_tokens": 11}));
    assert_eq!(reading(), Some((2.0, "cost")));
    t.report_top_level_credit(&json!({"data": [{}]}));
    assert_eq!(t.snapshot().total_tokens, 11);
    t.report_top_level_credit(&json!({"cost": 2}));
    assert_eq!(reading(), Some((2.0, "")));
    assert_eq!(t.snapshot().total_tokens, 0); // preserve the old credit-only token overwrite
    t.report_top_level_credit(&json!({"points_consumed": 0}));
    assert_eq!(reading(), Some((0.0, "reported")));
    t.note_attempt(None, "", "");
    assert_eq!(reading(), Some((0.0, "")));
    t.report_usage(&json!({"cost": 2}));
    assert_eq!(reading(), Some((2.0, "")));
    t.report_usage(&json!({"input_tokens": 4}));
    assert_eq!(reading(), None);
    t.report_usage(&json!({"credit": 1}));
    t.prepare_vision_retry();
    assert_eq!(reading(), None);
}
