use super::{
    credit_from_object, usage_with_credit, CreditReading, RequestTelemetry, TelemetrySnapshot,
    UsageTokens,
};
use serde_json::Value;

impl RequestTelemetry {
    pub(in crate::server::core::upstream) fn usage_provider(&self) -> Option<String> {
        self.lock().usage_provider().map(str::to_owned)
    }

    pub(in crate::server::core) fn report_usage_with_credit(
        &self,
        usage: &Value,
        credit: Option<CreditReading>,
    ) {
        if let Some(tokens) = usage_with_credit(usage, credit) {
            self.lock().set_usage(tokens);
        }
    }

    pub(in crate::server::core::upstream) fn report_top_level_credit(&self, payload: &Value) {
        // The documented provider exception concerns usage.cost, not image.cost.
        if let Some(reading) = payload
            .as_object()
            .and_then(|obj| credit_from_object(obj, None))
        {
            // Same credit-only report (including token reset) as before.
            self.lock().set_usage(UsageTokens {
                credit: Some(reading),
                ..Default::default()
            });
        }
    }
}

impl TelemetrySnapshot {
    pub(super) fn usage_provider(&self) -> Option<&str> {
        self.provider
            .as_deref()
            .filter(|_| self.usage_provider_known)
    }

    pub(super) fn set_usage(&mut self, tokens: UsageTokens) {
        self.prompt_tokens = tokens.prompt;
        self.completion_tokens = tokens.completion;
        self.total_tokens = tokens.total;
        self.cache_read_tokens = tokens.cache_read;
        self.cache_creation_tokens = tokens.cache_creation;
        self.cache_creation_1h_tokens = tokens.cache_creation_1h;
        // A multi-round f64 sum can overflow; the old JSON reparse discarded it.
        self.credit = tokens.credit.filter(|r| r.amount.is_finite());
    }
}
