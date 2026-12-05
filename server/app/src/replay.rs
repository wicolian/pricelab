//! replay: what each real customer would have paid in each of the last three
//! months under each proposed model. every number comes from stripe's
//! invoice preview (POST /v1/invoices/create_preview), not from our math.
//!
//! metered prices only preview the live period's usage, so for past months
//! pricelab prices the same tiers as licensed "shadow" prices and passes the
//! month's real meter usage as the quantity. stripe still does the tier math,
//! the coupons and the totals.
//!
//! a tier with an engine price book (any `Tier.engine`, even one whose blocks Stripe could
//! price, since shadow prices are built only from components) is priced by pricelab's engine
//! instead, and its model is marked "computed by pricelab, mapped to Stripe". pricelab's own
//! drafts have none, so they all stay on Stripe.

use crate::{
    pricing::{Component, Kind, PricingModel, Proposals},
    stripe::{i, s, Form, Stripe},
    sync::{Customer, Snapshot},
};
use anyhow::{Context, Result};
use futures::{stream, StreamExt};
pub use pricelab_core::replay::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// multiply an amount in `currency`'s smallest unit by this to get us cents (1 for usd)
fn to_usd(rates: &Rates, currency: &str) -> f64 {
    let cur = currency.to_lowercase();
    rates.get(&cur).map(|r| if crate::local::zero_decimal(&cur) { r * 100.0 } else { *r }).unwrap_or(1.0)
}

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
        for t in m.tiers.iter().filter(|t| t.native(m)) {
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

/// Private switch evidence saved atomically with the replay. The public replay shape is unchanged.
#[derive(serde::Serialize)]
pub(crate) struct SavedReplay {
    #[serde(flatten)]
    pub replay: Replay,
    pub switch_bindings: BTreeMap<String, BTreeMap<String, String>>,
}

impl<'de> serde::Deserialize<'de> for SavedReplay {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Deserialize the replay through JSON because serde's flatten buffer cannot read its u128 duration.
        let mut value = serde_json::Value::deserialize(deserializer)?;
        let switch_bindings = value.as_object_mut().and_then(|fields| fields.remove("switch_bindings"))
            .map(serde_json::from_value).transpose().map_err(serde::de::Error::custom)?.unwrap_or_default();
        let replay = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self { replay, switch_bindings })
    }
}

/// The quantity sent to Stripe for the component, or none when the preview omits it.
fn preview_quantity(model: &PricingModel, component: &Component, seats: i64, usage: &BTreeMap<String, f64>) -> Option<i64> {
    let quantity = model.quantity(component, seats, usage);
    if quantity <= 0.0 { None } else { Some(quantity as i64) }
}

pub(crate) fn switch_binding(snapshot: &Snapshot, customer: &Customer, model: &PricingModel) -> Option<String> {
    use sha2::{Digest, Sha256};

    let sub = customer.subscription_id.as_deref()?;
    let item = customer.subscription_item_id.as_deref()?;
    let tier = model.tier_for(&customer.plan)?;
    if customer.price_id.is_empty() || snapshot.windows.len() != customer.months.len() {
        return None;
    }
    let windows: Vec<_> = snapshot.windows.iter().zip(&customer.months).map(|(window, month)| {
        let quantities: Vec<_> = tier.components.iter()
            .map(|component| preview_quantity(model, component, customer.seats, &month.usage))
            .collect();
        (window.start, window.end, month.billed_cents, quantities)
    }).collect();
    let terms = serde_json::to_vec(&(
        &snapshot.account_id, &customer.id, sub, item, &customer.price_id, &customer.plan, tier,
        customer.seats, customer.quantity, &customer.currency, &customer.discount_coupon, &customer.country, windows,
    )).ok()?;
    Some(hex::encode(Sha256::digest(terms)))
}

