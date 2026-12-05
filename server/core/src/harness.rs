// SPDX-License-Identifier: Apache-2.0
//! the pre-call check the pricing harness asks before a model call: allow it,
//! switch it to a cheaper model, or cap it, for a customer who already costs
//! more than they pay. off by default: every answer is allow, and a losing
//! customer is only logged, until a workspace turns the rule on.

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

/// Some(true) when this margin analysis (as json) found the customer losing money,
/// None when it has no row for them
pub fn losing_in(analysis: &Value, customer: &str) -> Option<bool> {
    analysis
        .get("customers")
        .and_then(Value::as_array)
        .and_then(|cs| cs.iter().find(|c| c.get("id").and_then(Value::as_str) == Some(customer)))
        .map(|c| c.get("loss").and_then(Value::as_bool).unwrap_or(false))
}

/// the decision for one call to `model`. `losing` is [`losing_in`] for the customer
pub fn decide(rule: &Rule, losing: Option<bool>, model: &str, tasks: Tasks) -> Decision {
    let allow = |losing: bool, reason: &str| Decision { decision: Action::Allow, model: model.to_string(), losing, reason: reason.to_string(), tasks };
    let Some(losing) = losing else {
        return allow(false, "No margin data for this customer yet");
    };
    if !losing {
        return allow(false, "This customer pays more than they cost");
    }
    match (rule.action, rule.cheaper_model.as_deref()) {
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
    }
}
