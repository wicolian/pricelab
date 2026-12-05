//! money levers: every dollar a company loses on pricing, found per customer and
//! billing month, explained in the customer's own numbers, with a safe next step.
//!
//! five levers (the top 5 of the levers research, ids from it):
//!
//! | lever | id | group | what it finds |
//! |---|---|---|---|
//! | [`Lever::Margin`] | L1 | margin leak | a customer month below the target margin: the dollars to target |
//! | [`Lever::Unbilled`] | L4 + L7 | revenue leak | usage your records saw that Stripe did not meter or did not invoice |
//! | [`Lever::Discounts`] | L5 + L11 | revenue leak | a discount past its term, a trial past its end or far too long, a 100% coupon on a customer who uses AI |
//! | [`Lever::Unpaid`] | L10 | revenue leak | AI cost a past due or unpaid customer used after their invoice was due |
//! | [`Lever::ModelSavings`] | L12 | cost saving | a losing customer's runs moved to a cheaper model the workspace already uses for the same feature |
//!
//! each detector is a pure function: plain facts in, [`Finding`]s out. the facts come from
//! the same seams as the rest of pricelab: a [`crate::connector::BillingSource`] for the
//! snapshot, a [`crate::cost::CostStore`] for ai cost, and a [`LeverSource`] for the few
//! billing facts the snapshot does not keep (discount terms, trials, open invoices, invoice
//! lines for usage prices, daily meter totals). nothing here writes anywhere.
//!
//! [`found::money_found`] adds the findings up into one number per workspace without
//! counting a dollar twice: revenue leaks first, then the margin gap on the corrected revenue
//! and the remaining cost, then cost savings, which shrink the margin gap they close.
#![warn(clippy::pedantic)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
#![allow(clippy::module_name_repetitions, clippy::cast_precision_loss)]

pub mod discounts;
pub mod fixtures;
pub mod found;
pub mod ledger;
pub mod margin;
pub mod models;
pub mod unpaid;

use crate::connector::BoxFuture;
use crate::cost::CostStore;
use crate::engine::{Cents, Qty, Rate};
use crate::snapshot::{Snapshot, Window};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// one micro dollar is a millionth of a usd; a cent is 10,000 of them
pub const MICROS_PER_CENT: i64 = 10_000;

/// what can go wrong in the levers math. every input error is one of these, never a panic
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LeverError {
    #[error("the target margin must be from 0 to 99.99 percent, got {0} basis points")]
    Target(u32),
    #[error("an amount is too large to add up")]
    Overflow,
    #[error("the snapshot has no months to look at")]
    NoWindows,
}

/// the five levers built today
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lever {
    Margin,
    Unbilled,
    Discounts,
    Unpaid,
    ModelSavings,
}

/// where a lever's dollars sit when levers are added up
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// money earned but not billed or not collected
    Revenue,
    /// a customer who costs more than the target allows
    Margin,
    /// a lower cost for the same work
    Cost,
}

impl Lever {
    pub const ALL: [Lever; 5] = [Lever::Unbilled, Lever::Discounts, Lever::Unpaid, Lever::Margin, Lever::ModelSavings];

