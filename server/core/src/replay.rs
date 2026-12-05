//! replay results: what each real customer would have paid in each of the last
//! three months under each proposed model. the amounts come from stripe's
//! invoice preview (the server runs those calls); this is the shape of the
//! result and the sums over it.

use crate::{
    margin::pct,
    pricing::{Component, PricingModel},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    /// who worked out the amounts: Stripe's invoice preview (left out of the json, the
    /// default) or pricelab's engine, for shapes Stripe has no native object for
    #[serde(default, skip_serializing_if = "is_stripe")]
    pub priced_by: crate::engine::PricedBy,
    /// Whether an engine-priced model also includes a Stripe preview. Older replays omitted this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_pricing: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PricingSource {
    Stripe,
    Engine,
    Mixed,
    Unknown,
}

impl PricingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stripe => "stripe",
            Self::Engine => "pricelab",
            Self::Mixed => "mixed",
            Self::Unknown => "unknown",
        }
    }

    pub fn words(self) -> Option<&'static str> {
        match self {
            Self::Stripe => None,
            Self::Engine => Some("priced by pricelab, not by Stripe"),
            Self::Mixed => Some("includes rows priced by pricelab and Stripe invoice previews"),
            Self::Unknown => Some("saved replay does not identify every pricing source"),
        }
    }
}

fn is_stripe(p: &crate::engine::PricedBy) -> bool {
    *p == crate::engine::PricedBy::Stripe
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

impl Replay {
    pub fn pricing_source(&self, model: &ModelResult) -> PricingSource {
        use PricingSource::{Engine, Mixed, Stripe, Unknown};

        match (model.priced_by, model.mixed_pricing) {
            (crate::engine::PricedBy::Stripe, _) => return Stripe,
            (_, Some(true)) => return Mixed,
            (_, Some(false)) => return Engine,
            (_, None) => {}
        }

        let mut stripe = false;
        let mut engine = false;
        let mut zero_without_preview = false;
        let mut missing = self.rows.is_empty();
        for row in &self.rows {
            let Some((amounts, previews)) = row.models.get(&model.id).zip(row.previews.get(&model.id)) else {
                missing = true;
                continue;
            };
            missing |= amounts.is_empty() || amounts.len() != previews.len();
            for (amount, preview) in amounts.iter().zip(previews) {
                // A native window with no Stripe preview has a zero total.
                if !preview.is_empty() {
                    stripe = true;
                } else if *amount != 0 {
                    engine = true;
                } else {
                    zero_without_preview = true;
                }
            }
        }
        match (stripe, engine) {
            (true, true) => Mixed,
            _ if missing => Unknown,
            (true, false) if !zero_without_preview => Stripe,
            // The legacy writer counted every completed native window in stripe_previews.
            // With one engine-marked draft, any remaining completed windows belong to it.
            (true, false)
                if self.done > self.stripe_previews
                    && self
                        .results
                        .iter()
                        .filter(|m| !is_stripe(&m.priced_by))
                        .count()
                        == 1 =>
            {
                Mixed
            }
            (false, true) => Engine,
            (false, false) if self.stripe_previews == 0 => Engine,
            _ => Unknown,
        }
    }
}

pub fn shadow_key(m: &PricingModel, plan: &str, c: &Component) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(format!("{}|{}|{}|{:?}|{}|{}|{}", m.id, plan, c.key, c.kind, c.amount_cents, c.included, c.unit_cents));
    format!("pl_shadow_{}", hex::encode(&h.finalize()[..8]))
}

/// stripe's rate (us dollars for one unit) for each currency other than usd that customers pay in
pub type Rates = BTreeMap<String, f64>;

/// sum one model (or the baseline, when `baseline` is None) over every replayed customer.
/// `rev` gives a customer's amount per window under that model
pub fn summarise(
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
        priced_by: crate::engine::PricedBy::Stripe,
        mixed_pricing: None,
    }
}

