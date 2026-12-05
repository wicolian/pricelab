//! margin alarm: who costs more than they pay, and where the margin leaks.
#![forbid(unsafe_code)]

use crate::cost::CostRow;
use crate::snapshot::{Snapshot, DAY};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomerMargin {
    pub id: String,
    pub name: String,
    pub plan: String,
    pub plan_name: String,
    pub country: String,
    pub seats: i64,
    pub sub_status: String,
    pub billed_cents: i64,
    pub paid_cents: i64,
    pub cost_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_cost_cents: Option<i64>,
    pub margin_cents: i64,
    pub margin_pct: f64,
    pub loss: bool,
    pub failed_payment: bool,
    pub week_cost_cents: i64,
    pub week_revenue_cents: i64,
    pub cost_by_window: Vec<i64>,
    pub billed_by_window: Vec<i64>,
    pub top_feature: String,
    pub usage: BTreeMap<String, f64>,
    pub test_clock: Option<String>,
    pub schedule_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureLeak {
    pub event: String,
    pub name: String,
    pub units: f64,
    pub cost_cents: i64,
    pub cost_share: f64,
    pub unit_cost_cents: f64,
    pub cost_on_loss_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanLeak {
    pub plan: String,
    pub plan_name: String,
    pub customers: usize,
    pub billed_cents: i64,
    pub cost_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_cost_cents: Option<i64>,
    pub margin_pct: f64,
    pub loss_customers: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alarm {
    pub level: String,
    pub headline: String,
    pub detail: String,
    pub week_start: i64,
    pub week_end: i64,
    pub flagged: Vec<String>,
    pub leak_per_month_cents: i64,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Totals {
    pub customers: usize,
    pub mrr_cents: i64,
    pub billed_cents: i64,
    pub paid_cents: i64,
    pub cost_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_cost_cents: Option<i64>,
    pub margin_pct: f64,
    pub loss_customers: usize,
    pub failed_payments: usize,
    pub tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Analysis {
    pub as_of: i64,
    pub windows: Vec<crate::snapshot::Window>,
    pub totals: Totals,
    #[serde(default)]
    pub cost_sources: BTreeMap<String, crate::cost::SpendFeed>,
    pub customers: Vec<CustomerMargin>,
    pub by_feature: Vec<FeatureLeak>,
    pub by_plan: Vec<PlanLeak>,
    pub by_model: Vec<(String, i64)>,
    pub cost_by_window: Vec<i64>,
    pub billed_by_window: Vec<i64>,
    pub alarm: Alarm,
}

pub fn pct(num: i64, den: i64) -> f64 {
    if den == 0 {
        0.0
    } else {
        (num as f64 / den as f64 * 1000.0).round() / 10.0
    }
}

/// the days [`analyse`] reads cost rows for: the last week up to the snapshot's day
pub fn week_range(snap: &Snapshot) -> (i64, i64) {
    (snap.as_of - 7 * DAY, snap.as_of + DAY)
}

/// the margin analysis of a snapshot whose months already carry their ai cost.
/// `week` is the cost rows for [`week_range`]; `now` is when the check ran
pub fn analyse(snap: &Snapshot, week: &[CostRow], now: i64) -> Analysis {
    analyse_with_infrastructure(snap, week, now, &BTreeMap::new())
}

pub struct InfrastructureCost {
    /// Signed infrastructure cost in cents for each of the snapshot's windows.
    pub by_window: Vec<i64>,
    pub week_cents: i64,
}

#[must_use]
#[allow(clippy::too_many_lines, reason = "Build both margin modes from the same aggregation")]
pub fn analyse_with_infrastructure(
    snap: &Snapshot,
    week: &[CostRow],
    now: i64,
    infrastructure: &BTreeMap<String, InfrastructureCost>,
) -> Analysis {
    let (week_start, _) = week_range(snap);
    let mut customers = vec![];
    let mut by_feature_cost: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_feature_units: BTreeMap<String, f64> = BTreeMap::new();
    let mut by_feature_loss: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_model: BTreeMap<String, i64> = BTreeMap::new();
    let nw = snap.windows.len();
    let mut cost_by_window = vec![0i64; nw];
    let mut billed_by_window = vec![0i64; nw];
    let mut tokens = 0;

    for c in &snap.customers {
        let billed: i64 = c.months.iter().map(|m| m.billed_cents).sum();
        let paid: i64 = c.months.iter().map(|m| m.paid_cents).sum();
        let cost_micros: i64 = c.months.iter().map(|m| m.cost_micros).sum();
        let cost = cost_micros / 10_000;
        let mut usage: BTreeMap<String, f64> = BTreeMap::new();
        let mut feat: BTreeMap<String, i64> = BTreeMap::new();
        for (wi, m) in c.months.iter().enumerate() {
            cost_by_window[wi] += m.cost_micros / 10_000;
            billed_by_window[wi] += m.billed_cents;
            tokens += m.tokens;
            for (k, v) in &m.usage {
                *usage.entry(k.clone()).or_default() += v;
                *by_feature_units.entry(k.clone()).or_default() += v;
            }
            for (k, v) in &m.cost_by_feature {
                *feat.entry(k.clone()).or_default() += v;
                *by_feature_cost.entry(k.clone()).or_default() += v;
            }
            for (k, v) in &m.cost_by_model {
                *by_model.entry(k.clone()).or_default() += v;
            }
        }
        let cloud_cost_cents = infrastructure.get(&c.id).map(|infra| infra.by_window.iter().sum::<i64>());
        let margin = billed - cost - cloud_cost_cents.unwrap_or_default();
        let loss = margin < 0;
        if loss {
            for (k, v) in &feat {
                *by_feature_loss.entry(k.clone()).or_default() += v;
            }
        }
        let week_cost: i64 = week.iter().filter(|r| r.customer == c.id).map(|r| r.cost_micros).sum::<i64>() / 10_000;
        let last_billed = c.months.last().map(|m| m.billed_cents).unwrap_or(0);
        let top_feature = feat.iter().max_by_key(|(_, v)| **v).map(|(k, _)| k.clone()).unwrap_or_default();
        customers.push(CustomerMargin {
            id: c.id.clone(),
            name: c.name.clone(),
            plan: c.plan.clone(),
            plan_name: c.plan_name.clone(),
            country: c.country.clone(),
            seats: c.seats,
            sub_status: c.sub_status.clone(),
            billed_cents: billed,
            paid_cents: paid,
            cost_cents: cost,
            cloud_cost_cents,
            margin_cents: margin,
            margin_pct: pct(margin, billed),
            loss,
            failed_payment: c.months.iter().any(|m| m.failed) || c.sub_status == "past_due",
            week_cost_cents: week_cost,
            week_revenue_cents: last_billed * 7 / 30,
            cost_by_window: c.months.iter().map(|m| m.cost_micros / 10_000).collect(),
            billed_by_window: c.months.iter().map(|m| m.billed_cents).collect(),
            top_feature,
            usage,
            test_clock: c.test_clock.clone(),
            schedule_id: c.schedule_id.clone(),
        });
    }
    customers.sort_by(|a, b| a.margin_cents.cmp(&b.margin_cents));

    let total_cost: i64 = by_feature_cost.values().sum::<i64>() / 10_000;
    let names: BTreeMap<String, String> =
        snap.meters.iter().map(|m| (m.event_name.clone(), m.display_name.clone())).collect();
    let mut by_feature: Vec<FeatureLeak> = snap
        .meters
        .iter()
        .map(|m| {
            let cost = by_feature_cost.get(&m.event_name).copied().unwrap_or(0) / 10_000;
            let units = by_feature_units.get(&m.event_name).copied().unwrap_or(0.0);
            FeatureLeak {
                event: m.event_name.clone(),
                name: names.get(&m.event_name).cloned().unwrap_or_default(),
                units,
                cost_cents: cost,
                cost_share: pct(cost, total_cost),
                unit_cost_cents: if units > 0.0 { cost as f64 / units } else { 0.0 },
                cost_on_loss_cents: by_feature_loss.get(&m.event_name).copied().unwrap_or(0) / 10_000,
            }
        })
        .collect();
    by_feature.retain(|f| f.units > 0.0 || f.cost_cents > 0);
    by_feature.sort_by(|a, b| b.cost_cents.cmp(&a.cost_cents));

    let mut plans: BTreeMap<String, PlanLeak> = BTreeMap::new();
    for c in &customers {
        let p = plans.entry(c.plan.clone()).or_insert_with(|| PlanLeak {
            plan: c.plan.clone(),
            plan_name: c.plan_name.clone(),
            customers: 0,
            billed_cents: 0,
            cost_cents: 0,
            cloud_cost_cents: None,
            margin_pct: 0.0,
            loss_customers: 0,
        });
        p.customers += 1;
        p.billed_cents += c.billed_cents;
        p.cost_cents += c.cost_cents;
        if let Some(cost) = c.cloud_cost_cents {
            *p.cloud_cost_cents.get_or_insert(0) += cost;
        }
        p.loss_customers += c.loss as usize;
    }
    let mut by_plan: Vec<PlanLeak> = plans
        .into_values()
        .map(|mut p| {
            p.margin_pct = pct(p.billed_cents - p.cost_cents - p.cloud_cost_cents.unwrap_or_default(), p.billed_cents);
            p
        })
        .collect();
    by_plan.sort_by(|a, b| a.margin_pct.partial_cmp(&b.margin_pct).unwrap_or(std::cmp::Ordering::Equal));

    let billed: i64 = customers.iter().map(|c| c.billed_cents).sum();
    let paid: i64 = customers.iter().map(|c| c.paid_cents).sum();
    let cloud_total = (!infrastructure.is_empty()).then(|| customers.iter().filter_map(|c| c.cloud_cost_cents).sum::<i64>());
    let loss_ids: Vec<String> = customers.iter().filter(|c| c.loss).map(|c| c.id.clone()).collect();
    let week_flagged: Vec<String> = customers
        .iter()
        .filter(|c| {
            let cloud = infrastructure.get(&c.id).map_or(0, |infra| infra.week_cents);
            c.week_cost_cents + cloud > c.week_revenue_cents && c.week_revenue_cents > 0
        })
        .map(|c| c.id.clone())
        .collect();
    let leak_month: i64 = customers.iter().filter(|c| c.loss).map(|c| -c.margin_cents / 3).sum();
    let level = if loss_ids.len() >= 3 { "red" } else if !loss_ids.is_empty() { "amber" } else { "ok" };
    let headline = if loss_ids.is_empty() {
        "Every customer pays more than they cost".to_string()
    } else if cloud_total.is_some() {
        format!("{} customers cost more than they pay", loss_ids.len())
    } else {
        format!(
            "{} customers cost more in AI than they pay",
            loss_ids.len()
        )
    };
    // lower-case the first word for use mid-sentence, but keep acronyms like AI
    let top = by_feature
        .first()
        .map(|f| {
            let mut c = f.name.chars();
            match (c.next(), c.next()) {
                (Some(a), Some(b)) if a.is_uppercase() && b.is_lowercase() => a.to_lowercase().chain(f.name.chars().skip(1)).collect(),
                _ => f.name.clone(),
            }
        })
        .unwrap_or_default();
    let detail = if loss_ids.is_empty() {
        "No action needed this week".into()
    } else if cloud_total.is_some() {
        format!("{} of them crossed the line again this week.", week_flagged.len())
    } else {
        format!(
            "{} of them crossed the line again this week. Most of the leak is {}.",
            week_flagged.len(),
            top
        )
    };
    let mut flagged = loss_ids.clone();
    for id in week_flagged {
        if !flagged.contains(&id) {
            flagged.push(id);
        }
    }

    let mut by_model: Vec<(String, i64)> = by_model.into_iter().map(|(k, v)| (k, v / 10_000)).collect();
    by_model.sort_by(|a, b| b.1.cmp(&a.1));

    Analysis {
        as_of: snap.as_of,
        windows: snap.windows.clone(),
        cost_sources: BTreeMap::new(),
        totals: Totals {
            customers: customers.len(),
            mrr_cents: snap.customers.iter().filter(|c| c.sub_status != "canceled").map(|c| c.mrr_cents).sum(),
            billed_cents: billed,
            paid_cents: paid,
            cost_cents: total_cost,
            cloud_cost_cents: cloud_total,
            margin_pct: pct(billed - total_cost - cloud_total.unwrap_or_default(), billed),
            loss_customers: loss_ids.len(),
            failed_payments: customers.iter().filter(|c| c.failed_payment).count(),
            tokens,
        },
        customers,
        by_feature,
        by_plan,
        by_model,
        cost_by_window,
        billed_by_window,
        alarm: Alarm {
            level: level.into(),
            headline,
            detail,
            week_start,
            week_end: snap.as_of,
            flagged,
            leak_per_month_cents: leak_month,
            checked_at: now,
        },
    }
}
