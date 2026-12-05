//! seeds a believable fictional ai coding assistant ("pipwick") into a stripe sandbox.
//! software teams pay a flat price or a price per seat; a few power users run
//! coding agents all day and cost more in model fees than they pay.
//!
//! a sandbox has no past, so the seed puts every customer on a test clock that
//! starts 90 days ago, then walks the clocks forward one month at a time. after
//! each step it reports that month's usage to billing meters (meter events must
//! sit inside the clock's last 35 days) and writes the matching ai cost events.
//! the result is three real stripe invoices per customer, some paid, a few failed.
//!
//! a few customers also carry one money lever each, so a fresh seed gives every lever a
//! finding: a coupon kept past its agreed term (`pricelab_term_end` on the customer), a
//! 120 day trial, a customer whose card fails a month early and keeps using AI, an agent
//! runs add-on whose meter misses a tenth of the runs the app recorded, and agent runs
//! recorded one AUDR record per run on two models (the cheaper model lever reads those).

use crate::{
    db::{CostEvent, Db},
    sync::{Customer, Meter, Month, Snapshot, Window},
    metronome::{self, Metronome},
    rng::Rng,
    stripe::{s, Form, Stripe},
};
use anyhow::{anyhow, Context, Result};
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use sha2::Digest as _;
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

/// the agent runs meter: the add-on and the per run records use it
pub const AGENT_RUN: &str = "pipwick_agent_run";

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
    /// the month (0, 1 or 2) the declined card goes on, for a customer that fails payment
    pub fails_from_month: usize,
    pub coupon: bool,
    /// the coupon was agreed for this many days only; written as `pricelab_term_end`
    pub coupon_term_days: Option<i64>,
    /// a free trial of this many days from the start
    pub trial_days: Option<i64>,
    /// an agent runs add-on billed per run, whose meter gets only 90% of the runs
    pub runs_addon: bool,
    /// agent runs recorded as one AUDR record per run (both models), not as cost events
    pub audr_runs: bool,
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
            fails_from_month: if i == 6 { 1 } else { 2 },
            coupon: matches!(i, 14 | 33),
            coupon_term_days: (i == 14).then_some(30),
            trial_days: (i == 20).then_some(120),
            runs_addon: i == 25,
            audr_runs: heavy || i == 25,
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
    /// the agent runs add-on, a usage price on the agent runs meter
    runs_addon: String,
}

/// the add-on's price per agent run, in cents
pub const RUNS_ADDON_CENTS: &str = "40";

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
    let mut agent_meter = String::new();
    for f in FEATURES {
        let id = ensure_meter(st, f.event, f.name).await?;
        if f.event == AGENT_RUN {
            agent_meter = id;
        }
    }
    let lookup = format!("{APP}_agent_runs_addon");
    let found = st.get("/v1/prices", &Form::new().set("lookup_keys[0]", &lookup)).await?;
    let runs_addon = match found["data"][0]["id"].as_str() {
        Some(id) => id.to_string(),
        None => {
            let product = st
                .post(
                    "/v1/products",
                    &Form::new()
                        .set("name", "pipwick Agent runs add-on")
                        .set("description", "Agent runs past the plan, billed per run")
                        .set("metadata[app]", APP),
                )
                .await?;
            let price = st
                .post(
                    "/v1/prices",
                    &Form::new()
                        .set("product", s(&product["id"]))
                        .set("currency", "usd")
                        .set("unit_amount_decimal", RUNS_ADDON_CENTS)
                        .set("recurring[interval]", "month")
                        .set("recurring[usage_type]", "metered")
                        .set("recurring[meter]", &agent_meter)
                        .set("lookup_key", &lookup)
                        .set("metadata[app]", APP),
                )
                .await?;
            s(&price["id"])
        }
    };
    Ok(Catalog { prices, coupon, runs_addon })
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