/// `detached`: the previews run in pricelab's own sandbox, not in the account being replayed
/// (a live or read-only connection). stripe then prices each month for a customer described by
/// country and currency instead of the real customer id, and account-specific coupons are left out
pub async fn run(st: Stripe, detached: bool, snap: Snapshot, p: Proposals, state: Shared) -> Result<SavedReplay> {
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
    // customer-months the engine priced: not stripe previews
    let engine_jobs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let results = stream::iter(jobs)
        .map(|(ci, mi, wi)| {
            let st = st.clone();
            let rows = rows.clone();
            let state = state.clone();
            let engine_jobs = engine_jobs.clone();
            async move {
                let c = &snap_ref.customers[ci];
                let m = &p_ref.models[mi];
                let st = st.why(format!("Replay: {} in {}, priced as {}", c.name, snap_ref.windows[wi].label, m.name.to_lowercase()));
                let tier = m.tier_for(&c.plan).context("Model has no tiers")?;
                let usage = &c.months[wi].usage;
                if !tier.native(m) {
                    let w = &snap_ref.windows[wi];
                    let total = engine_amount(m, tier, c.seats, usage, (w.start, w.end), to_usd(rates_ref, &c.currency))
                        .map_err(|e| anyhow::anyhow!("{} for {} in {}: {e}", m.name, c.name, w.label))?;
                    rows.lock().unwrap().entry((ci, mi)).or_default().push((wi, total, String::new()));
                    engine_jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    state.lock().unwrap().done += 1;
                    return anyhow::Ok(());
                }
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
                    let Some(quantity) = preview_quantity(m, comp, c.seats, usage) else {
                        continue;
                    };
                    let key = keyed(crate::replay::shadow_key(m, &tier.plan, comp), rates_ref);
                    f.push(format!("subscription_details[items][{n}][price]"), &shadow_ref[&key]);
                    f.push(format!("subscription_details[items][{n}][quantity]"), quantity);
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
    let mut switch_bindings = BTreeMap::new();
    for (ci, c) in snap.customers.iter().enumerate() {
        let mut row = Row {
            customer: c.id.clone(),
            name: c.name.clone(),
            plan: c.plan.clone(),
            actual_cents: c.months.iter().map(|m| m.billed_cents).collect(),
            cost_cents: c.months.iter().map(|m| m.cost_micros / 10_000).collect(),
            currency: c.currency.to_lowercase(),
            country: c.country.to_uppercase(),
            to_usd: to_usd(&rates, &c.currency),
            ..Default::default()
        };
        for (mi, m) in p.models.iter().enumerate() {
            let mut totals = vec![0i64; nw];
            let mut ids = vec![String::new(); nw];
            for (wi, t, id) in rows_map.get(&(ci, mi)).cloned().unwrap_or_default() {
                totals[wi] = t;
                ids[wi] = id;
            }
            if ids.last().is_some_and(|id| !id.is_empty()) {
                if let Some(binding) = switch_binding(&snap, c, m) {
                    switch_bindings.entry(c.id.clone()).or_insert_with(BTreeMap::new)
                        .insert(m.id.clone(), binding);
                }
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
        .map(|m| {
            let engine = snap.customers.iter().any(|c| m.tier_for(&c.plan).is_some_and(|tier| !tier.native(m)));
            let native = out_rows.iter().any(|row| row.previews[&m.id].iter().any(|id| !id.is_empty()));
            ModelResult {
                priced_by: if engine { pricelab_core::engine::PricedBy::Engine } else { pricelab_core::engine::PricedBy::Stripe },
                mixed_pricing: engine.then_some(native),
                ..summarise(&m.id, &m.name, &out_rows, |r| r.models[&m.id].clone(), Some(&baseline))
            }
        })
        .collect();
    let mut s = state.lock().unwrap();
    s.rows = out_rows;
    s.baseline = baseline;
    s.results = results;
    s.stripe_previews = s.done - engine_jobs.load(std::sync::atomic::Ordering::Relaxed);
    s.status = "done".into();
    s.finished_at = chrono::Utc::now().timestamp();
    s.took_ms = t0.elapsed().as_millis();
    Ok(SavedReplay { replay: s.clone(), switch_bindings })
}
