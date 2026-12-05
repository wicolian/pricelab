//! pricelab's own pricing: it follows the customer's revenue.
//!
//! pricelab takes 1% of the connected account's own stripe revenue each month, with a
//! $9 floor and a $499 cap, so it costs little until the customer earns. stripe does
//! the math: each month pricelab reports the account's revenue (us cents, from its paid
//! invoices) to a billing meter, and a graduated tiered price turns that into the fee:
//! a flat $9 for the first $900, 1 cent per dollar up to $49,900, then nothing more.
//!
//! the recovered revenue (what moved customers pay above their old bill) is still
//! measured, to show what pricelab earned its fee with.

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
/// 5% of recovered revenue
pub const FEE_PCT: f64 = 5.0;
/// $1,500 a month, so at most $30,000 of recovered revenue counts in a month
pub const CAP_CENTS: i64 = 150_000;
pub const CAP_RECOVERED_CENTS: i64 = 3_000_000;
pub const MONTHS: i64 = 12;

/// the revenue share: the meter, its price, and the numbers the tiers are built from
pub const SHARE_EVENT: &str = "pricelab_stripe_revenue";
const SHARE_PRICE_KEY: &str = "pricelab_share_v1";
pub const SHARE_PCT: f64 = 1.0;
pub const FLOOR_CENTS: i64 = 900;
pub const SHARE_CAP_CENTS: i64 = 49_900;
/// revenue the floor covers ($900) and where the cap starts ($49,900)
pub const FLOOR_REVENUE_CENTS: i64 = (FLOOR_CENTS as f64 * 100.0 / SHARE_PCT) as i64;
pub const CAP_REVENUE_CENTS: i64 = (SHARE_CAP_CENTS as f64 * 100.0 / SHARE_PCT) as i64;

/// what the tiered price will bill for a month of revenue: (fee, on the floor, at the cap).
/// stripe computes the real number; this is for examples on the pricing page
pub fn share_fee(revenue_cents: i64) -> (i64, bool, bool) {
    let r = revenue_cents.max(0);
    if r <= FLOOR_REVENUE_CENTS {
        return (FLOOR_CENTS, true, false);
    }
    let fee = FLOOR_CENTS + ((r.min(CAP_REVENUE_CENTS) - FLOOR_REVENUE_CENTS) as f64 * SHARE_PCT / 100.0).round() as i64;
    (fee.min(SHARE_CAP_CENTS), false, r >= CAP_REVENUE_CENTS)
}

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
    /// pricelab invoices stripe told us were paid (webhook): (invoice id, amount, currency, at)
    #[serde(default)]
    pub paid: Vec<(String, i64, String, i64)>,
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
    format!("share:{ws}")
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

/// pricelab's own catalog in this stripe account: the revenue meter and the tiered price.
/// idempotent, so `pricelab setup` and the first bill page can both call it
pub async fn catalog(st: &Stripe) -> Result<(String, String)> {
    let st = &st.why("pricelab billing: the revenue meter and its tiered price");
    let meters = st.list_all("/v1/billing/meters", &Form::new()).await?;
    let meter = match meters.iter().find(|m| m["event_name"].as_str() == Some(SHARE_EVENT)) {
        Some(m) => {
            if m["status"].as_str() == Some("inactive") {
                st.post(&format!("/v1/billing/meters/{}/reactivate", s(&m["id"])), &Form::new()).await?;
            }
            s(&m["id"])
        }
        None => s(&st
            .post_idem(
                "/v1/billing/meters",
                &Form::new()
                    .set("display_name", "Your Stripe revenue (US cents)")
                    .set("event_name", SHARE_EVENT)
                    .set("default_aggregation[formula]", "sum")
                    .set("customer_mapping[type]", "by_id")
                    .set("customer_mapping[event_payload_key]", "stripe_customer_id")
                    .set("value_settings[event_payload_key]", "value"),
                "pricelab-share-meter-v1",
            )
            .await?["id"]),
    };
    let price = match find_price(st, SHARE_PRICE_KEY).await? {
        Some(p) => s(&p["id"]),
        None => {
            let prod = st
                .post_idem(
                    "/v1/products",
                    &Form::new()
                        .set("name", "pricelab revenue share")
                        .set("description", "1% of your Stripe revenue each month. At least $9, at most $499.")
                        .set("metadata[pricelab_role]", "self"),
                    "pricelab-share-product-v1",
                )
                .await?;
            // graduated tiers on the revenue meter: the first tier is the floor, the last one is free, so stripe enforces the cap
            let f = Form::new()
                .set("product", s(&prod["id"]))
                .set("currency", "usd")
                .set("billing_scheme", "tiered")
                .set("tiers_mode", "graduated")
                .set("tiers[0][up_to]", FLOOR_REVENUE_CENTS)
                .set("tiers[0][flat_amount]", FLOOR_CENTS)
                .set("tiers[0][unit_amount]", 0)
                .set("tiers[1][up_to]", CAP_REVENUE_CENTS)
                .set("tiers[1][unit_amount_decimal]", decimal(SHARE_PCT / 100.0))
                .set("tiers[2][up_to]", "inf")
                .set("tiers[2][unit_amount]", 0)
                .set("recurring[interval]", "month")
                .set("recurring[usage_type]", "metered")
                .set("recurring[meter]", &meter)
                .set("lookup_key", SHARE_PRICE_KEY)
                .set("nickname", "1% of Stripe revenue, $9 floor, $499 cap")
                .set("metadata[pricelab_role]", "self");
            s(&st.post_idem("/v1/prices", &f, "pricelab-share-price-v1").await?["id"])
        }
    };
    Ok((meter, price))
}

