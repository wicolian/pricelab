//! pricelab's own pricing: it charges for outcomes.
//!
//! checks and replays are free. when customers move through pricelab, pricelab takes
//! 5% of the extra revenue from those customers for 12 months, measured each month
//! from their real stripe invoices (new bill minus the bill before the move, never
//! below zero) and capped at $1,500 a month. the fee runs on a stripe billing meter
//! (value = recovered revenue in us cents) against a metered price with local
//! currency options, so the invoice arrives in the customer's currency.

use crate::{
    config::Config,
    db::Db,
    stripe::{i, s, Form, Stripe},
    switch,
    sync::Snapshot,
};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const METER_EVENT: &str = "pricelab_recovered_revenue";
const PRICE_KEY: &str = "pricelab_outcome_v1";
/// 5% of recovered revenue
pub const FEE_PCT: f64 = 5.0;
/// $1,500 a month, so at most $30,000 of recovered revenue counts in a month
pub const CAP_CENTS: i64 = 150_000;
pub const CAP_RECOVERED_CENTS: i64 = 3_000_000;
pub const MONTHS: i64 = 12;

/// local prices for the fee, set when the price is created. US cents per US cent recovered,
/// turned into paise and pence at a fixed rate that the bill page shows
pub const LOCAL: &[(&str, f64, &str)] = &[("inr", 88.0, "INR"), ("gbp", 0.76, "GBP")];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct State {
    pub customer: String,
    pub meter: String,
    pub price: String,
    pub subscription: Option<String>,
    pub currency: Option<String>,
    pub card: Option<String>,
    /// test mode only: the clock the billing customer runs on, so a month can be closed on demand
    pub test_clock: Option<String>,
    /// months already reported to the meter: (month, recovered cents counted, meter event identifier, at)
    pub reported: Vec<(String, i64, String, i64)>,
    pub status: Option<String>,
}