    /// the id the api and mcp use, also the route name proposed for `/v1/levers/{id}`
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Lever::Margin => "margin",
            Lever::Unbilled => "unbilled",
            Lever::Discounts => "discounts",
            Lever::Unpaid => "unpaid",
            Lever::ModelSavings => "model_savings",
        }
    }

    /// the id in the levers research (margin-levers L1 to L18)
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Lever::Margin => "L1",
            Lever::Unbilled => "L4+L7",
            Lever::Discounts => "L5+L11",
            Lever::Unpaid => "L10",
            Lever::ModelSavings => "L12",
        }
    }

    /// the place in the ranked top 5 (user-journey section 2), the order people read the levers in
    #[must_use]
    pub fn rank(self) -> u8 {
        match self {
            Lever::Margin => 1,
            Lever::Unbilled => 2,
            Lever::Discounts => 3,
            Lever::Unpaid => 4,
            Lever::ModelSavings => 5,
        }
    }

    /// the feature flag that will turn this lever on one by one (the platform layer's flags)
    #[must_use]
    pub fn flag(self) -> &'static str {
        match self {
            Lever::Margin => "lever_margin",
            Lever::Unbilled => "ledger_check",
            Lever::Discounts => "lever_discounts",
            Lever::Unpaid => "lever_unpaid",
            Lever::ModelSavings => "lever_model_savings",
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Lever::Margin => "Customers below target margin",
            Lever::Unbilled => "Usage recorded but not billed",
            Lever::Discounts => "Discounts, coupons and trials past their term",
            Lever::Unpaid => "Unpaid customers still using AI",
            Lever::ModelSavings => "Cheaper model for losing customers",
        }
    }

    #[must_use]
    pub fn group(self) -> Group {
        match self {
            Lever::Unbilled | Lever::Discounts | Lever::Unpaid => Group::Revenue,
            Lever::Margin => Group::Margin,
            Lever::ModelSavings => Group::Cost,
        }
    }
}

/// how sure a finding's dollars are
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// exact records and Stripe objects (an invoice preview, invoice lines, per operation records)
    Confirmed,
    /// allocated cost, a partial read, or a model of what would have happened
    Estimate,
}

/// the next step, always a draft or a notice first: nothing here writes to Stripe
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    /// `replay`, `harness_cap`, `harness_downgrade`, `remove_discount_at_renewal`, `end_trial`,
    /// `notify_developer` or `draft_invoice_item`
    pub kind: String,
    /// what a person does, in plain words
    pub steps: String,
    /// the existing pricelab route that starts it
    pub route: String,
    /// true when a named person must approve before anything changes in Stripe
    pub needs_approval: bool,
}

/// one finding: one lever, one customer, one billing month
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    /// stable across runs: `{lever}:{customer}:{month start}[:{detail}]`
    pub id: String,
    pub lever: Lever,
    pub customer: String,
    pub customer_name: String,
    /// index of the snapshot window this finding belongs to
    pub month: usize,
    pub month_label: String,
    /// the detector's dollars for this customer month, before levers are added up
    pub found_cents: Cents,
    pub basis: Basis,
    /// plain words with the customer's own numbers
    pub explanation: String,
    pub action: Action,
    /// the numbers behind the explanation, for the api and the digest
    pub numbers: serde_json::Value,
}

/// whether a lever could look, and what it saw
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Checked {
    /// it looked and found dollars
    Found,
    /// it looked at real data and found nothing
    Clean,
    /// it could not look: no data for this lever yet
    NoData,
    /// the lever is switched off for this workspace
    Off,
}

/// one lever's state in a run
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub lever: Lever,
    pub checked: Checked,
    /// why it is clean, has no data or is off, in plain words
    pub reason: String,
    /// the step that gives it data, when it has none
    pub fix: Option<String>,
    /// things it saw but could not price or judge, for example a discount with no term
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// L1 only: the dollars to the target margin, shown under the lever, never counted
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_of_target: Option<margin::ShortOfTarget>,
}

impl Status {
    fn off(lever: Lever) -> Status {
        Status { lever, checked: Checked::Off, reason: format!("{} is switched off for this workspace", lever.name()), fix: Some(format!("turn on the {} flag", lever.flag())), notes: vec![], short_of_target: None }
    }

    fn no_data(lever: Lever, reason: impl Into<String>, fix: impl Into<String>) -> Status {
        Status { lever, checked: Checked::NoData, reason: reason.into(), fix: Some(fix.into()), notes: vec![], short_of_target: None }
    }

    fn looked(lever: Lever, findings: &[Finding], clean: impl Into<String>, notes: Vec<String>) -> Status {
        let n = findings.iter().filter(|f| f.lever == lever).count();
        if n == 0 {
            Status { lever, checked: Checked::Clean, reason: clean.into(), fix: None, notes, short_of_target: None }
        } else {
            Status { lever, checked: Checked::Found, reason: if n == 1 { "1 customer month found".into() } else { format!("{n} customer months found") }, fix: None, notes, short_of_target: None }
        }
    }
}

