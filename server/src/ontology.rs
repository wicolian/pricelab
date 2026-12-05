//! the pricing ontology: one approved map of what this business's pricing
//! words mean, so the harness, the AUDR intake, the pricing drafts and the
//! screens agree on what a customer, a plan, a unit, a resolved task and the
//! margin target are. pricelab drafts it from what it already reads; a person
//! approves it, and each approval is a new version.

use crate::{db::Db, pricing, sync::Snapshot};
use anyhow::Result;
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

const APPROVED: &str = "ontology";
const DRAFT: &str = "ontology_draft";

pub fn approved(db: &Db) -> Result<Option<Ontology>> {
    db.get(APPROVED)
}

pub fn draft(db: &Db) -> Result<Option<Ontology>> {
    db.get(DRAFT)
}

/// the outcome rule in force: the approved one, else resolved harness runs
pub fn outcome_rule(db: &Db) -> OutcomeRule {
    approved(db).ok().flatten().map(|o| o.outcome).unwrap_or_default()
}

/// the margin target of the approved ontology, if one is approved
pub fn margin_target(db: &Db) -> Option<f64> {
    approved(db).ok().flatten().map(|o| o.margin_target.default_pct)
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
/// the features cost arrives for, and the runs the harness has sent
pub fn build_draft(snap: Option<&Snapshot>, db: &Db, target_margin_pct: f64, now: i64) -> Result<Ontology> {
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
    let costs = db.costs_raw(now - 90 * 86_400)?;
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
    let runs = db.audr_run_outcomes()?;
    evidence.insert("harness_runs".into(), runs.0);
    evidence.insert("harness_runs_with_outcome".into(), runs.1);
    for p in plans.values_mut() {
        p.price_ids.sort();
    }
    Ok(Ontology {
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
    })
}

pub fn save_draft(db: &Db, o: &Ontology) -> Result<()> {
    db.put(DRAFT, o)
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

/// Approve the server draft with optional edits to its pricing definitions.
pub fn approve(db: &Db, edit: impl Into<Option<Ontology>>, by: &str, now: i64) -> Result<Result<Ontology, ApproveError>> {
    let by = by.trim();
    if by.is_empty() || by.len() > 200 {
        return Ok(Err(ApproveError::Invalid("approved_by must be 1 to 200 characters".into())));
    }
    let edit = edit.into();
    // An edited approval can also start from current observations if no draft was saved.
    // The transaction still prefers any saved draft that exists when it begins.
    let fallback = if edit.is_some() && draft(db)?.is_none() {
        let snapshot: Option<Snapshot> = db.get("snapshot")?;
        Some(build_draft(snapshot.as_ref(), db, pricing::DEFAULT_TARGET_MARGIN_PCT, now)?)
    } else {
        None
    };
    db.promote(APPROVED, DRAFT, |current: Option<Ontology>, saved| {
        let mut o = saved.or(fallback).ok_or(ApproveError::NoDraft)?;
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{Customer, Meter, Window, DAY};
    use serde_json::json;

    fn cust(id: &str, plan: &str, plan_name: &str, price: &str) -> Customer {
        serde_json::from_value(json!({
            "id": id, "name": id, "email": "", "country": "", "plan": plan, "plan_name": plan_name, "price_id": price,
            "seats": 1, "quantity": 1, "items": 1, "mrr_cents": 0, "currency": "usd", "subscription_id": null,
            "subscription_item_id": null, "sub_status": "active", "period_end": 0, "test_clock": null,
            "discount_coupon": null, "schedule_id": null, "months": []
        }))
        .unwrap()
    }

    #[test]
    fn a_draft_from_a_seeded_workspace_names_its_plans_and_features_and_each_approval_is_a_new_version() {
        let now = 100 * DAY;
        let db = Db::open(":memory:").unwrap();
        // the demo seed's AI cost for one customer: four features
        let mut r = crate::rng::Rng::new(7);
        db.insert_costs(&crate::seed::cost_events_for("cus_a", &[10.0, 10.0, 1.0, 1.0], now - DAY, 0, &mut r)).unwrap();
        let snap: Snapshot = serde_json::from_value(json!({
            "account_id": "acct", "account_name": "pipwick", "as_of": now, "synced_at": now, "stripe_calls": 0, "took_ms": 0,
            "windows": [Window { start: now - 30 * DAY, end: now, label: "w".into() }],
            "meters": [Meter { id: "mtr_1".into(), event_name: "pipwick_agent_run".into(), display_name: "Agent runs".into() }],
            "customers": [cust("cus_a", "prod_team", "Team", "price_team_m"), cust("cus_b", "prod_team", "Team", "price_team_y"), cust("cus_c", "prod_solo", "Solo", "price_solo")],
        }))
        .unwrap();

        let d = build_draft(Some(&snap), &db, 60.0, now).unwrap();
        assert_eq!((d.version, d.status.as_str()), (0, "draft"));
        let plans: Vec<(&str, usize, Vec<&str>)> = d.plans.iter().map(|p| (p.id.as_str(), p.customers, p.price_ids.iter().map(String::as_str).collect())).collect();
        assert_eq!(plans, vec![("prod_solo", 1, vec!["price_solo"]), ("prod_team", 2, vec!["price_team_m", "price_team_y"])]);
        let features: Vec<(&str, Option<&str>)> = d.features.iter().map(|f| (f.event.as_str(), f.meter_id.as_deref())).collect();
        assert_eq!(
            features,
            vec![
                ("pipwick_agent_run", Some("mtr_1")),
                ("pipwick_chat_message", None),
                ("pipwick_completion", None),
                ("pipwick_pr_review", None),
            ]
        );
        assert_eq!(d.margin_target.default_pct, 60.0);

        let v1 = approve(&db, d.clone(), "owner", now).unwrap().unwrap();
        assert_eq!((v1.version, v1.status.as_str(), v1.approved_by.as_deref()), (1, "approved", Some("owner")));
        assert_eq!(margin_target(&db), Some(60.0));
        let mut edited = d;
        edited.margin_target.default_pct = 70.0;
        assert_eq!(approve(&db, edited, "owner", now + 1).unwrap().unwrap().version, 2);
        assert_eq!(margin_target(&db), Some(70.0));
    }

    #[test]
    fn approving_edits_preserves_draft_stripe_observations() {
        let db = Db::open(":memory:").unwrap();
        let snap: Snapshot = serde_json::from_value(json!({
            "account_id": "acct", "account_name": "fixture", "as_of": 100, "synced_at": 100,
            "stripe_calls": 0, "took_ms": 0, "windows": [],
            "meters": [Meter { id: "mtr_observed".into(), event_name: "agent_runs".into(), display_name: "Agent runs".into() }],
            "customers": [cust("cus_fixture", "prod_observed", "Team", "price_observed")]
        })).unwrap();
        let d = build_draft(Some(&snap), &db, 60.0, 100).unwrap();
        save_draft(&db, &d).unwrap();

        let mut edited = d.clone();
        edited.plans[0].id = "prod_manual".into();
        edited.plans[0].price_ids = vec!["price_manual".into()];
        edited.plans[0].customers = 99;
        edited.features[0].meter_id = Some("mtr_manual".into());
        edited.features[0].unit = "one completed run".into();
        edited.evidence.insert("stripe_customers".into(), 99);
        edited.margin_target.default_pct = 70.0;
        let approved = approve(&db, edited, "reviewer", 101).unwrap().unwrap();
        assert_eq!(approved.plans, d.plans);
        assert_eq!(approved.evidence, d.evidence);
        assert_eq!(approved.features[0].meter_id, d.features[0].meter_id);
        assert_eq!(approved.features[0].unit, "one completed run");
        assert_eq!(approved.margin_target.default_pct, 70.0);
    }
}
