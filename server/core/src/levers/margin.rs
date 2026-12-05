//! L1: customers below the target margin, judged on the snapshot window (the last 90 days,
//! billed basis). two lines per customer, and only the first counts in money found:
//! - loss below zero: AI cost minus billed, when the cost is higher. money lost
//! - short of target: `cost - (1 - target) x billed`, the dollars that bring the customer to
//!   target. shown under the lever, never added, because part of it is margin the customer
//!   already makes
//!
//! a month is each customer's window total divided by the number of months, rounded down to
//! the cent (see [`super::found`]).

use super::{micros_to_cents, money, Action, Basis, Finding, Lever, LeverError, Settings, Status, MICROS_PER_CENT};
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

/// AI cost in whole cents, cut down as the margin check does (`cost_micros / 10,000`), so
/// L1 and the margin check's `leak_per_month` give the same number
#[must_use]
pub fn cost_cents(cost_micros: i64) -> Cents {
    cost_micros.div_euclid(MICROS_PER_CENT)
}

/// the loss below zero: cost (in whole cents, see [`cost_cents`]) minus billed, `None` when
/// the cost is not higher
///
/// # Errors
/// [`LeverError::Overflow`] for amounts that do not fit
pub fn loss_cents(billed_cents: Cents, cost_micros: i64) -> Result<Option<Cents>, LeverError> {
    let loss = cost_cents(cost_micros).checked_sub(billed_cents).ok_or(LeverError::Overflow)?;
    Ok((loss > 0).then_some(loss))
}

/// the finding id of a customer's window: the lever, the customer and the window's bounds
pub(crate) fn window_id(customer: &str, snap: &Snapshot) -> String {
    let (start, end) = (snap.windows.first().map_or(0, |w| w.start), snap.windows.last().map_or(0, |w| w.end));
    format!("{}:{customer}:{start}-{end}", Lever::Margin.id())
}

/// # Errors
/// a target of 100% or more, or amounts that overflow
#[allow(clippy::too_many_lines)]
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
    let months = i64::try_from(snap.windows.len().max(1)).map_err(|_| LeverError::Overflow)?;
    let target_pct = f64::from(s.target_bps) / 100.0;
    let span = match (snap.windows.first(), snap.windows.last()) {
        (Some(a), Some(b)) if snap.windows.len() > 1 => format!("{} to {}", a.label, b.label),
        (Some(a), _) => a.label.clone(),
        _ => String::new(),
    };
    let days = snap.windows.iter().map(|w| w.end - w.start).sum::<i64>() / crate::snapshot::DAY;
    let mut findings = vec![];
    let (mut short_total, mut short_customers): (Cents, usize) = (0, 0);
    for c in &snap.customers {
        let billed = c.months.iter().try_fold(0i64, |a, m| a.checked_add(m.billed_cents)).ok_or(LeverError::Overflow)?;
        let cost_micros = c.months.iter().try_fold(0i64, |a, m| a.checked_add(m.cost_micros)).ok_or(LeverError::Overflow)?;
        if cost_micros <= 0 {
            continue;
        }
        let cost = cost_cents(cost_micros);
        let Some(short) = gap_cents(billed, cost.checked_mul(MICROS_PER_CENT).ok_or(LeverError::Overflow)?, s.target_bps)? else { continue };
        short_total = short_total.checked_add(short).ok_or(LeverError::Overflow)?;
        short_customers += 1;
        let loss = loss_cents(billed, cost_micros)?.unwrap_or(0);
        let pct = margin_pct(billed, cost);
        let mut top: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
        for m in &c.months {
            for (f, v) in &m.cost_by_feature {
                *top.entry(f.as_str()).or_default() += *v;
            }
        }
        let top = top.iter().max_by_key(|(_, v)| **v).map(|(k, _)| (*k).to_string()).unwrap_or_default();
        let made = if billed > 0 { format!(", margin {pct}%") } else { String::new() };
        let mostly = if top.is_empty() { String::new() } else { format!(", mostly {top}") };
        let mut words = format!("{}: billed {}, AI cost {} in {days} days{made}{mostly}.", c.name, money(billed), money(cost));
        if loss > 0 {
            let _ = write!(words, " It cost {} more than it was billed: {} a month lost.", money(loss), money(loss / months));
        } else {
            let _ = write!(words, " It does not lose money, but it is below your {target_pct}% target.");
        }
        let _ = write!(words, " Reaching {target_pct}% takes {} ({} a month); that line is shown, not added to money found.", money(short), money(short / months));
        let estimated = !s.cost_exact || c.months.iter().any(|m| m.cost_estimated);
        findings.push(Finding {
            id: window_id(&c.id, snap),
            lever,
            customer: c.id.clone(),
            customer_name: c.name.clone(),
            month: snap.windows.len().saturating_sub(1),
            month_label: span.clone(),
            found_cents: loss,
            basis: if estimated { Basis::Estimate } else { Basis::Confirmed },
            explanation: words,
            action: Action {
                kind: "replay".into(),
                steps: "Draft a plan that covers this customer's cost, replay it on their real usage, then switch at renewal with the first bill capped. Or cap their AI at plan terms with a harness rule, in log mode first. Or keep it on purpose.".into(),
                route: "POST /api/replay, then POST /api/switch (or POST /api/harness/rule)".into(),
                needs_approval: true,
            },
            numbers: json!({
                "window": "whole",
                "billed_cents": billed,
                "cost_cents": cost,
                "cost_micros": cost_micros,
                "margin_pct": pct,
                "target_bps": s.target_bps,
                "loss_below_zero_cents": loss,
                "loss_per_month_cents": loss / months,
                "short_of_target_cents": short,
                "top_feature": top,
                "plan": c.plan,
            }),
        });
    }
    let losing = findings.iter().filter(|f| f.found_cents > 0).count();
    let mut notes = vec![format!(
        "{losing} customers lose money. {short_customers} customers are below your {target_pct}% target: {} a month to reach it, shown, not added to money found",
        money(short_total / months)
    )];
    if findings.is_empty() {
        notes.clear();
    }
    let mut status = Status::looked(lever, &findings, format!("Every customer with AI cost is at or above the {target_pct}% target"), notes);
    if !findings.is_empty() {
        status.reason = format!("{short_customers} customers below target, {losing} of them losing money");
    }
    status.short_of_target = (!findings.is_empty()).then_some(ShortOfTarget { trailing_cents: short_total, monthly_cents: short_total / months, customers: short_customers });
    Ok(Out { findings, status })
}

/// the short of target line: shown under L1, never added to money found
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ShortOfTarget {
    pub trailing_cents: Cents,
    /// the trailing total divided by the months, rounded down to the cent
    pub monthly_cents: Cents,
    pub customers: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loss_is_cost_minus_billed_to_the_cent() {
        // the demo's worst customer: billed $5,700, AI cost $11,203.49
        assert_eq!(loss_cents(570_000, 11_203_490_000).unwrap(), Some(550_349));
        assert_eq!(loss_cents(570_000, 5_700_000_000).unwrap(), None);
        // cost is cut to whole cents first, as the margin check does: $1.009999 is $1.00
        assert_eq!(loss_cents(0, 1_009_999).unwrap(), Some(100));
    }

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
