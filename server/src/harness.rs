//! the pre-call check the pricing harness asks before a model call: allow it,
//! switch it to a cheaper model, or cap it, for a customer who already costs
//! more than they pay. off by default: every answer is allow, and a losing
//! customer is only logged, until a workspace turns the rule on.

use crate::db::Db;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// log only
    #[default]
    Allow,
    Downgrade,
    Cap,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default)]
    pub action: Action,
    /// the model a losing customer is switched to when action is downgrade
    #[serde(default)]
    pub cheaper_model: Option<String>,
    /// exact requested model ids eligible for replacement
    #[serde(default)]
    pub source_models: Vec<String>,
}

impl Rule {
    pub fn check(&self) -> Result<(), String> {
        match (&self.action, self.cheaper_model.as_deref()) {
            (Action::Downgrade, None) => Err("cheaper_model is required when action is downgrade".into()),
            (_, Some(m)) if m.trim().is_empty() || m.len() > 200 => Err("cheaper_model must be 1 to 200 characters".into()),
            (Action::Downgrade, Some(_)) if self.source_models.is_empty() => Err("source_models is required when action is downgrade".into()),
            (Action::Downgrade, Some(m)) if self.source_models.iter().any(|s| s.trim().is_empty() || s.len() > 200 || s == m) => {
                Err("source_models must contain model ids of 1 to 200 characters other than cheaper_model".into())
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Decision {
    /// allow, downgrade or cap
    pub decision: Action,
    /// the model to call: the one asked for, or the cheaper one
    pub model: String,
    /// the customer cost more than they paid in the last margin check
    pub losing: bool,
    pub reason: String,
    /// the customer's harness runs in the last 30 days, and how many count as
    /// resolved under the pricing ontology's outcome rule
    pub tasks: Tasks,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Tasks {
    pub resolved: usize,
    pub total: usize,
}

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
    Ok(a.as_ref()
        .and_then(|a| a.get("customers"))
        .and_then(Value::as_array)
        .and_then(|cs| cs.iter().find(|c| c.get("id").and_then(Value::as_str) == Some(customer)))
        .map(|c| c.get("loss").and_then(Value::as_bool).unwrap_or(false)))
}

pub fn check(db: &Db, customer: &str, model: &str) -> Result<Decision> {
    let now = chrono::Utc::now().timestamp();
    let rows = db.audr_task_rows(Some(customer), &[], now - 30 * 86_400, now + 86_400)?;
    let (resolved, total) = crate::ontology::count_tasks(&crate::ontology::outcome_rule(db), &rows);
    let tasks = Tasks { resolved, total };
    let rule = rule(db)?;
    let allow = |losing: bool, reason: &str| Decision { decision: Action::Allow, model: model.to_string(), losing, reason: reason.to_string(), tasks };
    let Some(losing) = losing(db, customer)? else {
        return Ok(allow(false, "No margin data for this customer yet"));
    };
    if !losing {
        return Ok(allow(false, "This customer pays more than they cost"));
    }
    Ok(match (rule.action, rule.cheaper_model.as_deref()) {
        (Action::Allow, _) => allow(true, "This customer costs more than they pay. The rule is off, so the call is only logged"),
        (Action::Downgrade, Some(cheaper)) if cheaper != model && rule.source_models.iter().any(|source| source == model) => Decision {
            decision: Action::Downgrade,
            model: cheaper.to_string(),
            losing: true,
            reason: format!("This customer costs more than they pay, so the call moves to {cheaper}"),
            tasks,
        },
        (Action::Downgrade, _) => allow(true, "This customer costs more than they pay. The requested model has no applicable downgrade"),
        (Action::Cap, _) => Decision {
            decision: Action::Cap,
            model: model.to_string(),
            losing: true,
            reason: "This customer costs more than they pay, so AI calls are capped".into(),
            tasks,
        },
    })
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
