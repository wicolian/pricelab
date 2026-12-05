//! safe switch. one click creates the products, prices and meters in stripe,
//! then moves the chosen subscribers with a subscription schedule: they finish
//! the month they already paid for, and the new prices start at renewal.
//! to show the first bill before anyone gets it, a twin of one moved customer
//! runs a month ahead on a test clock with that customer's real usage.

use crate::{
    config::Config,
    metronome::Metronome,
    pricing::{Kind, PricingModel, Proposals},
    replay::{self, price_form, Replay},
    seed,
    stripe::{i, s, Form, Stripe},
    sync::Snapshot,
};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Step {
    pub at: i64,
    pub label: String,
    pub detail: String,
    pub object: Option<String>,
    pub url: Option<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FirstBill {
    pub source_customer: String,
    pub source_name: String,
    pub twin_customer: String,
    pub test_clock: String,
    pub invoice_id: String,
    pub hosted_invoice_url: Option<String>,
    pub total_cents: i64,
    pub status: String,
    pub lines: Vec<(String, i64, i64)>,
    pub old_bill_cents: i64,
    pub cost_cents: i64,
    pub uncapped_cents: i64,
    pub ramp_credit_cents: i64,
    pub period_start: i64,
    pub period_end: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Run {
    pub id: String,
    pub status: String,
    pub model_id: String,
    pub model_name: String,
    pub customers: Vec<String>,
    pub started_at: i64,
    pub finished_at: i64,
    pub steps: Vec<Step>,
    pub prices: Vec<(String, String)>,
    pub schedules: Vec<(String, String, i64)>,
    pub meters: Vec<String>,
    pub first_bill: Option<FirstBill>,
    /// (customer, name, old monthly, projected monthly, capped monthly, credit grant id)
    pub ramps: Vec<(String, String, i64, i64, i64, String)>,
    pub metronome: Option<Value>,
    pub projection: Option<(i64, i64, f64, usize)>,
    pub baseline: Option<(i64, i64, f64, usize)>,
    pub error: Option<String>,
}

pub type Shared = Arc<Mutex<Run>>;

#[derive(Debug, Clone, Serialize)]
pub struct BoundSchedule {
    pub at: i64,
    pub phase_start: i64,
}

fn log(state: &Shared, label: &str, detail: String, object: Option<String>, url: Option<String>) {
    let mut r = state.lock().unwrap();
    r.steps.push(Step { at: chrono::Utc::now().timestamp(), label: label.into(), detail, object, url, ok: true });
}

/// Stripe's read-only meter lookup can be completed before a confirmed switch is dispatched.
pub(crate) enum CreditsMeter {
    NotNeeded,
    Missing,
    Existing(Value),
}

impl CreditsMeter {
    pub(crate) async fn read(st: &Stripe, cfg: &Config, model: &PricingModel) -> Result<Self> {
        let needs_credits = model.tiers.iter().flat_map(|t| &t.components).any(|c| c.source.as_deref() == Some("credits"));
        if !needs_credits {
            return Ok(Self::NotNeeded);
        }
        let event = format!("{}credits", cfg.meter_prefix());
        let meters = st.why("Switch: find the credits meter").list_all("/v1/billing/meters", &Form::new()).await?;
        Ok(meters.into_iter().find(|m| m["event_name"].as_str() == Some(event.as_str()))
            .map_or(Self::Missing, Self::Existing))
    }
}

pub(crate) async fn run(
    st: Stripe,
    cfg: Config,
    metronome: Option<Metronome>,
    snap: Snapshot,
    proposals: Proposals,
    replay: Option<Replay>,
    model_id: String,
    chosen: Vec<String>,
    state: Shared,
    bound_schedule: Option<BTreeMap<String, BoundSchedule>>,
    credits_meter: Option<CreditsMeter>,
) -> Result<()> {
    let st = st.why("Switch: products, prices and meters for the new pricing");
    let metronome = metronome.map(|m| m.why("Switch: Metronome rate card for contract deals"));
    let model = proposals
        .models
        .iter()
        .find(|m| m.id == model_id)
        .cloned()
        .ok_or_else(|| anyhow!("Unknown model {model_id}"))?;
    // a tier priced by an engine price book has no Stripe prices made for it yet: switching it
    // would move customers onto nothing. pricelab's own drafts never set one
    if let Some(t) = model.tiers.iter().find(|t| t.engine.is_some()) {
        anyhow::bail!("{} ({}) is an engine price book; switching one in Stripe is not built yet, so nothing was changed", t.name, model.name);
    }
    let run_id = state.lock().unwrap().id.clone();
    let meta = cfg.scope_meta();
    let with_meta = |mut f: Form| {
        for (k, v) in &meta {
            f.push(format!("metadata[{k}]"), v);
        }
        f.push("metadata[pricelab_model]", &model.id);
        f.push("metadata[pricelab_run]", &run_id);
        f
    };

    // meters: reuse the ones the business already reports, create new ones when the unit is new
    let mut meter_ids: BTreeMap<String, String> =
        snap.meters.iter().map(|m| (m.event_name.clone(), m.id.clone())).collect();
    let credits_meter = match credits_meter {
        Some(meter) => meter,
        None => CreditsMeter::read(&st, &cfg, &model).await?,
    };
    let credits_event = format!("{}credits", cfg.meter_prefix());
    let credits_id = match credits_meter {
        CreditsMeter::NotNeeded => None,
        CreditsMeter::Existing(m) => {
            // a demo reset turns this meter off; a new switch turns it back on
            if m["status"].as_str() == Some("inactive") {
                let path = format!("/v1/billing/meters/{}/reactivate", s(&m["id"]));
                if bound_schedule.is_some() {
                    st.post_idem(&path, &Form::new(), &format!("{run_id}-meter-reactivate")).await?;
                } else {
                    st.post(&path, &Form::new()).await?;
                }
            }
            log(&state, "meter", format!("Reusing meter {credits_event}"), Some(s(&m["id"])), None);
            Some(s(&m["id"]))
        }
        CreditsMeter::Missing => {
            let m = st
                .post_idem(
                    "/v1/billing/meters",
                    &Form::new()
                        .set("display_name", "Credits")
                        .set("event_name", &credits_event)
                        .set("default_aggregation[formula]", "sum")
                        .set("customer_mapping[type]", "by_id")
                        .set("customer_mapping[event_payload_key]", "stripe_customer_id")
                        .set("value_settings[event_payload_key]", "value"),
                    &format!("{run_id}-meter"),
                )
                .await?;
            log(&state, "meter", format!("Created billing meter {credits_event}"), Some(s(&m["id"])), Some(st.dashboard_url("billing/meters")));
            Some(s(&m["id"]))
        }
    };
    if let Some(id) = credits_id {
        meter_ids.insert("credits".into(), id.clone());
        state.lock().unwrap().meters.push(id);
    }

    // products and prices, one product per tier
    let mut live: BTreeMap<String, String> = BTreeMap::new(); // "plan|comp" -> price id
    for tier in &model.tiers {
        if !snap.customers.iter().any(|c| chosen.contains(&c.id) && c.plan == tier.plan) {
            continue;
        }
        let product = st
            .post_idem(
                "/v1/products",
                &with_meta(Form::new().set("name", &tier.name).set("description", &model.headline)),
                &format!("{run_id}-prod-{}", tier.plan),
            )
            .await?;
        let pid = s(&product["id"]);
        log(&state, "product", format!("Created product \"{}\"", tier.name), Some(pid.clone()), Some(st.dashboard_url(&format!("products/{pid}"))));
        for c in &tier.components {
            let mut f = with_meta(price_form(c, "usd").set("product", &pid).set("nickname", &c.label));
            if c.kind == Kind::Usage {
                let src = c.source.clone().unwrap_or_default();
                let meter = meter_ids.get(&src).ok_or_else(|| anyhow!("No meter for {src}"))?;
                f.push("recurring[usage_type]", "metered");
                f.push("recurring[meter]", meter);
            }
            let price = st
                .post_idem("/v1/prices", &f, &format!("{run_id}-price-{}-{}", tier.plan, c.key))
                .await
                .with_context(|| format!("Price {}", c.label))?;
            let id = s(&price["id"]);
            log(&state, "price", describe(c), Some(id.clone()), Some(st.dashboard_url(&format!("prices/{id}"))));
            live.insert(format!("{}|{}", tier.plan, c.key), id.clone());
            state.lock().unwrap().prices.push((c.label.clone(), id));
        }
    }

    // move subscribers with a schedule: current phase to period end, new prices after
    for c in snap.customers.iter().filter(|c| chosen.contains(&c.id)) {
        let (Some(sub_id), Some(tier)) = (&c.subscription_id, model.tier_for(&c.plan)) else { continue };
        if c.items > 1 {
            log(&state, "skipped", format!("{} has {} items on the subscription, move it by hand", c.name, c.items), None, None);
            continue;
        }
        let Some(new_prices) = tier
            .components
            .iter()
            .map(|comp| live.get(&format!("{}|{}", tier.plan, comp.key)).cloned())
            .collect::<Option<Vec<String>>>()
        else {
            log(&state, "skipped", format!("{}: No new prices for plan {}", c.name, c.plan), None, None);
            continue;
        };
        let st = st.why(format!("Switch: move {} at renewal, no mid-month change", c.name));
        let bound = bound_schedule.as_ref().and_then(|schedule| schedule.get(&c.id));
        let sched = match &c.schedule_id {
            Some(id) if bound.is_some() => serde_json::json!({"id": id}),
            Some(id) => st.get(&format!("/v1/subscription_schedules/{id}"), &Form::new()).await?,
            None => {
                st.post_idem(
                    "/v1/subscription_schedules",
                    &Form::new().set("from_subscription", sub_id),
                    &format!("{run_id}-sched-{}", c.id),
                )
                .await?
            }
        };
        let sched_id = s(&sched["id"]);
        // guardrail: the new price waits for the first renewal at least 30 days away
        let today = chrono::Utc::now().timestamp().clamp(c.period_end - 31 * 86_400, c.period_end);
        let at = bound.map_or_else(|| crate::guard::switch_at(c.period_end, today), |s| s.at);
        let phase_start = bound.map_or_else(
            || sched["current_phase"]["start_date"].as_i64()
                .or(sched["phases"][0]["start_date"].as_i64())
                .unwrap_or(c.period_end - 30 * 86_400),
            |s| s.phase_start,
        );
        let mut f = Form::new()
            .set("end_behavior", "release")
            .set("phases[0][items][0][price]", &c.price_id)
            .set("phases[0][items][0][quantity]", c.quantity.max(1))
            .set("phases[0][start_date]", phase_start)
            .set("phases[0][end_date]", at)
            .set("phases[1][duration][interval]", "month")
            .set("phases[1][duration][interval_count]", 1)
            .set("phases[1][proration_behavior]", "none")
            .set("phases[1][metadata][pricelab_model]", &model.id)
            .set("phases[1][metadata][pricelab_run]", &run_id);
        if let Some(coupon) = &c.discount_coupon {
            f.push("phases[0][discounts][0][coupon]", coupon);
            f.push("phases[1][discounts][0][coupon]", coupon);
        }
        for (n, comp) in tier.components.iter().enumerate() {
            f.push(format!("phases[1][items][{n}][price]"), &new_prices[n]);
            match comp.kind {
                Kind::Flat => f.push(format!("phases[1][items][{n}][quantity]"), 1),
                Kind::PerSeat => f.push(format!("phases[1][items][{n}][quantity]"), c.seats.max(1)),
                Kind::Usage => {}
            }
        }
        st.post_idem(&format!("/v1/subscription_schedules/{sched_id}"), &f, &format!("{run_id}-phase-{}", c.id))
            .await
            .with_context(|| format!("Schedule for {}", c.name))?;
        log(
            &state,
            "schedule",
            format!(
                "{} moves to \"{}\" on {}, after 30 days notice",
                c.name,
                tier.name,
                chrono::DateTime::from_timestamp(at, 0).map(|d| d.format("%-d %b").to_string()).unwrap_or_default()
            ),
            Some(sched_id.clone()),
            Some(st.dashboard_url(&format!("subscription_schedules/{sched_id}"))),
        );
        state.lock().unwrap().schedules.push((c.id.clone(), sched_id, at));
        if let Some((old, projected, cap)) = ramp_for(replay.as_ref(), &model.id, c) {
            let usage_prices: Vec<String> = tier
                .components
                .iter()
                .zip(&new_prices)
                .filter(|(x, _)| x.kind == Kind::Usage)
                .map(|(_, p)| p.clone())
                .collect();
            let grant = ramp_grant(&st, &c.id, projected - cap, &usage_prices, Some(at), &format!("{run_id}-ramp-{}", c.id)).await?;
            log(
                &state,
                "guard rail",
                format!("{}: first bill capped at ${:.0} instead of ${:.0} (was ${:.0})", c.name, cap as f64 / 100.0, projected as f64 / 100.0, old as f64 / 100.0),
                Some(grant.clone()),
                Some(st.dashboard_url(&format!("customers/{}", c.id))),
            );
            state.lock().unwrap().ramps.push((c.id.clone(), c.name.clone(), old, projected, cap, grant));
        }
    }

    // metronome mirror for contract deals
    if let Some(m) = &metronome {
        let rates: Vec<(String, String, f64)> = model
            .tiers
            .iter()
            .find(|t| t.plan == "team")
            .or(model.tiers.first())
            .map(|t| {
                t.components
                    .iter()
                    .filter(|c| c.kind == Kind::Usage)
                    .map(|c| {
                        let ev = if c.source.as_deref() == Some("credits") { credits_event.clone() } else { c.source.clone().unwrap_or_default() };
                        (format!("{} ({})", c.label, model.name), ev, c.unit_cents)
                    })
                    .collect()
            })
            .unwrap_or_default();
        match m.create_outcome_rate_card(&format!("{} rate card ({})", model.name, &run_id[..8]), &rates).await {
            Ok(v) => {
                log(&state, "metronome", format!("Rate card for contract deals: {}", v["rate_card_id"].as_str().unwrap_or("")), v["rate_card_id"].as_str().map(String::from), None);
                state.lock().unwrap().metronome = Some(v);
            }
            Err(e) => log(&state, "metronome", format!("Skipped: {e:#}"), None, None),
        }
    }

    // projected margin, using the replay numbers for the moved customers
    if let Some(r) = &replay {
        let p = replay::projection(r, &model.id, &chosen);
        let b = replay::projection(r, &model.id, &[]);
        let mut s = state.lock().unwrap();
        s.projection = Some(p);
        s.baseline = Some(b);
    }

    // first bill on a test clock
    let source = snap
        .customers
        .iter()
        .filter(|c| chosen.contains(&c.id) && c.subscription_id.is_some() && c.items <= 1)
        .min_by_key(|c| c.months.iter().map(|m| m.billed_cents - m.cost_micros / 10_000).sum::<i64>())
        .cloned();
    if let Some(src) = source {
        let ramp = ramp_for(replay.as_ref(), &model.id, &src);
        match first_bill(&st, &model, &live, &meter_ids, &credits_event, &src, &run_id, ramp, &state).await {
            Ok(fb) => state.lock().unwrap().first_bill = Some(fb),
            Err(e) => log(&state, "test clock", format!("first bill failed: {e:#}"), None, None),
        }
    }
    Ok(())
}

pub use pricelab_core::guard::{ramp_for, COST_FLOOR, RAMP};

async fn ramp_grant(st: &Stripe, customer: &str, cents: i64, prices: &[String], effective_at: Option<i64>, idem: &str) -> Result<String> {
    let mut f = Form::new()
        .set("customer", customer)
        .set("name", "transition credit: first bill capped")
        .set("category", "promotional")
        .set("amount[type]", "monetary")
        .set("amount[monetary][value]", cents)
        .set("amount[monetary][currency]", "usd")
        .set("metadata[pricelab_role]", "ramp");
    for (n, p) in prices.iter().enumerate() {
        f.push(format!("applicability_config[scope][prices][{n}][id]"), p);
    }
    if let Some(t) = effective_at {
        f.push("effective_at", t);
        f.push("expires_at", t + 70 * 86_400);
    }
    let g = st.post_idem("/v1/billing/credit_grants", &f, idem).await?;
    Ok(s(&g["id"]))
}

fn describe(c: &crate::pricing::Component) -> String {
    let money = crate::emails::money;
    match c.kind {
        Kind::Flat => format!("{}: {} a month", c.label, money(c.amount_cents as f64)),
        Kind::PerSeat => format!("{}: {} per seat a month", c.label, money(c.amount_cents as f64)),
        Kind::Usage if c.included > 0 => format!("{}: first {} free, then {} each (metered)", c.label, c.included, money(c.unit_cents)),
        Kind::Usage => format!("{}: {} per {} (metered)", c.label, money(c.unit_cents), c.unit_label),
    }
}

#[allow(clippy::too_many_arguments)]
async fn first_bill(
    st: &Stripe,
    model: &PricingModel,
    live: &BTreeMap<String, String>,
    meter_ids: &BTreeMap<String, String>,
    credits_event: &str,
    src: &crate::sync::Customer,
    run_id: &str,
    ramp: Option<(i64, i64, i64)>,
    state: &Shared,
) -> Result<FirstBill> {
    let st = &st.why(format!("First bill: a twin of {} runs a month ahead on a test clock", src.name));
    let tier = model.tier_for(&src.plan).ok_or_else(|| anyhow!("No tier"))?;
    let now = chrono::Utc::now().timestamp();
    let clock = st
        .post(
            "/v1/test_helpers/test_clocks",
            &Form::new().set("frozen_time", now).set("name", format!("pricelab first bill {}", &run_id[..8])),
        )
        .await?;
    let clock_id = s(&clock["id"]);
    log(state, "test clock", format!("test clock for a twin of {}", src.name), Some(clock_id.clone()), Some(st.dashboard_url(&format!("test-clocks/{clock_id}"))));
    let twin = st
        .post(
            "/v1/customers",
            &Form::new()
                .set("name", format!("{} (first bill twin)", src.name))
                .set("test_clock", &clock_id)
                .set("address[line1]", "1 Test Street")
                .set("address[city]", "Austin")
                .set("address[postal_code]", "78701")
                .set("address[country]", "US")
                .set("payment_method", "pm_card_visa")
                .set("invoice_settings[default_payment_method]", "pm_card_visa")
                .set("metadata[pricelab_role]", "twin")
                .set("metadata[twin_of]", &src.id),
        )
        .await?;
    let twin_id = s(&twin["id"]);
    let mut f = Form::new().set("customer", &twin_id).set("metadata[pricelab_role]", "twin").set("off_session", "true");
    let prices: Vec<String> = tier
        .components
        .iter()
        .map(|comp| live.get(&format!("{}|{}", tier.plan, comp.key)).cloned())
        .collect::<Option<Vec<String>>>()
        .ok_or_else(|| anyhow!("No new prices for plan {}", tier.plan))?;
    for (n, comp) in tier.components.iter().enumerate() {
        f.push(format!("items[{n}][price]"), &prices[n]);
        match comp.kind {
            Kind::Flat => f.push(format!("items[{n}][quantity]"), 1),
            Kind::PerSeat => f.push(format!("items[{n}][quantity]"), src.seats.max(1)),
            Kind::Usage => {}
        }
    }
    if let Some(coupon) = &src.discount_coupon {
        f.push("discounts[0][coupon]", coupon);
    }
    st.post("/v1/subscriptions", &f).await?;
    if let Some((_, projected, cap)) = ramp {
        let usage_prices: Vec<String> = tier
            .components
            .iter()
            .zip(&prices)
            .filter(|(x, _)| x.kind == Kind::Usage)
            .map(|(_, p)| p.clone())
            .collect();
        ramp_grant(st, &twin_id, projected - cap, &usage_prices, None, &format!("{run_id}-ramp-twin")).await?;
    }
    // replay the source customer's last month of usage into the new meters
    let usage = &src.months.last().map(|m| m.usage.clone()).unwrap_or_default();
    let mut sent = 0;
    let mut expect: Vec<(String, f64)> = vec![];
    for comp in tier.components.iter().filter(|c| c.kind == Kind::Usage) {
        let q = model.quantity(comp, src.seats, usage);
        let src_ev = comp.source.clone().unwrap_or_default();
        let ev = if src_ev == "credits" { credits_event.to_string() } else { src_ev.clone() };
        if !meter_ids.contains_key(&src_ev) {
            continue;
        }
        seed::meter_event(st, &ev, &twin_id, q, now, &format!("{run_id}-{twin_id}-{ev}")).await?;
        if q >= 1.0 {
            // only a sum meter reports exactly what we sent; for others, any count means it landed
            expect.push((meter_ids[&src_ev].clone(), if src_ev == "credits" { q.round() } else { 1.0 }));
        }
        sent += 1;
    }
    log(state, "usage", format!("sent last month's real usage for {} to {sent} meters", src.name), None, None);
    // meter events are counted a moment after they land. advancing before that bills zero usage
    for (meter, q) in &expect {
        let day = now / 86_400 * 86_400;
        let mut seen = 0.0;
        for _ in 0..60 {
            let rows = st
                .get(
                    &format!("/v1/billing/meters/{meter}/event_summaries"),
                    &Form::new().set("customer", &twin_id).set("start_time", day - 86_400).set("end_time", day + 2 * 86_400),
                )
                .await?;
            seen = rows["data"].as_array().map(|a| a.iter().map(|r| r["aggregated_value"].as_f64().unwrap_or(0.0)).sum()).unwrap_or(0.0);
            if seen >= *q {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        if seen < *q {
            return Err(anyhow!("Stripe has not counted the twin's usage yet ({seen} of {q}), try again in a minute"));
        }
    }
    log(state, "usage", "stripe counted the usage on the meter".into(), None, None);
    let target = now + 32 * 86400;
    seed::advance(st, &clock_id, target).await?;
    let invoices = st.list_all("/v1/invoices", &Form::new().set("customer", &twin_id)).await?;
    let inv = invoices
        .iter()
        .find(|i| i["billing_reason"].as_str() == Some("subscription_cycle"))
        .or(invoices.first())
        .cloned()
        .ok_or_else(|| anyhow!("No invoice on the twin yet"))?;
    let lines = st
        .list_all(&format!("/v1/invoices/{}/lines", s(&inv["id"])), &Form::new())
        .await?
        .into_iter()
        .map(|l| (s(&l["description"]), i(&l["amount"]), l["quantity"].as_i64().unwrap_or(0)))
        .collect();
    let last = src.months.last().cloned().unwrap_or_default();
    log(
        state,
        "invoice",
        format!("first full month on the new pricing: ${:.2}, {}", i(&inv["total"]) as f64 / 100.0, s(&inv["status"])),
        Some(s(&inv["id"])),
        inv["hosted_invoice_url"].as_str().map(String::from),
    );
    Ok(FirstBill {
        source_customer: src.id.clone(),
        source_name: src.name.clone(),
        twin_customer: twin_id,
        test_clock: clock_id,
        invoice_id: s(&inv["id"]),
        hosted_invoice_url: inv["hosted_invoice_url"].as_str().map(String::from),
        total_cents: i(&inv["total"]),
        status: s(&inv["status"]),
        lines,
        old_bill_cents: last.billed_cents,
        cost_cents: last.cost_micros / 10_000,
        uncapped_cents: ramp.map(|r| r.1).unwrap_or(i(&inv["total"])),
        // what stripe actually applied from credit grants on this invoice
        ramp_credit_cents: inv["total_pretax_credit_amounts"]
            .as_array()
            .map(|a| a.iter().map(|c| i(&c["amount"])).sum())
            .unwrap_or(0),
        period_start: i(&inv["period_start"]),
        period_end: i(&inv["period_end"]),
    })
}

#[cfg(test)]
mod tests {
    use super::ramp_for;
    use crate::replay::{Replay, Row};
    use crate::sync::{Customer, Month};
    use std::collections::BTreeMap;

    fn customer(id: &str) -> Customer {
        Customer {
            id: id.into(),
            name: id.into(),
            email: String::new(),
            country: "US".into(),
            plan: "school".into(),
            plan_name: "School".into(),
            price_id: "price_x".into(),
            seats: 1,
            quantity: 1,
            items: 1,
            mrr_cents: 0,
            currency: "usd".into(),
            subscription_id: Some("sub_x".into()),
            subscription_item_id: None,
            sub_status: "active".into(),
            period_end: 0,
            test_clock: None,
            discount_coupon: None,
            schedule_id: None,
            months: vec![Month::default()],
            metadata: Default::default(),
        }
    }

    fn replay(old: i64, new: i64, cost: i64) -> Replay {
        let mut models = BTreeMap::new();
        models.insert("credits".to_string(), vec![new]);
        Replay { rows: vec![Row { customer: "c".into(), actual_cents: vec![old], cost_cents: vec![cost], models, ..Default::default() }], ..Default::default() }
    }

    #[test]
    fn first_bill_is_capped_at_one_and_a_half_times_but_never_below_cost() {
        let c = customer("c");
        // $899 plan jumping to $4,084: capped at 1.5x the old bill
        assert_eq!(ramp_for(Some(&replay(89_900, 408_400, 100_000)), "credits", &c), Some((89_900, 408_400, 134_850)));
        // the customer costs more than 1.5x the old bill: the cap sits at cost plus 15%
        assert_eq!(ramp_for(Some(&replay(89_900, 408_400, 198_300)), "credits", &c), Some((89_900, 408_400, 228_045)));
        // a modest rise needs no cap, and neither does a model with no replay
        assert_eq!(ramp_for(Some(&replay(89_900, 120_000, 50_000)), "credits", &c), None);
        assert_eq!(ramp_for(None, "credits", &c), None);
    }
}