// --- the billing facts the snapshot does not keep, read by a LeverSource ---

/// one discount on a subscription, as Stripe holds it
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discount {
    pub coupon: String,
    pub name: String,
    /// percent off in basis points (2000 = 20%)
    pub percent_off_bps: Option<u32>,
    pub amount_off_cents: Option<Cents>,
    /// forever, once or repeating
    pub duration: String,
    pub start: i64,
    /// none: the discount never ends
    pub end: Option<i64>,
}

/// a customer's subscription terms: discounts, trial, and the term they were agreed for
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terms {
    pub customer: String,
    pub subscription: String,
    pub status: String,
    pub trial_start: Option<i64>,
    pub trial_end: Option<i64>,
    /// a month of the plan at list price, with no discount and no trial
    pub list_month_cents: Cents,
    pub discounts: Vec<Discount>,
    /// when the agreed discount ends: from the business map (a contract's discount window or
    /// initial term) or written on the Stripe customer or subscription as `pricelab_term_end`
    pub discount_until: Option<i64>,
    /// where `discount_until` came from, for the explanation
    pub term_source: Option<String>,
    /// Stripe's own preview of the next invoice, with and without the discounts
    pub preview: Option<Preview>,
    /// how often the plan bills when that is not every month, for example `every 12 months`.
    /// none: every month. the next invoice preview of such a plan is a whole period, not a
    /// month, so the discount rules leave it unpriced and say so
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_monthly: Option<String>,
}

/// two invoice previews from Stripe for the same subscription
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub with_discount_cents: Cents,
    pub without_discount_cents: Cents,
}

/// the oldest unpaid invoice of a past due or unpaid customer
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overdue {
    pub customer: String,
    /// `past_due` or `unpaid`
    pub status: String,
    pub invoice: String,
    /// when it was due (Stripe `due_date`, or when it was finalized for `charge_automatically`)
    pub due: i64,
    pub amount_due_cents: Cents,
}

/// one invoice line for a usage price, so the billed units can be compared with the meter
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLine {
    pub customer: String,
    /// the meter's event name
    pub meter: String,
    pub invoice: String,
    pub period_start: i64,
    pub period_end: i64,
    pub quantity: Qty,
    /// the price per unit, when the price is a flat per unit price (none for tiers)
    pub rate: Option<Rate>,
}

/// a day of a meter for one customer, from Stripe's meter event summaries
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeterDay {
    pub customer: String,
    pub meter: String,
    /// utc midnight of the day
    pub day: i64,
    pub value: Qty,
}

/// a meter and how Stripe adds its events up
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeterRule {
    pub event_name: String,
    /// how events add up, compared with records only when one event is one unit: `count`, or
    /// `sum` when the source knows each event carries 1. `sum_value` (a sum of a value per event,
    /// as Stripe sum meters are) and `last` are not compared
    pub formula: String,
    /// a flat per unit price for this meter on the customer's plan, if there is one
    #[serde(default)]
    pub rate: Option<Rate>,
}

/// per operation records (AUDR, one record per ai operation) added up per customer,
/// feature, model and utc day
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRow {
    pub customer: String,
    pub feature: String,
    pub model: String,
    pub day: i64,
    pub runs: i64,
    pub cost_micros: i64,
}

/// what a [`LeverSource`] returns
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    /// false when the source could not read subscriptions; the discount lever then has no data
    pub terms_read: bool,
    pub terms: Vec<Terms>,
    /// false when open invoices of past due customers could not be read
    pub overdue_read: bool,
    pub overdue: Vec<Overdue>,
    /// false when invoice lines of usage prices could not be read
    pub lines_read: bool,
    pub meters: Vec<MeterRule>,
    pub usage_lines: Vec<UsageLine>,
    pub meter_days: Vec<MeterDay>,
    /// Stripe calls made, for the activity log
    pub calls: u32,
}

