//! the playground: any business as three plain tables (customers, bills, usage),
//! checked with the same margin math and pricing drafts as a real workspace.
//! it never calls stripe or an llm, so it is safe on the public demo.

use crate::{
    config::Config,
    db::Db,
    margin::{self, Analysis},
    pricing::{self, Proposals},
    sync::{Customer, Meter, Month, Snapshot, Window, DAY, WINDOW},
};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MONTHS: i64 = 3;
const MAX_CUSTOMERS: usize = 2_000;
const MAX_ROWS: usize = 100_000;
const MAX_METERS: usize = 40;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomerRow {
    pub id: String,
    pub name: String,
    pub plan: String,
    #[serde(default = "one")]
    pub seats: i64,
}
fn one() -> i64 {
    1
}

/// what a customer was billed in a month (1 is the oldest, 3 the latest)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BillRow {
    pub customer: String,
    pub month: i64,
    pub billed_usd: f64,
    /// what was actually collected; defaults to the bill
    #[serde(default)]
    pub paid_usd: Option<f64>,
}

/// units a customer used on a meter in a month, and what that usage cost you in AI
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRow {
    pub customer: String,
    pub month: i64,
    pub meter: String,
    pub units: f64,
    pub ai_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Tables {
    pub customers: Vec<CustomerRow>,
    pub bills: Vec<BillRow>,
    pub usage: Vec<UsageRow>,
    /// optional readable names for meters
    #[serde(default)]
    pub meters: BTreeMap<String, String>,
}

#[derive(Serialize)]
pub struct Checked {
    pub analysis: Analysis,
    pub proposals: Proposals,
}

fn cents(usd: f64) -> i64 {
    (usd * 100.0).round() as i64
}

fn ok_num(v: f64, max: f64) -> bool {
    v.is_finite() && v >= 0.0 && v <= max
}

/// a meter name a person can read: "pipwick_agent_run" becomes "Agent run"
fn readable(event: &str) -> String {
    let last = event.split_once('_').map(|(_, r)| r).filter(|r| !r.is_empty()).unwrap_or(event);
    let words = last.replace('_', " ");
    let mut c = words.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => event.to_string(),
    }
}

/// the tables as a snapshot, so the margin check and the pricing drafts can run on them
pub fn to_snapshot(t: &Tables, now: i64) -> Result<Snapshot> {
    if t.customers.is_empty() {
        bail!("Add at least one customer");
    }
    if t.customers.len() > MAX_CUSTOMERS || t.bills.len() > MAX_ROWS || t.usage.len() > MAX_ROWS {
        bail!("The playground takes up to {MAX_CUSTOMERS} customers and {MAX_ROWS} rows per table");
    }
    let ids: BTreeSet<&str> = t.customers.iter().map(|c| c.id.as_str()).collect();
    if ids.len() != t.customers.len() {
        bail!("Each customer needs its own id");
    }
    for c in &t.customers {
        if c.id.is_empty() || c.id.len() > 120 || c.name.len() > 200 || c.plan.is_empty() || c.plan.len() > 80 {
            bail!("Customer {} needs a short id, name and plan", c.id.chars().take(40).collect::<String>());
        }
        if !(1..=1_000_000).contains(&c.seats) {
            bail!("Seats for {} must be between 1 and 1,000,000", c.id);
        }
    }
    for b in &t.bills {
        if !(1..=MONTHS).contains(&b.month) || !ok_num(b.billed_usd, 10_000_000.0) || !b.paid_usd.map(|p| ok_num(p, 10_000_000.0)).unwrap_or(true) {
            bail!("Bill for {} in month {} is out of range: month 1 to 3, amounts from 0 to 10,000,000", b.customer, b.month);
        }
    }
    let meters: BTreeSet<&str> = t.usage.iter().map(|u| u.meter.as_str()).collect();
    if meters.len() > MAX_METERS {
        bail!("Use at most {MAX_METERS} meters");
    }
    for u in &t.usage {
        if !(1..=MONTHS).contains(&u.month) || !ok_num(u.units, 1e12) || !ok_num(u.ai_cost_usd, 10_000_000.0) || u.meter.is_empty() || u.meter.len() > 80 {
            bail!("Usage for {} on {} in month {} is out of range: month 1 to 3, units and cost from 0 up", u.customer, u.meter, u.month);
        }
    }

    let as_of = now / DAY * DAY;
    let windows: Vec<Window> = (0..MONTHS)
        .map(|k| {
            let start = as_of - (MONTHS - k) * WINDOW;
            Window { start, end: start + WINDOW, label: format!("Month {}", k + 1) }
        })
        .collect();
    let meters: Vec<Meter> = meters
        .iter()
        .map(|m| Meter {
            id: m.to_string(),
            event_name: m.to_string(),
            display_name: t.meters.get(*m).cloned().unwrap_or_else(|| readable(m)),
        })
        .collect();

    let customers = t
        .customers
        .iter()
        .map(|c| {
            let mut months: Vec<Month> = (0..MONTHS).map(|_| Month::default()).collect();
            for b in t.bills.iter().filter(|b| b.customer == c.id) {
                let m = &mut months[(b.month - 1) as usize];
                m.billed_cents += cents(b.billed_usd);
                m.paid_cents += cents(b.paid_usd.unwrap_or(b.billed_usd));
            }
            for m in months.iter_mut() {
                m.failed = m.paid_cents < m.billed_cents;
            }
            for u in t.usage.iter().filter(|u| u.customer == c.id) {
                let m = &mut months[(u.month - 1) as usize];
                *m.usage.entry(u.meter.clone()).or_default() += u.units;
                let micros = (u.ai_cost_usd * 1_000_000.0).round() as i64;
                m.cost_micros += micros;
                *m.cost_by_feature.entry(u.meter.clone()).or_default() += micros;
                *m.cost_by_model.entry("reported".into()).or_default() += micros;
            }
            let last = months.last().map(|m| m.billed_cents).unwrap_or(0);
            Customer {
                id: c.id.clone(),
                name: if c.name.is_empty() { c.id.clone() } else { c.name.clone() },
                email: String::new(),
                country: String::new(),
                plan: c.plan.clone(),
                plan_name: c.plan.clone(),
                price_id: String::new(),
                seats: c.seats,
                quantity: c.seats,
                items: 1,
                mrr_cents: last,
                currency: "usd".into(),
                subscription_id: None,
                subscription_item_id: None,
                sub_status: "active".into(),
                period_end: 0,
                test_clock: None,
                discount_coupon: None,
                schedule_id: None,
                months,
                metadata: Default::default(),
            }
        })
        .collect();
    Ok(Snapshot {
        account_id: String::new(),
        account_name: "playground".into(),
        as_of,
        windows,
        meters,
        customers,
        synced_at: now,
        stripe_calls: 0,
        took_ms: 0,
    })
}

