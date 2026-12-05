//! guardrails for a price switch. these are rules the software cannot break: the server checks
//! them before it writes anything to stripe, the ui only shows them. a blocked customer is
//! skipped and the block is logged with its rule.
//!
//! - max increase: the first bill on new pricing is at most 50% above the last one
//! - price cap: no customer's monthly bill goes above $2,000
//! - notice: the new price starts at the first renewal at least 30 days away
//! - open dispute: a customer with a dispute that is not settled is never moved
//! - unpaid invoice: a customer with an open invoice or a past due subscription is never moved

use crate::{
    db::Db,
    stripe::{i, s, Form, Stripe},
};
use anyhow::Result;
use futures::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_INCREASE: f64 = 0.5;
pub const PRICE_CAP_CENTS: i64 = 200_000;
pub const NOTICE_DAYS: i64 = 30;
const LOG_KEY: &str = "guard_log";
const LOG_MAX: usize = 100;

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

fn block(rule: &str, detail: String) -> Option<Block> {
    Some(Block { rule: rule.into(), detail, fact: None })
}

fn block_on(rule: &str, detail: String, fact: String) -> Option<Block> {
    Some(Block { rule: rule.into(), detail, fact: Some(fact).filter(|f| !f.is_empty()) })
}

fn dollars(c: i64) -> String {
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

/// the account rules, read from stripe for one customer: open disputes, open invoices, past due subscription
pub async fn account_rules(st: &Stripe, customer: &str, subscription: Option<&str>) -> Result<Option<Block>> {
    let st = st.why("Guardrails: check disputes and unpaid invoices before a switch");
    let charges = st
        .get("/v1/charges", &Form::new().set("customer", customer).set("limit", 20).set("expand[]", "data.dispute"))
        .await?;
    for c in charges["data"].as_array().into_iter().flatten() {
        let d = &c["dispute"];
        if let Some(status) = d["status"].as_str() {
            if matches!(status, "needs_response" | "under_review" | "warning_needs_response" | "warning_under_review") {
                return Ok(block_on("dispute", format!("Dispute {} for {} is {}", s(&d["id"]), dollars(i(&d["amount"])), status.replace('_', " ")), s(&d["id"])));
            }
        }
    }
    let open = st.get("/v1/invoices", &Form::new().set("customer", customer).set("status", "open").set("limit", 5)).await?;
    if let Some(inv) = open["data"].as_array().and_then(|a| a.first()) {
        return Ok(block_on("unpaid", format!("Invoice {} for {} is not paid", inv["number"].as_str().unwrap_or(&s(&inv["id"])), dollars(i(&inv["amount_remaining"]))), s(&inv["id"])));
    }
    if let Some(sub) = subscription {
        let v = st.get(&format!("/v1/subscriptions/{sub}"), &Form::new()).await?;
        if let Some(status @ ("past_due" | "unpaid")) = v["status"].as_str() {
            return Ok(block_on("unpaid", format!("Subscription is {}", status.replace('_', " ")), sub.to_string()));
        }
    }
    Ok(None)
}

/// account rules for many customers, eight at a time. a customer stripe cannot answer for is blocked:
/// when the check fails the switch does not guess
pub async fn account_rules_many(st: &Stripe, who: Vec<(String, Option<String>)>) -> Vec<(String, Option<Block>)> {
    stream::iter(who)
        .map(|(id, sub)| async move {
            let r = account_rules(st, &id, sub.as_deref()).await.unwrap_or_else(|e| block("unchecked", format!("Could not check Stripe, so the switch will not guess: {e:#}")));
            (id, r)
        })
        .buffer_unordered(8)
        .collect()
        .await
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

pub fn log(db: &Db, entries: Vec<Entry>) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut all: Vec<Entry> = db.get(LOG_KEY)?.unwrap_or_default();
    all.extend(entries);
    let skip = all.len().saturating_sub(LOG_MAX);
    db.put(LOG_KEY, &all[skip..].to_vec())
}

pub fn read_log(db: &Db) -> Result<Vec<Entry>> {
    let mut all: Vec<Entry> = db.get(LOG_KEY)?.unwrap_or_default();
    all.reverse();
    Ok(all)
}

/// the fictional demo business gets one customer with an open card dispute and one with an unpaid
/// invoice, so the account rules have something real to block. both are made with stripe's own test
/// card and test invoice; a customer already blocked is left alone, so running it again adds nothing
pub async fn fixtures(st: &Stripe, candidates: &[(String, String, Option<String>)]) -> Result<Vec<String>> {
    let st = st.why("Demo: a disputed charge and an unpaid invoice for the guardrails to block");
    let mut done = vec![];
    let checks = account_rules_many(&st, candidates.iter().map(|(id, _, sub)| (id.clone(), sub.clone())).collect()).await;
    let has = |rule: &str| checks.iter().any(|(_, b)| b.as_ref().is_some_and(|b| b.rule == rule));
    let free: Vec<&(String, String, Option<String>)> =
        candidates.iter().filter(|(id, _, _)| checks.iter().any(|(c, b)| c == id && b.is_none())).collect();
    let mut free = free.into_iter();
    if !has("dispute") {
        if let Some((id, name, _)) = free.next() {
            st.post(
                "/v1/payment_intents",
                &Form::new()
                    .set("amount", 4_900)
                    .set("currency", "usd")
                    .set("customer", id)
                    .set("payment_method", "pm_card_createDispute")
                    .set("confirm", "true")
                    // off session: an account that asks for 3d secure on card payments (india) still charges it
                    .set("off_session", "true")
                    .set("automatic_payment_methods[enabled]", "true")
                    .set("automatic_payment_methods[allow_redirects]", "never")
                    .set("description", "Extra agent run pack (demo: this charge is disputed)")
                    .set("metadata[pricelab_fixture]", "dispute"),
            )
            .await?;
            done.push(format!("dispute for {name}"));
        }
    }
    if !has("unpaid") {
        if let Some((id, name, _)) = free.next() {
            let inv = st
                .post(
                    "/v1/invoices",
                    &Form::new()
                        .set("customer", id)
                        .set("collection_method", "send_invoice")
                        .set("days_until_due", 14)
                        .set("auto_advance", "false")
                        .set("description", "Onboarding workshop (demo: not paid yet)")
                        .set("metadata[pricelab_fixture]", "unpaid"),
                )
                .await?;
            let inv_id = s(&inv["id"]);
            st.post("/v1/invoiceitems", &Form::new().set("customer", id).set("invoice", &inv_id).set("amount", 12_000).set("currency", "usd").set("description", "Onboarding workshop"))
                .await?;
            st.post(&format!("/v1/invoices/{inv_id}/finalize"), &Form::new().set("auto_advance", "false")).await?;
            done.push(format!("unpaid invoice for {name}"));
        }
    }
    Ok(done)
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
