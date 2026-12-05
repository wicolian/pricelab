//! seeds a believable fictional ai coding assistant ("pipwick") into a stripe sandbox.
//! software teams pay a flat price or a price per seat; a few power users run
//! coding agents all day and cost more in model fees than they pay.
//!
//! a sandbox has no past, so the seed puts every customer on a test clock that
//! starts 90 days ago, then walks the clocks forward one month at a time. after
//! each step it reports that month's usage to billing meters (meter events must
//! sit inside the clock's last 35 days) and writes the matching ai cost events.
//! the result is three real stripe invoices per customer, some paid, a few failed.

use crate::{
    db::{CostEvent, Db},
    metronome::{self, Metronome},
    rng::Rng,
    stripe::{s, Form, Stripe},
};
use anyhow::{anyhow, Context, Result};
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::Semaphore;

pub const APP: &str = "pipwick";
const DAY: i64 = 86_400;
const MONTH: i64 = 30 * DAY;
pub const CLOCK_PREFIX: &str = "pipwick sim";
/// clocks an older demo left behind, removed by the same wipe
const OLD_CLOCK_PREFIX: &str = "tutorly sim";

pub struct Feature {
    pub event: &'static str,
    pub name: &'static str,
    /// monthly units per active seat for an average customer
    pub per_seat: f64,
    /// (model, share of units, usd cost per unit, tokens per unit)
    pub models: &'static [(&'static str, f64, f64, i64)],
}

pub const FEATURES: &[Feature] = &[
    Feature {
        event: "pipwick_completion",
        name: "Code completions",
        per_seat: 5_200.0,
        models: &[("gpt-5.4-mini", 0.7, 0.0004, 1_700), ("claude-haiku-5-5", 0.3, 0.0007, 1_900)],
    },
    Feature {
        event: "pipwick_chat_message",
        name: "Chat messages",
        per_seat: 150.0,
        models: &[("claude-sonnet-5-5", 0.65, 0.034, 9_500), ("gpt-6", 0.35, 0.028, 8_800)],
    },
    Feature {
        event: "pipwick_agent_run",
        name: "Agent runs",
        per_seat: 3.0,
        models: &[("claude-opus-5-5", 0.6, 1.35, 420_000), ("gpt-6.2-astra", 0.4, 0.95, 380_000)],
    },
    Feature {
        event: "pipwick_pr_review",
        name: "PR reviews",
        per_seat: 11.0,
        models: &[("claude-sonnet-5-5", 1.0, 0.19, 62_000)],
    },
];

struct PlanDef {
    key: &'static str,
    product: &'static str,
    cents: i64,
    per_seat: bool,
    blurb: &'static str,
}

const PLANS: &[PlanDef] = &[
    PlanDef { key: "pro", product: "pipwick Pro", cents: 2000, per_seat: false, blurb: "one developer, unlimited completions, chat and agents" },
    PlanDef { key: "team", product: "pipwick Team", cents: 4000, per_seat: true, blurb: "per seat, unlimited completions, chat and agents" },
    PlanDef { key: "business", product: "pipwick Business", cents: 190_000, per_seat: false, blurb: "whole engineering org, unlimited seats and ai" },
];

const PREFIXES: &[&str] = &[
    "Okapi", "Saffron", "Bluefin", "Juniper", "Marigold", "Cobalt", "Tamarind", "Kestrel", "Lantern", "Pebble",
    "Quillon", "Riverbend", "Starling", "Teakwood", "Umberfield", "Verdant", "Willowmere", "Yarrow", "Zephyrine",
    "Amberly", "Birchwood", "Cinderfall", "Driftwood", "Emberly", "Fernhill", "Glimmerton", "Harborlight", "Indigo Fox",
    "Jasperleaf", "Kumquat", "Larkspur", "Mosswood", "Nimbusfield", "Orchardine", "Parsnip", "Quokka", "Rookery",
    "Sorrel", "Thistledown", "Uplander", "Vesperine", "Wrenfield", "Xylo", "Yewbridge", "Zinnia",
];
const COUNTRIES: &[(&str, &str)] = &[
    ("US", "Austin"), ("IN", "Pune"), ("GB", "Leeds"), ("DE", "Leipzig"), ("BR", "Curitiba"), ("JP", "Fukuoka"),
    ("CA", "Halifax"), ("AU", "Hobart"), ("SG", "Singapore"), ("NG", "Lagos"), ("MX", "Puebla"), ("FR", "Lyon"),
    ("AE", "Sharjah"), ("KE", "Nairobi"), ("ID", "Bandung"), ("NL", "Utrecht"), ("ES", "Valencia"), ("PH", "Cebu"),
];