/// the billing facts the levers need beyond the snapshot. the server reads them from Stripe
/// (read only); a test or another billing system implements it the same way. it reads daily
/// meter totals only for the customer and meter pairs that have usage priced invoice lines
pub trait LeverSource: Send + Sync {
    fn facts<'a>(&'a self, snap: &'a Snapshot) -> BoxFuture<'a, anyhow::Result<Facts>>;
}

/// per operation records, for the unbilled and model levers. the server reads its AUDR table
pub trait RunStore {
    /// rows with day in [from, to)
    ///
    /// # Errors
    /// when the store can not be read
    fn runs_between(&self, from: i64, to: i64) -> anyhow::Result<Vec<RunRow>>;
}

/// the settings one run uses
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// the workspace's target gross margin in basis points (6700 = 67%)
    pub target_bps: u32,
    /// the levers switched on
    pub enabled: BTreeSet<Lever>,
    /// a usage gap smaller than this share of the recorded units is timing noise (50 = 0.5%)
    pub min_gap_bps: u32,
    /// a trial longer than this many days is past a normal trial
    pub max_trial_days: i64,
    /// a model needs at least this many runs of a feature before its cost per run is trusted
    pub min_runs: i64,
    /// false when part of the ai cost is split by usage or estimated: findings built on cost
    /// are then estimates
    pub cost_exact: bool,
}

impl Settings {
    /// every lever on, at a target margin in percent
    #[must_use]
    pub fn all_on(target_pct: f64, cost_exact: bool) -> Settings {
        Settings {
            target_bps: pct_to_bps(target_pct),
            enabled: Lever::ALL.into_iter().collect(),
            min_gap_bps: 50,
            max_trial_days: 30,
            min_runs: 20,
            cost_exact,
        }
    }
}

/// a percent as basis points, kept inside 0 to 99.99
#[must_use]
pub fn pct_to_bps(pct: f64) -> u32 {
    if !pct.is_finite() || pct <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let bps = (pct * 100.0).round().min(9_999.0) as u32;
    bps
}

/// everything one run found
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub as_of: i64,
    pub windows: Vec<Window>,
    pub target_bps: u32,
    pub findings: Vec<Finding>,
    pub statuses: Vec<Status>,
    /// usage Stripe billed above what the records show: reported, never counted as found
    pub over_billed: Vec<ledger::Discrepancy>,
}

/// all of a run's inputs, already read
pub struct Inputs<'a> {
    /// a snapshot whose months carry their ai cost ([`crate::cost::attach`])
    pub snap: &'a Snapshot,
    pub facts: &'a Facts,
    pub runs: &'a [RunRow],
    /// the cost store, for the cost an overdue customer used after the due date
    pub costs: &'a dyn CostStore,
    pub settings: &'a Settings,
}

/// runs every switched on detector over the inputs
///
/// # Errors
/// a bad target margin, a snapshot with no months, or a cost store that fails
pub fn detect(inp: &Inputs<'_>) -> Result<Report, DetectError> {
    let s = inp.settings;
    if s.target_bps >= 10_000 {
        return Err(LeverError::Target(s.target_bps).into());
    }
    if inp.snap.windows.is_empty() {
        return Err(LeverError::NoWindows.into());
    }
    let mut findings = vec![];
    let mut statuses = vec![];
    let mut over_billed = vec![];

    // margin first among detectors: the model lever reads which customer months lose money
    let margin = margin::detect(inp.snap, s)?;
    for lever in Lever::ALL {
        if !s.enabled.contains(&lever) {
            statuses.push(Status::off(lever));
            continue;
        }
        let status = match lever {
            Lever::Margin => {
                findings.extend(margin.findings.iter().cloned());
                margin.status.clone()
            }
            Lever::Unbilled => {
                let out = ledger::detect(inp.snap, inp.facts, inp.runs, s)?;
                over_billed = out.over_billed;
                findings.extend(out.findings);
                out.status
            }
            Lever::Discounts => {
                let out = discounts::detect(inp.snap, inp.facts, s);
                findings.extend(out.findings);
                out.status
            }
            Lever::Unpaid => {
                let out = unpaid::detect(inp.snap, inp.facts, inp.costs, s).map_err(DetectError::Store)?;
                findings.extend(out.findings);
                out.status
            }
            Lever::ModelSavings => {
                let out = models::detect(inp.snap, inp.runs, &margin.findings, s)?;
                findings.extend(out.findings);
                out.status
            }
        };
        statuses.push(status);
    }
    findings.sort_by(|a, b| b.found_cents.cmp(&a.found_cents).then_with(|| a.id.cmp(&b.id)));
    tracing::info!(target: "pricelab::levers", findings = findings.len(), "levers checked");
    Ok(Report { as_of: inp.snap.as_of, windows: inp.snap.windows.clone(), target_bps: s.target_bps, findings, statuses, over_billed })
}

