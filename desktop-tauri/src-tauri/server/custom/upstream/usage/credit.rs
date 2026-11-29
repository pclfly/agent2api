use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CreditSource {
    #[default]
    Unknown,
    Native,
    Usd,
}

impl CreditSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "",
            Self::Native => "reported",
            Self::Usd => "cost",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreditReading {
    pub amount: f64,
    pub source: CreditSource,
}

// 候选版的别名及顺序不变：第一个正数，否则第一个显式零；缺失不当作零。
const CREDIT_KEYS: &[&str] = &[
    "credit", "credits", "credit_used", "creditUsed", "credits_used", "creditsUsed",
    "credit_cost", "creditCost", "credit_consumed", "creditConsumed",
    "points_consumed", "pointsConsumed", "points_used", "pointsUsed", "cost",
];

pub(in crate::server::core::upstream) fn credit_from_object(
    object: &Map<String, Value>, usage_provider: Option<&str>,
) -> Option<CreditReading> {
    let mut zero = None;
    for &key in CREDIT_KEYS {
        let Some(reading) = credit_field(object, key, usage_provider) else { continue };
        if reading.amount > 0.0 { return Some(reading); }
        zero.get_or_insert(CreditReading { amount: 0.0, ..reading });
    }
    zero
}

pub(in crate::server::core::upstream) fn credit_field(
    object: &Map<String, Value>, key: &str, usage_provider: Option<&str>,
) -> Option<CreditReading> {
    let amount = amount_field(object.get(key))?;
    let source = if key == "cost" { cost_source(object, usage_provider) } else { native_source(object) };
    Some(CreditReading { amount, source })
}

fn native_source(object: &Map<String, Value>) -> CreditSource {
    // credit/points 已指明单位；若有相反或无法解释的显式单位，不把该数当作原生积分。
    for unit in ["unit", "currency", "credit_unit", "creditUnit", "credit_currency", "creditCurrency", "points_unit", "pointsUnit"]
        .iter().filter_map(|key| object.get(*key)) {
        if !unit.as_str().is_some_and(|s| ["credit", "credits", "point", "points", "积分"]
            .iter().any(|v| s.trim().eq_ignore_ascii_case(v))) { return CreditSource::Unknown; }
    }
    CreditSource::Native
}

fn cost_source(object: &Map<String, Value>, usage_provider: Option<&str>) -> CreditSource {
    // 即使来自 Cline，矛盾、空或非 USD 声明也不能落成美元。只对 usage.cost 使用
    // 候选版已记录的 Cline 契约；未识别提供商的裸 cost 保留数值、留空来源。
    let mut explicit_usd = false;
    for unit in ["unit", "currency", "cost_unit", "costUnit", "cost_currency", "costCurrency"]
        .iter().filter_map(|key| object.get(*key)) {
        if !unit.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("USD")) { return CreditSource::Unknown; }
        explicit_usd = true;
    }
    if explicit_usd || usage_provider == Some("cline") { CreditSource::Usd } else { CreditSource::Unknown }
}

fn amount_field(value: Option<&Value>) -> Option<f64> {
    let raw = match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    raw.filter(|number| number.is_finite() && *number >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn host_credit_only_labels_the_selected_reading_with_evidence() {
        use CreditSource::{Native, Unknown, Usd};
        for (usage, provider, expected) in [
            (json!({"credit": "0.375", "cost": 4}), None, Some((0.375, Native))),
            (json!({"credit": 0, "pointsConsumed": "2.5"}), None, Some((2.5, Native))),
            (json!({"credit": 0, "cost": 2, "currency": "USD"}), None, Some((2.0, Usd))),
            (json!({"credit": 0, "cost": 0}), None, Some((0.0, Native))),
            (json!({"cost": 0, "cost_currency": "usd"}), None, Some((0.0, Usd))),
            (json!({"cost": 3, "costCurrency": " USD "}), None, Some((3.0, Usd))),
            (json!({"cost": 1.5}), Some("cline"), Some((1.5, Usd))),
            (json!({"cost": 1.5}), Some("custom-cline"), Some((1.5, Unknown))),
            (json!({"cost": 0, "creditSource": "cost"}), None, Some((0.0, Unknown))),
            (json!({"cost": 2, "currency": "EUR"}), Some("cline"), Some((2.0, Unknown))),
            (json!({"cost": 2, "currency": "USD", "cost_currency": "CNY"}), None, Some((2.0, Unknown))),
            (json!({"cost": 2, "currency": null}), Some("cline"), Some((2.0, Unknown))),
            (json!({"cost": 2, "costUnit": "cents"}), Some("cline"), Some((2.0, Unknown))),
            (json!({"credit": 2, "creditUnit": "USD"}), None, Some((2.0, Unknown))),
            (json!({"points_used": 2, "unit": "points"}), None, Some((2.0, Native))),
            (json!({"credit": "NaN", "cost": -1}), None, None),
            (json!({"credit": "inf", "cost": "1e999", "points_used": []}), None, None),
            (json!({"credit": null, "cost": false}), None, None),
            (json!({"costUsd": 4.0, "total_tokens": 99}), None, None),
        ] {
            let reading = credit_from_object(usage.as_object().unwrap(), provider);
            assert_eq!(reading.map(|r| (r.amount, r.source)), expected, "{usage}");
        }
    }
}
