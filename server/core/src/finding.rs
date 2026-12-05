//! Shared, signed monthly findings. Currency is USD in integer cents.
#![forbid(unsafe_code)]

use crate::engine::Cents;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    Leak,
    Margin,
    Upside,
    Forecast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Med,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ForecastRange {
    pub low_monthly_cents: Cents,
    pub high_monthly_cents: Cents,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    Open,
    Approved,
    Dismissed,
    Resolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    ContractClause,
    InvoiceLine,
    UsageLine,
    CostLine,
    Quote,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Evidence {
    pub kind: EvidenceKind,
    /// Where this record can be verified. Aggregates name their snapshot source.
    pub source: String,
    pub id: String,
    pub label: String,
    pub amount_cents: Option<Cents>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct InvoicePreview {
    pub id: String,
    pub period: String,
    pub billed_cents: Cents,
    pub proposed_cents: Cents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FindingAction {
    pub model_id: String,
    pub proposed_change: String,
    pub invoice_preview: InvoicePreview,
    /// Send this version back when approving the preview shown here.
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Finding {
    pub id: String,
    pub customer_id: String,
    pub customer_name: String,
    pub title: String,
    pub description: String,
    pub period: String,
    /// Signed USD cents per month, after overlapping findings have been accounted for.
    pub monthly_cents: Cents,
    pub kind: FindingKind,
    pub confidence: Confidence,
    pub forecast_range: Option<ForecastRange>,
    pub evidence: Vec<Evidence>,
    pub action: Option<FindingAction>,
    pub status: FindingStatus,
    pub next_step: Option<String>,
    pub switch_proposal_id: Option<String>,
}

/// # Errors
/// Returns `None` if the signed total exceeds the supported range.
#[must_use]
pub fn open_total(findings: &[Finding]) -> Option<Cents> {
    let total = findings
        .iter()
        .filter(|f| f.status == FindingStatus::Open)
        .map(|f| i128::from(f.monthly_cents))
        .sum::<i128>();
    Cents::try_from(total).ok()
}
