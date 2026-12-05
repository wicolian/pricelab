//! replay: what each real customer would have paid in each of the last three
//! months under each proposed model. every number comes from stripe's
//! invoice preview (POST /v1/invoices/create_preview), not from our math.
//!
//! metered prices only preview the live period's usage, so for past months
//! pricelab prices the same tiers as licensed "shadow" prices and passes the
//! month's real meter usage as the quantity. stripe still does the tier math,
//! the coupons and the totals.

use crate::{
    margin::pct,
    pricing::{Component, Kind, PricingModel, Proposals},
    stripe::{i, s, Form, Stripe},
    sync::Snapshot,
};
use anyhow::{Context, Result};
use futures::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Row {
    pub customer: String,
    pub name: String,
    pub plan: String,
    pub actual_cents: Vec<i64>,
    pub cost_cents: Vec<i64>,
    /// the customer's billing currency: paid and replayed amounts are in it
    #[serde(default)]
    pub currency: String,
    /// the customer's country (two letters, from their stripe address), empty when unknown
    #[serde(default)]
    pub country: String,
    /// multiply an amount in that currency's smallest unit by this to get us cents (1 for usd)
    #[serde(default)]
    pub to_usd: f64,
    /// model id -> stripe preview total per window
    pub models: BTreeMap<String, Vec<i64>>,
    /// model id -> preview invoice ids (retrievable for 72h)
    pub previews: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelResult {
    pub id: String,
    pub name: String,
    pub revenue_cents: i64,
    pub cost_cents: i64,
    pub margin_pct: f64,
    pub loss_customers: usize,
    pub pay_more: usize,
    pub pay_less: usize,
    pub same: usize,
    pub median_change_pct: f64,
    pub biggest_rise: Option<(String, f64)>,
    pub revenue_by_window: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Replay {
    pub status: String,
    pub done: usize,
    pub total: usize,
    pub started_at: i64,
    pub finished_at: i64,
    pub proposals_hash: String,
    pub baseline: ModelResult,
    pub results: Vec<ModelResult>,
    pub rows: Vec<Row>,
    pub shadow_prices: BTreeMap<String, String>,
    pub stripe_previews: usize,
    pub error: Option<String>,
    pub took_ms: u128,
}

pub fn shadow_key(m: &PricingModel, plan: &str, c: &Component) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(format!("{}|{}|{}|{:?}|{}|{}|{}", m.id, plan, c.key, c.kind, c.amount_cents, c.included, c.unit_cents));
    format!("pl_shadow_{}", hex::encode(&h.finalize()[..8]))
}

/// stripe's rate (us dollars for one unit) for each currency other than usd that customers pay in
pub type Rates = BTreeMap<String, f64>;

/// the shadow key for an account where some customers pay in other currencies: those prices
/// carry currency options, so they get their own key. all-usd accounts keep the plain key
fn keyed(key: String, rates: &Rates) -> String {
    if rates.is_empty() {
        key
    } else {
        format!("{key}_{}", rates.keys().cloned().collect::<Vec<_>>().join("_"))
    }
}

/// currency options on a shadow price: pricelab's local price for each currency (see local
/// prices), so a customer who pays in pounds is replayed in pounds, as stripe would bill them
fn currency_options(mut f: Form, c: &Component, rates: &Rates) -> Form {
    for (cur, rate) in rates {
        let o = format!("currency_options[{cur}]");
        match c.kind {
            Kind::Flat | Kind::PerSeat => f.push(format!("{o}[unit_amount]"), crate::local::local_amount(c.amount_cents, cur, *rate)),
            Kind::Usage => {
                let unit = format!("{:.6}", crate::local::local_rate(c.unit_cents, cur, *rate));
                if c.included > 0 {
                    f.push(format!("{o}[tiers][0][up_to]"), c.included);
                    f.push(format!("{o}[tiers][0][unit_amount]"), 0);
                    f.push(format!("{o}[tiers][1][up_to]"), "inf");
                    f.push(format!("{o}[tiers][1][unit_amount_decimal]"), unit);
                } else {
                    f.push(format!("{o}[unit_amount_decimal]"), unit);
                }
            }
        }
    }
    f
}

/// price params shared by the shadow (licensed) and live (metered) versions
pub fn price_form(c: &Component, currency: &str) -> Form {
    let mut f = Form::new().set("currency", currency).set("recurring[interval]", "month");
    match c.kind {
        Kind::Flat | Kind::PerSeat => f = f.set("unit_amount", c.amount_cents),
        Kind::Usage => {
            if c.included > 0 {
                f = f
                    .set("billing_scheme", "tiered")
                    .set("tiers_mode", "graduated")
                    .set("tiers[0][up_to]", c.included)
                    .set("tiers[0][unit_amount]", 0)
                    .set("tiers[1][up_to]", "inf")
                    .set("tiers[1][unit_amount_decimal]", format!("{:.4}", c.unit_cents));
            } else {
                f = f.set("unit_amount_decimal", format!("{:.4}", c.unit_cents));
            }
        }
    }
    f
}

async fn ensure_shadow_prices(st: &Stripe, p: &Proposals, rates: &Rates) -> Result<BTreeMap<String, String>> {
    let mut wanted: Vec<(String, &PricingModel, &str, &Component)> = vec![];
    for m in &p.models {
        for t in &m.tiers {
            for c in &t.components {
                wanted.push((keyed(shadow_key(m, &t.plan, c), rates), m, t.plan.as_str(), c));
            }
        }
    }
    let mut found = BTreeMap::new();
    for chunk in wanted.chunks(10) {
        let mut q = Form::new();
        for (n, (k, ..)) in chunk.iter().enumerate() {
            q.push(format!("lookup_keys[{n}]"), k);
        }
        q.push("limit", 10);
        for pr in st.get("/v1/prices", &q).await?["data"].as_array().cloned().unwrap_or_default() {
            found.insert(s(&pr["lookup_key"]), s(&pr["id"]));
        }
    }
    let missing: Vec<_> = wanted.iter().filter(|(k, ..)| !found.contains_key(k)).collect();
    if !missing.is_empty() {
        let product = st
            .post(
                "/v1/products",
                &Form::new()
                    .set("name", "pricelab replay prices")
                    .set("description", "licensed twins of proposed prices, used only for invoice previews")
                    .set("metadata[pricelab_role]", "shadow"),
            )
            .await?;
        let pid = s(&product["id"]);
        for (k, m, plan, c) in missing {
            let f = currency_options(price_form(c, "usd"), c, rates)
                .set("product", &pid)
                .set("lookup_key", k)
                .set("nickname", format!("{} / {} / {}", m.name, plan, c.label))
                .set("metadata[pricelab_role]", "shadow")
                .set("metadata[model]", &m.id);
            let pr = st.post("/v1/prices", &f).await.with_context(|| format!("Shadow price {}", c.label))?;
            found.insert(k.clone(), s(&pr["id"]));
        }
    }
    Ok(found)
}

pub type Shared = Arc<Mutex<Replay>>;

/// `detached`: the previews run in pricelab's own sandbox, not in the account being replayed
/// (a live or read-only connection). stripe then prices each month for a customer described by
/// country and currency instead of the real customer id, and account-specific coupons are left out
pub async fn run(st: Stripe, detached: bool, snap: Snapshot, p: Proposals, state: Shared) -> Result<Replay> {
    let t0 = std::time::Instant::now();
    // customers who pay in another currency are replayed in it: stripe's rate for each one
    let mut rates = Rates::new();
    let others: Vec<String> = snap.customers.iter().map(|c| c.currency.to_lowercase()).filter(|c| !c.is_empty() && c != "usd").collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    if !others.is_empty() {
        let refs: Vec<&str> = others.iter().map(String::as_str).collect();
        let q = st.why("Replay: Stripe's rates for customers who pay in another currency").fx_rates("usd", &refs).await.context("Stripe rates for other currencies")?;
        for cur in &others {
            let r = q["rates"][cur.as_str()]["rate_details"]["base_rate"].as_f64().or_else(|| q["rates"][cur.as_str()]["exchange_rate"].as_f64());
            match r {
                Some(r) if r > 0.0 => {
                    rates.insert(cur.clone(), r);
                }
                _ => anyhow::bail!("Stripe has no rate for {}, so customers who pay in it cannot be replayed", cur.to_uppercase()),
            }
        }
    }
    let shadow = ensure_shadow_prices(&st.why("Replay: licensed twin prices so Stripe can price past months"), &p, &rates).await?;
    let nw = snap.windows.len();
    let mut jobs = vec![];
    for (ci, c) in snap.customers.iter().enumerate() {
        let _ = c;
        for mi in 0..p.models.len() {
            for wi in 0..nw {
                jobs.push((ci, mi, wi));
            }
        }
    }
    {
        let mut s = state.lock().unwrap();
        s.total = jobs.len();
        s.shadow_prices = shadow.clone();
    }
    let rows: Arc<Mutex<HashMap<(usize, usize), Vec<(usize, i64, String)>>>> = Arc::new(Mutex::new(HashMap::new()));
    let snap_ref = &snap;
    let p_ref = &p;
    let shadow_ref = &shadow;
    let rates_ref = &rates;
    let results = stream::iter(jobs)
        .map(|(ci, mi, wi)| {
            let st = st.clone();
            let rows = rows.clone();
            let state = state.clone();
            async move {
                let c = &snap_ref.customers[ci];
                let m = &p_ref.models[mi];
                let st = st.why(format!("Replay: {} in {}, priced as {}", c.name, snap_ref.windows[wi].label, m.name.to_lowercase()));
                let tier = m.tier_for(&c.plan).context("Model has no tiers")?;
                let usage = &c.months[wi].usage;
                let mut f = if detached {
                    let mut f = Form::new().set("currency", &c.currency).set("customer_details[tax_exempt]", "none");
                    if !c.country.is_empty() {
                        f.push("customer_details[address][country]", &c.country);
                    }
                    f
                } else {
                    Form::new().set("customer", &c.id).set("currency", &c.currency)
                };
                let mut n = 0;
                for comp in &tier.components {
                    let q = m.quantity(comp, c.seats, usage);
                    if q <= 0.0 {
                        continue;
                    }
                    let key = keyed(crate::replay::shadow_key(m, &tier.plan, comp), rates_ref);
                    f.push(format!("subscription_details[items][{n}][price]"), &shadow_ref[&key]);
                    f.push(format!("subscription_details[items][{n}][quantity]"), q as i64);
                    n += 1;
                }
                if let Some(coupon) = c.discount_coupon.as_ref().filter(|_| !detached) {
                    f.push("discounts[0][coupon]", coupon);
                }
                let (total, id) = if n == 0 {
                    (0, String::new())
                } else {
                    let inv = st.post("/v1/invoices/create_preview", &f).await?;
                    (i(&inv["total"]), s(&inv["id"]))
                };
                rows.lock().unwrap().entry((ci, mi)).or_default().push((wi, total, id));
                state.lock().unwrap().done += 1;
                anyhow::Ok(())
            }
        })
        .buffer_unordered(12)
        .collect::<Vec<_>>()
        .await;
    let errors: Vec<String> = results.into_iter().filter_map(|r| r.err().map(|e| format!("{e:#}"))).collect();
    if errors.len() > 0 {
        anyhow::bail!("{} previews failed, first: {}", errors.len(), errors[0]);
    }

    let rows_map = rows.lock().unwrap().clone();
    let mut out_rows = vec![];
    for (ci, c) in snap.customers.iter().enumerate() {
        let mut row = Row {
            customer: c.id.clone(),
            name: c.name.clone(),
            plan: c.plan.clone(),
            actual_cents: c.months.iter().map(|m| m.billed_cents).collect(),
            cost_cents: c.months.iter().map(|m| m.cost_micros / 10_000).collect(),
            currency: c.currency.to_lowercase(),
            country: c.country.to_uppercase(),
            to_usd: rates.get(&c.currency.to_lowercase()).map(|r| if crate::local::zero_decimal(&c.currency.to_lowercase()) { r * 100.0 } else { *r }).unwrap_or(1.0),
            ..Default::default()
        };
        for (mi, m) in p.models.iter().enumerate() {
            let mut totals = vec![0i64; nw];
            let mut ids = vec![String::new(); nw];
            for (wi, t, id) in rows_map.get(&(ci, mi)).cloned().unwrap_or_default() {
                totals[wi] = t;
                ids[wi] = id;
            }
            row.models.insert(m.id.clone(), totals);
            row.previews.insert(m.id.clone(), ids);
        }
        out_rows.push(row);
    }

    let baseline = summarise("current", "Current pricing", &out_rows, |r| r.actual_cents.clone(), None);
    let results: Vec<ModelResult> = p
        .models
        .iter()
        .map(|m| summarise(&m.id, &m.name, &out_rows, |r| r.models[&m.id].clone(), Some(&baseline)))
        .collect();
    let mut s = state.lock().unwrap();
    s.rows = out_rows;
    s.baseline = baseline;
    s.results = results;
    s.stripe_previews = s.done;
    s.status = "done".into();
    s.finished_at = chrono::Utc::now().timestamp();
    s.took_ms = t0.elapsed().as_millis();
    Ok(s.clone())
}

fn summarise(
    id: &str,
    name: &str,
    rows: &[Row],
    rev: impl Fn(&Row) -> Vec<i64>,
    baseline: Option<&ModelResult>,
) -> ModelResult {
    let nw = rows.first().map(|r| r.actual_cents.len()).unwrap_or(3);
    let mut by_w = vec![0i64; nw];
    let (mut revenue, mut cost, mut loss, mut more, mut less, mut same) = (0i64, 0i64, 0usize, 0usize, 0usize, 0usize);
    let mut changes = vec![];
    let mut biggest: Option<(String, f64)> = None;
    for r in rows {
        // other currencies count in us cents, at stripe's rate
        let k = if r.to_usd > 0.0 { r.to_usd } else { 1.0 };
        let v: Vec<i64> = rev(r).iter().map(|x| (*x as f64 * k).round() as i64).collect();
        let tot: i64 = v.iter().sum();
        for (w, x) in v.iter().enumerate() {
            by_w[w] += x;
        }
        let c: i64 = r.cost_cents.iter().sum();
        revenue += tot;
        cost += c;
        if c > tot {
            loss += 1;
        }
        if baseline.is_some() {
            let act: i64 = (r.actual_cents.iter().sum::<i64>() as f64 * k).round() as i64;
            let ch = if act > 0 { (tot - act) as f64 / act as f64 * 100.0 } else { 0.0 };
            changes.push(ch);
            if ch > 2.0 {
                more += 1;
            } else if ch < -2.0 {
                less += 1;
            } else {
                same += 1;
            }
            if biggest.as_ref().map(|b| ch > b.1).unwrap_or(true) {
                biggest = Some((r.name.clone(), (ch * 10.0).round() / 10.0));
            }
        }
    }
    changes.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = if changes.is_empty() { 0.0 } else { changes[changes.len() / 2] };
    ModelResult {
        id: id.into(),
        name: name.into(),
        revenue_cents: revenue,
        cost_cents: cost,
        margin_pct: pct(revenue - cost, revenue),
        loss_customers: loss,
        pay_more: more,
        pay_less: less,
        same,
        median_change_pct: (median * 10.0).round() / 10.0,
        biggest_rise: biggest,
        revenue_by_window: by_w,
    }
}

/// projected margin if only `moved` customers switch to `model`
pub fn projection(r: &Replay, model: &str, moved: &[String]) -> (i64, i64, f64, usize) {
    let (mut rev, mut cost, mut loss) = (0i64, 0i64, 0usize);
    for row in &r.rows {
        let v: i64 = if moved.contains(&row.customer) {
            row.models.get(model).map(|v| v.iter().sum()).unwrap_or(0)
        } else {
            row.actual_cents.iter().sum()
        };
        let c: i64 = row.cost_cents.iter().sum();
        rev += v;
        cost += c;
        if c > v {
            loss += 1;
        }
    }
    (rev, cost, pct(rev - cost, rev), loss)
}