#[derive(Clone, Debug)]
pub struct Profile {
    pub name: String,
    pub email: String,
    pub country: &'static str,
    pub city: &'static str,
    pub plan: &'static str,
    pub seats: i64,
    /// usage multiplier per feature (completions, chat, agent runs, reviews)
    pub mult: [f64; 4],
    /// month over month growth
    pub growth: f64,
    pub fails_payment: bool,
    pub coupon: bool,
}

pub fn profiles() -> Vec<Profile> {
    let mut r = Rng::new(20261115);
    let mut out = vec![];
    for (i, prefix) in PREFIXES.iter().enumerate() {
        // 22 pro, 16 team, 7 business
        let plan = if i < 22 { "pro" } else if i < 38 { "team" } else { "business" };
        let suffix = match plan {
            "pro" => ["Dev", "Labs", "Studio", "Apps"][i % 4],
            "team" => ["Software", "Systems", "Engineering", "Cloud"][i % 4],
            _ => ["Technologies", "Fintech", "Health Tech", "Logistics"][i % 4],
        };
        let name = format!("{prefix} {suffix}");
        let slug: String = name.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let (country, city) = COUNTRIES[(i * 7 + 3) % COUNTRIES.len()];
        let mut seats = match plan {
            "pro" => 1,
            "team" => r.int(3, 18),
            _ => r.int(45, 150),
        };
        let mut mult = [r.range(0.6, 1.35), r.range(0.5, 1.5), r.range(0.4, 1.4), r.range(0.5, 1.5)];
        // one developer on pro uses a little less than a seat on a busy team,
        // a seat in a big org much less (many seats are barely used)
        let scale = match plan {
            "pro" => 0.7,
            "business" => 0.3,
            _ => 0.9,
        };
        for m in mult.iter_mut() {
            *m *= scale;
        }
        // the power users that run coding agents all day and quietly eat the margin
        let heavy = matches!(i, 2 | 9 | 17 | 24 | 31 | 39 | 43);
        if heavy {
            match (plan, i) {
                ("pro", _) => mult = [2.5, 3.5, 20.0, 4.0],
                ("team", _) => mult = [1.6, 2.2, 6.0, 2.0],
                // the worst account: a big org on the flat plan whose agents burn about twice the price
                ("business", 39) => {
                    seats = 110;
                    mult = [0.9, 1.2, 5.5, 1.5];
                }
                _ => {
                    seats = 100;
                    mult = [0.8, 1.0, 2.2, 1.2];
                }
            }
        }
        out.push(Profile {
            name,
            email: format!("billing@{slug}.example"),
            country,
            city,
            plan,
            seats,
            mult,
            growth: if heavy { r.range(1.08, 1.2) } else { r.range(0.97, 1.08) },
            fails_payment: matches!(i, 6 | 27 | 35),
            coupon: matches!(i, 14 | 33),
        });
    }
    out
}

/// units of each feature a customer used in a month (index = feature order)
pub fn monthly_units(p: &Profile, month: usize, r: &mut Rng) -> [f64; 4] {
    let g = p.growth.powi(month as i32);
    let seats = p.seats as f64;
    let mut u = [0.0; 4];
    for (fi, f) in FEATURES.iter().enumerate() {
        u[fi] = (f.per_seat * seats * p.mult[fi] * g * r.jitter(0.12)).round();
    }
    u
}

struct Catalog {
    prices: std::collections::HashMap<&'static str, String>,
    coupon: String,
}

async fn ensure_meter(st: &Stripe, event: &str, name: &str) -> Result<String> {
    let meters = st.list_all("/v1/billing/meters", &Form::new()).await?;
    if let Some(m) = meters.iter().find(|m| m["event_name"].as_str() == Some(event)) {
        if m["status"].as_str() == Some("inactive") {
            st.post(&format!("/v1/billing/meters/{}/reactivate", s(&m["id"])), &Form::new()).await?;
        }
        return Ok(s(&m["id"]));
    }
    let m = st
        .post(
            "/v1/billing/meters",
            &Form::new()
                .set("display_name", name)
                .set("event_name", event)
                .set("default_aggregation[formula]", "sum")
                .set("customer_mapping[type]", "by_id")
                .set("customer_mapping[event_payload_key]", "stripe_customer_id")
                .set("value_settings[event_payload_key]", "value"),
        )
        .await?;
    Ok(s(&m["id"]))
}

