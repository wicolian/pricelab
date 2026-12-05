//! The forecast's pure adapter to the shared Finding shape.
#![forbid(unsafe_code)]

use super::{Confidence, Evidence, Range, ReasonKind, Signals};
use crate::{
    Cents,
    money::{Rounding, div_round},
};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Forecast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImpactBasis {
    MarginShortfall,
    CustomerOverage,
    CommitBurnDown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ForecastRange {
    pub low_monthly_cents: Cents,
    pub high_monthly_cents: Cents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FindingParts {
    pub kind: Kind,
    pub monthly_cents: Cents,
    pub confidence: Confidence,
    pub forecast_range: ForecastRange,
    pub evidence: Vec<Evidence>,
    pub impact_basis: ImpactBasis,
    /// Forecasts have no proposed action or invoice preview.
    pub action: Option<()>,
}

pub(super) fn margin_gap(bill: Cents, cost: Cents, target_bps: u16) -> Cents {
    // The margin floor is met when cost is at most revenue times the allowed cost share.
    let allowed_cost = div_round(
        i128::from(bill.max(0)) * (10_000 - i128::from(target_bps)),
        10_000,
        Rounding::Down,
    );
    let gap = (i128::from(cost) - allowed_cost).max(0);
    i64::try_from(gap).unwrap_or(i64::MAX)
}

pub(super) fn finding(
    bill: &Range,
    cost: Option<&Range>,
    signals: &Signals,
    confidence: Confidence,
    target_bps: u16,
) -> Option<FindingParts> {
    let (impact_basis, range) = if let Some(cost) = cost
        && margin_gap(bill.mid, cost.mid, target_bps) > 0
    {
        (
            ImpactBasis::MarginShortfall,
            Range {
                low: -margin_gap(bill.low, cost.high, target_bps),
                mid: -margin_gap(bill.mid, cost.mid, target_bps),
                high: -margin_gap(bill.high, cost.low, target_bps),
            },
        )
    } else if let Some(overage) = signals.overage.as_ref() {
        // This amount is exposure on the customer's bill. It is signed as a
        // downside, with a separate basis to distinguish it from lost margin.
        (
            ImpactBasis::CustomerOverage,
            Range {
                low: overage.cents.high.saturating_neg(),
                mid: overage.cents.mid.saturating_neg(),
                high: overage.cents.low.saturating_neg(),
            },
        )
    } else if signals
        .commit
        .as_ref()
        .is_some_and(|c| c.runs_out_on.is_some())
    {
        // Meeting a minimum spend alone never changes the customer's prices.
        (ImpactBasis::CommitBurnDown, Range::default())
    } else {
        return None;
    };
    let mut evidence = Vec::new();
    for reason in &signals.reasons {
        if reason.kind == ReasonKind::Assumption {
            continue;
        }
        for item in &reason.evidence {
            if !evidence.contains(item) {
                evidence.push(item.clone());
            }
        }
    }
    Some(FindingParts {
        kind: Kind::Forecast,
        monthly_cents: range.mid,
        confidence,
        forecast_range: ForecastRange {
            low_monthly_cents: range.low,
            high_monthly_cents: range.high,
        },
        evidence,
        impact_basis,
        action: None,
    })
}
