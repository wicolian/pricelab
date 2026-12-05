//! guardrails on the server: the price rules are pricelab_core::guard; here
//! the account rules read from stripe, the demo fixtures and the block log.

use crate::{
    db::Db,
    stripe::{i, s, Form, Stripe},
};
use anyhow::Result;
use futures::{stream, StreamExt};
pub use pricelab_core::guard::*;

const LOG_KEY: &str = "guard_log";
const LOG_MAX: usize = 100;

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
                return Ok(block_on("dispute", format!("Open dispute: the customer asked their bank to take back {}", dollars(i(&d["amount"]))), s(&d["id"])));
            }
        }
    }
    let open = st.get("/v1/invoices", &Form::new().set("customer", customer).set("status", "open").set("limit", 5)).await?;
    if let Some(inv) = open["data"].as_array().and_then(|a| a.first()) {
        return Ok(block_on("unpaid", format!("Unpaid invoice: {} is still owed", dollars(i(&inv["amount_remaining"]))), s(&inv["id"])));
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