async fn ensure_catalog(st: &Stripe) -> Result<Catalog> {
    let mut prices = std::collections::HashMap::new();
    for p in PLANS {
        let lookup = format!("{APP}_{}_monthly", p.key);
        let found = st.get("/v1/prices", &Form::new().set("lookup_keys[0]", &lookup)).await?;
        if let Some(id) = found["data"][0]["id"].as_str() {
            prices.insert(p.key, id.to_string());
            continue;
        }
        let product = st
            .post(
                "/v1/products",
                &Form::new()
                    .set("name", p.product)
                    .set("description", p.blurb)
                    .set("metadata[app]", APP)
                    .set("metadata[plan]", p.key),
            )
            .await?;
        let price = st
            .post(
                "/v1/prices",
                &Form::new()
                    .set("product", s(&product["id"]))
                    .set("currency", "usd")
                    .set("unit_amount", p.cents)
                    .set("recurring[interval]", "month")
                    .set("lookup_key", &lookup)
                    .set("nickname", if p.per_seat { "per seat" } else { "flat" })
                    .set("metadata[app]", APP)
                    .set("metadata[plan]", p.key),
            )
            .await?;
        prices.insert(p.key, s(&price["id"]));
    }
    let coupon = format!("{APP}_startup20");
    if st.get(&format!("/v1/coupons/{coupon}"), &Form::new()).await.is_err() {
        st.post(
            "/v1/coupons",
            &Form::new()
                .set("id", &coupon)
                .set("name", "STARTUP20 early stage")
                .set("percent_off", 20)
                .set("duration", "forever")
                .set("metadata[app]", APP),
        )
        .await?;
    }
    for f in FEATURES {
        ensure_meter(st, f.event, f.name).await?;
    }
    Ok(Catalog { prices, coupon })
}

/// delete old simulation clocks (stripe deletes their customers and subscriptions too)
pub async fn wipe(st: &Stripe, db: &Db) -> Result<usize> {
    let clocks = st.list_all("/v1/test_helpers/test_clocks", &Form::new()).await?;
    let mut n = 0;
    for c in clocks {
        let name = s(&c["name"]);
        if name.starts_with(CLOCK_PREFIX) || name.starts_with(OLD_CLOCK_PREFIX) || name.starts_with("pricelab first bill") {
            st.delete(&format!("/v1/test_helpers/test_clocks/{}", s(&c["id"]))).await?;
            n += 1;
        }
    }
    // retire products an earlier switch made, so the catalogue starts clean
    for p in st.list_all("/v1/products", &Form::new().set("active", "true")).await? {
        if p["metadata"]["pricelab_model"].is_string() && p["metadata"]["app"].as_str() == Some(APP) {
            st.post(&format!("/v1/products/{}", s(&p["id"])), &Form::new().set("active", "false")).await?;
        }
    }
    db.clear_costs()?;
    for k in ["snapshot", "analysis", "proposals", "replay", "switch_run", "alarms"] {
        db.del(k)?;
    }
    Ok(n)
}

pub async fn wait_clock(st: &Stripe, clock: &str) -> Result<i64> {
    for _ in 0..240 {
        let c = st.get(&format!("/v1/test_helpers/test_clocks/{clock}"), &Form::new()).await?;
        match c["status"].as_str() {
            Some("ready") => return Ok(c["frozen_time"].as_i64().unwrap_or(0)),
            Some("internal_failure") => return Err(anyhow!("Test clock {clock} failed to advance")),
            _ => tokio::time::sleep(std::time::Duration::from_millis(1500)).await,
        }
    }
    Err(anyhow!("Test clock {clock} still advancing after 6 minutes"))
}

pub async fn advance(st: &Stripe, clock: &str, to: i64) -> Result<i64> {
    st.post(&format!("/v1/test_helpers/test_clocks/{clock}/advance"), &Form::new().set("frozen_time", to))
        .await?;
    wait_clock(st, clock).await
}

pub async fn meter_event(st: &Stripe, event: &str, customer: &str, value: f64, ts: i64, ident: &str) -> Result<()> {
    if value <= 0.0 {
        return Ok(());
    }
    st.post(
        "/v1/billing/meter_events",
        &Form::new()
            .set("event_name", event)
            .set("timestamp", ts)
            .set("identifier", ident)
            .set("payload[stripe_customer_id]", customer)
            .set("payload[value]", value.round() as i64),
    )
    .await
    .map(|_| ())
    .or_else(|e| {
        // a rerun inside 24h sends the same identifier: that event is already in
        if e.to_string().contains("already") { Ok(()) } else { Err(e) }
    })
}

