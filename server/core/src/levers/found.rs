//! money found: one number per workspace, with no dollar counted twice.
//!
//! every finding belongs to one cell: a customer over the snapshot window (L1 judges the
//! whole window, so the cell does too). per customer:
//! 1. revenue leaks first (unbilled usage, discounts past term, unpaid cost): counted in full
//! 2. the L1 loss below zero is worked out again on the corrected revenue (billed plus the
//!    revenue leaks) and the remaining cost (cost minus what the unpaid lever already took),
//!    so an expired discount that also makes a customer lose money counts in the discount
//!    lever first and L1 only counts what is left. L1 short of target is never counted
//! 3. cost savings come out of the remaining cost and shrink the loss they close, so loss
//!    plus saving for a customer is never more than the larger of the two
//! 4. dismissed findings count nothing; recovered never exceeds what the finding counts
//!
//! "found" is the detector's estimate; "recovered" is what landed on a Stripe invoice (or the
//! cost drop in AUDR records) after the action. the headline shows a monthly run rate: for
//! each lever and customer, the trailing total divided by the snapshot's months, rounded down
//! to the cent, then summed (the demo's `leak_per_month` rule).

use super::{margin::{loss_cents, ShortOfTarget}, Basis, Checked, Finding, Group, Lever, LeverError, Report, Status, MICROS_PER_CENT};
use crate::engine::Cents;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// where a finding is in its life
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Open,
    /// a person started the action (a draft, a rule in log mode, a notice)
    Actioned,
    /// money landed: on a Stripe invoice, or as a cost drop in the records
    Recovered,
    /// a person decided to keep it on purpose; it counts nothing
    Dismissed,
}

/// what a person or a later check recorded about one finding
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub state: State,
    /// recovered so far, in cents
    pub recovered_cents: Cents,
}

/// one finding as it counts toward money found
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counted {
    pub id: String,
    pub lever: Lever,
    pub customer: String,
    pub month: usize,
    pub found_cents: Cents,
    /// what is left for this lever after the earlier levers in the same customer month
    pub counted_cents: Cents,
    pub recovered_cents: Cents,
    pub basis: Basis,
    pub state: State,
}