/// one customer-month of a tier priced by pricelab's engine, for a tier Stripe cannot price:
/// the month's usage per meter (rounded to whole events) and the seat count go in, the total
/// comes out in the customer's currency (`to_usd` as in [`Row::to_usd`], plain rate, no local
/// price level). `start` and `end` are the window's unix seconds
pub fn engine_amount(
    m: &PricingModel,
    tier: &crate::pricing::Tier,
    seats: i64,
    usage: &BTreeMap<String, f64>,
    (start, end): (i64, i64),
    to_usd: f64,
) -> Result<i64, crate::engine::Error> {
    use crate::engine::{price_window, Rounding, Usage};
    let day = |t: i64| chrono::DateTime::from_timestamp(t, 0).map(|d| d.date_naive()).ok_or(crate::engine::Error::Date);
    let (from, to) = (day(start)?, day(end)?);
    let to = if to <= from { from.succ_opt().ok_or(crate::engine::Error::Date)? } else { to };
    let mut records: Vec<Usage> = usage
        .iter()
        .filter(|(_, v)| v.is_finite())
        .map(|(k, v)| Usage { day: from, time: None, meter: k.clone(), tenant: String::new(), quantity: v.round() as i64 })
        .collect();
    records.push(Usage { day: from, time: None, meter: crate::pricing::SEATS_METER.into(), tenant: String::new(), quantity: seats.max(1) });
    let usd = price_window(&tier.engine_plan(m), &records, from, to, Rounding::HalfUp)?.total;
    let k = if to_usd > 0.0 { to_usd } else { 1.0 };
    Ok((usd as f64 / k).round() as i64)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{fixtures, PricedBy};
    use crate::pricing::{Kind, Tier};

    fn model(tiers: Vec<Tier>) -> PricingModel {
        PricingModel {
            id: "m".into(),
            name: "M".into(),
            headline: String::new(),
            reasoning: vec![],
            risks: vec![],
            credit_rates: BTreeMap::new(),
            credit_cents: 0.0,
            tiers,
            explain: vec![],
        }
    }

    // 1 april 2026 to 1 may 2026, unix seconds
    const APRIL: (i64, i64) = (1_775_001_600, 1_777_593_600);

    #[test]
    fn a_draft_tier_priced_by_the_engine_is_its_own_component_math() {
        let comp = |key: &str, kind, amount_cents, included, unit_cents| Component {
            key: key.into(),
            label: key.into(),
            kind,
            source: (kind == Kind::Usage).then(|| "tasks".to_string()),
            unit_label: "task".into(),
            amount_cents,
            included,
            unit_cents,
        };
        let tier = Tier {
            plan: "team".into(),
            name: "Team + usage".into(),
            components: vec![comp("base", Kind::Flat, 4_900, 0, 0.0), comp("seats", Kind::PerSeat, 1_500, 0, 0.0), comp("tasks", Kind::Usage, 0, 1_000, 0.35)],
            engine: None,
        };
        let m = model(vec![tier.clone()]);
        let usage = BTreeMap::from([("tasks".to_string(), 3_000.4)]);
        // $49 + 4 seats x $15 + (3,000 - 1,000) x 0.35 cents = 4,900 + 6,000 + 700
        assert_eq!(engine_amount(&m, &tier, 4, &usage, APRIL, 1.0), Ok(11_600));
        // the same tier from a customer paying in a currency worth $1.25 a unit
        assert_eq!(engine_amount(&m, &tier, 4, &usage, APRIL, 1.25), Ok(9_280));
        assert!(tier.native(&m));
        assert_eq!(m.priced_by(), PricedBy::Stripe);
    }

    #[test]
    fn an_engine_tier_is_priced_by_pricelab_and_says_so_while_stripe_models_keep_their_json() {
        let list = fixtures::enterprise().list;
        let tier = Tier { plan: "team".into(), name: "Enterprise".into(), components: vec![], engine: Some(list) };
        let m = model(vec![tier.clone()]);
        let usage = BTreeMap::from([("api_requests".to_string(), 7_512_345.0)]);
        // 500.823 units at the $0.90 list price = $450.7407 -> $450.74
        assert_eq!(engine_amount(&m, &tier, 1, &usage, APRIL, 1.0), Ok(45_074));
        assert_eq!(m.priced_by(), PricedBy::Engine);
        let engine = serde_json::to_value(ModelResult { priced_by: m.priced_by(), ..ModelResult::default() }).unwrap();
        assert_eq!(engine["priced_by"], "pricelab");
        let stripe = serde_json::to_value(ModelResult::default()).unwrap();
        assert!(stripe.get("priced_by").is_none());
    }

    #[test]
    fn an_engine_tier_whose_blocks_stripe_could_price_is_still_priced_by_the_engine_in_replay() {
        // review E1: volume tiers on a sum meter map to a native Stripe price, but replay's Stripe
        // path only previews `components`, so an engine tier must never take that path
        let tier = Tier { plan: "team".into(), name: "API".into(), components: vec![], engine: Some(fixtures::volume_tiers().list) };
        let m = model(vec![tier.clone()]);
        assert!(!tier.native(&m));
        assert_eq!(m.priced_by(), PricedBy::Engine);
        let usage = BTreeMap::from([("calls".to_string(), 10_001.0)]);
        // 10,001 calls all at the $0.008 tier = $80.008 -> $80.01
        assert_eq!(engine_amount(&m, &tier, 1, &usage, APRIL, 1.0), Ok(8_001));
    }
}
