//! the pre-call check the pricing harness asks before a model call: allow it,
//! switch it to a cheaper model, or cap it, for a customer who already costs
//! more than they pay. off by default: every answer is allow, and a losing
//! customer is only logged, until a workspace turns the rule on.
//! the rule and the decision are pricelab_core::harness; here they are read
//! from and saved to the workspace database.

use crate::db::Db;
use anyhow::Result;
pub use pricelab_core::harness::*;
use serde_json::Value;

const RULE_KEY: &str = "harness_rule";

pub fn rule(db: &Db) -> Result<Rule> {
    Ok(db.get(RULE_KEY)?.unwrap_or_default())
}

pub fn save_rule(db: &Db, rule: &Rule) -> Result<()> {
    db.put(RULE_KEY, rule)
}

/// Some(true) when the last margin check found this customer losing money,
/// None when pricelab has no margin data for them yet
fn losing(db: &Db, customer: &str) -> Result<Option<bool>> {
    let a: Option<Value> = db.get("analysis")?;
    Ok(a.as_ref().and_then(|a| losing_in(a, customer)))
}

pub fn check(db: &Db, customer: &str, model: &str) -> Result<Decision> {
    let now = chrono::Utc::now().timestamp();
    let rows = db.audr_task_rows(Some(customer), &[], now - 30 * 86_400, now + 86_400)?;
    let (resolved, total) = crate::ontology::count_tasks(&crate::ontology::outcome_rule(db), &rows);
    let tasks = Tasks { resolved, total };
    let rule = rule(db)?;
    let losing = losing(db, customer)?;
    Ok(decide(&rule, losing, model, tasks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_losing_customer_is_downgraded_only_when_the_workspace_turns_the_rule_on() {
        let db = Db::open(":memory:").unwrap();
        db.put("analysis", &serde_json::json!({"customers": [{"id": "cus_loss", "loss": true}, {"id": "cus_ok", "loss": false}]})).unwrap();
        // default: off, so a losing customer is allowed and only logged
        let d = check(&db, "cus_loss", "claude-opus-5-5").unwrap();
        assert_eq!((d.decision, d.model.as_str(), d.losing), (Action::Allow, "claude-opus-5-5", true));

        save_rule(&db, &Rule {
            action: Action::Downgrade,
            cheaper_model: Some("claude-haiku-5-5".into()),
            source_models: vec!["claude-opus-5-5".into()],
        }).unwrap();
        let d = check(&db, "cus_loss", "claude-opus-5-5").unwrap();
        assert_eq!((d.decision, d.model.as_str()), (Action::Downgrade, "claude-haiku-5-5"));
        // a customer who pays their way, or one pricelab has not seen, is never touched
        assert_eq!(check(&db, "cus_ok", "claude-opus-5-5").unwrap().decision, Action::Allow);
        assert_eq!(check(&db, "cus_new", "claude-opus-5-5").unwrap().decision, Action::Allow);
    }

    #[test]
    fn downgrade_applies_only_to_the_configured_source_model() {
        let db = Db::open(":memory:").unwrap();
        db.put("analysis", &serde_json::json!({"customers": [{"id": "cus_loss", "loss": true}]})).unwrap();
        let rule = serde_json::from_value(serde_json::json!({
            "action": "downgrade", "cheaper_model": "balanced", "source_models": ["premium"]
        })).unwrap();
        save_rule(&db, &rule).unwrap();

        assert_eq!(check(&db, "cus_loss", "premium").unwrap().model, "balanced");
        let low_cost = check(&db, "cus_loss", "economy").unwrap();
        assert_eq!((low_cost.decision, low_cost.model.as_str()), (Action::Allow, "economy"));
    }
}