/// one lever's line under the headline
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeverLine {
    pub lever: Lever,
    pub code: String,
    pub name: String,
    pub group: Group,
    pub flag: String,
    /// `found`, `clean`, `no_data` or `off`: "no data for this lever yet" is a real state, never $0
    pub checked: Checked,
    pub reason: String,
    pub fix: Option<String>,
    pub notes: Vec<String>,
    pub findings: usize,
    pub customers: usize,
    /// null when the lever did not look (no data or off)
    pub monthly_cents: Option<Cents>,
    pub trailing_cents: Option<Cents>,
    pub recovered_cents: Option<Cents>,
    /// L1 only: dollars to the target margin, shown, never added to money found
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_of_target: Option<ShortOfTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoneyFound {
    /// how many months the trailing total covers
    pub months: usize,
    /// null when no lever could look
    pub monthly_cents: Option<Cents>,
    pub trailing_cents: Option<Cents>,
    pub recovered_cents: Cents,
    /// the monthly number split by how sure it is; the two add up to `monthly_cents`
    pub confirmed_monthly_cents: Cents,
    pub estimate_monthly_cents: Cents,
    pub headline: String,
    pub levers: Vec<LeverLine>,
    pub counted: Vec<Counted>,
}

fn add(a: Cents, b: Cents) -> Result<Cents, LeverError> {
    a.checked_add(b).ok_or(LeverError::Overflow)
}

/// how much of each finding counts, per the attribution order
///
/// # Errors
/// amounts that overflow, or a bad target in a margin finding
pub fn attribute(findings: &[Finding], marks: &BTreeMap<String, Mark>) -> Result<Vec<Counted>, LeverError> {
    let mark = |f: &Finding| marks.get(&f.id).copied().unwrap_or_default();
    let mut cells: BTreeMap<&str, Vec<&Finding>> = BTreeMap::new();
    for f in findings {
        cells.entry(f.customer.as_str()).or_default().push(f);
    }
    let mut out = vec![];
    for cell in cells.values_mut() {
        // a fixed order inside the cell, so a capped saving never depends on the input order
        cell.sort_by(|a, b| a.id.cmp(&b.id));
        let cell = &*cell;
        let live = |f: &&&Finding| mark(f).state != State::Dismissed;
        let mut counted: BTreeMap<&str, Cents> = BTreeMap::new();
        // 1. revenue leaks, counted in full
        let mut revenue_fix: Cents = 0;
        let mut unpaid_cost: Cents = 0;
        for f in cell.iter().filter(live) {
            match f.lever {
                Lever::Unbilled | Lever::Discounts => {
                    revenue_fix = add(revenue_fix, f.found_cents.max(0))?;
                    counted.insert(&f.id, f.found_cents.max(0));
                }
                Lever::Unpaid => {
                    unpaid_cost = add(unpaid_cost, f.found_cents.max(0))?;
                    counted.insert(&f.id, f.found_cents.max(0));
                }
                Lever::Margin | Lever::ModelSavings => {}
            }
        }
        // 2. the loss below zero on the corrected revenue and the remaining cost
        let margin = cell.iter().filter(live).find(|f| f.lever == Lever::Margin);
        let (mut gap, mut remaining_cost) = (0, Cents::MAX);
        if let Some(m) = margin {
            let billed = m.numbers["billed_cents"].as_i64().unwrap_or(0);
            let cost_micros = m.numbers["cost_micros"].as_i64().unwrap_or(0);
            let cost_left = cost_micros.saturating_sub(unpaid_cost.saturating_mul(MICROS_PER_CENT)).max(0);
            remaining_cost = super::margin::cost_cents(cost_left);
            gap = loss_cents(add(billed, revenue_fix)?, cost_left)?.unwrap_or(0).min(m.found_cents.max(0));
        }
        // 3. cost savings out of the remaining cost; they shrink the gap they close
        let mut saved: Cents = 0;
        for f in cell.iter().filter(live).filter(|f| f.lever == Lever::ModelSavings) {
            let left = remaining_cost.saturating_sub(saved).max(0);
            let c = f.found_cents.max(0).min(left);
            saved = add(saved, c)?;
            counted.insert(&f.id, c);
        }
        if let Some(m) = margin {
            counted.insert(&m.id, (gap - saved).max(0));
        }
        for f in cell {
            let mk = mark(f);
            let c = counted.get(f.id.as_str()).copied().unwrap_or(0);
            out.push(Counted {
                id: f.id.clone(),
                lever: f.lever,
                customer: f.customer.clone(),
                month: f.month,
                found_cents: f.found_cents,
                counted_cents: c,
                recovered_cents: mk.recovered_cents.clamp(0, c),
                basis: f.basis,
                state: mk.state,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// a month of a trailing total: divided by the months, rounded down to the cent
fn per_month(trailing: Cents, months: usize) -> Cents {
    let m = i64::try_from(months.max(1)).unwrap_or(1);
    trailing.div_euclid(m)
}

/// the monthly number of some counted findings: per lever and customer, the trailing total
/// divided by the months and rounded down, then summed
fn monthly<'a>(counted: impl Iterator<Item = &'a Counted>, months: usize) -> Result<Cents, LeverError> {
    let mut per: BTreeMap<(Lever, &str), Cents> = BTreeMap::new();
    for c in counted {
        let e = per.entry((c.lever, c.customer.as_str())).or_default();
        *e = add(*e, c.counted_cents)?;
    }
    per.values().try_fold(0, |a, t| add(a, per_month(*t, months)))
}

fn line(st: &Status, counted: &[Counted], months: usize) -> Result<LeverLine, LeverError> {
    let mine: Vec<&Counted> = counted.iter().filter(|c| c.lever == st.lever && c.state != State::Dismissed).collect();
    let looked = matches!(st.checked, Checked::Found | Checked::Clean);
    let trailing: Cents = mine.iter().map(|c| c.counted_cents).sum();
    let month = monthly(mine.iter().copied(), months)?;
    let recovered: Cents = mine.iter().map(|c| c.recovered_cents).sum();
    let mut customers: Vec<&str> = mine.iter().map(|c| c.customer.as_str()).collect();
    customers.sort_unstable();
    customers.dedup();
    Ok(LeverLine {
        lever: st.lever,
        code: st.lever.code().into(),
        name: st.lever.name().into(),
        group: st.lever.group(),
        flag: st.lever.flag().into(),
        checked: st.checked,
        reason: st.reason.clone(),
        fix: st.fix.clone(),
        notes: st.notes.clone(),
        findings: mine.len(),
        customers: customers.len(),
        monthly_cents: looked.then_some(month),
        trailing_cents: looked.then_some(trailing),
        recovered_cents: looked.then_some(recovered),
        short_of_target: st.short_of_target,
    })
}

/// the one number for a workspace, and a line per lever
///
/// # Errors
/// amounts that overflow
pub fn money_found(report: &Report, marks: &BTreeMap<String, Mark>) -> Result<MoneyFound, LeverError> {
    let months = report.windows.len();
    let counted = attribute(&report.findings, marks)?;
    let live: Vec<&Counted> = counted.iter().filter(|c| c.state != State::Dismissed).collect();
    let trailing = live.iter().try_fold(0, |a, c| add(a, c.counted_cents))?;
    let recovered = live.iter().try_fold(0, |a, c| add(a, c.recovered_cents))?;
    let mut levers: Vec<LeverLine> = report.statuses.iter().map(|s| line(s, &counted, months)).collect::<Result<_, _>>()?;
    // the order people read them in, not the order the dollars are attributed in
    levers.sort_by_key(|l| l.lever.rank());
    let looked = levers.iter().any(|l| l.monthly_cents.is_some());
    let month = monthly(live.iter().copied(), months)?;
    let confirmed_month = monthly(live.iter().copied().filter(|c| c.basis == Basis::Confirmed), months)?.min(month);
    let not_looked: Vec<&str> = levers.iter().filter(|l| l.monthly_cents.is_none()).map(|l| l.code.as_str()).collect();
    let headline = if !looked {
        "pricelab has not checked anything yet: no lever has data. Each lever says what it needs.".to_string()
    } else if trailing == 0 {
        let not_checked = if not_looked.is_empty() { "Nothing".to_string() } else { not_looked.join(", ") };
        // customers below target but none losing: no money lost, but not "clean" either
        match levers.iter().find_map(|l| l.short_of_target).filter(|st| st.customers > 0) {
            Some(st) => format!(
                "No money lost found. {} below your {}% target: {} a month to reach it, not counted.{}",
                if st.customers == 1 { "1 customer is".to_string() } else { format!("{} customers are", st.customers) },
                f64::from(report.target_bps) / 100.0,
                super::money(st.monthly_cents),
                if not_looked.is_empty() { String::new() } else { format!(" {} not checked yet.", not_looked.join(", ")) }
            ),
            None => format!("Every checked lever is clean. {not_checked} not checked yet."),
        }
    } else {
        format!("pricelab found {} a month. {} recovered so far.", super::money(month), super::money(recovered))
    };
    Ok(MoneyFound {
        months,
        monthly_cents: looked.then_some(month),
        trailing_cents: looked.then_some(trailing),
        recovered_cents: recovered,
        confirmed_monthly_cents: confirmed_month,
        estimate_monthly_cents: month - confirmed_month,
        headline,
        levers,
        counted,
    })
}
