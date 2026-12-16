use super::*;

#[test]
fn host_credit_round_sum_keeps_wire_numbers_but_labels_only_complete_compatible_units() {
    let t = usage::RequestTelemetry::new();
    for (left_provider, left, right_provider, right, expected, source) in [
        (
            "a",
            json!({"credit":1}),
            "a",
            json!({"points_used":2}),
            Some(3.0),
            "reported",
        ),
        (
            "a",
            json!({"credit":1}),
            "b",
            json!({"credit":2}),
            Some(3.0),
            "",
        ),
        (
            "cline",
            json!({"cost":1}),
            "b",
            json!({"cost":2,"currency":"USD"}),
            Some(3.0),
            "cost",
        ),
        (
            "a",
            json!({"credit":1}),
            "cline",
            json!({"cost":2}),
            Some(3.0),
            "",
        ),
        ("a", json!({}), "a", json!({"credit":1}), Some(1.0), ""),
        ("a", json!({"credit":1}), "a", json!({}), Some(1.0), ""),
        ("a", json!({}), "a", json!({}), None, ""),
    ] {
        t.note_attempt(None, "", left_provider);
        let first = round_usage(&t, Some(&left));
        t.note_attempt(None, "", right_provider);
        let merged = sum_tokens(&[first, round_usage(&t, Some(&right))]);
        let wire = usage_json(&merged);
        assert_eq!(wire.get("credit").and_then(Value::as_f64), expected);
        assert!(wire.get("creditSource").is_none());
        t.report_usage_with_credit(&wire, merged.credit);
        let r = t.snapshot().credit;
        assert_eq!(r.map(|r| r.amount), expected);
        assert_eq!(r.map_or("", |r| r.source.as_str()), source);
    }
}