/// a customer moved through pricelab, and what they paid before
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Moved {
    pub customer: String,
    pub name: String,
    pub baseline_cents: i64,
    pub currency: String,
    pub moved_at: i64,
    pub run_id: String,
    /// a twin on a test clock, used in test mode to show the first bill before it happens
    #[serde(default)]
    pub simulated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Invoice {
    pub id: String,
    pub url: String,
    pub cents: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub customer: String,
    pub name: String,
    pub baseline_cents: i64,
    pub new_cents: i64,
    pub recovered_cents: i64,
    pub invoices: Vec<Invoice>,
    pub simulated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Month {
    pub month: String,
    pub lines: Vec<Line>,
    pub recovered_cents: i64,
    pub counted_cents: i64,
    pub fee_cents: i64,
    pub capped: bool,
    pub reported: bool,
}

fn key(ws: &str) -> String {
    format!("outcome:{ws}")
}

pub fn fee_for(recovered_cents: i64) -> (i64, i64, bool) {
    let counted = recovered_cents.clamp(0, CAP_RECOVERED_CENTS);
    let fee = (counted as f64 * FEE_PCT / 100.0).round() as i64;
    (counted, fee.min(CAP_CENTS), recovered_cents > CAP_RECOVERED_CENTS)
}

fn month_of(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0).map(|d| d.format("%Y-%m").to_string()).unwrap_or_default()
}

/// after a switch: who moved, and their bill before the move
pub fn record_moved(db: &Db, run: &switch::Run, snap: &Snapshot) -> Result<()> {
    let mut moved: Vec<Moved> = db.get("moved")?.unwrap_or_default();
    for (cid, _sched, start) in &run.schedules {
        let Some(c) = snap.customers.iter().find(|c| &c.id == cid) else { continue };
        let baseline = c.months.last().map(|m| m.billed_cents).filter(|v| *v > 0).unwrap_or(c.mrr_cents);
        moved.retain(|m| &m.customer != cid);
        moved.push(Moved {
            customer: cid.clone(),
            name: c.name.clone(),
            baseline_cents: baseline,
            currency: c.currency.clone(),
            moved_at: *start,
            run_id: run.id.clone(),
            simulated: false,
        });
    }
    if let Some(fb) = &run.first_bill {
        moved.retain(|m| m.customer != fb.twin_customer);
        moved.push(Moved {
            customer: fb.twin_customer.clone(),
            name: format!("{} (first bill, test clock)", fb.source_name),
            baseline_cents: fb.old_bill_cents,
            currency: "usd".into(),
            moved_at: fb.period_start,
            run_id: run.id.clone(),
            simulated: true,
        });
    }
    db.put("moved", &moved)
}

/// measure recovered revenue month by month, from the moved customers' real invoices
pub async fn measure(user: &Stripe, ws_db: &Db, billing_db: &Db, ws: &str) -> Result<Vec<Month>> {
    let st = user.why("Your bill: read the moved customers' invoices to measure recovered revenue");
    let moved: Vec<Moved> = ws_db.get("moved")?.unwrap_or_default();
    let state: Option<State> = billing_db.get(&key(ws))?;
    let mut by_month: BTreeMap<String, Vec<Line>> = BTreeMap::new();
    for m in &moved {
        let until = m.moved_at + MONTHS * 31 * 86_400;
        let invoices = st
            .list_all("/v1/invoices", &Form::new().set("customer", &m.customer).set("status", "paid"))
            .await?;
        let mut months: BTreeMap<String, Vec<Invoice>> = BTreeMap::new();
        for inv in invoices {
            let at = inv["period_end"].as_i64().unwrap_or(i(&inv["created"]));
            // the first invoice at the new price closes the first period after the move
            if at < m.moved_at || at > until || i(&inv["amount_paid"]) <= 0 {
                continue;
            }
            let fx = usd_rate(inv["currency"].as_str().unwrap_or("usd"));
            months.entry(month_of(at)).or_default().push(Invoice {
                id: s(&inv["id"]),
                url: st.dashboard_url(&format!("invoices/{}", s(&inv["id"]))),
                cents: (i(&inv["amount_paid"]) as f64 / fx).round() as i64,
            });
        }
        let base = (m.baseline_cents as f64 / usd_rate(&m.currency)).round() as i64;
        for (month, invs) in months {
            let new_cents: i64 = invs.iter().map(|x| x.cents).sum();
            by_month.entry(month).or_default().push(Line {
                customer: m.customer.clone(),
                name: m.name.clone(),
                baseline_cents: base,
                new_cents,
                recovered_cents: (new_cents - base).max(0),
                invoices: invs,
                simulated: m.simulated,
            });
        }
    }
    let reported: Vec<String> = state.map(|s| s.reported.into_iter().map(|r| r.0).collect()).unwrap_or_default();
    Ok(by_month
        .into_iter()
        .rev()
        .map(|(month, lines)| {
            let recovered: i64 = lines.iter().map(|l| l.recovered_cents).sum();
            let (counted, fee, capped) = fee_for(recovered);
            Month { reported: reported.contains(&month), month, lines, recovered_cents: recovered, counted_cents: counted, fee_cents: fee, capped }
        })
        .collect())
}

/// us dollars per unit of a currency is not needed: invoices outside usd are turned into us cents
/// at the same fixed rates the local prices use
fn usd_rate(currency: &str) -> f64 {
    match currency {
        "usd" => 1.0,
        "inr" => 88.0,
        "gbp" => 0.76,
        "eur" => 0.87,
        "cad" => 1.39,
        "aud" => 1.53,
        _ => 1.0,
    }
}

async fn find_price(st: &Stripe, key: &str) -> Result<Option<Value>> {
    let v = st.get("/v1/prices", &Form::new().set("lookup_keys[0]", key).set("expand[0]", "data.currency_options")).await?;
    Ok(v["data"].get(0).cloned())
}

/// the meter, the metered price and this workspace's billing customer
/// a price in minor units for stripe: at most 12 decimal places, no float noise (0.038, not 0.038000000000000006)
fn decimal(v: f64) -> String {
    let s = format!("{v:.12}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

pub async fn ensure(st: &Stripe, db: &Db, ws: &str, label: &str) -> Result<State> {
    let st = &st.why("pricelab billing: the outcome meter, its price and your billing customer");
    if let Some(s) = db.get::<State>(&key(ws))? {
        if !s.customer.is_empty() && !s.price.is_empty() {
            return Ok(s);
        }
    }
    let meters = st.list_all("/v1/billing/meters", &Form::new()).await?;
    let meter = match meters.iter().find(|m| m["event_name"].as_str() == Some(METER_EVENT)) {
        Some(m) => s(&m["id"]),
        None => s(&st
            .post_idem(
                "/v1/billing/meters",
                &Form::new()
                    .set("display_name", "Recovered revenue (US cents)")
                    .set("event_name", METER_EVENT)
                    .set("default_aggregation[formula]", "sum")
                    .set("customer_mapping[type]", "by_id")
                    .set("customer_mapping[event_payload_key]", "stripe_customer_id")
                    .set("value_settings[event_payload_key]", "value"),
                "pricelab-outcome-meter-v1",
            )
            .await?["id"]),
    };
    let price = match find_price(st, PRICE_KEY).await? {
        Some(p) => s(&p["id"]),
        None => {
            let prod = st
                .post_idem(
                    "/v1/products",
                    &Form::new()
                        .set("name", "pricelab outcome fee")
                        .set("description", "5% of the extra revenue from customers moved through pricelab, for 12 months, capped at $1,500 a month")
                        .set("metadata[pricelab_role]", "self"),
                    "pricelab-outcome-product-v1",
                )
                .await?;
            let mut f = Form::new()
                .set("product", s(&prod["id"]))
                .set("currency", "usd")
                .set("unit_amount_decimal", decimal(FEE_PCT / 100.0))
                .set("recurring[interval]", "month")
                .set("recurring[usage_type]", "metered")
                .set("recurring[meter]", &meter)
                .set("lookup_key", PRICE_KEY)
                .set("nickname", "5% of recovered revenue")
                .set("metadata[pricelab_role]", "self");
            for (cur, rate, _) in LOCAL {
                f.push(format!("currency_options[{cur}][unit_amount_decimal]"), decimal(FEE_PCT / 100.0 * rate));
            }
            s(&st.post_idem("/v1/prices", &f, "pricelab-outcome-price-v1").await?["id"])
        }
    };
    let mut f = Form::new()
        .set("name", format!("pricelab workspace: {label}"))
        .set("description", "the account pricelab bills for its outcome fee")
        .set("metadata[pricelab_role]", "workspace")
        .set("metadata[pricelab_workspace]", ws);
    // in a sandbox the billing customer runs on its own test clock, so a month can be closed on demand
    let mut test_clock = None;
    if st.key_mode() == "test" {
        let clock = st
            .post(
                "/v1/test_helpers/test_clocks",
                &Form::new().set("frozen_time", chrono::Utc::now().timestamp()).set("name", format!("pricelab bill {}", &ws[..ws.len().min(8)])),
            )
            .await?;
        test_clock = Some(s(&clock["id"]));
        f.push("test_clock", s(&clock["id"]));
    }
    let customer = s(&st.post("/v1/customers", &f).await?["id"]);
    let state = State { customer, meter, price, test_clock, ..Default::default() };
    db.put(&key(ws), &state)?;
    Ok(state)
}

pub fn state(db: &Db, ws: &str) -> Result<Option<State>> {
    db.get(&key(ws))
}

/// checkout in setup mode: save a card, nothing is charged now
pub async fn checkout(st: &Stripe, cfg: &Config, db: &Db, ws: &str) -> Result<String> {
    let st = &st.why("pricelab billing: checkout to save a card for the outcome fee");
    let state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    let base = cfg.public_url.trim_end_matches('/');
    let session = st
        .post(
            "/v1/checkout/sessions",
            &Form::new()
                .set("mode", "setup")
                .set("customer", &state.customer)
                .set("currency", "usd")
                .set("allowed_payment_method_types[0]", "card")
                .set("success_url", format!("{base}/bill?setup={{CHECKOUT_SESSION_ID}}"))
                .set("cancel_url", format!("{base}/bill"))
                .set("metadata[pricelab_role]", "outcome_setup")
                .set("metadata[pricelab_workspace]", ws)
                .set("custom_text[submit][message]", "Nothing is charged now. pricelab bills 5% of recovered revenue each month, capped at $1,500, in your local currency."),
        )
        .await?;
    let url = s(&session["url"]);
    if url.is_empty() {
        return Err(anyhow!("Stripe returned no checkout link"));
    }
    Ok(url)
}

/// local currency from the card's country
pub fn currency_for(country: &str) -> &'static str {
    match country {
        "IN" => "inr",
        "GB" => "gbp",
        _ => "usd",
    }
}

/// after checkout: make the card the default and start the metered subscription in local currency
pub async fn confirm(st: &Stripe, db: &Db, ws: &str, session_id: &str) -> Result<State> {
    let st = &st.why("pricelab billing: save your card and start the outcome subscription");
    let mut state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    let session = st
        .get(&format!("/v1/checkout/sessions/{session_id}"), &Form::new().set("expand[0]", "setup_intent.payment_method"))
        .await?;
    if s(&session["customer"]) != state.customer || session["status"].as_str() != Some("complete") {
        return Err(anyhow!("That checkout is not complete for this workspace"));
    }
    let pm = &session["setup_intent"]["payment_method"];
    let pm_id = s(&pm["id"]);
    let country = s(&pm["card"]["country"]);
    st.post(&format!("/v1/customers/{}", state.customer), &Form::new().set("invoice_settings[default_payment_method]", &pm_id)).await?;
    let brand = match s(&pm["card"]["brand"]).as_str() {
        "visa" => "Visa".to_string(),
        "mastercard" => "Mastercard".to_string(),
        "amex" => "American Express".to_string(),
        "rupay" => "RuPay".to_string(),
        other => other.to_string(),
    };
    state.card = Some(format!("{brand} ending {}", s(&pm["card"]["last4"])));
    if state.subscription.is_none() {
        let currency = currency_for(&country);
        let mut f = Form::new()
            .set("customer", &state.customer)
            .set("items[0][price]", &state.price)
            .set("currency", currency)
            .set("default_payment_method", &pm_id)
            .set("metadata[pricelab_role]", "outcome")
            .set("metadata[pricelab_workspace]", ws);
        if tax_ready(st).await {
            f.push("automatic_tax[enabled]", "true");
        }
        let sub = st.post_idem("/v1/subscriptions", &f, &format!("pricelab-outcome-sub-{}", state.customer)).await?;
        state.subscription = Some(s(&sub["id"]));
        state.currency = Some(currency.into());
        state.status = Some(s(&sub["status"]));
    }
    db.put(&key(ws), &state)?;
    Ok(state)
}

/// stripe tax only runs when the account has finished its tax setup
pub async fn tax_ready(st: &Stripe) -> bool {
    st.get("/v1/tax/settings", &Form::new()).await.map(|t| t["status"].as_str() == Some("active")).unwrap_or(false)
}

/// report each measured month once. the identifier makes a repeat a no-op on stripe's side too
pub async fn report(st: &Stripe, db: &Db, ws: &str, months: &[Month]) -> Result<Vec<String>> {
    let st = &st.why("pricelab billing: report recovered revenue to the outcome meter");
    let mut state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    if state.subscription.is_none() {
        return Ok(vec![]);
    }
    // the event must land inside the subscription's current period, or stripe bills it nowhere.
    // on a test clock that is the clock's time, which starts exactly at the subscription's start
    let now = match &state.test_clock {
        Some(c) => i(&st.get(&format!("/v1/test_helpers/test_clocks/{c}"), &Form::new()).await?["frozen_time"]),
        None => chrono::Utc::now().timestamp(),
    };
    let mut sent = vec![];
    for m in months {
        if m.counted_cents <= 0 || state.reported.iter().any(|r| r.0 == m.month) {
            continue;
        }
        let ident = format!("pricelab-outcome-{}-{}", state.customer, m.month);
        st.post(
            "/v1/billing/meter_events",
            &Form::new()
                .set("event_name", METER_EVENT)
                .set("timestamp", now)
                .set("identifier", &ident)
                .set("payload[stripe_customer_id]", &state.customer)
                .set("payload[value]", m.counted_cents),
        )
        .await?;
        state.reported.push((m.month.clone(), m.counted_cents, ident.clone(), now));
        sent.push(ident);
    }
    db.put(&key(ws), &state)?;
    Ok(sent)
}

/// pricelab's own invoices for this workspace, plus the next one as stripe previews it
pub async fn invoices(st: &Stripe, db: &Db, ws: &str) -> Result<Value> {
    let st = &st.why("pricelab billing: your pricelab invoices");
    let Some(state) = db.get::<State>(&key(ws))? else { return Ok(json!({"invoices": [], "next": null})) };
    let list = st.get("/v1/invoices", &Form::new().set("customer", &state.customer).set("limit", 12)).await?;
    let invoices: Vec<Value> = list["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|v| {
            json!({"id": v["id"], "number": v["number"], "status": v["status"], "total": v["total"], "currency": v["currency"],
                   "period_start": v["period_start"], "period_end": v["period_end"], "url": v["hosted_invoice_url"],
                   "pdf": v["invoice_pdf"], "tax": v["tax"], "lines": v["lines"]["data"].as_array().map(|l| l.iter().map(|x| json!({"description": x["description"], "amount": x["amount"], "quantity": x["quantity"]})).collect::<Vec<_>>())})
        })
        .collect();
    let next = match &state.subscription {
        Some(sub) => st
            .post("/v1/invoices/create_preview", &Form::new().set("customer", &state.customer).set("subscription", sub))
            .await
            .ok()
            .map(|v| json!({"total": v["total"], "currency": v["currency"], "period_end": v["period_end"]})),
        None => None,
    };
    Ok(json!({"invoices": invoices, "next": next}))
}

/// test mode only: move the billing clock past the period end, so stripe closes the month and bills the fee
pub async fn close_month(st: &Stripe, db: &Db, ws: &str) -> Result<()> {
    let st = &st.why("pricelab billing: close the month on the test clock");
    let state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    let clock = state.test_clock.ok_or_else(|| anyhow!("Only a sandbox can close a month early"))?;
    let sub = st.get(&format!("/v1/subscriptions/{}", state.subscription.as_deref().ok_or_else(|| anyhow!("Add a card first"))?), &Form::new()).await?;
    let end = sub["items"]["data"][0]["current_period_end"].as_i64().unwrap_or(0);
    crate::seed::advance(st, &clock, end + 3600).await?;
    Ok(())
}

pub async fn portal(st: &Stripe, cfg: &Config, db: &Db, ws: &str) -> Result<String> {
    let st = &st.why("pricelab billing: open the Stripe customer portal");
    let state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    let v = st
        .post(
            "/v1/billing_portal/sessions",
            &Form::new().set("customer", &state.customer).set("return_url", format!("{}/bill", cfg.public_url.trim_end_matches('/'))),
        )
        .await?;
    Ok(s(&v["url"]))
}

/// webhook: keep the subscription status current
pub fn on_subscription(db: &Db, sub: &Value) -> Result<()> {
    let Some(ws) = sub["metadata"]["pricelab_workspace"].as_str() else { return Ok(()) };
    if let Some(mut state) = db.get::<State>(&key(ws))? {
        if state.subscription.as_deref() == sub["id"].as_str() {
            state.status = sub["status"].as_str().map(String::from);
            db.put(&key(ws), &state)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fee_is_five_percent_of_recovered_revenue_capped_at_1500_a_month() {
        assert_eq!(fee_for(-5_000), (0, 0, false));
        assert_eq!(fee_for(100_000), (100_000, 5_000, false));
        assert_eq!(fee_for(3_000_000), (3_000_000, 150_000, false));
        assert_eq!(fee_for(9_000_000), (3_000_000, 150_000, true));
    }
}
