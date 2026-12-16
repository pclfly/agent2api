use std::collections::HashMap;

use serde_json::{json, Value};

use super::{number, ratio_of};

#[derive(Default)]
pub(super) struct Totals<'a> {
    pub(super) shared: usize,
    individual: f64,
    pools: HashMap<&'a str, f64>,
}

pub(super) enum Pool<'a> {
    Individual,
    Shared(Option<&'a str>),
}

impl<'a> Totals<'a> {
    pub(super) fn observe(&mut self, usage: &'a Value) -> Pool<'a> {
        if usage["sharedPool"] != true {
            return Pool::Individual;
        }
        self.shared += 1;
        let id = usage["sharedPoolId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        Pool::Shared(id)
    }

    pub(super) fn add(&mut self, pool: Pool<'a>, amount: f64) {
        match pool {
            Pool::Individual => self.individual += amount,
            Pool::Shared(Some(id)) => {
                self.pools
                    .entry(id)
                    .and_modify(|current| *current = current.max(amount))
                    .or_insert(amount);
            }
            Pool::Shared(None) => {}
        }
    }

    pub(super) fn sum(&self) -> f64 {
        self.individual + self.pools.values().sum::<f64>()
    }
}

impl Pool<'_> {
    pub(super) fn reading(
        &self,
        usage: &Value,
        value: Option<f64>,
        unit: &str,
    ) -> (Option<f64>, Option<Value>) {
        match self {
            Self::Individual => (value, ratio_of(usage, value)),
            Self::Shared(Some(_)) if unit != "%" && value.is_some() => (value, None),
            Self::Shared(_) => {
                let ratio = number(&usage["groupPercent"]).map(|percent| {
                    let percent = percent.clamp(0.0, 100.0);
                    json!({ "percent": percent, "hasShortWindow": false, "adjusted": false,
                        "windows": [{ "label": "", "percent": percent, "unlimited": false }] })
                });
                (None, ratio)
            }
        }
    }
}

#[cfg(test)]
#[path = "balance_shared_pool_tests.rs"]
mod tests;
