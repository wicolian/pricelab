//! L1: customer months below the target margin. the dollars are the dollars to target:
//! `cost - (1 - target) x billed`, the margin a customer month is short of the target. a
//! customer month that costs more than it was billed also shows its loss below zero, as a
//! sub line inside the same finding (never added on top).

use super::{
    finding_id, label, micros_to_cents, money, Action, Basis, Finding, Lever, LeverError, Settings, Status,
    MICROS_PER_CENT,
};
use crate::engine::Cents;
use crate::snapshot::Snapshot;
use serde_json::json;
use std::fmt::Write as _;

pub struct Out {
    pub findings: Vec<Finding>,
    pub status: Status,
}

/// the margin gap of one customer month, in micro dollars times 10,000 (exact), and the
/// same rounded to cents. `None` when the month is at or above the target
///
/// # Errors
/// [`LeverError::Overflow`] for amounts that do not fit
pub fn gap_cents(billed_cents: Cents, cost_micros: i64, target_bps: u32) -> Result<Option<Cents>, LeverError> {
    if target_bps >= 10_000 {
        return Err(LeverError::Target(target_bps));
    }
    let keep = 10_000 - i128::from(target_bps);
    // cost x 10,000 minus billed (in micros) x the cost share the target allows (x 10,000)
    let scaled = i128::from(cost_micros) * 10_000 - i128::from(billed_cents) * i128::from(MICROS_PER_CENT) * keep;
    if scaled <= 0 {
        return Ok(None);
    }
    let cents = micros_to_cents(super::div_half_up(scaled, 10_000))?;
    Ok((cents > 0).then_some(cents))
}

/// margin percent with one decimal, for words only (money stays integer)
fn margin_pct(billed: Cents, cost_cents: Cents) -> f64 {
    if billed == 0 {
        return 0.0;
    }
    ((billed - cost_cents) as f64 / billed as f64 * 1000.0).round() / 10.0
}

/// # Errors
/// a target of 100% or more, or amounts that overflow
pub fn detect(snap: &Snapshot, s: &Settings) -> Result<Out, LeverError> {
    let lever = Lever::Margin;
    let any_cost = snap.customers.iter().any(|c| c.months.iter().any(|m| m.cost_micros > 0));
    if !any_cost {
        return Ok(Out {
            findings: vec![],
            status: Status::no_data(
                lever,
                "No AI cost on any customer yet, so margin can not be checked",
                "Send cost events or AUDR records with the SDK, or add a provider cost key on the data sources page",
            ),
        });
    }
    let target_pct = f64::from(s.target_bps) / 100.0;
    let mut findings = vec![];
    for c in &snap.customers {
        for (wi, m) in c.months.iter().enumerate() {
            if m.cost_micros <= 0 {
                continue;
            }
            let Some(gap) = gap_cents(m.billed_cents, m.cost_micros, s.target_bps)? else { continue };
            let cost = micros_to_cents(i128::from(m.cost_micros))?;
            let loss = (cost - m.billed_cents).max(0);
            let month = label(&snap.windows, wi);
            let pct = margin_pct(m.billed_cents, cost);
            let made = if m.billed_cents > 0 { format!(", a margin of {pct}%") } else { String::new() };
            let mut words = format!(
                "{} was billed {} in {month} and used {} of AI{made}. At your {target_pct}% target that is {} short.",
                c.name,
                money(m.billed_cents),
                money(cost),
                money(gap)
            );
            if loss > 0 {
                let _ = write!(words, " It cost {} more than it was billed.", money(loss));
            }
            let top = m.cost_by_feature.iter().max_by_key(|(_, v)| **v).map(|(k, _)| k.clone()).unwrap_or_default();
            findings.push(Finding {
                id: finding_id(lever, &c.id, &snap.windows, wi, ""),
                lever,
                customer: c.id.clone(),
                customer_name: c.name.clone(),
                month: wi,
                month_label: month,
                found_cents: gap,
                basis: if m.cost_estimated || !s.cost_exact { Basis::Estimate } else { Basis::Confirmed },
                explanation: words,
                action: Action {
                    kind: "replay".into(),
                    steps: "Draft a plan that covers this customer's cost, replay it on their real usage, then switch at renewal with the first bill capped. Or cap their AI at plan terms with a harness rule, in log mode first.".into(),
                    route: "POST /api/replay, then POST /api/switch (or POST /api/harness/rule)".into(),
                    needs_approval: true,
                },
                numbers: json!({
                    "billed_cents": m.billed_cents,
                    "cost_cents": cost,
                    "cost_micros": m.cost_micros,
                    "margin_pct": pct,
                    "target_bps": s.target_bps,
                    "dollars_to_target_cents": gap,
                    "loss_below_zero_cents": loss,
                    "top_feature": top,
                    "plan": c.plan,
                }),
            });
        }
    }
    let status = Status::looked(lever, &findings, format!("Every customer month with AI cost is at or above the {target_pct}% target"), vec![]);
    Ok(Out { findings, status })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gap_is_the_margin_short_of_target_to_the_cent() {
        // billed $99, cost $340, target 67%: 340 - 0.33 x 99 = 307.33
        assert_eq!(gap_cents(9_900, 340_000_000, 6_700).unwrap(), Some(30_733));
        // exactly at target: no gap
        assert_eq!(gap_cents(10_000, 33_000_000, 6_700).unwrap(), None);
        // a target of 0 is the loss below zero
        assert_eq!(gap_cents(9_900, 340_000_000, 0).unwrap(), Some(24_100));
        // half a cent rounds up
        assert_eq!(gap_cents(0, 5_000, 6_700).unwrap(), Some(1));
        assert!(gap_cents(0, 1, 10_000).is_err());
    }
}