pub fn cost_events_for(customer: &str, units: &[f64; 4], slot_ts: i64, slot: usize, r: &mut Rng) -> Vec<CostEvent> {
    let mut out = vec![];
    for (fi, f) in FEATURES.iter().enumerate() {
        for (model, share, usd, tokens) in f.models {
            let n = units[fi] * share;
            if n <= 0.0 {
                continue;
            }
            let cost = n * usd * r.jitter(0.08);
            let tok = (n * *tokens as f64) as i64;
            out.push(CostEvent {
                id: format!("{customer}-{}-{model}-{slot_ts}-{slot}", f.event),
                customer: customer.to_string(),
                feature: f.event.to_string(),
                model: model.to_string(),
                input_tokens: tok * 7 / 10,
                output_tokens: tok * 3 / 10,
                cost_micros: (cost * 1_000_000.0).round() as i64,
                ts: slot_ts,
            });
        }
    }
    out
}

/// the seed keeps its ai cost events in the local database only. a fresh server
/// (a container without a disk) gets them back from the meter usage stripe
/// holds, priced with the same unit costs the seed used.
pub fn costs_from_usage(snap: &crate::sync::Snapshot) -> Vec<CostEvent> {
    let mut out = vec![];
    for (ci, c) in snap.customers.iter().enumerate() {
        let mut r = Rng::new(9_000 + ci as u64);
        for (wi, w) in snap.windows.iter().enumerate() {
            let Some(m) = c.months.get(wi) else { continue };
            let mut units = [0.0; 4];
            for (fi, f) in FEATURES.iter().enumerate() {
                units[fi] = m.usage.get(f.event).copied().unwrap_or(0.0);
            }
            out.extend(cost_events_for(&c.id, &units, w.start + 15 * DAY, wi, &mut r));
        }
    }
    out
}

pub type Progress = Arc<dyn Fn(String) + Send + Sync>;

pub async fn run(st: Stripe, db: Db, metronome: Option<Metronome>, say: Progress) -> Result<()> {
    let t0 = std::time::Instant::now();
    say("Seed: wiping old pipwick simulation".to_string());
    let wiped = wipe(&st, &db).await?;
    say(format!("Seed: removed {wiped} old clocks"));
    let st = st.why("Seed: build the fictional pipwick business");
    let cat = Arc::new(ensure_catalog(&st).await.context("Catalog")?);
    say("Seed: catalog ready (3 plans, 4 meters, 1 coupon)".to_string());

    let now = chrono::Utc::now().timestamp();
    let start = now / DAY * DAY - 90 * DAY; // midnight utc, 90 days ago
    let profiles = profiles();
    let groups: Vec<Vec<Profile>> = profiles.chunks(3).map(|c| c.to_vec()).collect();
    let adv = Arc::new(Semaphore::new(6));
    let all_costs = Arc::new(tokio::sync::Mutex::new(Vec::<CostEvent>::new()));

    let results = stream::iter(groups.into_iter().enumerate())
        .map(|(gi, group)| {
            let st = st.clone();
            let cat = cat.clone();
            let adv = adv.clone();
            let say = say.clone();
            let all_costs = all_costs.clone();
            async move { seed_group(&st, &cat, &adv, gi, group, start, all_costs, say).await.with_context(|| format!("Group {gi}")) }
        })
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    for r in &results {
        if let Err(e) = r {
            say(format!("Seed: error {e:#}"));
        }
    }
    let costs = all_costs.lock().await.clone();
    db.insert_costs(&costs)?;
    say(format!("Seed: wrote {} AI cost events", costs.len()));

    if let Some(m) = metronome {
        match mirror_to_metronome(&m, &costs, now).await {
            Ok(n) => say(format!("Seed: mirrored {n} recent cost events into the Metronome cost ledger")),
            Err(e) => say(format!("Seed: Metronome skipped: {e:#}")),
        }
    }
    let failed = results.iter().filter(|r| r.is_err()).count();
    say(format!("Seed: done in {:.0}s, {failed} groups failed", t0.elapsed().as_secs_f64()));
    if failed > 0 {
        return Err(anyhow!("{failed} clock groups failed. Run the seed again"));
    }
    Ok(())
}

