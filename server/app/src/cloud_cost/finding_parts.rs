//! Pure adapter for the shared Finding envelope.
#![forbid(unsafe_code)]

use super::{
    allocation::{Allocation, AppliedCloudRule},
    day_start,
};
use pricelab_core::{margin::InfrastructureCost, snapshot::Snapshot};
use serde::Serialize;
use std::collections::{BTreeMap, btree_map::Entry};
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloudFindingKind {
    Margin,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloudFindingConfidence {
    Med,
    High,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloudFindingEvidenceKind {
    CostLine,
}

#[derive(Serialize, ToSchema)]
pub struct CloudFindingEvidence {
    pub kind: CloudFindingEvidenceKind,
    pub source: String,
    pub id: String,
    pub label: String,
    pub amount_cents: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct FindingParts {
    pub customer_id: String,
    pub customer_name: String,
    /// Start (inclusive) and end (exclusive) of the workspace's billing window in UTC.
    pub period: String,
    pub monthly_cents: i64,
    pub kind: CloudFindingKind,
    pub confidence: CloudFindingConfidence,
    pub evidence: Vec<CloudFindingEvidence>,
    /// Always null. The finding only reports a shortfall.
    pub action: Option<()>,
    /// Always null. The finding uses imported costs rather than a prediction.
    pub forecast_range: Option<()>,
}

#[allow(clippy::cast_possible_truncation)]
pub fn findings(
    snapshot: &Snapshot,
    costs: &BTreeMap<String, InfrastructureCost>,
    allocations: &[Allocation<'_>],
    target_pct: f64,
) -> Vec<FindingParts> {
    let target_bps = (target_pct * 100.0).round().clamp(0.0, 10_000.0) as i64;
    let mut findings = BTreeMap::new();
    for customer in &snapshot.customers {
        let Some(cost) = costs.get(&customer.id) else {
            continue;
        };
        for (index, (month, window)) in customer.months.iter().zip(&snapshot.windows).enumerate() {
            let cloud = i128::from(cost.by_window.get(index).copied().unwrap_or_default());
            let billed = i128::from(month.billed_cents);
            if cloud <= 0 || billed <= 0 {
                continue;
            }
            let before = billed - i128::from(month.cost_micros / 10_000);
            let target = (billed * i128::from(target_bps) + 9_999) / 10_000;
            let after = before - cloud;
            if before < target || after >= target {
                continue;
            }
            let Ok(monthly_cents) = i64::try_from(target - after) else {
                continue;
            };
            let Some(start) = chrono::DateTime::from_timestamp(window.start, 0) else {
                continue;
            };
            let Some(end) = chrono::DateTime::from_timestamp(window.end, 0) else {
                continue;
            };
            findings.insert(
                (customer.id.as_str(), index),
                FindingParts {
                    customer_id: customer.id.clone(),
                    customer_name: customer.name.clone(),
                    period: format!("{}/{}", start.to_rfc3339(), end.to_rfc3339()),
                    monthly_cents,
                    kind: CloudFindingKind::Margin,
                    confidence: if month.cost_estimated {
                        CloudFindingConfidence::Med
                    } else {
                        CloudFindingConfidence::High
                    },
                    evidence: Vec::new(),
                    action: None,
                    forecast_range: None,
                },
            );
        }
    }

    let mut grouped = BTreeMap::new();
    for allocation in allocations {
        let Some(customer) = allocation.customer else {
            continue;
        };
        let day = day_start(allocation.evidence.day);
        let Some(index) = snapshot
            .windows
            .iter()
            .position(|w| (w.start..w.end).contains(&day))
        else {
            continue;
        };
        let Some(finding) = findings.get_mut(&(customer, index)) else {
            continue;
        };
        let evidence = &allocation.evidence;
        if matches!(evidence.rule, AppliedCloudRule::UsageShare { .. }) {
            finding.confidence = CloudFindingConfidence::Med;
        }
        let id = format!("{}/{}", evidence.file_sha256, evidence.rule.label());
        match grouped.entry(((customer, index), evidence.source.as_str(), id)) {
            Entry::Occupied(mut entry) => *entry.get_mut() += evidence.amount_cents,
            Entry::Vacant(entry) => {
                entry.insert(evidence.amount_cents);
            }
        }
    }
    for ((key, source, id), cents) in grouped {
        if let Some(finding) = findings.get_mut(&key) {
            let label = id
                .split_once('/')
                .map_or("", |(_, label)| label)
                .to_string();
            finding.evidence.push(CloudFindingEvidence {
                kind: CloudFindingEvidenceKind::CostLine,
                source: source.to_string(),
                id,
                label,
                amount_cents: Some(cents),
            });
        }
    }
    findings.into_values().collect()
}