/// where a workspace handle is mapped back to its id, so a webhook finds a workspace that is not in memory
pub fn handle_key(handle: &str) -> String {
    format!("handle:{handle}")
}

fn remember_handle(db: &Db, ws: &str) -> Result<()> {
    let k = handle_key(&crate::platform::handle(ws));
    if db.get::<String>(&k)?.is_none() {
        db.put(&k, &ws.to_string())?;
    }
    Ok(())
}

pub async fn ensure(st: &Stripe, db: &Db, ws: &str, label: &str) -> Result<State> {
    let st = &st.why("pricelab billing: your billing customer");
    remember_handle(db, ws)?;
    if let Some(s) = db.get::<State>(&key(ws))? {
        if !s.customer.is_empty() && !s.price.is_empty() {
            return Ok(s);
        }
    }
    let (meter, price) = catalog(st).await?;
    let mut f = Form::new()
        .set("name", format!("pricelab workspace: {label}"))
        .set("description", "the account pricelab bills for its outcome fee")
        .set("metadata[pricelab_role]", "workspace")
        .set("metadata[pricelab_workspace]", crate::platform::handle(ws));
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

/// checkout in subscription mode on the revenue-share price. the price is metered, so nothing is
/// charged today: stripe bills the month at its end, at least the $9 floor
pub async fn checkout(st: &Stripe, cfg: &Config, db: &Db, ws: &str) -> Result<String> {
    remember_handle(db, ws)?;
    let st = &st.why("pricelab billing: checkout for the revenue share");
    let state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    let base = cfg.public_url.trim_end_matches('/');
    let mut f = Form::new()
        .set("mode", "subscription")
        .set("customer", &state.customer)
        .set("line_items[0][price]", &state.price)
        .set("allowed_payment_method_types[0]", "card")
        .set("success_url", format!("{base}/bill?setup={{CHECKOUT_SESSION_ID}}"))
        .set("cancel_url", format!("{base}/bill"))
        .set("metadata[pricelab_role]", "share_checkout")
        .set("metadata[pricelab_workspace]", crate::platform::handle(ws))
        .set("subscription_data[metadata][pricelab_role]", "outcome")
        .set("subscription_data[metadata][pricelab_workspace]", crate::platform::handle(ws))
        .set("custom_text[submit][message]", "Nothing is charged today. Each month pricelab bills 1% of your Stripe revenue: at least $9, at most $499, plus $1 per crash test run.");
    // the per run crash test price rides on the same subscription; it bills only months with runs
    if let Ok((_, run_price)) = crate::crash::run_catalog(st).await {
        f.push("line_items[1][price]", run_price);
    }
    if tax_ready(st).await {
        f.push("automatic_tax[enabled]", "true");
    }
    let session = st.post("/v1/checkout/sessions", &f).await?;
    let url = s(&session["url"]);
    if url.is_empty() {
        return Err(anyhow!("Stripe returned no checkout link"));
    }
    Ok(url)
}

/// after checkout (the return page or the webhook, whichever comes first): keep the subscription and the card
pub async fn confirm(st: &Stripe, db: &Db, ws: &str, session_id: &str) -> Result<State> {
    let st = &st.why("pricelab billing: read the finished checkout");
    let mut state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    let session = st
        .get(&format!("/v1/checkout/sessions/{session_id}"), &Form::new().set("expand[0]", "subscription.default_payment_method"))
        .await?;
    if s(&session["customer"]) != state.customer || session["status"].as_str() != Some("complete") {
        return Err(anyhow!("That checkout is not complete for this workspace"));
    }
    let sub = &session["subscription"];
    let pm = &sub["default_payment_method"];
    if let Some(pm_id) = pm["id"].as_str() {
        st.post(&format!("/v1/customers/{}", state.customer), &Form::new().set("invoice_settings[default_payment_method]", pm_id)).await?;
        let brand = match s(&pm["card"]["brand"]).as_str() {
            "visa" => "Visa".to_string(),
            "mastercard" => "Mastercard".to_string(),
            "amex" => "American Express".to_string(),
            "rupay" => "RuPay".to_string(),
            other => other.to_string(),
        };
        state.card = Some(format!("{brand} ending {}", s(&pm["card"]["last4"])));
    }
    state.subscription = Some(s(&sub["id"]));
    state.currency = Some(s(&sub["currency"]).to_lowercase()).filter(|c| !c.is_empty()).or(Some("usd".into()));
    state.status = Some(s(&sub["status"]));
    db.put(&key(ws), &state)?;
    Ok(state)
}

/// stripe tax only runs when the account has finished its tax setup
pub async fn tax_ready(st: &Stripe) -> bool {
    st.get("/v1/tax/settings", &Form::new()).await.map(|t| t["status"].as_str() == Some("active")).unwrap_or(false)
}

/// the connected account's stripe revenue for its last month, in us cents: what its customers
/// paid on their stripe invoices, read per customer by the last sync (that also reaches customers
/// on test clocks, which a plain invoice list leaves out). without a sync, the paid invoices of the
/// last 30 days. pricelab's own bill never counts
pub async fn revenue_month(user: &Stripe, ws_db: &Db, own_customer: Option<&str>) -> Result<(i64, usize, String)> {
    if let Some(snap) = ws_db.get::<Snapshot>("snapshot")? {
        let label = snap.windows.last().map(|w| w.label.clone()).unwrap_or_else(|| "last month".into());
        let mut cents = 0i64;
        let mut n = 0usize;
        for c in snap.customers.iter().filter(|c| own_customer != Some(c.id.as_str())) {
            if let Some(m) = c.months.last() {
                cents += (m.paid_cents as f64 / usd_rate(&c.currency)).round() as i64;
                n += m.invoices.len();
            }
        }
        return Ok((cents, n, label));
    }
    let st = user.why("Your bill: read your paid invoices to measure your Stripe revenue");
    let since = chrono::Utc::now().timestamp() - 30 * 86_400;
    let invoices = st.list_all("/v1/invoices", &Form::new().set("status", "paid").set("created[gte]", since).set("limit", 100)).await?;
    let mut cents = 0i64;
    let mut n = 0usize;
    for inv in invoices {
        if own_customer.is_some_and(|c| inv["customer"].as_str() == Some(c)) {
            continue;
        }
        let paid = i(&inv["amount_paid"]);
        if paid <= 0 {
            continue;
        }
        cents += (paid as f64 / usd_rate(inv["currency"].as_str().unwrap_or("usd"))).round() as i64;
        n += 1;
    }
    Ok((cents, n, "the last 30 days".into()))
}

/// report this period's revenue to the meter, once per billing period. the identifier makes a
/// repeat a no-op on stripe's side too
pub async fn report(st: &Stripe, user: &Stripe, ws_db: &Db, db: &Db, ws: &str) -> Result<Option<(i64, usize)>> {
    let st = &st.why("pricelab billing: report your Stripe revenue to the revenue meter");
    let mut state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Billing is not set up yet"))?;
    let Some(sub_id) = state.subscription.clone() else { return Ok(None) };
    let sub = st.get(&format!("/v1/subscriptions/{sub_id}"), &Form::new()).await?;
    let period_start = sub["items"]["data"][0]["current_period_start"].as_i64().unwrap_or(0);
    let period = month_of(period_start);
    if state.reported.iter().any(|r| r.0 == period) {
        return Ok(None);
    }
    // the event must land inside the subscription's current period: on a test clock that is the clock's time
    let now = match &state.test_clock {
        Some(c) => i(&st.get(&format!("/v1/test_helpers/test_clocks/{c}"), &Form::new()).await?["frozen_time"]),
        None => chrono::Utc::now().timestamp(),
    };
    let (cents, n, _) = revenue_month(user, ws_db, Some(&state.customer)).await?;
    let ident = format!("pricelab-share-{}-{period_start}", state.customer);
    st.post(
        "/v1/billing/meter_events",
        &Form::new()
            .set("event_name", SHARE_EVENT)
            .set("timestamp", now.max(period_start))
            .set("identifier", &ident)
            .set("payload[stripe_customer_id]", &state.customer)
            .set("payload[value]", cents),
    )
    .await?;
    state.reported.push((period, cents, ident, now));
    db.put(&key(ws), &state)?;
    Ok(Some((cents, n)))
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
    // two hours past the period end: stripe closes the month, finalizes the draft after an hour and charges the card
    crate::seed::advance(st, &clock, end + 7200).await?;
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
pub fn on_subscription(db: &Db, ws: &str, sub: &Value) -> Result<()> {
    if let Some(mut state) = db.get::<State>(&key(ws))? {
        if state.subscription.as_deref() == sub["id"].as_str() {
            state.status = sub["status"].as_str().map(String::from);
            db.put(&key(ws), &state)?;
        }
    }
    Ok(())
}

/// webhook: one of pricelab's own invoices was paid. read it back from stripe before trusting it
pub async fn on_invoice_paid(st: &Stripe, db: &Db, ws: &str, invoice_id: &str) -> Result<bool> {
    let Some(mut state) = db.get::<State>(&key(ws))? else { return Ok(false) };
    let inv = st.why("pricelab billing: check a paid invoice").get(&format!("/v1/invoices/{invoice_id}"), &Form::new()).await?;
    if s(&inv["customer"]) != state.customer || inv["status"].as_str() != Some("paid") {
        return Ok(false);
    }
    if !state.paid.iter().any(|p| p.0 == invoice_id) {
        state.paid.push((invoice_id.to_string(), i(&inv["amount_paid"]), s(&inv["currency"]), chrono::Utc::now().timestamp()));
        state.status = Some("paid".into());
        db.put(&key(ws), &state)?;
    }
    Ok(true)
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

    #[test]
    fn the_revenue_share_is_one_percent_with_a_nine_dollar_floor_and_a_499_dollar_cap() {
        assert_eq!(share_fee(0), (900, true, false));
        assert_eq!(share_fee(90_000), (900, true, false));
        assert_eq!(share_fee(1_590_000), (15_900, false, false));
        assert_eq!(share_fee(4_990_000), (49_900, false, true));
        assert_eq!(share_fee(90_000_000), (49_900, false, true));
    }
}

/// the stripe events pricelab's own billing listens for
pub const WEBHOOK_EVENTS: [&str; 5] = [
    "checkout.session.completed",
    "invoice.paid",
    "customer.subscription.created",
    "customer.subscription.updated",
    "customer.subscription.deleted",
];

/// create or update a webhook endpoint at `url` with the events above. returns the endpoint id and,
/// only when it was just created, its signing secret. `fresh` deletes a matching endpoint first,
/// for when its secret was lost and a new one is needed
pub async fn webhook(st: &Stripe, url: &str, fresh: bool) -> Result<(String, Option<String>)> {
    let mut form = Form::new();
    for (i, e) in WEBHOOK_EVENTS.iter().enumerate() {
        form.push(format!("enabled_events[{i}]"), e);
    }
    let existing = st.list_all("/v1/webhook_endpoints", &Form::new()).await?;
    if let Some(ep) = existing.iter().find(|e| s(&e["url"]) == url) {
        let id = s(&ep["id"]);
        if !fresh {
            st.post(&format!("/v1/webhook_endpoints/{id}"), &form).await?;
            return Ok((id, None));
        }
        st.delete(&format!("/v1/webhook_endpoints/{id}")).await?;
    }
    let ep = st.post("/v1/webhook_endpoints", &form.set("url", url).set("description", "pricelab billing")).await?;
    Ok((s(&ep["id"]), ep["secret"].as_str().map(String::from)))
}

/// a visitor's own sandbox bills them, so its events must reach this server too: one endpoint in
/// their sandbox at `{base}/api/stripe/webhook/{ws}`, its secret kept in the workspace store
pub async fn workspace_webhook(st: &Stripe, db: &Db, base: &str, ws: &str) -> Result<()> {
    if !base.starts_with("https://") {
        return Ok(());
    }
    let base = base.trim_end_matches('/');
    // the url names the workspace by its handle: the id is a credential and must not sit in Stripe
    let url = format!("{base}/api/stripe/webhook/{}", crate::platform::handle(ws));
    let st = st.why("Listen for this sandbox's payments to pricelab");
    // an endpoint made before handles names the id: remove it, and take a fresh secret for the new one
    let old = format!("{base}/api/stripe/webhook/{ws}");
    let mut replaced = false;
    for ep in st.list_all("/v1/webhook_endpoints", &Form::new()).await? {
        if s(&ep["url"]) == old {
            st.delete(&format!("/v1/webhook_endpoints/{}", s(&ep["id"]))).await?;
            replaced = true;
        }
    }
    let have = db.get::<String>("share_webhook_secret")?.is_some() && !replaced;
    let (_, secret) = webhook(&st, &url, !have).await?;
    if let Some(w) = secret {
        db.put("share_webhook_secret", &w)?;
    }
    Ok(())
}
