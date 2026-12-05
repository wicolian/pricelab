// SPDX-License-Identifier: Apache-2.0
//! the pricing ontology: one approved map of what this business's pricing
//! words mean, so the harness, the AUDR intake, the pricing drafts and the
//! screens agree on what a customer, a plan, a unit, a resolved task and the
//! margin target are. pricelab drafts it from what it already reads; a person
//! approves it, and each approval is a new version.

use crate::{cost::CostEvent, engine, pricing, snapshot::Snapshot};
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
    /// the pricing itself in the engine's blocks: units, price books, contracts and tenants
    #[serde(default, skip_serializing_if = "Book::is_empty")]
    pub pricing: Book,
}

/// the pricing in the engine's blocks (pricelab-pricing). the draft holds one raw unit per
/// Stripe meter, as Stripe shows it; a person adds derived units (for example 1 unit =
/// 15,000 api requests), price books and customer contracts when approving. Stripe's
/// observations are never edited by the caller: an edit to a raw unit Stripe shows is ignored
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Book {
    #[serde(default)]
    pub units: Vec<engine::UnitDef>,
    #[serde(default)]
    pub plans: Vec<engine::Plan>,
    #[serde(default)]
    pub contracts: Vec<engine::Contract>,
}

impl Book {
    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.plans.is_empty() && self.contracts.is_empty()
    }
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
    let mut units = vec![];
    if let Some(s) = snap {
        for c in s.customers.iter().filter(|c| !c.plan.is_empty()) {
            let p = plans.entry(c.plan.clone()).or_insert_with(|| Plan { id: c.plan.clone(), name: c.plan_name.clone(), price_ids: vec![], customers: 0 });
            p.customers += 1;
            if !c.price_id.is_empty() && !p.price_ids.contains(&c.price_id) {
                p.price_ids.push(c.price_id.clone());
            }
        }
        for m in &s.meters {
            units.push(engine::UnitDef {
                id: m.event_name.clone(),
                name: m.event_name.replace(['_', '-'], " "),
                source: engine::Source::Meter { meter: m.event_name.clone() },
                over_time: engine::OverTime::Sum,
                about: format!("from Stripe meter {}", m.display_name),
            });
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
        pricing: Book { units, ..Book::default() },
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
    validate_book(o)
}

/// every unit reads a meter this ontology knows (a feature, or the seat count), and every
/// price book and contract passes the engine's checks
fn validate_book(o: &Ontology) -> Result<(), String> {
    let known = |m: &str| m == pricing::SEATS_METER || o.features.iter().any(|f| f.event == m);
    let check_units = |where_: &str, units: &[engine::UnitDef]| -> Result<(), String> {
        for u in units {
            if let Some(m) = u.meters().into_iter().find(|m| !known(m)) {
                return Err(format!("{where_}: unit {} reads {m}, which is not a feature of this ontology", u.id));
            }
        }
        Ok(())
    };
    let mut ids = BTreeSet::new();
    if let Some(u) = o.pricing.units.iter().find(|u| !ids.insert(u.id.as_str())) {
        return Err(format!("pricing.units: {} appears twice", u.id));
    }
    check_units("pricing.units", &o.pricing.units)?;
    for p in &o.pricing.plans {
        p.validate().map_err(|e| format!("pricing.plans {}: {e}", p.id))?;
        check_units(&format!("pricing.plans {}", p.id), &p.units)?;
    }
    for c in &o.pricing.contracts {
        c.validate().map_err(|e| format!("pricing.contracts {}: {e}", c.id))?;
        check_units(&format!("pricing.contracts {}", c.id), &c.list.units)?;
    }
    Ok(())
}

/// the ontology's pricing in plain words: its units, price books and contracts
pub fn pricing_words(o: &Ontology) -> Vec<String> {
    let mut out: Vec<String> = o.pricing.units.iter().map(engine::unit_words).collect();
    for p in &o.pricing.plans {
        out.extend(engine::plan_words(p));
    }
    for c in &o.pricing.contracts {
        out.extend(engine::contract_words(c));
    }
    out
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
        // raw units stay as Stripe shows them; a person adds the rest
        let observed = o.pricing.units.clone();
        let added = edit.pricing.units.into_iter().filter(|u| !observed.iter().any(|x| x.id == u.id));
        o.pricing = Book { units: observed.iter().cloned().chain(added).collect(), plans: edit.pricing.plans, contracts: edit.pricing.contracts };
    }
    validate(&o).map_err(ApproveError::Invalid)?;
    o.version = current.map(|a| a.version).unwrap_or(0).checked_add(1)
        .ok_or_else(|| ApproveError::Invalid("ontology version limit reached".into()))?;
    o.status = "approved".into();
    o.approved_by = Some(by.to_string());
    o.approved_at = Some(now);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{fixtures, OverTime, Source, TenantAggregation, UnitDef, UnitRounding};

    fn draft() -> Ontology {
        let snap: Snapshot = serde_json::from_value(serde_json::json!({
            "account_id": "acct", "account_name": "fixture", "as_of": 100, "synced_at": 100,
            "stripe_calls": 0, "took_ms": 0, "windows": [], "customers": [],
            "meters": [{ "id": "mtr_observed", "event_name": "api_requests", "display_name": "API requests" }]
        }))
        .unwrap();
        draft_from(Some(&snap), &[], (0, 0), 60.0, 100)
    }

    #[test]
    fn the_pricing_book_keeps_stripe_raw_units_and_takes_a_persons_derived_units_and_contracts() {
        let d = draft();
        assert_eq!(d.pricing.units.len(), 1);
        let mut edit = d.clone();
        // a person tries to change what Stripe shows, and adds a derived unit and a contract
        edit.pricing.units[0].over_time = OverTime::Max;
        edit.pricing.units.push(UnitDef {
            id: "unit".into(),
            name: "unit".into(),
            source: Source::Derived { meter: "api_requests".into(), per: 15_000, rounding: UnitRounding::Exact, tenants: TenantAggregation::RollUp, decimals: 4 },
            over_time: OverTime::Sum,
            about: "about 750 dashboard views".into(),
        });
        edit.pricing.contracts.push(fixtures::enterprise());
        let approved = approval(d.clone(), Some(edit.clone()), None, "owner", 101).unwrap();
        assert_eq!(approved.pricing.units[0], d.pricing.units[0]);
        assert_eq!(approved.pricing.units.len(), 2);
        assert_eq!(approved.pricing.contracts, vec![fixtures::enterprise()]);
        assert!(pricing_words(&approved).iter().any(|w| w.contains("1 unit = 15,000 api requests")));

        // a unit on a meter this business does not have is refused
        let mut bad = edit;
        bad.pricing.units.push(UnitDef { id: "x".into(), name: "x".into(), source: Source::Meter { meter: "made_up".into() }, over_time: OverTime::Sum, about: String::new() });
        assert!(matches!(approval(d, Some(bad), None, "owner", 102), Err(ApproveError::Invalid(m)) if m.contains("made_up")));
    }
}
