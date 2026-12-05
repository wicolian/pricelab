//! crash test: before a pricing change goes out, six simulated customers live through
//! three months of billing on stripe test clocks, three customers per clock. pricelab
//! writes down what each invoice should be, then compares it with what stripe really
//! billed, and flags every invoice that differs: a trial that converts at the wrong
//! amount, a proration that does not add up, a renewal that stays on the old price.
//!
//! the plan amounts come from the account's own monthly prices; the simulated customers
//! use copies of them on a separate "crash test" product, so the real catalog is not
//! touched. the clocks are deleted at the end (stripe deletes their customers with them),
//! and every run sends one event to pricelab's per run meter.

use crate::{
    seed,
    stripe::{i, s, Form, Stripe},
};
use anyhow::{anyhow, Context, Result};
use futures::future::try_join_all;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

pub const RUN_EVENT: &str = "pricelab_crash_test_runs";
pub const RUN_PRICE_KEY: &str = "pricelab_crash_run_v1";
pub const RUN_PRICE_CENTS: i64 = 100;
const CLOCK_NAME: &str = "pricelab crash test";
const PRODUCT_KEY: &str = "pricelab_crash";
const DAY: i64 = 86_400;
/// stripe rounds each proration line on its own, so two lines can be one cent off each
const TOLERANCE: i64 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Check {
    pub label: String,
    pub expected_cents: i64,
    pub actual_cents: Option<i64>,
    pub ok: bool,
    pub invoice: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Case {
    pub id: String,
    pub title: String,
    /// what the owner did, in a sentence
    pub action: String,
    /// why the result matters when it is flagged
    pub risk: String,
    pub checks: Vec<Check>,
    pub ok: bool,
    /// one line on what went wrong, empty when it passed
    pub finding: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Run {
    pub status: String,
    pub step: String,
    pub started_at: i64,
    pub finished_at: i64,
    /// the plan amounts the run used: (name, cents)
    pub plans: Vec<(String, i64)>,
    pub cases: Vec<Case>,
    pub clocks: usize,
    pub customers: usize,
    pub flagged: usize,
    /// the per run meter event, or why none was sent
    pub metered: Option<String>,
    pub error: Option<String>,
}

pub type Shared = Arc<Mutex<Run>>;

fn step(state: &Shared, text: &str) {
    state.lock().unwrap().step = text.into();
}

fn money(c: i64) -> String {
    if c % 100 == 0 {
        format!("${}", c / 100)
    } else {
        format!("${:.2}", c as f64 / 100.0)
    }
}

fn add_months(ts: i64, n: u32) -> i64 {
    chrono::DateTime::from_timestamp(ts, 0)
        .and_then(|d| d.checked_add_months(chrono::Months::new(n)))
        .map(|d| d.timestamp())
        .unwrap_or(ts + n as i64 * 30 * DAY)
}

/// the two plan amounts to test with: the account's two cheapest monthly prices, or two
/// plain amounts when the account has fewer
pub async fn plan_amounts(st: &Stripe) -> Result<Vec<(String, i64)>> {
    let prices = st
        .list_all("/v1/prices", &Form::new().set("active", "true").set("type", "recurring").set("expand[]", "data.product"))
        .await?;
    let mut found: Vec<(String, i64)> = prices
        .iter()
        .filter(|p| {
            p["recurring"]["interval"].as_str() == Some("month")
                && p["recurring"]["interval_count"].as_i64().unwrap_or(1) == 1
                && p["recurring"]["usage_type"].as_str() == Some("licensed")
                && p["currency"].as_str() == Some("usd")
                && i(&p["unit_amount"]) >= 500
                && p["product"]["metadata"]["pricelab_role"].is_null()
                && p["product"]["metadata"][PRODUCT_KEY].is_null()
        })
        .map(|p| {
            let name = p["product"]["name"].as_str().unwrap_or("Plan").to_string();
            (name, i(&p["unit_amount"]))
        })
        .collect();
    found.sort_by_key(|(_, c)| *c);
    found.dedup_by_key(|(_, c)| *c);
    if found.len() < 2 {
        return Ok(vec![("Starter".into(), 4_900), ("Pro".into(), 14_900)]);
    }
    let low = found[0].clone();
    let high = found.iter().find(|(_, c)| *c > low.1).cloned().unwrap_or(("Pro".into(), low.1 * 3));
    Ok(vec![low, high])
}

/// the copies of the plan amounts on the crash test product, made once and reused
async fn crash_price(st: &Stripe, product: &str, cents: i64) -> Result<String> {
    let key = format!("{PRODUCT_KEY}_{cents}");
    let v = st.get("/v1/prices", &Form::new().set("lookup_keys[0]", &key)).await?;
    if let Some(p) = v["data"].get(0) {
        return Ok(s(&p["id"]));
    }
    let p = st
        .post_idem(
            "/v1/prices",
            &Form::new()
                .set("product", product)
                .set("currency", "usd")
                .set("unit_amount", cents)
                .set("recurring[interval]", "month")
                .set("lookup_key", &key)
                .set("metadata[pricelab_crash]", "1"),
            &format!("pricelab-crash-price-{cents}-v1"),
        )
        .await?;
    Ok(s(&p["id"]))
}

async fn crash_product(st: &Stripe) -> Result<String> {
    let found = st.get("/v1/products/search", &Form::new().set("query", format!("metadata['{PRODUCT_KEY}']:'1'"))).await;
    if let Ok(v) = found {
        if let Some(p) = v["data"].get(0) {
            return Ok(s(&p["id"]));
        }
    }
    let p = st
        .post_idem(
            "/v1/products",
            &Form::new()
                .set("name", "pricelab crash test")
                .set("description", "Copies of your plan amounts for simulated customers. Not sold to anyone.")
                .set(format!("metadata[{PRODUCT_KEY}]"), "1"),
            "pricelab-crash-product-v1",
        )
        .await?;
    Ok(s(&p["id"]))
}

async fn customer(st: &Stripe, clock: &str, name: &str) -> Result<String> {
    let c = st
        .post(
            "/v1/customers",
            &Form::new()
                .set("name", name)
                .set("test_clock", clock)
                .set("address[line1]", "1 Test Street")
                .set("address[city]", "Austin")
                .set("address[postal_code]", "78701")
                .set("address[country]", "US")
                .set("payment_method", "pm_card_visa")
                .set("invoice_settings[default_payment_method]", "pm_card_visa")
                .set("metadata[pricelab_crash]", "1"),
        )
        .await?;
    Ok(s(&c["id"]))
}

async fn subscribe(st: &Stripe, cust: &str, price: &str, extra: Form) -> Result<serde_json::Value> {
    let mut f = extra;
    f.push("customer", cust);
    f.push("items[0][price]", price);
    f.push("metadata[pricelab_crash]", "1");
    f.push("off_session", "true");
    st.post("/v1/subscriptions", &f).await
}

/// every invoice a customer got, oldest first: (id, total, status)
async fn invoices(st: &Stripe, cust: &str) -> Result<Vec<(String, i64, String)>> {
    let mut v = st.list_all("/v1/invoices", &Form::new().set("customer", cust)).await?;
    v.sort_by_key(|x| (i(&x["created"]), i(&x["period_end"])));
    Ok(v.iter().map(|x| (s(&x["id"]), i(&x["total"]), s(&x["status"]))).collect())
}

/// delete earlier crash test clocks; stripe deletes their customers and subscriptions too
pub async fn wipe(st: &Stripe) -> Result<usize> {
    let mut n = 0;
    for c in st.list_all("/v1/test_helpers/test_clocks", &Form::new()).await? {
        if s(&c["name"]).starts_with(CLOCK_NAME) {
            st.delete(&format!("/v1/test_helpers/test_clocks/{}", s(&c["id"]))).await?;
            n += 1;
        }
    }
    Ok(n)
}

struct Planned {
    case: Case,
    customer: String,
    subscription: String,
}

fn check(label: &str, expected: i64) -> Check {
    Check { label: label.into(), expected_cents: expected, ..Default::default() }
}

/// what an invoice should be after a mid-cycle switch from `old` to `new` at `at`,
/// in a period from `start` to `end`: the new price for the next month, plus the unused
/// part of the old price credited and the rest of the new price charged
pub fn upgrade_invoice(old: i64, new: i64, start: i64, end: i64, at: i64) -> i64 {
    let left = (end - at) as f64 / (end - start) as f64;
    new + (new as f64 * left).round() as i64 - (old as f64 * left).round() as i64
}

pub async fn run(st: Stripe, state: Shared) -> Result<Run> {
    let st = st.why("Crash test: simulated customers on test clocks, three months of invoices");
    if st.is_live() {
        return Err(anyhow!("A crash test runs only in a sandbox"));
    }
    step(&state, "Cleaning up the last run");
    wipe(&st).await?;

    step(&state, "Reading your plan prices");
    let plans = plan_amounts(&st).await?;
    let (a_name, a) = plans[0].clone();
    let (b_name, b) = plans[1].clone();
    // the price rise a careless change would make: 20%, rounded to a dollar
    let a2 = ((a as f64 * 1.2) / 100.0).round() as i64 * 100;
    state.lock().unwrap().plans = plans.clone();

    let product = crash_product(&st).await?;
    let (pa, pb, pa2) = futures::try_join!(crash_price(&st, &product, a), crash_price(&st, &product, b), crash_price(&st, &product, a2))?;
    let coupon = st
        .post_idem(
            "/v1/coupons",
            &Form::new().set("percent_off", 20).set("duration", "once").set("name", "20% off the first month").set("metadata[pricelab_crash]", "1"),
            "pricelab-crash-coupon-20-once-v1",
        )
        .await
        .map(|c| s(&c["id"]))
        .context("make the 20% coupon")?;

    step(&state, "Starting two test clocks");
    let now = chrono::Utc::now().timestamp() / 60 * 60;
    let mut clocks = vec![];
    for n in 1..=2 {
        let c = st
            .post(
                "/v1/test_helpers/test_clocks",
                &Form::new().set("frozen_time", now).set("name", format!("{CLOCK_NAME} {n}, {}", chrono::Utc::now().format("%d %b %H:%M"))),
            )
            .await?;
        clocks.push(s(&c["id"]));
    }
    let t0 = now;
    let (m1, m2, m3) = (add_months(t0, 1), add_months(t0, 2), add_months(t0, 3));
    let day15 = t0 + 15 * DAY;

    step(&state, "Signing up six simulated customers");
    let names = ["Trial Tess", "Upgrade Uma", "List price Lee", "Scheduled Sam", "Coupon Cara", "Cancel Cal"];
    let custs = try_join_all(names.iter().enumerate().map(|(n, name)| customer(&st, &clocks[n / 3], name))).await?;

    let trial = subscribe(&st, &custs[0], &pa, Form::new().set("trial_period_days", 14)).await?;
    let upgrade = subscribe(&st, &custs[1], &pa, Form::new()).await?;
    let list = subscribe(&st, &custs[2], &pa, Form::new()).await?;
    let sched = subscribe(&st, &custs[3], &pa, Form::new()).await?;
    let coupon_sub = subscribe(&st, &custs[4], &pa, Form::new().set("discounts[0][coupon]", &coupon)).await?;
    let cancel = subscribe(&st, &custs[5], &pa, Form::new()).await?;

    let trial_end = i(&trial["trial_end"]);
    let mut planned = vec![
        Planned {
            customer: custs[0].clone(),
            subscription: s(&trial["id"]),
            case: Case {
                id: "trial".into(),
                title: format!("Free trial converts to {a_name}"),
                action: format!("Signs up with a 14 day trial on {a_name} ({}).", money(a)),
                risk: "A trial that converts at the wrong amount, or not at all, is a lost or angry customer on day 15.".into(),
                checks: vec![
                    check("Trial starts, nothing to pay", 0),
                    check("Trial ends, first paid month", a),
                    check("Renewal", a),
                    check("Renewal", a),
                ],
                ..Default::default()
            },
        },
        Planned {
            customer: custs[1].clone(),
            subscription: s(&upgrade["id"]),
            case: Case {
                id: "proration".into(),
                title: format!("Upgrade to {b_name} on day 15"),
                action: format!("Starts on {a_name} ({}), moves to {b_name} ({}) halfway through the month.", money(a), money(b)),
                risk: "A proration that does not add up shows on the invoice, and that is when customers dispute.".into(),
                checks: vec![check("First month", a), check("Renewal on the new plan, with the half month made up", 0), check("Renewal", b), check("Renewal", b)],
                ..Default::default()
            },
        },
        Planned {
            customer: custs[2].clone(),
            subscription: s(&list["id"]),
            case: Case {
                id: "list_price".into(),
                title: format!("List price raised to {}", money(a2)),
                action: format!("On day 15 the {a_name} price goes from {} to {} by changing the product's default price.", money(a), money(a2)),
                risk: "Changing a price in Stripe does not move existing subscriptions. Customers keep renewing at the old price and the rise never arrives.".into(),
                checks: vec![check("First month", a), check("Renewal at the new price", a2), check("Renewal", a2), check("Renewal", a2)],
                ..Default::default()
            },
        },
        Planned {
            customer: custs[3].clone(),
            subscription: s(&sched["id"]),
            case: Case {
                id: "schedule".into(),
                title: format!("Price rise to {} with a schedule", money(a2)),
                action: format!("On day 15 a subscription schedule moves the customer to {} at the next renewal. This is how pricelab switches.", money(a2)),
                risk: "The schedule must finish the paid month on the old price and start the new one at renewal.".into(),
                checks: vec![check("First month", a), check("Renewal at the new price", a2), check("Renewal", a2), check("Renewal", a2)],
                ..Default::default()
            },
        },
        Planned {
            customer: custs[4].clone(),
            subscription: s(&coupon_sub["id"]),
            case: Case {
                id: "coupon".into(),
                title: "20% off the first month".into(),
                action: format!("Signs up to {a_name} with a 20% coupon for one month."),
                risk: "A one time discount that keeps going loses revenue every month.".into(),
                checks: vec![
                    check("First month, 20% off", a - (a as f64 * 0.2).round() as i64),
                    check("Renewal at full price", a),
                    check("Renewal", a),
                    check("Renewal", a),
                ],
                ..Default::default()
            },
        },
        Planned {
            customer: custs[5].clone(),
            subscription: s(&cancel["id"]),
            case: Case {
                id: "cancel".into(),
                title: "Cancels on day 15".into(),
                action: format!("Pays for {a_name}, then cancels at the end of the period on day 15."),
                risk: "A cancelled customer who is charged again is a refund and a chargeback.".into(),
                checks: vec![check("First month", a)],
                ..Default::default()
            },
        },
    ];
    // a trial that ends later than expected would move every check; say so plainly
    if trial_end != t0 + 14 * DAY && trial_end > 0 {
        planned[0].case.finding = format!("The trial ends on day {}, not day 14", (trial_end - t0) / DAY);
    }
    {
        let mut r = state.lock().unwrap();
        r.clocks = clocks.len();
        r.customers = custs.len();
    }

    step(&state, "Moving the clocks to day 15");
    try_join_all(clocks.iter().map(|c| seed::advance(&st, c, day15))).await?;

    step(&state, "Day 15: upgrade, price change, schedule and cancel");
    // upgrade with proration, at a known time so the expected amount can be worked out
    let item = upgrade["items"]["data"][0]["id"].as_str().unwrap_or_default().to_string();
    st.post(
        &format!("/v1/subscriptions/{}", s(&upgrade["id"])),
        &Form::new()
            .set("items[0][id]", &item)
            .set("items[0][price]", &pb)
            .set("proration_behavior", "create_prorations")
            .set("proration_date", day15),
    )
    .await?;
    let period_start = i(&upgrade["current_period_start"]).max(i(&upgrade["items"]["data"][0]["current_period_start"]));
    let period_end = i(&upgrade["current_period_end"]).max(i(&upgrade["items"]["data"][0]["current_period_end"]));
    let (ps, pe) = if period_start > 0 && period_end > period_start { (period_start, period_end) } else { (t0, m1) };
    planned[1].case.checks[1].expected_cents = upgrade_invoice(a, b, ps, pe, day15);

    // the careless way: a new default price on the product. existing subscriptions do not move
    st.post(&format!("/v1/products/{product}"), &Form::new().set("default_price", &pa2)).await?;

    // the careful way: a schedule that starts the new price at renewal
    let schedule = st.post("/v1/subscription_schedules", &Form::new().set("from_subscription", s(&sched["id"]))).await?;
    let phase0 = &schedule["phases"][0];
    st.post(
        &format!("/v1/subscription_schedules/{}", s(&schedule["id"])),
        &Form::new()
            .set("end_behavior", "release")
            .set("phases[0][items][0][price]", &pa)
            .set("phases[0][start_date]", i(&phase0["start_date"]))
            .set("phases[0][end_date]", i(&phase0["end_date"]))
            .set("phases[1][items][0][price]", &pa2)
            .set("phases[1][duration][interval]", "month")
            .set("phases[1][duration][interval_count]", 3)
            .set("proration_behavior", "none"),
    )
    .await
    .context("schedule the price rise")?;

    st.post(&format!("/v1/subscriptions/{}", s(&cancel["id"])), &Form::new().set("cancel_at_period_end", "true")).await?;

    // month by month, so no subscription skips a renewal in one jump
    for (n, to) in [m1, m2, m3].iter().enumerate() {
        step(&state, &format!("Moving the clocks to month {}", n + 1));
        try_join_all(clocks.iter().map(|c| seed::advance(&st, c, to + 2 * 3600))).await?;
    }

    step(&state, "Comparing every invoice with the plan");
    let got = try_join_all(planned.iter().map(|p| invoices(&st, &p.customer))).await?;
    let mut cases = vec![];
    for (mut p, inv) in planned.into_iter().zip(got) {
        for (n, c) in p.case.checks.iter_mut().enumerate() {
            if let Some((id, total, status)) = inv.get(n) {
                c.actual_cents = Some(*total);
                c.invoice = Some(id.clone());
                c.status = Some(status.clone());
                c.ok = (total - c.expected_cents).abs() <= TOLERANCE;
            }
        }
        let extra = inv.len().saturating_sub(p.case.checks.len());
        let wrong: Vec<&Check> = p.case.checks.iter().filter(|c| !c.ok).collect();
        p.case.ok = wrong.is_empty() && extra == 0 && p.case.finding.is_empty();
        if p.case.finding.is_empty() {
            if let Some(c) = wrong.first() {
                p.case.finding = match c.actual_cents {
                    Some(v) if p.case.id == "list_price" && v == a => format!("Renewed at the old price {}, the plan says {}", money(v), money(c.expected_cents)),
                    Some(v) => format!("{}: billed {}, the plan says {}", c.label, money(v), money(c.expected_cents)),
                    None => format!("{}: no invoice, the plan says {}", c.label, money(c.expected_cents)),
                };
            } else if extra > 0 {
                p.case.finding = format!("{extra} invoice{} more than the plan", if extra == 1 { "" } else { "s" });
            }
        }
        let _ = p.subscription;
        cases.push(p.case);
    }

    step(&state, "Deleting the test clocks");
    // the results are kept here; the simulated customers go with their clocks
    for c in &clocks {
        let _ = st.delete(&format!("/v1/test_helpers/test_clocks/{c}")).await;
    }

    let flagged = cases.iter().filter(|c| !c.ok).count();
    let mut r = state.lock().unwrap();
    r.cases = cases;
    r.flagged = flagged;
    r.status = "done".into();
    r.step = String::new();
    r.finished_at = chrono::Utc::now().timestamp();
    Ok(r.clone())
}

/// pricelab's per run meter and its price in pricelab's own account, made once
pub async fn run_catalog(st: &Stripe) -> Result<(String, String)> {
    let st = &st.why("pricelab billing: the crash test meter and its per run price");
    let meters = st.list_all("/v1/billing/meters", &Form::new()).await?;
    let meter = match meters.iter().find(|m| m["event_name"].as_str() == Some(RUN_EVENT)) {
        Some(m) => s(&m["id"]),
        None => s(&st
            .post_idem(
                "/v1/billing/meters",
                &Form::new()
                    .set("display_name", "Crash test runs")
                    .set("event_name", RUN_EVENT)
                    .set("default_aggregation[formula]", "count")
                    .set("customer_mapping[type]", "by_id")
                    .set("customer_mapping[event_payload_key]", "stripe_customer_id"),
                "pricelab-crash-meter-v1",
            )
            .await?["id"]),
    };
    let found = st.get("/v1/prices", &Form::new().set("lookup_keys[0]", RUN_PRICE_KEY)).await?;
    let price = match found["data"].get(0) {
        Some(p) => s(&p["id"]),
        None => {
            let prod = st
                .post_idem(
                    "/v1/products",
                    &Form::new().set("name", "pricelab crash test").set("description", "$1 per crash test run.").set("metadata[pricelab_role]", "self"),
                    "pricelab-crash-run-product-v1",
                )
                .await?;
            s(&st
                .post_idem(
                    "/v1/prices",
                    &Form::new()
                        .set("product", s(&prod["id"]))
                        .set("currency", "usd")
                        .set("unit_amount", RUN_PRICE_CENTS)
                        .set("recurring[interval]", "month")
                        .set("recurring[usage_type]", "metered")
                        .set("recurring[meter]", &meter)
                        .set("lookup_key", RUN_PRICE_KEY)
                        .set("nickname", "$1 per crash test run")
                        .set("metadata[pricelab_role]", "self"),
                    "pricelab-crash-run-price-v1",
                )
                .await?["id"])
        }
    };
    Ok((meter, price))
}

/// one meter event for one run, on the workspace's pricelab billing customer
pub async fn meter_run(st: &Stripe, customer: &str, run_id: &str) -> Result<String> {
    let st = st.why("pricelab billing: one crash test run");
    run_catalog(&st).await?;
    let v = st
        .post_idem(
            "/v1/billing/meter_events",
            &Form::new()
                .set("event_name", RUN_EVENT)
                .set("payload[stripe_customer_id]", customer)
                .set("payload[value]", 1)
                .set("identifier", run_id),
            run_id,
        )
        .await?;
    Ok(s(&v["identifier"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_upgrade_halfway_charges_the_new_month_plus_half_the_difference() {
        let start = 1_796_000_000;
        let end = start + 30 * DAY;
        // $49 to $149 at the half: $149 for next month, minus $24.50 unused, plus $74.50
        assert_eq!(upgrade_invoice(4_900, 14_900, start, end, start + 15 * DAY), 14_900 + 7_450 - 2_450);
        // no time left: just the new price
        assert_eq!(upgrade_invoice(4_900, 14_900, start, end, end), 14_900);
    }
}