/// a run that could not finish
#[derive(Debug, thiserror::Error)]
pub enum DetectError {
    #[error(transparent)]
    Lever(#[from] LeverError),
    #[error("the cost store could not be read: {0:#}")]
    Store(anyhow::Error),
}

// --- small money helpers, integer only ---

/// `n / d`, a half rounded away from zero. `d` above zero
pub(crate) fn div_half_up(n: i128, d: i128) -> i128 {
    if d <= 0 {
        return 0;
    }
    let q = n.div_euclid(d);
    let r = n.rem_euclid(d);
    if r * 2 >= d { q + 1 } else { q }
}

/// ai cost in micro dollars as whole cents
pub(crate) fn micros_to_cents(micros: i128) -> Result<Cents, LeverError> {
    i64::try_from(div_half_up(micros, i128::from(MICROS_PER_CENT))).map_err(|_| LeverError::Overflow)
}

/// `q` units at `rate`, in cents
pub(crate) fn units_cost(q: Qty, rate: Rate) -> Result<Cents, LeverError> {
    let exact = i128::from(q.0) * i128::from(rate.0);
    i64::try_from(div_half_up(exact, 1_000_000_000_000)).map_err(|_| LeverError::Overflow)
}

/// the window a unix time falls in
pub(crate) fn window_of(windows: &[Window], t: i64) -> Option<usize> {
    windows.iter().position(|w| t >= w.start && t < w.end)
}

/// a stable finding id
pub(crate) fn finding_id(lever: Lever, customer: &str, windows: &[Window], month: usize, detail: &str) -> String {
    let start = windows.get(month).map_or(0, |w| w.start);
    if detail.is_empty() { format!("{}:{customer}:{start}", lever.id()) } else { format!("{}:{customer}:{start}:{detail}", lever.id()) }
}

pub(crate) fn money(c: Cents) -> String {
    crate::engine::money::fmt_cents(c)
}

pub(crate) fn label(windows: &[Window], month: usize) -> String {
    windows.get(month).map(|w| w.label.clone()).unwrap_or_default()
}

pub(crate) fn days(secs: i64) -> i64 {
    secs.div_euclid(crate::snapshot::DAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_up_rounding_matches_the_engine_rule() {
        assert_eq!(div_half_up(5, 10), 1);
        assert_eq!(div_half_up(4, 10), 0);
        assert_eq!(div_half_up(15, 10), 2);
        assert_eq!(micros_to_cents(5_000).unwrap(), 1);
        assert_eq!(micros_to_cents(4_999).unwrap(), 0);
        assert_eq!(units_cost(Qty::units(1_450), Rate::cents(6)).unwrap(), 8_700);
    }

    #[test]
    fn a_target_is_kept_below_one_hundred_percent() {
        assert_eq!(pct_to_bps(67.0), 6_700);
        assert_eq!(pct_to_bps(150.0), 9_999);
        assert_eq!(pct_to_bps(f64::NAN), 0);
        assert_eq!(pct_to_bps(-3.0), 0);
    }
}
