// SPDX-License-Identifier: Apache-2.0
//! guardrails for a price switch. these are rules the software cannot break: the server checks
//! them before it writes anything to stripe, the ui only shows them. a blocked customer is
//! skipped and the block is logged with its rule.
//!
//! - max increase: the first bill on new pricing is at most 50% above the last one
//! - price cap: no customer's monthly bill goes above $2,000
//! - notice: the new price starts at the first renewal at least 30 days away
//! - open dispute: a customer with a dispute that is not settled is never moved
//! - unpaid invoice: a customer with an open invoice or a past due subscription is never moved

use crate::{replay::Replay, snapshot::Customer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_INCREASE: f64 = 0.5;
pub const PRICE_CAP_CENTS: i64 = 200_000;
pub const NOTICE_DAYS: i64 = 30;

/// the rules as the ui shows them, with the numbers the server uses
pub fn rules() -> Value {
    json!([
        {"id": "max_increase", "title": "At most 50% more per cycle", "detail": "The first new bill is never more than 1.5x the last one. A customer who would need more stays put."},
        {"id": "price_cap", "title": "Never above $2,000 a month", "detail": "No customer is moved to a monthly bill above the cap."},
        {"id": "notice", "title": "30 days notice", "detail": "The Stripe subscription schedule starts the new price at the first renewal at least 30 days away."},
        {"id": "dispute", "title": "Not while a dispute is open", "detail": "A customer with an unsettled card dispute is never moved."},
        {"id": "unpaid", "title": "Not while an invoice is unpaid", "detail": "A customer with an open invoice or a past due subscription is never moved."},
    ])
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Block {
    pub rule: String,
    pub detail: String,
    /// the stripe object behind an account rule (dispute, invoice, subscription id)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact: Option<String>,
}

/// a block on a rule, with no stripe object behind it
pub fn block(rule: &str, detail: String) -> Option<Block> {
    Some(Block { rule: rule.into(), detail, fact: None })
}

/// a block on a rule, naming the stripe object behind it
pub fn block_on(rule: &str, detail: String, fact: String) -> Option<Block> {
    Some(Block { rule: rule.into(), detail, fact: Some(fact).filter(|f| !f.is_empty()) })
}

pub fn dollars(c: i64) -> String {
    format!("${:.0}", c as f64 / 100.0)
}

/// the price rules. `first` is the first new bill after the ramp credit, `next` the bill after that
pub fn price_rules(old: i64, first: i64, next: i64) -> Option<Block> {
    if next.max(first) > PRICE_CAP_CENTS {
        return block("price_cap", format!("New bill {} is above the {} cap", dollars(next.max(first)), dollars(PRICE_CAP_CENTS)));
    }
    if old > 0 && first as f64 > old as f64 * (1.0 + MAX_INCREASE) + 0.5 {
        let up = (first as f64 / old as f64 - 1.0) * 100.0;
        return block("max_increase", format!("First bill {} is {:.0}% above {}, the limit is 50%", dollars(first), up, dollars(old)));
    }
    None
}

/// when the new price may start: the first renewal at least NOTICE_DAYS after `now`
pub fn switch_at(period_end: i64, now: i64) -> i64 {
    let earliest = now + NOTICE_DAYS * 86_400;
    let mut at = chrono::DateTime::from_timestamp(period_end, 0).unwrap_or_default();
    while at.timestamp() < earliest {
        at = at.checked_add_months(chrono::Months::new(1)).unwrap_or(at);
    }
    at.timestamp()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub at: i64,
    pub customer: String,
    pub name: String,
    pub rule: String,
    pub detail: String,
    pub model: String,
    /// "switch" when a real switch skipped them, "try" when someone tried one by hand
    pub source: String,
    /// the stripe object behind the block, when the rule read one
    #[serde(default)]
    pub fact: Option<String>,
}

/// first-bill guard rail: the first bill on new pricing is at most RAMP x the
/// old one, but never below what the customer costs you plus COST_FLOOR.
pub const RAMP: f64 = 1.5;
pub const COST_FLOOR: f64 = 1.15;

/// (old monthly bill, projected new monthly from stripe preview, cap)
pub fn ramp_for(replay: Option<&Replay>, model: &str, c: &Customer) -> Option<(i64, i64, i64)> {
    let row = replay?.rows.iter().find(|r| r.customer == c.id)?;
    let projected = *row.models.get(model)?.last()?;
    let old = *row.actual_cents.last()?;
    let cost = *row.cost_cents.last()?;
    let cap = ((old as f64 * RAMP).max(cost as f64 * COST_FLOOR)).round() as i64;
    if projected > cap && old > 0 {
        Some((old, projected, cap))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_is_blocked_above_fifty_percent_or_above_the_cap() {
        assert_eq!(price_rules(10_000, 15_000, 20_000), None);
        assert_eq!(price_rules(10_000, 15_100, 15_100).unwrap().rule, "max_increase");
        assert_eq!(price_rules(150_000, 160_000, 200_100).unwrap().rule, "price_cap");
        assert_eq!(price_rules(0, 5_000, 5_000), None);
    }

    #[test]
    fn the_new_price_waits_for_the_first_renewal_after_thirty_days_notice() {
        let day = 86_400;
        let now = 1_796_000_000;
        // renewal in 40 days: no wait
        assert_eq!(switch_at(now + 40 * day, now), now + 40 * day);
        // renewal in 10 days: one month later
        let at = switch_at(now + 10 * day, now);
        assert!(at >= now + 30 * day && at <= now + 42 * day);
    }
}
