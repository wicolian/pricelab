// SPDX-License-Identifier: Apache-2.0
//! the pricing ontology: one approved map of what this business's pricing
//! words mean, so the harness, the AUDR intake, the pricing drafts and the
//! screens agree on what a customer, a plan, a unit, a resolved task and the
//! margin target are. pricelab drafts it from what it already reads; a person
//! approves it, and each approval is a new version.

use crate::{cost::CostEvent, pricing, snapshot::Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ontology {
    /// 0 for a draft, then 1, 2, ... for each approval
    pub version: u32,
    /// draft or approved
    pub status: String,
    pub drafted_at: i64,
    #[serde(default)]
    pub approved_by: Option<String>,
    #[serde(default)]
    pub approved_at: Option<i64>,
    pub customer: Entity,
    pub plans: Vec<Plan>,
    pub features: Vec<Feature>,
    pub task: Entity,
    pub outcome: OutcomeRule,
    pub cost_basis: CostBasis,
    pub margin_target: MarginTarget,
    /// what the draft was built from, so a reviewer can check it
    #[serde(default)]
    pub evidence: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entity {
    pub meaning: String,
    /// the field that names one, in each place it appears
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// the Stripe product id
    pub id: String,
    pub name: String,
    pub price_ids: Vec<String>,
    pub customers: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feature {
    /// the meter event name, cost event feature and AUDR feature_id
    pub event: String,
    pub name: String,
    #[serde(default)]
    pub meter_id: Option<String>,
    /// what one billable unit is
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutcomeRule {
    /// a run whose harness outcome record says one of these
    HarnessOutcome { values: Vec<String> },
    /// a run with an AUDR record for this resource name, for example ticket_closed
    Event { name: String },
}

impl Default for OutcomeRule {
    fn default() -> Self {
        OutcomeRule::HarnessOutcome { values: vec!["resolved".into()] }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostBasis {
    /// which costs count against margin. "ai" is the only one pricelab reads today
    pub include: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarginTarget {
    pub default_pct: f64,
    /// per Stripe product id. Stored and shown; the drafts use default_pct
    #[serde(default)]
    pub by_plan: BTreeMap<String, f64>,
}

pub type TaskRow = (String, String, Option<String>, String);

/// (resolved, total) tasks, grouped by customer and run.
pub fn count_tasks(rule: &OutcomeRule, rows: &[TaskRow]) -> (usize, usize) {
    let mut runs: BTreeMap<_, bool> = BTreeMap::new();
    for (customer, run, outcome, name) in rows {
        let hit = match rule {
            OutcomeRule::HarnessOutcome { values } => outcome.as_ref().is_some_and(|o| values.contains(o)),
            OutcomeRule::Event { name: event } => name == event,
        };
        *runs.entry((customer, run)).or_default() |= hit;
    }
    (runs.values().filter(|r| **r).count(), runs.len())
}

/// a first version from what pricelab already reads: Stripe plans and meters,
/// the features cost arrives for, and the runs the harness has sent.
/// `costs` is the last 90 days of cost events, `runs` is (harness runs, runs with an outcome)
pub fn draft_from(snap: Option<&Snapshot>, costs: &[CostEvent], runs: (i64, i64), target_margin_pct: f64, now: i64) -> Ontology {
    let mut plans: BTreeMap<String, Plan> = BTreeMap::new();
    let mut features: BTreeMap<String, Feature> = BTreeMap::new();
    let mut evidence = BTreeMap::new();
    if let Some(s) = snap {
        for c in s.customers.iter().filter(|c| !c.plan.is_empty()) {
            let p = plans.entry(c.plan.clone()).or_insert_with(|| Plan { id: c.plan.clone(), name: c.plan_name.clone(), price_ids: vec![], customers: 0 });
            p.customers += 1;
            if !c.price_id.is_empty() && !p.price_ids.contains(&c.price_id) {
                p.price_ids.push(c.price_id.clone());
            }
        }
        for m in &s.meters {
            features.insert(
                m.event_name.clone(),
                Feature { event: m.event_name.clone(), name: m.display_name.clone(), meter_id: Some(m.id.clone()), unit: format!("one {} meter event", m.event_name) },
            );
        }
        evidence.insert("stripe_customers".into(), s.customers.len() as i64);
        evidence.insert("stripe_meters".into(), s.meters.len() as i64);
    }
    let seen: BTreeSet<&str> = costs.iter().map(|e| e.feature.as_str()).collect();
    for f in &seen {
        features.entry(f.to_string()).or_insert_with(|| Feature {
            event: f.to_string(),
            name: f.replace(['_', '-'], " "),
            meter_id: None,
            unit: format!("one {f} call, from cost events (no Stripe meter yet)"),
        });
    }
    evidence.insert("cost_events_90d".into(), costs.len() as i64);
    evidence.insert("harness_runs".into(), runs.0);
    evidence.insert("harness_runs_with_outcome".into(), runs.1);
    for p in plans.values_mut() {
        p.price_ids.sort();
    }
    Ontology {
        version: 0,
        status: "draft".into(),
        drafted_at: now,
        approved_by: None,
        approved_at: None,
        customer: Entity {
            meaning: "A Stripe customer: the account that pays the bill".into(),
            key: "Stripe customer id (cus_...): AUDR attribution.account_id, cost event customer, harness run customer".into(),
        },
        plans: plans.into_values().collect(),
        features: features.into_values().collect(),
        task: Entity { meaning: "One harness run: an agent's attempt at one job for one customer".into(), key: "AUDR run.run_id".into() },
        outcome: OutcomeRule::default(),
        cost_basis: CostBasis { include: vec!["ai".into()] },
        margin_target: MarginTarget { default_pct: target_margin_pct, by_plan: BTreeMap::new() },
        evidence,
    }
}

/// check an ontology a person sends back, edited or not
pub fn validate(o: &Ontology) -> Result<(), String> {
    let pct_ok = |p: f64| p.is_finite() && (pricing::MIN_TARGET_MARGIN_PCT..=pricing::MAX_TARGET_MARGIN_PCT).contains(&p);
    if !pct_ok(o.margin_target.default_pct) || !o.margin_target.by_plan.values().all(|p| pct_ok(*p)) {
        return Err(format!("margin_target must be from {} to {} percent", pricing::MIN_TARGET_MARGIN_PCT, pricing::MAX_TARGET_MARGIN_PCT));
    }
    match &o.outcome {
        OutcomeRule::HarnessOutcome { values } => {
            if values.is_empty() || !values.iter().all(|v| ["resolved", "escalated", "abandoned", "failed"].contains(&v.as_str())) {
                return Err("outcome.values must list resolved, escalated, abandoned or failed".into());
            }
        }
        OutcomeRule::Event { name } if name.trim().is_empty() || name.len() > 200 => return Err("outcome.name must be 1 to 200 characters".into()),
        OutcomeRule::Event { .. } => {}
    }
    if o.features.iter().any(|f| f.event.trim().is_empty() || f.unit.trim().is_empty()) {
        return Err("every feature needs an event and a unit".into());
    }
    if o.cost_basis.include.iter().any(|c| c != "ai") {
        return Err("cost_basis.include can only be ai for now".into());
    }
    Ok(())
}

#[derive(Debug)]
pub enum ApproveError {
    NoDraft,
    Invalid(String),
}

/// the next approved version: `draft` with a person's `edit` applied to its pricing
/// definitions (plans, evidence and meter ids stay as observed), checked, and stamped
/// as the version after `current` (the version approved now, if any). `by` is who approves
pub fn approval(mut o: Ontology, edit: Option<Ontology>, current: Option<Ontology>, by: &str, now: i64) -> Result<Ontology, ApproveError> {
    let by = by.trim();
    if by.is_empty() || by.len() > 200 {
        return Err(ApproveError::Invalid("approved_by must be 1 to 200 characters".into()));
    }
    if let Some(edit) = edit {
        o.customer.meaning = edit.customer.meaning;
        o.task.meaning = edit.task.meaning;
        let features: BTreeMap<_, _> = edit.features.into_iter().map(|f| (f.event, f.unit)).collect();
        for f in &mut o.features {
            if let Some(unit) = features.get(&f.event) {
                f.unit.clone_from(unit);
            }
        }
        o.outcome = edit.outcome;
        o.cost_basis = edit.cost_basis;
        o.margin_target = edit.margin_target;
        o.margin_target.by_plan.retain(|id, _| o.plans.iter().any(|p| &p.id == id));
    }
    validate(&o).map_err(ApproveError::Invalid)?;
    o.version = current.map(|a| a.version).unwrap_or(0).checked_add(1)
        .ok_or_else(|| ApproveError::Invalid("ontology version limit reached".into()))?;
    o.status = "approved".into();
    o.approved_by = Some(by.to_string());
    o.approved_at = Some(now);
    Ok(o)
}
