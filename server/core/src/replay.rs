// SPDX-License-Identifier: Apache-2.0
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
