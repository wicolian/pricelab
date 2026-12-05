//! the money levers on the server: reads what the levers need beyond the snapshot from
//! Stripe (read only, plus invoice previews, which change nothing), runs the pure detectors
//! in `pricelab_core::levers`, and keeps the findings with their state (open, actioned,
//! recovered, dismissed) in the workspace database.
//!
//! service api for the api layer (`/v1/levers`, mcp tools, webhooks):
//! - [`view`]: money found, a line per lever, every finding with what it counts
//! - [`set_state`]: a person or a later check marks a finding actioned, recovered or dismissed
//!
//! behind the `money_levers` server switch (`PRICELAB_MONEY_LEVERS=on`), off by default.

use crate::api::Ws;
use crate::db::Db;
use crate::stripe::{i, s, Form, Stripe};
use crate::sync::Snapshot;
use anyhow::{anyhow, Result};
use futures::{stream, StreamExt};
use pricelab_core::connector::BoxFuture;
use pricelab_core::engine::{Contract, Override, Qty, Rate};
use pricelab_core::levers::{
    self,
    found::{self, Mark, State},
    Discount, Facts, LeverSource, MeterDay, MeterRule, Overdue, Preview, RunStore, Settings, Terms, UsageLine,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

/// the last run, in the workspace's key/value store
pub const KEY: &str = "levers";
/// what people marked on findings, kept apart so a new run never loses it
pub const MARKS: &str = "lever_marks";
/// the billing facts the local seed wrote for its own snapshot (`pricelab seed`)
pub const LOCAL_FACTS: &str = "seed_lever_facts";

/// facts kept with the snapshot they belong to. they stand only for that snapshot: a sync
/// from Stripe saves a new snapshot, and the levers then read Stripe again
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalFacts {
    account_id: String,
    synced_at: i64,
    facts: Facts,
}

/// keeps the facts the local seed knows for the snapshot it saved
///
/// # Errors
/// the database
pub fn keep_local_facts(db: &Db, snap: &Snapshot, facts: Facts) -> Result<()> {
    db.put(LOCAL_FACTS, &LocalFacts { account_id: snap.account_id.clone(), synced_at: snap.synced_at, facts })
}

/// the local seed's facts, when the snapshot is the one the seed saved; else none
fn local_facts(db: &Db, snap: &Snapshot) -> Result<Option<Facts>> {
    Ok(db.get::<LocalFacts>(LOCAL_FACTS)?.filter(|l| l.account_id == snap.account_id && l.synced_at == snap.synced_at).map(|l| l.facts))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stored {
    pub run_at: i64,
    /// the snapshot the run read; a newer snapshot means the run is stale
    pub synced_at: i64,
    pub target_bps: u32,
    pub stripe_calls: u32,
    pub report: levers::Report,
}

/// what went wrong, so the route can answer with the right status
#[derive(Debug, thiserror::Error)]
#[allow(dead_code)] // UnknownFinding and BadRecovered come from set_state, which the api layer routes
pub enum LeversError {
    #[error("Check margin first: the levers read the last margin check")]
    NotChecked,
    #[error("No finding {0} in the last levers run")]
    UnknownFinding(String),
    #[error("Recovered is an amount of 0 or more, in cents, and only with the state recovered")]
    BadRecovered,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

// --- reading the facts from stripe ---

/// reads the facts the levers need from Stripe. every read is a GET on a read only client;
/// the only POST is an invoice preview, which prices a bill that does not exist and changes nothing
pub struct StripeFacts {
    read: Stripe,
    preview: Stripe,
    meter_in_scope: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// sum meters whose value is a count of operations (`PRICELAB_COUNT_METERS`)
    count_meters: Vec<String>,
    contracts: Vec<Contract>,
}

impl StripeFacts {
    pub fn new(ws: &Ws, contracts: Vec<Contract>) -> StripeFacts {
        let cfg = ws.cfg.clone();
        StripeFacts {
            read: ws.st.clone().read_only().why("Money levers: discounts, trials, open invoices and usage lines, read only"),
            preview: ws.st.why("Money levers: invoice preview with and without a discount past its term"),
            count_meters: cfg.count_meters.clone(),
            meter_in_scope: Box::new(move |e| cfg.meter_in_scope(e)),
            contracts,
        }
    }
}

fn date_ts(v: &str) -> Option<i64> {
    chrono::NaiveDate::parse_from_str(v.trim(), "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)).map(|d| d.and_utc().timestamp())
}

/// a decimal number of cents (Stripe `unit_amount_decimal`) as a rate, when it fits 6 decimals.
/// none for tiers and for a price that bills per package of units (`transform_quantity`, for
/// example $5 per 100 runs): its unit amount is not the price of one unit, so a gap in units is
/// left unpriced rather than valued at the package price
fn rate_of(price: &Value) -> Option<Rate> {
    if price["billing_scheme"].as_str() != Some("per_unit") || !price["transform_quantity"].is_null() {
        return None;
    }
    let dec = price["unit_amount_decimal"].as_str().map(String::from).or_else(|| price["unit_amount"].as_i64().map(|c| c.to_string()))?;
    Qty::parse(&dec).ok().map(|q| Rate(q.0))
}

/// how a Stripe meter's events add up, as the levers compare them. a Stripe `sum` meter adds a
/// value each event carries (tokens, minutes, credits); AUDR records carry no such value, so one
/// record is not one unit of it and it is not compared, unless the workspace says its value is
/// a count of operations (`count_meters`)
fn meter_formula(meter: &Value, count_meters: &[String]) -> String {
    match meter["default_aggregation"]["formula"].as_str() {
        Some("sum") if count_meters.iter().any(|m| meter["event_name"].as_str() == Some(m.as_str())) => "sum".to_string(),
        Some("sum") => levers::ledger::SUM_VALUE.to_string(),
        other => other.unwrap_or_default().to_string(),
    }
}

/// the discount Stripe took off each invoice: (created, cents), from `total_discount_amounts`
fn invoice_discounts(invoices: &[Value]) -> Vec<(i64, i64)> {
    invoices
        .iter()
        .filter(|v| !matches!(v["status"].as_str(), Some("draft" | "void")))
        .map(|v| (i(&v["created"]), v["total_discount_amounts"].as_array().into_iter().flatten().map(|d| i(&d["amount"])).sum()))
        .collect()
}

/// true when the invoices made since `since` exist and each took off exactly `diff`: then the
/// next invoice preview's discount is what the past months really lost. else the preview is a
/// guess about past months and is not used
fn preview_holds(discounts: &[(i64, i64)], since: i64, diff: i64) -> bool {
    let after: Vec<i64> = discounts.iter().filter(|(t, _)| *t >= since).map(|(_, d)| *d).collect();
    !after.is_empty() && after.iter().all(|d| *d == diff)
}

fn qty_of(v: &Value) -> Qty {
    #[allow(clippy::cast_possible_truncation)]
    let q = (v.as_f64().unwrap_or(0.0) * 1_000_000.0).round() as i64;
    Qty(q)
}

/// how often a subscription bills when that is not every month, for example `every 12 months`;
/// none when every recurring item bills every month. the next invoice preview of such a plan is
/// a whole period (a year's discount on a yearly plan), so it does not stand for a month
fn not_monthly(sub: &Value) -> Option<String> {
    sub["items"]["data"].as_array().into_iter().flatten().find_map(|item| {
        let rec = &item["price"]["recurring"];
        let every = rec["interval_count"].as_i64().unwrap_or(1);
        match rec["interval"].as_str() {
            Some("month") | None if every == 1 => None,
            Some("year") => Some(format!("every {} months", every.saturating_mul(12))),
            Some("month") | None => Some(format!("every {every} months")),
            Some(unit) if every == 1 => Some(format!("every {unit}")),
            Some(unit) => Some(format!("every {every} {unit}s")),
        }
    })
}

/// the business map's discount end for a customer: a discount override's end, else the initial term
fn contract_until(contracts: &[Contract], id: &str, name: &str) -> Option<i64> {
    let c = contracts.iter().find(|c| c.customer == id || c.customer == name)?;
    let until = c
        .overrides
        .iter()
        .find_map(|o| match o {
            Override::Discount { window, .. } => window.until,
            _ => None,
        })
        .or(c.initial_term_end)?;
    until.and_hms_opt(0, 0, 0).map(|d| d.and_utc().timestamp())
}

struct Sub {
    terms: Terms,
    /// metered items: (meter id, price id, rate)
    metered: Vec<(String, String, Option<Rate>)>,
    calls: u32,
}

impl StripeFacts {
    async fn coupon(&self, d: &Value) -> Result<(Value, u32)> {
        let c = if d["coupon"].is_object() { &d["coupon"] } else { &d["source"]["coupon"] };
        if c.is_object() {
            return Ok((c.clone(), 0));
        }
        let id = c.as_str().ok_or_else(|| anyhow!("a discount with no coupon"))?;
        Ok((self.read.get(&format!("/v1/coupons/{id}"), &Form::new()).await?, 1))
    }

    async fn total(&self, customer: &str, sub: &str, without: bool) -> Result<i64> {
        let mut f = Form::new().set("customer", customer).set("subscription", sub);
        if without {
            // an empty value: the preview inherits no discount
            f = f.set("discounts", "");
        }
        Ok(i(&self.preview.post("/v1/invoices/create_preview", &f).await?["total"]))
    }

    async fn subscription(&self, c: &crate::sync::Customer, start: i64, as_of: i64) -> Result<Sub> {
        let id = c.subscription_id.as_deref().ok_or_else(|| anyhow!("no subscription"))?;
        let sub = self.read.get(&format!("/v1/subscriptions/{id}"), &Form::new().set("expand[]", "discounts")).await?;
        let mut calls = 1;
        let mut list_month = 0i64;
        let mut metered = vec![];
        for item in sub["items"]["data"].as_array().into_iter().flatten() {
            let p = &item["price"];
            let rec = &p["recurring"];
            if rec["usage_type"].as_str() == Some("metered") {
                if let Some(m) = rec["meter"].as_str() {
                    metered.push((m.to_string(), s(&p["id"]), rate_of(p)));
                }
                continue;
            }
            let q = item["quantity"].as_i64().unwrap_or(1);
            let amount = p["unit_amount"].as_i64().unwrap_or(0).saturating_mul(q);
            let every = rec["interval_count"].as_i64().unwrap_or(1).max(1);
            list_month += match rec["interval"].as_str() {
                Some("year") => amount / (12 * every),
                Some("week") => amount * 52 / (12 * every),
                Some("day") => amount * 365 / (12 * every),
                _ => amount / every,
            };
        }
        let mut discounts = vec![];
        for d in sub["discounts"].as_array().into_iter().flatten().filter(|d| d.is_object()) {
            let (coupon, n) = self.coupon(d).await?;
            calls += n;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let bps = coupon["percent_off"].as_f64().map(|p| (p * 100.0).round().clamp(0.0, 10_000.0) as u32);
            discounts.push(Discount {
                coupon: s(&coupon["id"]),
                name: coupon["name"].as_str().map_or_else(|| s(&coupon["id"]), String::from),
                percent_off_bps: bps,
                amount_off_cents: coupon["amount_off"].as_i64(),
                duration: s(&coupon["duration"]),
                start: i(&d["start"]),
                end: d["end"].as_i64(),
            });
        }
        let (until, source) = match sub["metadata"]["pricelab_term_end"].as_str().and_then(date_ts) {
            Some(t) => (Some(t), Some("pricelab_term_end on the Stripe subscription".to_string())),
            None => match c.metadata.get("pricelab_term_end").and_then(|v| date_ts(v)) {
                Some(t) => (Some(t), Some("pricelab_term_end on the Stripe customer".to_string())),
                None => match contract_until(&self.contracts, &c.id, &c.name) {
                    Some(t) => (Some(t), Some("the contract in the approved business map".to_string())),
                    None => (None, None),
                },
            },
        };
        let active = discounts.iter().any(|d| d.end.is_none_or(|e| e > as_of));
        // a `once` coupon has no end date either, but it is used up on the first invoice
        let free_since = discounts.iter().find(|d| d.percent_off_bps == Some(10_000) && d.end.is_none() && d.duration == "forever").map(|d| d.start);
        let past_term = until.is_some_and(|u| u <= as_of) && active;
        let every = not_monthly(&sub);
        // a plan that does not bill every month gets no preview: it would price a whole period
        let preview = if every.is_none() && (past_term || free_since.is_some()) {
            let both = async { Ok::<_, anyhow::Error>((self.total(&c.id, id, false).await?, self.total(&c.id, id, true).await?)) };
            calls += 2;
            match both.await {
                Ok((with, without)) => {
                    // the preview prices the next invoice; it stands for the past months only when
                    // the invoices since the term (or the coupon) took off the same amount
                    let since = if past_term { until.unwrap_or(start) } else { free_since.unwrap_or(start) }.max(start);
                    calls += 1;
                    let past = self.read.list_all("/v1/invoices", &Form::new().set("customer", &c.id).set("subscription", id).set("created[gte]", start)).await?;
                    if preview_holds(&invoice_discounts(&past), since, without - with) {
                        Some(Preview { with_discount_cents: with, without_discount_cents: without })
                    } else {
                        tracing::info!(target: "pricelab::levers", customer = %c.id, "past invoices do not show the previewed discount, so the months are an estimate");
                        None
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "pricelab::levers", customer = %c.id, "invoice preview failed, using list price times the discount: {e:#}");
                    None
                }
            }
        } else {
            None
        };
        Ok(Sub {
            terms: Terms {
                customer: c.id.clone(),
                subscription: id.to_string(),
                status: s(&sub["status"]),
                trial_start: sub["trial_start"].as_i64(),
                trial_end: sub["trial_end"].as_i64(),
                list_month_cents: list_month,
                discounts,
                discount_until: until,
                term_source: source,
                preview,
                not_monthly: every,
            },
            metered,
            calls,
        })
    }

    async fn overdue(&self, c: &crate::sync::Customer) -> Result<Option<Overdue>> {
        let open = self.read.list_all("/v1/invoices", &Form::new().set("customer", &c.id).set("status", "open")).await?;
        let due = |inv: &Value| inv["due_date"].as_i64().or_else(|| inv["status_transitions"]["finalized_at"].as_i64()).unwrap_or_else(|| i(&inv["created"]));
        Ok(open.iter().min_by_key(|inv| due(inv)).map(|inv| Overdue {
            customer: c.id.clone(),
            status: c.sub_status.clone(),
            invoice: s(&inv["id"]),
            due: due(inv),
            amount_due_cents: i(&inv["amount_remaining"]),
        }))
    }

    /// invoice lines of the metered prices on this customer's subscription
    async fn lines(&self, customer: &str, from: i64, priced: &HashMap<String, (String, Option<Rate>)>) -> Result<(Vec<UsageLine>, u32)> {
        let invoices = self.read.list_all("/v1/invoices", &Form::new().set("customer", customer).set("created[gte]", from)).await?;
        let mut calls = 1;
        let mut out = vec![];
        for inv in invoices.iter().filter(|v| !matches!(v["status"].as_str(), Some("draft" | "void"))) {
            let mut lines = inv["lines"]["data"].as_array().cloned().unwrap_or_default();
            if inv["lines"]["has_more"].as_bool() == Some(true) {
                lines = self.read.list_all(&format!("/v1/invoices/{}/lines", s(&inv["id"])), &Form::new()).await?;
                calls += 1;
            }
            for l in &lines {
                let price = l["pricing"]["price_details"]["price"].as_str().or_else(|| l["price"]["id"].as_str()).unwrap_or("");
                let Some((meter, rate)) = priced.get(price) else { continue };
                out.push(UsageLine {
                    customer: customer.to_string(),
                    meter: meter.clone(),
                    invoice: s(&inv["id"]),
                    period_start: i(&l["period"]["start"]),
                    period_end: i(&l["period"]["end"]),
                    quantity: qty_of(&l["quantity"]),
                    rate: *rate,
                });
            }
        }
        Ok((out, calls))
    }

    #[allow(clippy::too_many_lines)]
    async fn read_all(&self, snap: &Snapshot) -> Result<Facts> {
        let mut facts = Facts { terms_read: true, overdue_read: true, lines_read: true, ..Facts::default() };
        let start = snap.windows.first().map_or(snap.as_of, |w| w.start);
        let end = snap.windows.last().map_or(snap.as_of, |w| w.end);
        // meters and how they add up
        let mut meter_names: HashMap<String, String> = HashMap::new();
        match self.read.list_all("/v1/billing/meters", &Form::new()).await {
            Ok(ms) => {
                for m in ms {
                    let ev = s(&m["event_name"]);
                    if !(self.meter_in_scope)(&ev) {
                        continue;
                    }
                    meter_names.insert(s(&m["id"]), ev.clone());
                    facts.meters.push(MeterRule { event_name: ev, formula: meter_formula(&m, &self.count_meters), rate: None });
                }
            }
            Err(e) => {
                tracing::warn!(target: "pricelab::levers", "meters not read: {e:#}");
                facts.lines_read = false;
            }
        }
        facts.calls += 1;

        // subscriptions: discounts, trials and metered prices, four at a time
        let with_sub: Vec<_> = snap.customers.iter().filter(|c| c.subscription_id.is_some() && c.sub_status != "canceled").collect();
        let mut reads: Vec<BoxFuture<'_, (String, Result<Sub>)>> = vec![];
        for c in &with_sub {
            let id = c.id.clone();
            let read = self.subscription(c, start, snap.as_of);
            reads.push(Box::pin(async move { (id, read.await) }));
        }
        let subs: Vec<(String, Result<Sub>)> = stream::iter(reads).buffer_unordered(4).collect().await;
        let mut priced: HashMap<String, HashMap<String, (String, Option<Rate>)>> = HashMap::new();
        for (id, r) in subs {
            match r {
                Ok(sub) => {
                    facts.calls += sub.calls;
                    for (meter_id, price, rate) in sub.metered {
                        if let Some(ev) = meter_names.get(&meter_id) {
                            priced.entry(id.clone()).or_default().insert(price, (ev.clone(), rate));
                        }
                    }
                    facts.terms.push(sub.terms);
                }
                Err(e) => {
                    tracing::warn!(target: "pricelab::levers", customer = %id, "subscription not read: {e:#}");
                    facts.terms_read = false;
                }
            }
        }
        facts.terms.sort_by(|a, b| a.customer.cmp(&b.customer));

        // open invoices of past due and unpaid customers
        for c in snap.customers.iter().filter(|c| c.sub_status == "past_due" || c.sub_status == "unpaid") {
            facts.calls += 1;
            match self.overdue(c).await {
                Ok(Some(o)) => facts.overdue.push(o),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(target: "pricelab::levers", customer = %c.id, "open invoices not read: {e:#}");
                    facts.overdue_read = false;
                }
            }
        }

        // usage lines and the daily meter for customers with a usage price
        let mut ids: Vec<&String> = priced.keys().collect();
        ids.sort();
        for id in ids {
            let Some(p) = priced.get(id) else { continue };
            match self.lines(id, start, p).await {
                Ok((lines, n)) => {
                    facts.calls += n;
                    facts.usage_lines.extend(lines);
                }
                Err(e) => {
                    tracing::warn!(target: "pricelab::levers", customer = %id, "usage invoice lines not read: {e:#}");
                    facts.lines_read = false;
                }
            }
        }
        let mut pairs: Vec<(String, String)> = facts.usage_lines.iter().map(|l| (l.customer.clone(), l.meter.clone())).collect();
        pairs.sort();
        pairs.dedup();
        for (customer, meter) in pairs {
            let Some(meter_id) = meter_names.iter().find(|(_, ev)| **ev == meter).map(|(id, _)| id.clone()) else { continue };
            let q = Form::new().set("customer", &customer).set("start_time", start).set("end_time", end).set("value_grouping_window", "day");
            facts.calls += 1;
            match self.read.list_all(&format!("/v1/billing/meters/{meter_id}/event_summaries"), &q).await {
                Ok(rows) => facts.meter_days.extend(rows.iter().map(|r| MeterDay {
                    customer: customer.clone(),
                    meter: meter.clone(),
                    day: i(&r["start_time"]),
                    value: qty_of(&r["aggregated_value"]),
                })),
                Err(e) => {
                    tracing::warn!(target: "pricelab::levers", customer = %customer, "daily meter totals not read: {e:#}");
                    facts.lines_read = false;
                }
            }
        }
        Ok(facts)
    }
}

impl LeverSource for StripeFacts {
    fn facts<'a>(&'a self, snap: &'a Snapshot) -> BoxFuture<'a, Result<Facts>> {
        Box::pin(self.read_all(snap))
    }
}

// --- the service ---

/// one run at a time per workspace
static RUNNING: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

fn lock_for(ws: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = RUNNING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(ws.to_string()).or_default().clone()
}

/// false when part of the ai cost is estimated from usage or split from a provider total
fn cost_exact(db: &Db, snap: &Snapshot) -> Result<bool> {
    if snap.customers.iter().any(|c| c.months.iter().any(|m| m.cost_estimated)) {
        return Ok(false);
    }
    let (from, to) = (snap.windows.first().map_or(0, |w| w.start), snap.windows.last().map_or(0, |w| w.end));
    Ok(db.split_cost_count(from, to)? == 0)
}

/// runs every lever on the workspace's last snapshot and keeps the result
///
/// # Errors
/// no snapshot yet, the database, or a Stripe read the levers can not do without
pub async fn run(ws: &Ws, target_pct: f64) -> Result<Stored, LeversError> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or(LeversError::NotChecked)?;
    let lock = lock_for(&ws.id);
    let _guard = lock.lock().await;
    let t0 = std::time::Instant::now();
    tracing::info!(target: "pricelab::levers", ws = %ws.id, "levers run start");
    // the local seed's snapshot carries its own facts; any other snapshot reads Stripe
    let facts = match local_facts(&ws.db, &snap)? {
        Some(f) => f,
        None => {
            let contracts = crate::ontology::approved(&ws.db)?.map(|o| o.pricing.contracts).unwrap_or_default();
            StripeFacts::new(ws, contracts).facts(&snap).await?
        }
    };
    let stored = detect_and_keep(&ws.db, &snap, &facts, target_pct)?;
    tracing::info!(target: "pricelab::levers", ws = %ws.id, findings = stored.report.findings.len(), stripe_calls = facts.calls, took_ms = t0.elapsed().as_millis(), "levers run done");
    Ok(stored)
}

fn detect_and_keep(db: &Db, snap: &Snapshot, facts: &Facts, target_pct: f64) -> Result<Stored, LeversError> {
    let (from, to) = (snap.windows.first().map_or(0, |w| w.start), snap.windows.last().map_or(0, |w| w.end));
    let runs = db.runs_between(from, to)?;
    let settings = Settings::all_on(target_pct, cost_exact(db, snap)?);
    let report = levers::detect(&levers::Inputs { snap, facts, runs: &runs, costs: db, settings: &settings }).map_err(|e| anyhow!("{e}"))?;
    let stored = Stored { run_at: chrono::Utc::now().timestamp(), synced_at: snap.synced_at, target_bps: settings.target_bps, stripe_calls: facts.calls, report };
    db.put(KEY, &stored)?;
    Ok(stored)
}

/// runs every lever on the local seed's snapshot with the facts the seed kept, with no
/// Stripe client at all: what `pricelab seed` prints
///
/// # Errors
/// no snapshot, a snapshot the local seed did not write, or the database
pub fn run_local(db: &Db, target_pct: f64) -> Result<(Stored, found::MoneyFound), LeversError> {
    let snap: Snapshot = db.get("snapshot")?.ok_or(LeversError::NotChecked)?;
    let facts = local_facts(db, &snap)?.ok_or_else(|| anyhow!("the snapshot is not the local seed's, so its levers read Stripe"))?;
    let stored = detect_and_keep(db, &snap, &facts, target_pct)?;
    let marks: BTreeMap<String, Mark> = db.get(MARKS)?.unwrap_or_default();
    let money = found::money_found(&stored.report, &marks).map_err(|e| anyhow!("{e}"))?;
    Ok((stored, money))
}

/// money found and the levers, from the last run when it read the current snapshot at the
/// same target, else from a new run
///
/// # Errors
/// see [`run`]
pub async fn view(ws: &Ws, target_pct: f64, refresh: bool) -> Result<Value, LeversError> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or(LeversError::NotChecked)?;
    let target_bps = levers::pct_to_bps(target_pct);
    let stored = match ws.db.get::<Stored>(KEY)? {
        Some(st) if !refresh && st.synced_at == snap.synced_at && st.target_bps == target_bps => st,
        _ => run(ws, target_pct).await?,
    };
    let marks: BTreeMap<String, Mark> = ws.db.get(MARKS)?.unwrap_or_default();
    let money = found::money_found(&stored.report, &marks).map_err(|e| anyhow!("{e}"))?;
    let counted: HashMap<&str, &found::Counted> = money.counted.iter().map(|c| (c.id.as_str(), c)).collect();
    let findings: Vec<Value> = stored
        .report
        .findings
        .iter()
        .map(|f| {
            let c = counted.get(f.id.as_str());
            let mut v = json!(f);
            v["state"] = json!(c.map_or(State::Open, |c| c.state));
            v["counted_cents"] = json!(c.map_or(0, |c| c.counted_cents));
            v["recovered_cents"] = json!(c.map_or(0, |c| c.recovered_cents));
            v
        })
        .collect();
    Ok(json!({
        "flag": "money_levers",
        "money_found": {
            "headline": money.headline,
            "monthly_cents": money.monthly_cents,
            "trailing_cents": money.trailing_cents,
            "months": money.months,
            "recovered_cents": money.recovered_cents,
            "confirmed_monthly_cents": money.confirmed_monthly_cents,
            "estimate_monthly_cents": money.estimate_monthly_cents,
        },
        "levers": money.levers,
        "findings": findings,
        "over_billed": stored.report.over_billed,
        "target_margin_pct": f64::from(stored.target_bps) / 100.0,
        "run_at": stored.run_at,
        "synced_at": stored.synced_at,
        "stripe_calls": stored.stripe_calls,
    }))
}

/// marks one finding. `recovered_cents` only with [`State::Recovered`]; money found clamps it
/// to what the finding counts
///
/// # Errors
/// an unknown finding, a bad amount, or the database
#[allow(dead_code)] // the api layer's PATCH /v1/levers/findings/{id} calls it; tested here
pub fn set_state(db: &Db, id: &str, state: State, recovered_cents: Option<i64>) -> Result<Mark, LeversError> {
    let stored: Stored = db.get(KEY)?.ok_or(LeversError::NotChecked)?;
    if !stored.report.findings.iter().any(|f| f.id == id) {
        return Err(LeversError::UnknownFinding(id.to_string()));
    }
    let recovered = match (state, recovered_cents) {
        (State::Recovered, Some(c)) if c >= 0 => c,
        (_, None) => 0,
        _ => return Err(LeversError::BadRecovered),
    };
    let mut marks: BTreeMap<String, Mark> = db.get(MARKS)?.unwrap_or_default();
    let mark = Mark { state, recovered_cents: recovered };
    marks.insert(id.to_string(), mark);
    db.put(MARKS, &marks)?;
    tracing::info!(target: "pricelab::levers", finding = id, state = ?state, "finding marked");
    Ok(mark)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pricelab_core::levers::fixtures::{ready, Leaky};

    fn db() -> Db {
        Db::open(":memory:").unwrap()
    }

    fn stored(db: &Db) -> Stored {
        let biz = Leaky::new();
        let snap = biz.costed().unwrap();
        let facts = ready(biz.facts(&snap)).unwrap();
        let report = levers::detect(&levers::Inputs { snap: &snap, facts: &facts, runs: &biz.runs, costs: &biz, settings: &Settings::all_on(67.0, true) }).unwrap();
        let st = Stored { run_at: 1, synced_at: snap.synced_at, target_bps: 6_700, stripe_calls: 0, report };
        db.put(KEY, &st).unwrap();
        st
    }

    /// a workspace whose Stripe client has no key: any Stripe read fails
    fn keyless_ws(db: Db) -> Ws {
        let cfg = crate::config::Config::from_env().unwrap();
        let st = Stripe::new(String::new(), None).unwrap();
        Ws {
            id: "levers-local".into(),
            cfg: cfg.clone(),
            billing: Arc::new(crate::sync::stripe_billing(&st.clone().read_only(), &cfg)),
            usage: None,
            cost_sources: crate::sources::workspace_sources("levers-local", &cfg),
            st,
            db,
            metronome: None,
            replay: Default::default(),
            switch: Default::default(),
            crash: Default::default(),
            syncing: Default::default(),
            seeding: Default::default(),
            account: Value::Null,
            visitor: true,
            last_seen: Default::default(),
            warm: Default::default(),
            warm_error: Default::default(),
            link: None,
        }
    }

    #[tokio::test]
    async fn the_levers_read_the_local_seed_facts_only_for_the_snapshot_the_seed_saved() {
        let db = db();
        crate::seed::local(&db, 1_796_472_000).unwrap();
        // the run the levers route makes: the seed's own facts, no Stripe read
        let st = run(&keyless_ws(db.clone()), 67.0).await.unwrap();
        assert_eq!(st.stripe_calls, 0);
        assert!(st.report.statuses.iter().all(|s| s.checked == levers::Checked::Found), "{:?}", st.report.statuses);
        // a sync from Stripe saves a newer snapshot, or one of another account: the seed's
        // facts do not stand for it, and the levers read Stripe for it
        let seeded: Snapshot = db.get("snapshot").unwrap().unwrap();
        let mut newer = seeded.clone();
        newer.synced_at += 1;
        let mut other = seeded.clone();
        other.account_id = "acct_1Real".into();
        assert!(local_facts(&db, &seeded).unwrap().is_some());
        assert!(local_facts(&db, &newer).unwrap().is_none());
        assert!(local_facts(&db, &other).unwrap().is_none());
        db.put("snapshot", &newer).unwrap();
        assert!(run_local(&db, 67.0).is_err());
    }

    #[test]
    fn a_mark_survives_and_counts_in_money_found() {
        let db = db();
        let st = stored(&db);
        let unpaid = st.report.findings.iter().find(|f| f.lever == levers::Lever::Unpaid).unwrap().id.clone();
        set_state(&db, &unpaid, State::Recovered, Some(9_999)).unwrap();
        // a new run writes the report again; the marks are kept apart and still apply
        let st = stored(&db);
        let marks: BTreeMap<String, Mark> = db.get(MARKS).unwrap().unwrap();
        let money = found::money_found(&st.report, &marks).unwrap();
        assert_eq!(money.recovered_cents, 800, "recovered is clamped to the $8.00 the finding counts");
    }

    #[test]
    fn a_mark_needs_a_known_finding_and_a_sane_amount() {
        let db = db();
        let st = stored(&db);
        let id = st.report.findings[0].id.clone();
        assert!(matches!(set_state(&db, "margin:nobody:0", State::Dismissed, None), Err(LeversError::UnknownFinding(_))));
        assert!(matches!(set_state(&db, &id, State::Recovered, Some(-5)), Err(LeversError::BadRecovered)));
        assert!(matches!(set_state(&db, &id, State::Dismissed, Some(5)), Err(LeversError::BadRecovered)));
        assert_eq!(set_state(&db, &id, State::Dismissed, None).unwrap().state, State::Dismissed);
    }

    fn record(id: &str, component: &str, span: &str, now: i64) -> crate::audr::AudrRec {
        let when = chrono::DateTime::from_timestamp(now - 3_600, 0).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let v = json!({
            "spec_version": "1.0.0",
            "record_id": id,
            "emitter": {"component": component, "name": "fixture", "version": "1.0.0"},
            "timing": {"event_time": when},
            "resource": {"provider": "anthropic", "type": "model", "name": "opus-x", "operation": "generation", "modality": "text"},
            "run": {"run_id": "01K4N8B0M2C5F7H9J1L3N6P8QR", "span_id": span},
            "attribution": {"environment": "production", "account_id": "cus_varnow", "labels": {"feature": "agent_run"}},
            "usage": {"llm": {"input_tokens": 1_000, "output_tokens": 200}},
            "cost": {"total_cost": 1.2, "currency": "USD"}
        });
        let crate::audr::Parsed::Keep(r) = crate::audr::parse(&v, now).unwrap() else { panic!("expected a kept record") };
        r
    }

    #[test]
    fn one_operation_is_one_run_even_when_two_emitters_report_it() {
        let now = chrono::Utc::now().timestamp();
        let db = db();
        // span 1 from the router and the provider (one operation), span 2 from the router
        let recs = [record("01K4N8D2J4P7Q9R3S6T8V1W5X1", "router", "s1", now), record("01K4N8D2J4P7Q9R3S6T8V1W5X2", "provider", "s1", now), record("01K4N8D2J4P7Q9R3S6T8V1W5X3", "router", "s2", now)];
        db.ingest_audr(&recs).unwrap().unwrap();
        let rows = db.runs_between(0, now + 86_400).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].customer.as_str(), rows[0].feature.as_str(), rows[0].runs, rows[0].cost_micros), ("cus_varnow", "agent_run", 2, 2_400_000));
        assert_eq!(rows[0].day % 86_400, 0, "runs are bucketed by utc day");
    }

    #[test]
    fn a_stripe_sum_meter_is_a_different_unit_and_never_compared() {
        // a Stripe sum meter adds a value per event (tokens, minutes, credits). the fixture's
        // 60 recorded runs against a meter total of 54 are then not a 6 unit gap
        assert_eq!(meter_formula(&json!({"default_aggregation": {"formula": "count"}}), &[]), "count");
        // a sum meter the workspace says counts operations is compared
        let counted = json!({"event_name": "agent_run", "default_aggregation": {"formula": "sum"}});
        assert_eq!(meter_formula(&counted, &["agent_run".to_string()]), "sum");
        let biz = Leaky::new();
        let mut facts = biz.facts.clone();
        for m in &mut facts.meters {
            m.formula = meter_formula(&json!({"event_name": m.event_name, "default_aggregation": {"formula": "sum"}}), &[]);
        }
        let out = levers::ledger::detect(&biz.snapshot, &facts, &biz.runs, &Settings::all_on(67.0, true)).unwrap();
        assert!(out.findings.is_empty(), "{:?}", out.findings.iter().map(|f| f.found_cents).collect::<Vec<_>>());
        assert!(out.status.notes.iter().any(|n| n.contains("Meter agent_run") && n.contains("different unit")), "{:?}", out.status.notes);
    }

    #[test]
    fn a_price_per_package_of_units_has_no_per_unit_rate() {
        // $5.00 per 100 runs: the unit amount is the package price, not the price of a run
        let per_100 = json!({"billing_scheme": "per_unit", "unit_amount_decimal": "500", "transform_quantity": {"divide_by": 100, "round": "up"}});
        assert_eq!(rate_of(&per_100), None);
        let per_run = json!({"billing_scheme": "per_unit", "unit_amount_decimal": "40", "transform_quantity": null});
        assert_eq!(rate_of(&per_run), Some(Rate::cents(40)));
    }

    #[test]
    fn a_preview_stands_for_past_months_only_when_their_invoices_took_the_same_off() {
        let inv = |created: i64, status: &str, amounts: &[i64]| json!({"created": created, "status": status, "total_discount_amounts": amounts.iter().map(|a| json!({"amount": a})).collect::<Vec<_>>()});
        let invoices = [inv(100, "paid", &[1_980]), inv(200, "paid", &[1_000, 980]), inv(250, "draft", &[5]), inv(50, "paid", &[0])];
        let d = invoice_discounts(&invoices);
        assert_eq!(d, vec![(100, 1_980), (200, 1_980), (50, 0)]);
        // since the term (day 90): both invoices took $19.80 off, as the preview says
        assert!(preview_holds(&d, 90, 1_980));
        // the preview says $25.00 a month, the invoices $19.80: the preview is not what was lost
        assert!(!preview_holds(&d, 90, 2_500));
        // no invoice since the term: nothing confirms the preview
        assert!(!preview_holds(&d, 300, 1_980));
    }

    #[test]
    fn only_a_plan_billed_every_month_has_a_preview_that_stands_for_a_month() {
        let sub = |items: &[(&str, i64)]| json!({"items": {"data": items.iter().map(|(i, n)| json!({"price": {"recurring": {"interval": i, "interval_count": n}}})).collect::<Vec<_>>()}});
        assert_eq!(not_monthly(&sub(&[("month", 1), ("month", 1)])), None);
        assert_eq!(not_monthly(&sub(&[("year", 1)])).as_deref(), Some("every 12 months"));
        assert_eq!(not_monthly(&sub(&[("month", 3)])).as_deref(), Some("every 3 months"));
        assert_eq!(not_monthly(&sub(&[("month", 1), ("week", 2)])).as_deref(), Some("every 2 weeks"));
    }

    #[test]
    fn the_business_map_term_is_a_discount_end_else_the_initial_term() {
        let mut c = pricelab_core::engine::fixtures::enterprise();
        c.customer = "cus_1".into();
        let terms = contract_until(std::slice::from_ref(&c), "cus_1", "x");
        assert!(terms.is_some());
        assert_eq!(contract_until(&[c], "cus_2", "y"), None);
    }
}
