//! money found: one number per workspace, with no dollar counted twice.
//!
//! every finding belongs to one cell: (customer, billing month, lever). per customer month:
//! 1. revenue leaks first (unbilled usage, discounts past term, unpaid cost): counted in full
//! 2. the margin gap is worked out again on the corrected revenue (billed plus the revenue
//!    leaks) and the remaining cost (cost minus what the unpaid lever already took), so an
//!    expired discount that also makes a customer lose money counts in the discount lever
//!    first and the margin lever only counts what is left
//! 3. cost savings come out of the remaining cost and shrink the margin gap they close, so
//!    margin plus saving in a cell is never more than the larger of the two
//! 4. dismissed findings count nothing; recovered never exceeds what the finding counts
//!
//! "found" is the detector's estimate; "recovered" is what landed on a Stripe invoice (or the
//! cost drop in AUDR records) after the action. the headline shows a monthly run rate: the
//! trailing total over the snapshot's months, divided by the number of months.

use super::{margin::gap_cents, Basis, Checked, Finding, Group, Lever, LeverError, Report, Status, MICROS_PER_CENT};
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
    let mut cells: BTreeMap<(String, usize), Vec<&Finding>> = BTreeMap::new();
    for f in findings {
        cells.entry((f.customer.clone(), f.month)).or_default().push(f);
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
        // 2. the margin gap on the corrected revenue and the remaining cost
        let margin = cell.iter().filter(live).find(|f| f.lever == Lever::Margin);
        let (mut gap, mut remaining_cost) = (0, Cents::MAX);
        if let Some(m) = margin {
            let billed = m.numbers["billed_cents"].as_i64().unwrap_or(0);
            let cost_micros = m.numbers["cost_micros"].as_i64().unwrap_or(0);
            let target = m.numbers["target_bps"].as_u64().and_then(|t| u32::try_from(t).ok()).unwrap_or(0);
            let cost_left = cost_micros.saturating_sub(unpaid_cost.saturating_mul(MICROS_PER_CENT)).max(0);
            remaining_cost = super::micros_to_cents(i128::from(cost_left))?;
            gap = gap_cents(add(billed, revenue_fix)?, cost_left, target)?.unwrap_or(0).min(m.found_cents.max(0));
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

fn monthly(trailing: Cents, months: usize) -> Cents {
    let m = i128::try_from(months.max(1)).unwrap_or(1);
    i64::try_from(super::div_half_up(i128::from(trailing), m)).unwrap_or(Cents::MAX)
}

fn line(st: &Status, counted: &[Counted], months: usize) -> LeverLine {
    let mine: Vec<&Counted> = counted.iter().filter(|c| c.lever == st.lever && c.state != State::Dismissed).collect();
    let looked = matches!(st.checked, Checked::Found | Checked::Clean);
    let trailing: Cents = mine.iter().map(|c| c.counted_cents).sum();
    let recovered: Cents = mine.iter().map(|c| c.recovered_cents).sum();
    let mut customers: Vec<&str> = mine.iter().map(|c| c.customer.as_str()).collect();
    customers.sort_unstable();
    customers.dedup();
    LeverLine {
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
        monthly_cents: looked.then(|| monthly(trailing, months)),
        trailing_cents: looked.then_some(trailing),
        recovered_cents: looked.then_some(recovered),
    }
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
    let confirmed = live.iter().filter(|c| c.basis == Basis::Confirmed).try_fold(0, |a, c| add(a, c.counted_cents))?;
    let levers: Vec<LeverLine> = report.statuses.iter().map(|s| line(s, &counted, months)).collect();
    let looked = levers.iter().any(|l| l.monthly_cents.is_some());
    let month = monthly(trailing, months);
    let confirmed_month = monthly(confirmed, months).min(month);
    let not_looked: Vec<&str> = levers.iter().filter(|l| l.monthly_cents.is_none()).map(|l| l.code.as_str()).collect();
    let headline = if !looked {
        "pricelab has not checked anything yet: no lever has data. Each lever says what it needs.".to_string()
    } else if trailing == 0 {
        format!("Every checked lever is clean. {} not checked yet.", if not_looked.is_empty() { "Nothing".to_string() } else { not_looked.join(", ") })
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
