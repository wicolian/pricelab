//! the pricing ontology: one approved map of what this business's pricing
//! words mean, so the harness, the AUDR intake, the pricing drafts and the
//! screens agree on what a customer, a plan, a unit, a resolved task and the
//! margin target are. pricelab drafts it from what it already reads; a person
//! approves it, and each approval is a new version.

//! the map, its checks and the approval merge are pricelab_core::ontology;
//! here the draft and the approved versions are read from and saved to the
//! workspace database.

use crate::{db::Db, pricing, sync::Snapshot};
use anyhow::Result;
pub use pricelab_core::ontology::*;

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

/// a first version from what pricelab already reads: Stripe plans and meters,
/// the features cost arrives for, and the runs the harness has sent
pub fn build_draft(snap: Option<&Snapshot>, db: &Db, target_margin_pct: f64, now: i64) -> Result<Ontology> {
    let costs = db.costs_raw(now - 90 * 86_400)?;
    let runs = db.audr_run_outcomes()?;
    Ok(draft_from(snap, &costs, runs, target_margin_pct, now))
}

pub fn save_draft(db: &Db, o: &Ontology) -> Result<()> {
    db.put(DRAFT, o)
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
        let o = saved.or(fallback).ok_or(ApproveError::NoDraft)?;
        approval(o, edit, current, by, now)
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
