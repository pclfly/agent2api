use super::*;

#[test]
fn host_credit_image_envelope_does_not_discard_unit_evidence() {
    let telemetry = Arc::new(RequestTelemetry::new());
    for (value, source) in [
        (json!({"credit": 0.25, "cost": 9}), "reported"),
        (
            json!({"credit": 0.25, "unit": "other", "input_tokens": 7}),
            "",
        ),
    ] {
        let payload = json!({"data": {"data": [{"fixture": true}], "usage": value}});
        assert!(workbuddy_body(&payload, 200, &telemetry).is_ok());
        let s = telemetry.snapshot();
        let r = s.credit.unwrap();
        assert_eq!(
            (r.amount, r.source.as_str(), s.total_tokens),
            (0.25, source, 0)
        );
    }
}