async fn seed_group(
    st: &Stripe,
    cat: &Catalog,
    adv: &Semaphore,
    gi: usize,
    group: Vec<Profile>,
    start: i64,
    all_costs: Arc<tokio::sync::Mutex<Vec<CostEvent>>>,
    say: Progress,
) -> Result<()> {
    let clock = st
        .post(
            "/v1/test_helpers/test_clocks",
            &Form::new().set("frozen_time", start).set("name", format!("{CLOCK_PREFIX} {:02}", gi + 1)),
        )
        .await?;
    let clock = s(&clock["id"]);
    let mut custs = vec![];
    for p in &group {
        let c = st
            .post(
                "/v1/customers",
                &Form::new()
                    .set("name", &p.name)
                    .set("email", &p.email)
                    .set("test_clock", &clock)
                    .set("address[country]", p.country)
                    .set("address[city]", p.city)
                    // a full address: sandboxes on indian accounts refuse a usd charge without one
                    .set("address[line1]", format!("{} Market Street", 10 + p.seats % 90))
                    .set("address[postal_code]", "10001")
                    .set("payment_method", "pm_card_visa")
                    .set("invoice_settings[default_payment_method]", "pm_card_visa")
                    .set("metadata[app]", APP)
                    .set("metadata[plan]", p.plan)
                    .set("metadata[active_seats]", p.seats),
            )
            .await?;
        let cid = s(&c["id"]);
        let mut f = Form::new()
            .set("customer", &cid)
            .set("items[0][price]", &cat.prices[p.plan])
            .set("items[0][quantity]", if p.plan == "team" { p.seats } else { 1 })
            .set("metadata[app]", APP)
            .set("metadata[plan]", p.plan)
            // the saved test card pays the first invoice off session, so an account that asks
            // for 3d secure on every on-session card payment (india) still starts the plan
            .set("off_session", "true");
        if p.coupon {
            f = f.set("discounts[0][coupon]", &cat.coupon);
        }
        st.post("/v1/subscriptions", &f).await?;
        custs.push((cid, p.clone()));
    }

    let mut r = Rng::new(7_000 + gi as u64);
    for month in 0..3usize {
        // a few customers switch to a card that will be declined before the last bill
        if month == 2 {
            for (cid, p) in &custs {
                if p.fails_payment {
                    let pm = st
                        .post(
                            "/v1/payment_methods/pm_card_chargeCustomerFail/attach",
                            &Form::new().set("customer", cid),
                        )
                        .await?;
                    st.post(
                        &format!("/v1/customers/{cid}"),
                        &Form::new().set("invoice_settings[default_payment_method]", s(&pm["id"])),
                    )
                    .await?;
                }
            }
        }
        let target = start + (month as i64 + 1) * MONTH + 2 * 3600;
        {
            let _permit = adv.acquire().await?;
            advance(st, &clock, target).await?;
        }
        // usage for the month that just passed, in 6 slots of 5 days
        let mut costs = vec![];
        for (cid, p) in &custs {
            let units = monthly_units(p, month, &mut r);
            let weights: Vec<f64> = (0..6).map(|_| r.range(0.7, 1.3)).collect();
            let wsum: f64 = weights.iter().sum();
            for slot in 0..6usize {
                let ts = start + month as i64 * MONTH + slot as i64 * 5 * DAY + 12 * 3600 + r.int(0, 3600 * 8);
                let share = weights[slot] / wsum;
                let mut slot_units = [0.0; 4];
                for fi in 0..4 {
                    slot_units[fi] = (units[fi] * share).round();
                    let ident = format!("{cid}-{}-{month}-{slot}", FEATURES[fi].event);
                    meter_event(st, FEATURES[fi].event, cid, slot_units[fi], ts, &ident).await?;
                }
                costs.extend(cost_events_for(cid, &slot_units, ts, slot, &mut r));
            }
        }
        all_costs.lock().await.extend(costs);
        say(format!("Seed: clock {:02} month {} done", gi + 1, month + 1));
    }
    Ok(())
}

pub async fn mirror_to_metronome(m: &Metronome, costs: &[CostEvent], now: i64) -> Result<usize> {
    m.ensure_metric(metronome::COST_METRIC, metronome::COST_EVENT, "cost_micros", &["model", "feature"])
        .await?;
    m.ensure_ledger_customer().await?;
    let recent: Vec<Value> = costs
        .iter()
        .filter(|c| c.ts > now - 30 * DAY)
        .map(|c| {
            json!({
                "transaction_id": c.id,
                "customer_id": metronome::LEDGER_ALIAS,
                "event_type": metronome::COST_EVENT,
                "timestamp": chrono::DateTime::from_timestamp(c.ts, 0).unwrap().to_rfc3339(),
                "properties": {
                    "cost_micros": c.cost_micros,
                    "model": c.model,
                    "feature": c.feature,
                    "tokens": c.input_tokens + c.output_tokens,
                    "stripe_customer": c.customer,
                }
            })
        })
        .collect();
    m.ingest(&recent).await
}
