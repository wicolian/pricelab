use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct Usage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Production,
    Staging,
    Development,
    Test,
    Evaluation,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    Generation,
    Embedding,
}

/// Observed model usage and an optional USD cost supplied by the caller or provider.
#[derive(Debug, Clone)]
pub struct CallCost<'a> {
    pub customer: &'a str,
    pub feature: Option<&'a str>,
    pub model: &'a str,
    pub provider: &'a str,
    pub environment: Environment,
    pub operation: Operation,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
}

impl CallCost<'_> {
    /// Build one AUDR record. Keep the returned record ID when resending a report.
    ///
    /// # Errors
    /// Returns an input error if the reported cost cannot be represented as an AUDR USD cost.
    pub fn into_audr(self) -> Result<Value, crate::Error> {
        if self
            .cost_usd
            .is_some_and(|cost| !(0.0..=100.0).contains(&cost))
        {
            return Err(crate::Error::Input(
                "AUDR cost must be between 0 and 100 USD",
            ));
        }
        let id = Uuid::now_v7().to_string();
        let mut record = json!({
            "spec_version": "1.1.0",
            "record_id": id,
            "emitter": {
                "component": "harness",
                "name": "pricelab-sdk",
                "version": env!("CARGO_PKG_VERSION")
            },
            "timing": {"event_time": chrono::Utc::now().to_rfc3339()},
            "resource": {
                "type": "model", "provider": self.provider, "name": self.model,
                "operation": self.operation
            },
            "usage": {"llm": self.usage},
            "run": {"run_id": id, "span_id": "model-call-1", "run_type": "single_call"},
            "attribution": {"environment": self.environment, "account_id": self.customer}
        });
        if let Some(feature) = self.feature {
            record["attribution"]["feature_id"] = json!(feature);
        }
        if let Some(cost) = self.cost_usd {
            record["cost"] = json!({"total_cost": cost, "currency": "USD"});
        }
        Ok(record)
    }
}