/// a workspace snapshot as tables, so the playground can start from real data
pub fn from_snapshot(s: &Snapshot) -> Tables {
    let mut t = Tables::default();
    for m in &s.meters {
        t.meters.insert(m.event_name.clone(), m.display_name.clone());
    }
    for c in &s.customers {
        t.customers.push(CustomerRow { id: c.id.clone(), name: c.name.clone(), plan: c.plan_name.clone(), seats: c.seats.max(1) });
        for (i, m) in c.months.iter().enumerate() {
            let month = i as i64 + 1;
            t.bills.push(BillRow {
                customer: c.id.clone(),
                month,
                billed_usd: m.billed_cents as f64 / 100.0,
                paid_usd: Some(m.paid_cents as f64 / 100.0),
            });
            for (meter, units) in &m.usage {
                let cost = m.cost_by_feature.get(meter).copied().unwrap_or(0) as f64 / 1_000_000.0;
                t.usage.push(UsageRow { customer: c.id.clone(), month, meter: meter.clone(), units: *units, ai_cost_usd: (cost * 100.0).round() / 100.0 });
            }
        }
    }
    t
}

/// the margin check and the three pricing drafts, without stripe and without an llm
pub async fn check(base: &Config, t: &Tables) -> Result<Checked> {
    let snap = to_snapshot(t, chrono::Utc::now().timestamp())?;
    let db = Db::open(":memory:")?;
    let analysis = margin::analyse(&snap, &db)?;
    let mut cfg = base.clone();
    cfg.llm_key = None;
    let mut proposals = pricing::generate("playground", &cfg, &snap, &analysis, None, pricing::DEFAULT_TARGET_MARGIN_PCT, &mut |_| {}).await?;
    proposals.source = "pricelab draft from the playground tables (no AI, nothing in Stripe)".into();
    Ok(Checked { analysis, proposals })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(billed: f64, cost: f64) -> Tables {
        Tables {
            customers: vec![CustomerRow { id: "c1".into(), name: "Free user".into(), plan: "free".into(), seats: 1 }],
            bills: (1..=3).map(|m| BillRow { customer: "c1".into(), month: m, billed_usd: billed, paid_usd: None }).collect(),
            usage: (1..=3)
                .map(|m| UsageRow { customer: "c1".into(), month: m, meter: "app_events".into(), units: 50_000.0, ai_cost_usd: cost })
                .collect(),
            meters: BTreeMap::new(),
        }
    }

    // a free plan bills nothing: the customer still counts as losing money, and nothing divides by zero
    #[test]
    fn a_free_customer_who_costs_money_is_a_loss() {
        let snap = to_snapshot(&tables(0.0, 4.0), 1_800_000_000).unwrap();
        let a = margin::analyse(&snap, &Db::open(":memory:").unwrap()).unwrap();
        assert_eq!(a.totals.billed_cents, 0);
        assert_eq!(a.totals.loss_customers, 1);
        assert!(a.totals.margin_pct.is_finite());
    }

    #[test]
    fn bad_rows_are_refused() {
        let mut t = tables(10.0, 1.0);
        t.usage[0].month = 4;
        assert!(to_snapshot(&t, 1_800_000_000).is_err());
        let mut t = tables(10.0, 1.0);
        t.bills[0].billed_usd = f64::NAN;
        assert!(to_snapshot(&t, 1_800_000_000).is_err());
    }
}
