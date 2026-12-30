//! Only sum amounts actually received, keeping unknown currency and rate versions explicit.
use super::*;
use serde_json::Number;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CostTotals {
    pub reported_messages: u64,
    pub unreported_messages: u64,
    pub known: Vec<ReportedCost>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportedCost {
    pub currency: Option<String>,
    pub rate_version: Option<String>,
    /// Null if the sum of the reported amounts overflowed.
    pub amount: Option<Number>,
}

impl CostTotals {
    pub(super) fn receipt(total: &Value, currency: &Value, version: &Value) -> Self {
        let Some(amount) = total
            .as_f64()
            .filter(|n| *n >= 0.)
            .and_then(Number::from_f64)
        else {
            return Self {
                unreported_messages: 1,
                ..Self::default()
            };
        };
        Self {
            reported_messages: 1,
            unreported_messages: 0,
            known: vec![ReportedCost {
                currency: text(currency).map(str::to_owned),
                rate_version: text(version).map(str::to_owned),
                amount: Some(amount),
            }],
        }
    }

    pub(super) fn merge(&mut self, other: &Self) {
        self.reported_messages = self
            .reported_messages
            .saturating_add(other.reported_messages);
        self.unreported_messages = self
            .unreported_messages
            .saturating_add(other.unreported_messages);
        for cost in &other.known {
            if let Some(entry) = self
                .known
                .iter_mut()
                .find(|c| c.currency == cost.currency && c.rate_version == cost.rate_version)
            {
                entry.amount = entry
                    .amount
                    .as_ref()
                    .and_then(Number::as_f64)
                    .zip(cost.amount.as_ref().and_then(Number::as_f64))
                    .and_then(|(a, b)| Number::from_f64(a + b));
            } else {
                self.known.push(cost.clone());
            }
        }
    }
}
