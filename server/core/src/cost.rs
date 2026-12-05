// SPDX-License-Identifier: Apache-2.0
//! ai cost as pricelab counts it: one cost event per operation, rows summed
//! per customer, feature and model, and the cost put on each customer month.

use crate::snapshot::{Customer, Window};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostEvent {
    pub id: String,
    pub customer: String,
    pub feature: String,
    pub model: String,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    /// cost in millionths of a usd, so tiny calls stay exact
    pub cost_micros: i64,
    pub ts: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AudrStored {
    pub stored: usize,
    pub duplicates: usize,
    /// stored, but with no usd cost to count
    pub unpriced: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CostRow {
    pub customer: String,
    pub feature: String,
    pub model: String,
    pub cost_micros: i64,
    pub tokens: i64,
    pub events: i64,
}

/// a store of cost events. the server's database implements it; anything that
/// can answer these three calls (a file, a test's vec) can stand in for it.
/// The workspace selects one spend feed for each billing source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendFeed {
    Collector,
    Audr,
}

pub trait CostStore {
    fn insert_costs(&self, events: &[CostEvent]) -> anyhow::Result<usize>;
    /// cost rows per customer, feature and model with ts in [from, to)
    fn costs_between(&self, from: i64, to: i64) -> anyhow::Result<Vec<CostRow>>;
    /// replace one provider's rows for [from, to) with these events
    fn replace_source_costs(&self, provider: &str, from: i64, to: i64, events: &[CostEvent]) -> anyhow::Result<usize>;
    /// which feed supplies each billing source's spend in margin
    fn cost_sources(&self) -> anyhow::Result<BTreeMap<String, SpendFeed>>;
}

/// puts the ai cost on each customer month: reported cost rows first (one list
/// per window, in window order), then usage times the unit costs (cents per
/// unit, keyed by meter event name) for months without any
pub fn attach(customers: &mut [Customer], windows: &[Window], rows_per_window: &[Vec<CostRow>], unit_costs: &BTreeMap<String, f64>) {
    for c in customers.iter_mut() {
        for m in c.months.iter_mut() {
            m.cost_micros = 0;
            m.tokens = 0;
            m.cost_by_feature.clear();
            m.cost_by_model.clear();
            m.cost_estimated = false;
        }
    }
    // ai cost per window
    for (wi, _) in windows.iter().enumerate() {
        let Some(rows) = rows_per_window.get(wi) else { continue };
        for row in rows {
            if let Some(c) = customers.iter_mut().find(|c| c.id == row.customer) {
                let m = &mut c.months[wi];
                m.cost_micros += row.cost_micros;
                m.tokens += row.tokens;
                *m.cost_by_feature.entry(row.feature.clone()).or_default() += row.cost_micros;
                *m.cost_by_model.entry(row.model.clone()).or_default() += row.cost_micros;
            }
        }
    }
    // no cost events for a month: estimate from usage and the unit costs set on the workspace page
    if !unit_costs.is_empty() {
        for c in customers.iter_mut() {
            for m in c.months.iter_mut() {
                if m.cost_micros > 0 {
                    continue;
                }
                for (ev, units) in m.usage.clone() {
                    if let Some(cents) = unit_costs.get(&ev) {
                        let micros = (units * cents * 10_000.0).round() as i64;
                        m.cost_micros += micros;
                        *m.cost_by_feature.entry(ev.clone()).or_default() += micros;
                        *m.cost_by_model.entry("estimated".into()).or_default() += micros;
                        m.cost_estimated = true;
                    }
                }
            }
        }
    }
}
