use super::usage::{self, CreditReading, CreditSource};
use serde_json::Value;

// Bind the provider to each round, not the last provider seen by the request.
// Native credits from different providers need not denote the same unit.
pub(super) type RoundUsage = (usage::UsageTokens, Option<String>);

pub(super) fn round_usage(
    telemetry: &usage::RequestTelemetry,
    value: Option<&Value>,
) -> RoundUsage {
    let provider = telemetry.usage_provider();
    let tokens = value
        .and_then(|v| usage::extract_usage_for_provider(v, provider.as_deref()))
        .unwrap_or_default();
    (tokens, provider)
}

pub(super) fn sum_credit(rounds: &[RoundUsage]) -> Option<CreditReading> {
    let (first, provider) = rounds.first()?;
    let mut source = first
        .credit
        .map(|reading| reading.source)
        .unwrap_or_default();
    let mut amount = None;
    for (round, current) in rounds {
        if round.credit.map(|reading| reading.source) != Some(source)
            || (source == CreditSource::Native && (provider.is_none() || current != provider))
        {
            source = CreditSource::Unknown;
        }
        if let Some(reading) = round.credit {
            *amount.get_or_insert(0.0) += reading.amount;
        }
    }
    amount.map(|amount| CreditReading { amount, source })
}
