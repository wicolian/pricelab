use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Input to `POST /v1/quotes`. Expected cost is in millionths of a USD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteRequest {
    pub feature: String,
    pub expected_cost_micros: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub customer: Option<String>,
}

/// Price and attribution returned by pricelab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotedPrice {
    pub feature: String,
    pub unit: String,
    pub price_cents: i64,
    pub expected_cost_micros: i64,
    pub target_margin_bps: u32,
    pub customer: Option<String>,
    pub currency: String,
}

/// Server-issued quote and inert protocol challenges.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quote {
    pub id: String,
    pub expires_at: String,
    pub mode: String,
    pub price: QuotedPrice,
    pub x402: Value,
    pub payment_required: String,
    pub mpp: Value,
    pub www_authenticate: String,
}

/// Input to `POST /v1/paid-requests`. The server accepts test references only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaidRequest {
    pub quote_id: String,
    pub payment_reference: String,
    pub amount_cents: i64,
    pub currency: String,
}

/// Server receipt for a simulated paid request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaidReceipt {
    pub quote_id: String,
    pub payment_reference: String,
    pub recorded_at: i64,
    pub mode: String,
    pub price: QuotedPrice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardAction {
    Allow,
    Downgrade,
    Cap,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GuardDecision {
    pub decision: GuardAction,
    pub model: String,
    pub losing: bool,
    pub reason: String,
    pub tasks: Option<TaskCounts>,
    #[serde(skip)]
    pub failed_open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct TaskCounts {
    pub resolved: u64,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IgnoredRecord {
    pub record_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IngestReceipt {
    pub stored: u64,
    pub duplicates: u64,
    pub unpriced: u64,
    pub ignored: Vec<IgnoredRecord>,
    pub tasks: TaskCounts,
}