/// one AUDR record per agent run, split over the feature's models by their share, priced at
/// the model's cost per run with the same jitter as the cost events. each run is its own
/// operation (its own merge key), so the levers count runs, not batches
pub fn agent_runs_as_audr(customer: &str, runs: f64, slot_ts: i64, tag: &str, r: &mut Rng) -> Vec<crate::audr::AudrRec> {
    let mut out = vec![];
    let Some(f) = FEATURES.iter().find(|f| f.event == AGENT_RUN) else { return out };
    for (model, share, usd, tokens) in f.models {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = (runs * share).round().max(0.0) as usize;
        for k in 0..n {
            let cost = usd * r.jitter(0.08);
            let key = format!("seed:{customer}:{tag}:{model}:{k}");
            out.push(crate::audr::AudrRec {
                record_id: hex::encode(sha2::Sha256::digest(key.as_bytes()))[..32].to_string(),
                corrects: None,
                component: "harness".into(),
                merge_key: key.clone(),
                run_id: key,
                outcome: None,
                customer: customer.to_string(),
                feature: AGENT_RUN.to_string(),
                model: model.to_string(),
                billing_source: if model.starts_with("claude") { "anthropic".into() } else { "openai".into() },
                input_tokens: tokens * 7 / 10,
                output_tokens: tokens * 3 / 10,
                // the same answer the store gives a record kept before layer 0 added this field
                token_counts_reported: tokens * 7 / 10 > 0 || tokens * 3 / 10 > 0,
                cost_micros: Some((cost * 1_000_000.0).round() as i64),
                ts: slot_ts + i64::try_from(k).unwrap_or(0) % 3_600,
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
    say("Seed: catalog ready (3 plans, 4 meters, 1 coupon, 1 usage add-on)".to_string());

    let now = chrono::Utc::now().timestamp();
    let start = now / DAY * DAY - 90 * DAY; // midnight utc, 90 days ago
    let profiles = profiles();
    let groups: Vec<Vec<Profile>> = profiles.chunks(3).map(|c| c.to_vec()).collect();
    let adv = Arc::new(Semaphore::new(6));
    let all_costs = Arc::new(tokio::sync::Mutex::new(Vec::<CostEvent>::new()));
    let all_runs = Arc::new(tokio::sync::Mutex::new(Vec::<crate::audr::AudrRec>::new()));

    let results = stream::iter(groups.into_iter().enumerate())
        .map(|(gi, group)| {
            let st = st.clone();
            let cat = cat.clone();
            let adv = adv.clone();
            let say = say.clone();
            let all_costs = all_costs.clone();
            let all_runs = all_runs.clone();
            async move { seed_group(&st, &cat, &adv, gi, group, start, (all_costs, all_runs), say).await.with_context(|| format!("Group {gi}")) }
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
    let runs = all_runs.lock().await.clone();
    match db.ingest_audr(&runs)? {
        Ok(stored) => say(format!("Seed: wrote {} agent runs as AUDR records", stored.stored)),
        Err(e) => say(format!("Seed: AUDR records refused: {e}")),
    }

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

// --- the local seed: the same business, written to the local database only ---

/// the account id of a snapshot the local seed wrote; no Stripe account has it
pub const LOCAL_ACCOUNT: &str = "acct_pipwick_local_seed";
/// where `pricelab_term_end` came from, in the discount lever's words
const LOCAL_TERM_SOURCE: &str = "pricelab_term_end on the seeded customer";
const COUPON_ID: &str = "pipwick_startup20";
const COUPON_NAME: &str = "STARTUP20 early stage";
const COUPON_BPS: i64 = 2_000;

/// the business the local seed builds: what a sync would have read, the ai cost the app
/// reported, the agent runs as AUDR records, and the billing facts the money levers read
pub struct Local {
    pub snapshot: Snapshot,
    pub costs: Vec<CostEvent>,
    pub runs: Vec<crate::audr::AudrRec>,
    pub facts: pricelab_core::levers::Facts,
}

fn day_label(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%b %-d").to_string()).unwrap_or_default()
}

fn slug(name: &str) -> String {
    name.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect()
}

/// a plan's month at list price: flat, or per seat on team
fn list_month(p: &Profile) -> i64 {
    let unit = PLANS.iter().find(|d| d.key == p.plan).map_or(0, |d| d.cents);
    if p.plan == "team" { unit * p.seats } else { unit }
}

/// the invoice the plan sends at each renewal, before usage: the list price less the coupon
fn renewal(p: &Profile) -> i64 {
    let list = list_month(p);
    if p.coupon { list - list * COUPON_BPS / 10_000 } else { list }
}

/// the same 45 customers, plans, usage, ai cost and lever cases as the stripe seed, built with
/// no network: the subscriptions start 90 days before `now` (midnight utc) and renew every 30
/// days, as the stripe seed's test clocks do. what stripe would answer is worked out the way
/// stripe bills it: an invoice at the start and at each renewal, licensed prices in advance,
/// the agent runs add-on in arrears, the coupon on every invoice, a $0 invoice for a trial,
/// a declined card from the renewal after the switch. no invoice preview is made up: the
/// discount lever prices from the list price, as it does when stripe has no preview
#[allow(clippy::too_many_lines)]
pub fn build_local(now: i64) -> Local {
    use pricelab_core::engine::{Qty, Rate};
    use pricelab_core::levers::{ledger::SUM_VALUE, Discount, Facts, MeterDay, MeterRule, Overdue, Terms, UsageLine};
    let as_of = now / DAY * DAY;
    let start = as_of - 90 * DAY;
    let windows: Vec<Window> = (0..3)
        .map(|k| {
            let from = start + k * MONTH;
            Window { start: from, end: from + MONTH, label: format!("{} to {}", day_label(from), day_label(from + MONTH - DAY)) }
        })
        .collect();
    let meters: Vec<Meter> = FEATURES
        .iter()
        .map(|f| Meter { id: format!("mtr_local_{}", f.event), event_name: f.event.to_string(), display_name: f.name.to_string() })
        .collect();
    let mut facts = Facts { terms_read: true, overdue_read: true, lines_read: true, ..Facts::default() };
    // the agent runs meter adds up a run count per event (what PRICELAB_COUNT_METERS says for a
    // stripe sum meter); the other meters are compared with nothing, so they keep stripe's sum
    facts.meters = FEATURES
        .iter()
        .map(|f| MeterRule { event_name: f.event.to_string(), formula: if f.event == AGENT_RUN { "sum".into() } else { SUM_VALUE.into() }, rate: None })
        .collect();
    let addon_rate = Rate::cents(RUNS_ADDON_CENTS.parse().unwrap_or(0));
    let (mut customers, mut costs, mut runs) = (vec![], vec![], vec![]);

    for (gi, group) in profiles().chunks(3).enumerate() {
        let custs: Vec<(String, Profile)> = group.iter().map(|p| (format!("cus_local_{}", slug(&p.name)), p.clone())).collect();
        // what the meters add up to: per customer, meter and month, and per day for the add-on
        let mut usage: std::collections::HashMap<(String, &'static str), [f64; 3]> = std::collections::HashMap::new();
        let mut addon_days: std::collections::BTreeMap<(String, i64), f64> = std::collections::BTreeMap::new();
        let mut r = Rng::new(7_000 + gi as u64);
        for month in 0..3usize {
            let plan = plan_month(&custs, month, start, &mut r);
            for e in &plan.meter {
                usage.entry((e.customer.clone(), e.event)).or_insert([0.0; 3])[month] += e.value;
                if e.event == AGENT_RUN && custs.iter().any(|(id, p)| *id == e.customer && p.runs_addon) && e.value > 0.0 {
                    *addon_days.entry((e.customer.clone(), e.ts / DAY * DAY)).or_default() += e.value;
                }
            }
            costs.extend(plan.costs);
            runs.extend(plan.runs);
        }
        for (cid, p) in &custs {
            let s = slug(&p.name);
            let fails_from = p.fails_payment.then_some(p.fails_from_month + 1);
            let runs_billed = |k: usize| -> i64 {
                if !p.runs_addon || k == 0 {
                    return 0;
                }
                #[allow(clippy::cast_possible_truncation)]
                let n = usage.get(&(cid.clone(), AGENT_RUN)).map_or(0.0, |u| u[k - 1]) as i64;
                n * RUNS_ADDON_CENTS.parse::<i64>().unwrap_or(0)
            };
            let invoice = |k: usize| -> i64 { if p.trial_days.is_some() { 0 } else { renewal(p) + runs_billed(k) } };
            let months: Vec<Month> = (0..3usize)
                .map(|k| {
                    // a trial sends one $0 invoice when it starts and none until it ends
                    if p.trial_days.is_some() && k > 0 {
                        return Month { usage: FEATURES.iter().map(|f| (f.event.to_string(), usage.get(&(cid.clone(), f.event)).map_or(0.0, |u| u[k]))).collect(), ..Month::default() };
                    }
                    let billed = invoice(k);
                    let failed = fails_from.is_some_and(|f| k >= f);
                    Month {
                        billed_cents: billed,
                        paid_cents: if failed { 0 } else { billed },
                        failed,
                        invoices: vec![format!("in_local_{s}_{k}")],
                        usage: FEATURES.iter().map(|f| (f.event.to_string(), usage.get(&(cid.clone(), f.event)).map_or(0.0, |u| u[k]))).collect(),
                        ..Month::default()
                    }
                })
                .collect();
            let status = if p.trial_days.is_some() {
                "trialing"
            } else if p.fails_payment {
                "past_due"
            } else {
                "active"
            };
            let term_end = p.coupon_term_days.map(|d| start + d * DAY);
            let mut metadata = std::collections::BTreeMap::new();
            metadata.insert("app".to_string(), APP.to_string());
            metadata.insert("plan".to_string(), p.plan.to_string());
            metadata.insert("active_seats".to_string(), p.seats.to_string());
            if let Some(t) = term_end.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
                metadata.insert("pricelab_term_end".to_string(), t.format("%Y-%m-%d").to_string());
            }
            let quantity = if p.plan == "team" { p.seats } else { 1 };
            let def = PLANS.iter().find(|d| d.key == p.plan);
            customers.push(Customer {
                id: cid.clone(),
                name: p.name.clone(),
                email: p.email.clone(),
                country: p.country.to_string(),
                plan: p.plan.to_string(),
                plan_name: def.map_or_else(String::new, |d| d.product.to_string()),
                price_id: format!("price_local_{}", p.plan),
                seats: p.seats,
                quantity,
                items: if p.runs_addon { 2 } else { 1 },
                mrr_cents: list_month(p),
                currency: "usd".into(),
                subscription_id: Some(format!("sub_local_{s}")),
                subscription_item_id: Some(format!("si_local_{s}")),
                sub_status: status.into(),
                period_end: start + 4 * MONTH,
                test_clock: None,
                discount_coupon: p.coupon.then(|| COUPON_ID.to_string()),
                schedule_id: None,
                months,
                metadata,
            });
            facts.terms.push(Terms {
                customer: cid.clone(),
                subscription: format!("sub_local_{s}"),
                status: status.into(),
                trial_start: p.trial_days.map(|_| start),
                trial_end: p.trial_days.map(|d| start + d * DAY),
                list_month_cents: list_month(p),
                discounts: if p.coupon {
                    vec![Discount {
                        coupon: COUPON_ID.into(),
                        name: COUPON_NAME.into(),
                        percent_off_bps: u32::try_from(COUPON_BPS).ok(),
                        amount_off_cents: None,
                        duration: "forever".into(),
                        start,
                        end: None,
                    }]
                } else {
                    vec![]
                },
                discount_until: term_end,
                term_source: term_end.map(|_| LOCAL_TERM_SOURCE.to_string()),
                preview: None,
                not_monthly: None,
            });
            if let Some(f) = fails_from {
                facts.overdue.push(Overdue {
                    customer: cid.clone(),
                    status: "past_due".into(),
                    invoice: format!("in_local_{s}_{f}"),
                    due: start + i64::try_from(f).unwrap_or(0) * MONTH,
                    amount_due_cents: invoice(f),
                });
            }
            if p.runs_addon {
                // the add-on bills each month's metered runs on the next renewal's invoice
                for k in 1..=3usize {
                    #[allow(clippy::cast_possible_truncation)]
                    let n = usage.get(&(cid.clone(), AGENT_RUN)).map_or(0.0, |u| u[k - 1]) as i64;
                    let from = start + i64::try_from(k - 1).unwrap_or(0) * MONTH;
                    facts.usage_lines.push(UsageLine {
                        customer: cid.clone(),
                        meter: AGENT_RUN.into(),
                        invoice: format!("in_local_{s}_{k}"),
                        period_start: from,
                        period_end: from + MONTH,
                        quantity: Qty::units(n),
                        rate: Some(addon_rate),
                    });
                }
            }
        }
        #[allow(clippy::cast_possible_truncation)]
        facts.meter_days.extend(addon_days.into_iter().map(|((customer, day), v)| MeterDay { customer, meter: AGENT_RUN.into(), day, value: Qty::units(v as i64) }));
    }
    customers.sort_by(|a, b| a.name.cmp(&b.name));
    facts.terms.sort_by(|a, b| a.customer.cmp(&b.customer));
    Local {
        snapshot: Snapshot {
            account_id: LOCAL_ACCOUNT.into(),
            account_name: format!("{APP} (fictional demo, local seed)"),
            as_of,
            windows,
            meters,
            customers,
            synced_at: now,
            stripe_calls: 0,
            took_ms: 0,
        },
        costs,
        runs,
        facts,
    }
}

/// the default seed: builds pipwick into the local database and nothing else. it makes no
/// Stripe call. it removes the last seed's local data first, then saves the snapshot with
/// its ai cost the way a sync does, and the facts the money levers read for this snapshot
///
/// # Errors
/// the database
pub fn local(db: &Db, now: i64) -> Result<Snapshot> {
    let l = build_local(now);
    db.clear_costs()?;
    for k in ["snapshot", "analysis", "proposals", "replay", "switch_run", "alarms", crate::levers::KEY, crate::levers::LOCAL_FACTS] {
        db.del(k)?;
    }
    db.insert_costs(&l.costs)?;
    if let Err(e) = db.ingest_audr(&l.runs)? {
        return Err(anyhow!("AUDR records refused: {e}"));
    }
    let mut snap = l.snapshot;
    crate::sync::attach_costs(&mut snap.customers, &snap.windows, db)?;
    db.put("snapshot", &snap)?;
    crate::levers::keep_local_facts(db, &snap, l.facts)?;
    Ok(snap)
}

/// what every group adds to: ai cost events, and agent runs as AUDR records
type Collected = (Arc<tokio::sync::Mutex<Vec<CostEvent>>>, Arc<tokio::sync::Mutex<Vec<crate::audr::AudrRec>>>);

async fn seed_group(
    st: &Stripe,
    cat: &Catalog,
    adv: &Semaphore,
    gi: usize,
    group: Vec<Profile>,
    start: i64,
    (all_costs, all_runs): Collected,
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
                    .set("metadata[active_seats]", p.seats)
                    .set(
                        "metadata[pricelab_term_end]",
                        p.coupon_term_days
                            .and_then(|d| chrono::DateTime::from_timestamp(start + d * DAY, 0))
                            .map(|t| t.format("%Y-%m-%d").to_string())
                            .unwrap_or_default(),
                    ),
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
        if let Some(d) = p.trial_days {
            f = f.set("trial_end", start + d * DAY);
        }
        if p.runs_addon {
            f = f.set("items[1][price]", &cat.runs_addon);
        }
        st.post("/v1/subscriptions", &f).await?;
        custs.push((cid, p.clone()));
    }

    let mut r = Rng::new(7_000 + gi as u64);
    for month in 0..3usize {
        // a few customers switch to a card that will be declined (one a month early, so it
        // keeps using AI after an unpaid invoice)
        {
            for (cid, p) in &custs {
                if p.fails_payment && p.fails_from_month == month {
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
        let plan = plan_month(&custs, month, start, &mut r);
        for e in &plan.meter {
            meter_event(st, e.event, &e.customer, e.value, e.ts, &e.ident).await?;
        }
        all_runs.lock().await.extend(plan.runs);
        let costs = plan.costs;
        all_costs.lock().await.extend(costs);
        say(format!("Seed: clock {:02} month {} done", gi + 1, month + 1));
    }
    Ok(())
}

/// one meter event the seed reports to a billing meter
pub struct MeterEvt {
    pub event: &'static str,
    pub customer: String,
    pub value: f64,
    pub ts: i64,
    pub ident: String,
}

/// one month of usage for a group of customers: the meter events, the ai cost events and the
/// agent runs as AUDR records. the stripe seed sends the meter events; the local seed adds them
/// up into the snapshot. both walk the random numbers in the same order, so both give the same
/// business
pub struct MonthPlan {
    pub meter: Vec<MeterEvt>,
    pub costs: Vec<CostEvent>,
    pub runs: Vec<crate::audr::AudrRec>,
}

pub fn plan_month(custs: &[(String, Profile)], month: usize, start: i64, r: &mut Rng) -> MonthPlan {
    let mut plan = MonthPlan { meter: vec![], costs: vec![], runs: vec![] };
    for (cid, p) in custs {
        let units = monthly_units(p, month, r);
        let weights: Vec<f64> = (0..6).map(|_| r.range(0.7, 1.3)).collect();
        let wsum: f64 = weights.iter().sum();
        for slot in 0..6usize {
            let ts = start + month as i64 * MONTH + slot as i64 * 5 * DAY + 12 * 3600 + r.int(0, 3600 * 8);
            let share = weights[slot] / wsum;
            let mut slot_units = [0.0; 4];
            for fi in 0..4 {
                slot_units[fi] = (units[fi] * share).round();
                let ident = format!("{cid}-{}-{month}-{slot}", FEATURES[fi].event);
                // the add-on customer's app drops a tenth of its agent run meter events
                let sent = if p.runs_addon && FEATURES[fi].event == AGENT_RUN { (slot_units[fi] * 0.9).floor() } else { slot_units[fi] };
                plan.meter.push(MeterEvt { event: FEATURES[fi].event, customer: cid.clone(), value: sent, ts, ident });
            }
            if p.audr_runs {
                let ai = FEATURES.iter().position(|f| f.event == AGENT_RUN).unwrap_or(2);
                let runs = slot_units[ai];
                slot_units[ai] = 0.0;
                plan.runs.extend(agent_runs_as_audr(cid, runs, ts, &format!("{month}-{slot}"), r));
            }
            plan.costs.extend(cost_events_for(cid, &slot_units, ts, slot, r));
        }
    }
    plan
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

#[cfg(test)]
mod tests {
    use super::*;
    use pricelab_core::levers::RunStore;

    #[test]
    fn seeded_agent_runs_are_one_run_each_on_both_models() {
        let db = Db::open(":memory:").unwrap();
        let ts = chrono::Utc::now().timestamp() / DAY * DAY - 2 * DAY + 3_600;
        let mut r = Rng::new(1);
        let mut recs = agent_runs_as_audr("cus_x", 50.0, ts, "0-0", &mut r);
        // the same slot sent again (a rerun of the seed) adds nothing
        recs.extend(agent_runs_as_audr("cus_x", 50.0, ts, "0-0", &mut Rng::new(1)));
        db.ingest_audr(&recs).unwrap().unwrap();
        let rows = db.runs_between(0, ts + DAY).unwrap();
        let by_model: Vec<(&str, i64)> = rows.iter().map(|r| (r.model.as_str(), r.runs)).collect();
        // 60% of 50 on the first model, 40% on the second
        assert_eq!(by_model, vec![("claude-opus-5-5", 30), ("gpt-6.2-astra", 20)]);
        assert!(rows.iter().all(|r| r.feature == AGENT_RUN && r.cost_micros > 0));
    }

    /// 5 Dec 2026, 12:00 utc: the seed's three months run 6 Sep to 4 Dec
    const NOW: i64 = 1_796_472_000;

    #[test]
    fn the_local_seed_finds_dollars_on_all_five_levers_with_no_stripe_call() {
        use pricelab_core::levers::{Checked, Lever};
        let db = Db::open(":memory:").unwrap();
        let snap = local(&db, NOW).unwrap();
        assert_eq!((snap.account_id.as_str(), snap.customers.len(), snap.stripe_calls), (LOCAL_ACCOUNT, 45, 0));
        let (stored, money) = crate::levers::run_local(&db, 67.0).unwrap();
        assert_eq!(stored.stripe_calls, 0);
        for lever in Lever::ALL {
            let line = money.levers.iter().find(|l| l.lever == lever).unwrap();
            assert_eq!(line.checked, Checked::Found, "{lever:?}: {}", line.reason);
            assert!(line.trailing_cents.unwrap_or(0) > 0, "{lever:?} counts no dollars");
        }
        // one customer's found cents by month, oldest first
        let found = |lever: Lever, name: &str| -> Vec<(usize, i64)> {
            let mut v: Vec<(usize, i64)> = stored.report.findings.iter().filter(|f| f.lever == lever && f.customer_name == name).map(|f| (f.month, f.found_cents)).collect();
            v.sort_unstable();
            v
        };
        // a 120 day trial on Pro ($20 a month): the second and third months are past a 30 day trial
        assert_eq!(found(Lever::Discounts, "Birchwood Dev"), vec![(1, 2_000), (2, 2_000)]);
        // 20% off Pro, agreed for the first 30 days only: $4 in each month after
        assert_eq!(found(Lever::Discounts, "Umberfield Studio"), vec![(1, 400), (2, 400)]);
        // the add-on meter drops a tenth of the agent runs: 44, 56 and 53 recorded, 38, 48 and 46
        // metered and invoiced, the gap at $0.40 a run
        assert_eq!(found(Lever::Unbilled, "Glimmerton Systems"), vec![(0, 240), (1, 320), (2, 280)]);
        // the card fails from the third invoice (due at the start of the last month): the AI
        // used in that month is after the due date
        assert_eq!(found(Lever::Unpaid, "Tamarind Studio"), vec![(2, 739)]);
        // the seven agent heavy customers lose money and run part of their agent runs on the
        // dearer of two models
        let mut cheaper: Vec<&str> = stored.report.findings.iter().filter(|f| f.lever == Lever::ModelSavings).map(|f| f.customer_name.as_str()).collect();
        cheaper.sort_unstable();
        cheaper.dedup();
        assert_eq!(cheaper, ["Bluefin Studio", "Fernhill Software", "Mosswood Cloud", "Pebble Labs", "Uplander Logistics", "Yarrow Labs", "Yewbridge Logistics"]);
    }
}
