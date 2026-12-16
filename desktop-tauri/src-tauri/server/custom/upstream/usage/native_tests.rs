use super::*;

#[test]
fn host_credit_native_observer_keeps_evidence_across_token_only_events() {
    let t = RequestTelemetry::new();
    t.note_attempt(None, "", "fixture");
    let mut observer = Observer::default();
    observer.observe(
        WireProtocol::Anthropic,
        &json!({"message":{"usage":{"cost":0.75,"currency":"USD","input_tokens":3}}}),
        &t,
    );
    observer.observe(
        WireProtocol::Anthropic,
        &json!({"usage":{"output_tokens":4}}),
        &t,
    );
    let s = t.snapshot();
    let r = s.credit.unwrap();
    assert_eq!(
        (r.amount, r.source.as_str(), s.total_tokens),
        (0.75, "cost", 7)
    );
    observer.observe(
        WireProtocol::Responses,
        &json!({"response":{"usage":{"cost":0}}}),
        &t,
    );
    let r = t.snapshot().credit.unwrap();
    assert_eq!((r.amount, r.source.as_str()), (0.0, ""));
}
