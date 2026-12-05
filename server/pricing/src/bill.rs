//! the billing run: a contract and its usage in, the invoices out, to the cent.
//!
//! the rules, in the order they apply:
//! 1. periods: every `every_months`, from the 1st (calendar) or the start day (anniversary),
//!    cut to the contract's term. only periods that are over by `to` are billed.
//! 2. a period is split where an override starts or ends and where a contract year ends,
//!    so a discount that ends mid-month prices each part at its own rate.
//! 3. fixed fees (flat fees and seats) are prorated by days: amount x days used / days in
//!    the full period. in advance they go on the invoice at the period's start; in arrears
//!    on the one at its end. seats in advance are the count on the period's first day; in
//!    arrears the last (or highest) count in each part, carried in from before it when the
//!    part has no new record.
//! 4. usage is always billed after the period. per charge: the period's units, less the
//!    included allowance, less prepaid credits; the rest is priced by the charge's shape.
//!    tiers count the billed units of the whole period, across its parts.
//! 5. a cap cuts a usage charge to its cap with a negative line.
//! 6. at the end of a contract year, a commit shortfall is billed as a true-up. a year cut
//!    short by the contract's end has its commit prorated by days.
//! 7. each invoice line is rounded once, to the cent, by the contract's rounding rule. a
//!    discount comes off the exact amount, not the rate.
//! 8. with fixed fees in advance, the last period's usage is billed on the day it ends, also
//!    when the contract runs on past `to` (when it bills something).
//! 9. a gauge across a price change follows the contract's `billing.proration`, Stripe's
//!    `proration_behavior` on that change:
//!    - absent (pricelab's own rule, kept for contracts written before the field): a gauge
//!      bills one count per period at one price. a `last` gauge bills its final count at the
//!      price in effect at the period end; a `max` gauge bills its max at the price of the
//!      part where the max was reached (the earliest part if tied). the allowance and prepaid
//!      credits come off that count first, so a falling gauge never bills a line below zero.
//!    - price segments: the period is cut at the instant the charge's Stripe Price changes (an
//!      override that sets its price starts or ends, at its time of day when it has one), not
//!      where only a discount changes. two overrides with equal terms are two Prices. each
//!      event goes to the segment its day and time fall in; an event with no time on the day
//!      of a swap at a time of day is refused, as is a counter whose Price changes twice a day.
//!    - `create_prorations` (Stripe's default, flexible billing mode): the period is cut where
//!      the charge's Price changes. each price segment of a `last` gauge bills the last value
//!      reported inside it, at its own price, priced alone (its own tiers, the whole period
//!      allowance off its own count). a segment with no value bills 0: nothing is carried
//!      forward. so a gauge re-reported after a change bills in both segments.
//!    - `none` (Stripe's `none`, and classic billing mode): only usage after the period's last
//!      price change is billed, at the new price. for a `last` gauge, the last value reported
//!      after that change, 0 when there is none. counters (`sum`) lose the usage before it too:
//!      the new Price aggregates only the events after the swap, before any unit rounding.
//!    - `max` is a legacy Stripe shape (Billing Meters offer sum, count and last only): it
//!      keeps the absent rule whatever `proration` says.
//!    - a part with no Price change (a contract-year cut, a discount that starts or ends) is
//!      not a segment. a `last` gauge segment takes the discount in effect at its start.
//!    - sources: <https://docs.stripe.com/billing/subscriptions/usage-based/manage-billing-setup.md>
//!      ("Update prices mid-cycle"), <https://docs.stripe.com/billing/subscriptions/usage-based/meters/configure.md>,
//!      and a Stripe sandbox run of a `last` meter across a price swap (5 dec 2026).

use crate::contract::{Billing, Contract, Counts, Proration, Timing};
use crate::error::Error;
use crate::explain::{money_words, price_words_in};
use crate::money::{
    Cents, MICRO, Qty, Rounding, add, exact_cents, fmt_qty, share, share_kept, sum, to_cents_kept,
};
use crate::price::{AllowancePer, Charge, Plan, Price};
use crate::unit::{Ledger, OverTime, Source, Usage, midnight};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// what a line is for
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Fixed,
    Usage,
    Credits,
    Cap,
    TrueUp,
    /// the top-up to a period's minimum spend
    Minimum,
    CommitFunding,
    CommitDrawdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub kind: LineKind,
    pub charge: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    /// the service days this line covers: `[start, end)`
    pub start: NaiveDate,
    pub end: NaiveDate,
    /// the units this line bills (after allowances and credits)
    pub quantity: Qty,
    pub amount: Cents,
    /// how the amount was worked out, in plain words
    pub how: String,
}

/// prepaid credits in one period
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditState {
    pub granted: Qty,
    pub used: Qty,
    pub expired: Qty,
    pub forfeited: Qty,
    pub balance: Qty,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Invoice {
    pub issued_on: NaiveDate,
    pub lines: Vec<Line>,
    /// Single-currency total. Use the currency subtotals on a mixed agreement.
    #[serde(default)]
    pub total: Cents,
    #[serde(default)]
    pub totals_by_currency: Option<BTreeMap<String, Cents>>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub credits: Option<CreditState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Statement {
    pub contract: String,
    #[serde(default)]
    pub currency: String,
    pub invoices: Vec<Invoice>,
    /// Single-currency total. Use the currency subtotals on a mixed agreement.
    #[serde(default)]
    pub total: Cents,
    #[serde(default)]
    pub totals_by_currency: Option<BTreeMap<String, Cents>>,
}

impl Statement {
    /// Totals in the agreement's currencies, including legacy single-currency statements.
    #[must_use]
    pub fn currency_totals(&self) -> BTreeMap<String, Cents> {
        self.totals_by_currency
            .clone()
            .unwrap_or_else(|| BTreeMap::from([(self.currency.clone(), self.total)]))
    }
}

impl Serialize for Invoice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_struct(
            "Invoice",
            3 + usize::from(!self.notes.is_empty()) + usize::from(self.credits.is_some()),
        )?;
        out.serialize_field("issued_on", &self.issued_on)?;
        out.serialize_field("lines", &self.lines)?;
        if let Some(totals) = &self.totals_by_currency {
            out.serialize_field("totals_by_currency", totals)?;
        } else {
            out.serialize_field("total", &self.total)?;
        }
        if !self.notes.is_empty() {
            out.serialize_field("notes", &self.notes)?;
        }
        if let Some(credits) = &self.credits {
            out.serialize_field("credits", credits)?;
        }
        out.end()
    }
}

impl Serialize for Statement {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_struct(
            "Statement",
            if self.totals_by_currency.is_some() {
                3
            } else {
                4
            },
        )?;
        out.serialize_field("contract", &self.contract)?;
        if self.totals_by_currency.is_none() {
            out.serialize_field("currency", &self.currency)?;
        }
        out.serialize_field("invoices", &self.invoices)?;
        if let Some(totals) = &self.totals_by_currency {
            out.serialize_field("totals_by_currency", totals)?;
        } else {
            out.serialize_field("total", &self.total)?;
        }
        out.end()
    }
}

fn add_to_currency(
    totals: &mut BTreeMap<String, Cents>,
    currency: &str,
    amount: Cents,
) -> Result<(), Error> {
    let total = totals.entry(currency.to_owned()).or_default();
    *total = add(*total, amount)?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct Period {
    /// the nominal period
    ns: NaiveDate,
    ne: NaiveDate,
    /// the part of it inside the contract
    cs: NaiveDate,
    ce: NaiveDate,
}

struct Grant {
    left: Qty,
    last_period: usize,
}

#[derive(Default)]
struct Run {
    grants: Vec<Grant>,
    year_allowance: BTreeMap<(String, u32, String), Qty>,
    spend: BTreeMap<u32, Cents>,
    prepaid: Cents,
}

struct Group {
    fixed: Vec<Line>,
    usage: Vec<Line>,
    notes: Vec<String>,
    credits: Option<CreditState>,
}

fn days(a: NaiveDate, b: NaiveDate) -> i64 {
    (b - a).num_days()
}

fn qmin(a: Qty, b: Qty) -> Qty {
    Qty(a.0.min(b.0))
}

/// every invoice of a contract for the periods that are over by `to`
///
/// # Errors
/// [`Error::Invalid`] when the contract does not hold together, [`Error::Overflow`] or
/// [`Error::Date`] when a number or a date is out of range
#[tracing::instrument(level = "debug", skip_all, fields(contract = %c.id, to = %to, records = usage.len()))]
pub fn statement(c: &Contract, usage: &[Usage], to: NaiveDate) -> Result<Statement, Error> {
    c.validate()?;
    check_usage(usage)?;
    let ledger = Ledger { usage };
    let periods = periods(c, to)?;
    let currencies = c.currencies();
    let mixed = currencies.len() > 1;
    let mut run = Run {
        prepaid: c
            .commit
            .as_ref()
            .and_then(|cm| cm.prepaid)
            .unwrap_or_default(),
        ..Run::default()
    };
    let opening = (c.start <= to && run.prepaid > 0).then(|| funding_line(c, run.prepaid));
    let mut groups = Vec::with_capacity(periods.len());
    for (k, p) in periods.iter().enumerate() {
        groups.push(period(c, &ledger, *p, k, &mut run)?);
    }
    let mut invoices = issue_invoices(c, &periods, groups, mixed)?;
    if let Some(funding) = opening {
        if let Some(first) = invoices
            .first_mut()
            .filter(|first| first.issued_on == c.start)
        {
            let mut lines = std::mem::take(&mut first.lines);
            lines.insert(0, funding);
            *first = invoice(
                c.start,
                lines,
                std::mem::take(&mut first.notes),
                first.credits.take(),
                mixed,
            )?;
        } else {
            invoices.insert(0, invoice(c.start, vec![funding], vec![], None, mixed)?);
        }
    }
    invoices.retain(|i| !i.lines.is_empty() || !i.notes.is_empty());
    let (total, totals_by_currency) = if mixed {
        let mut totals = currencies
            .iter()
            .map(|&code| (code.to_owned(), 0))
            .collect();
        for (code, amount) in invoices
            .iter()
            .filter_map(|i| i.totals_by_currency.as_ref())
            .flatten()
        {
            add_to_currency(&mut totals, code, *amount)?;
        }
        (0, Some(totals))
    } else {
        (sum(invoices.iter().map(|i| i.total))?, None)
    };
    tracing::debug!(invoices = invoices.len(), "priced");
    Ok(Statement {
        contract: c.id.clone(),
        currency: if mixed {
            String::new()
        } else {
            currencies
                .first()
                .copied()
                .unwrap_or(&c.list.currency)
                .to_owned()
        },
        invoices,
        total,
        totals_by_currency,
    })
}

/// Place rated lines on their issue dates, keeping advance fees with the previous period's usage.
fn issue_invoices(
    c: &Contract,
    periods: &[Period],
    groups: Vec<Group>,
    mixed: bool,
) -> Result<Vec<Invoice>, Error> {
    let mut invoices = vec![];
    match c.billing.fixed_fees {
        Timing::Arrears => {
            for (p, g) in periods.iter().zip(groups) {
                let mut lines = g.fixed;
                lines.extend(g.usage);
                invoices.push(invoice(p.ce, lines, g.notes, g.credits, mixed)?);
            }
        }
        Timing::Advance => {
            let mut carry: Option<Group> = None;
            for (p, g) in periods.iter().zip(groups) {
                let Group {
                    fixed,
                    usage,
                    notes,
                    credits,
                } = g;
                let mut lines = fixed;
                let (mut n, mut cr) = (vec![], None);
                if let Some(prev) = carry.take() {
                    lines.extend(prev.usage);
                    n = prev.notes;
                    cr = prev.credits;
                }
                invoices.push(invoice(p.cs, lines, n, cr, mixed)?);
                carry = Some(Group {
                    fixed: vec![],
                    usage,
                    notes,
                    credits,
                });
            }
            // the last period's usage goes on the invoice issued the day it ends. a contract
            // that runs on bills it there too: that day is on or before `to`, so it is due. a
            // run on bills it only when there is something on it; nothing billed is no invoice
            if let (Some(prev), Some(last)) = (carry, periods.last())
                && (c.end == Some(last.ce)
                    || !prev.notes.is_empty()
                    || prev.usage.iter().any(|l| l.amount != 0))
            {
                invoices.push(invoice(
                    last.ce,
                    prev.usage,
                    prev.notes,
                    prev.credits,
                    mixed,
                )?);
            }
        }
    }
    Ok(invoices)
}

/// one window of a list price book with no contract on top: what replay and what-if call for
/// a month of a customer's usage. everything is billed for the whole window, nothing prorated
///
/// # Errors
/// as [`statement`]
#[tracing::instrument(level = "debug", skip_all, fields(plan = %plan.id, from = %from, to = %to, records = usage.len()))]
pub fn price_window(
    plan: &Plan,
    usage: &[Usage],
    from: NaiveDate,
    to: NaiveDate,
    rounding: Rounding,
) -> Result<Invoice, Error> {
    let c = Contract {
        id: format!("{}-window", plan.id),
        customer: String::new(),
        list: plan.clone(),
        start: from,
        end: Some(to),
        initial_term_end: None,
        billing: Billing {
            every_months: 1,
            anchor: crate::contract::Anchor::Anniversary,
            fixed_fees: Timing::Arrears,
            rounding,
            proration: None,
        },
        overrides: vec![],
        commit: None,
        minimum: None,
        credits: None,
        bands: None,
        account: None,
    };
    c.validate()?;
    check_usage(usage)?;
    let p = Period {
        ns: from,
        ne: to,
        cs: from,
        ce: to,
    };
    let g = period(&c, &Ledger { usage }, p, 0, &mut Run::default())?;
    let mut lines = g.fixed;
    lines.extend(g.usage);
    invoice(to, lines, g.notes, None, c.currencies().len() > 1)
}

/// usage is a count of events: never below zero (credit notes are not modelled)
fn check_usage(usage: &[Usage]) -> Result<(), Error> {
    match usage.iter().find(|u| u.quantity < 0) {
        Some(u) => Err(Error::Invalid(format!(
            "usage of {} on {} is negative; usage must be 0 or more",
            u.meter, u.day
        ))),
        None => Ok(()),
    }
}

fn invoice(
    issued_on: NaiveDate,
    lines: Vec<Line>,
    notes: Vec<String>,
    credits: Option<CreditState>,
    mixed: bool,
) -> Result<Invoice, Error> {
    let (total, totals_by_currency) = if mixed {
        let mut totals = BTreeMap::new();
        for line in &lines {
            let currency = line.currency.as_deref().ok_or_else(|| {
                Error::Invalid("Every mixed invoice line needs a currency".into())
            })?;
            add_to_currency(&mut totals, currency, line.amount)?;
        }
        (0, Some(totals))
    } else {
        (sum(lines.iter().map(|l| l.amount))?, None)
    };
    Ok(Invoice {
        issued_on,
        lines,
        total,
        totals_by_currency,
        notes,
        credits,
    })
}

fn periods(c: &Contract, to: NaiveDate) -> Result<Vec<Period>, Error> {
    let mut out = vec![];
    for k in 0..=2_400_u32 {
        let ns = c.boundary(k)?;
        let ne = c.boundary(k + 1)?;
        if ns >= to || c.end.is_some_and(|e| ns >= e) {
            return Ok(out);
        }
        let cs = ns.max(c.start);
        let ce = c.end.map_or(ne, |e| ne.min(e));
        if ce > to {
            return Ok(out);
        }
        if cs < ce {
            out.push(Period { ns, ne, cs, ce });
        }
    }
    Err(Error::Invalid("more than 200 years of periods".into()))
}

/// the parts of a period with one price each: cut where an override starts or ends and where a contract year ends
fn segments(c: &Contract, p: Period) -> Result<Vec<(NaiveDate, NaiveDate)>, Error> {
    let mut cuts = vec![p.cs, p.ce];
    for o in &c.overrides {
        cuts.extend(o.window().from);
        cuts.extend(o.window().until);
    }
    let mut y = 2;
    loop {
        let ys = c.year_start(y)?;
        if ys >= p.ce {
            break;
        }
        cuts.push(ys);
        y += 1;
    }
    cuts.retain(|d| *d >= p.cs && *d <= p.ce);
    cuts.sort_unstable();
    cuts.dedup();
    Ok(cuts.windows(2).map(|w| (w[0], w[1])).collect())
}

fn unit_name(plan: &Plan, ch: &Charge) -> String {
    ch.unit
        .as_deref()
        .and_then(|u| plan.unit(u))
        .map_or_else(String::new, |u| u.name.clone())
}

fn period(
    con: &Contract,
    ledger: &Ledger,
    per: Period,
    idx: usize,
    run: &mut Run,
) -> Result<Group, Error> {
    let segs = segments(con, per)?;
    let mut fixed = fixed_lines(con, ledger, per, &segs)?;
    let mut credits = None;
    if let Some(cr) = &con.credits {
        let (line, state) = open_credits(
            cr,
            per,
            idx,
            run,
            shown_currency(con, con.credits_currency(cr)),
        )?;
        fixed.push(line);
        credits = Some(state);
    }
    let mut usage = vec![];
    let explicit_currency = con.uses_extended_billing();
    for ch in con.list.charges.iter().filter(|ch| !con.list.is_fixed(ch)) {
        usage.extend(usage_lines(
            con,
            ledger,
            per,
            &segs,
            (ch, explicit_currency.then(|| con.list.charge_currency(ch))),
            run,
            credits.as_mut(),
        )?);
    }
    if let Some(state) = credits.as_mut() {
        state.balance = Qty(sum(run.grants.iter().map(|gr| gr.left.0))?);
    }
    if let Some(min) = &con.minimum {
        usage.extend(minimum_line(con, min, per, &fixed, &usage)?);
    }
    let mut notes = vec![];
    if let Some(cm) = &con.commit {
        let commit_currency = con.spend_currency(cm.currency.as_deref());
        for line in counted_lines(con, &fixed, &usage, cm.counts, commit_currency) {
            let spent = run.spend.entry(con.year_of(line.start)?).or_default();
            *spent = add(*spent, line.amount)?;
        }
        if let Some(drawdown) = drawdown_line(con, per, run, &usage, commit_currency)? {
            usage.push(drawdown);
        }
        trueups(con, cm, per, run, &mut usage, &mut notes)?;
    }
    if let Some(note) = band_note(con, ledger, per)? {
        notes.push(note);
    }
    Ok(Group {
        fixed,
        usage,
        notes,
        credits,
    })
}

fn shown_currency<'a>(contract: &Contract, currency: &'a str) -> Option<&'a str> {
    contract.uses_extended_billing().then_some(currency)
}

fn counted_lines<'a>(
    con: &'a Contract,
    fixed: &'a [Line],
    usage: &'a [Line],
    counts: Counts,
    currency: &'a str,
) -> impl Iterator<Item = &'a Line> {
    fixed.iter().chain(usage.iter()).filter(move |line| {
        line.currency.as_deref().unwrap_or(&con.list.currency) == currency
            && match line.kind {
                LineKind::Usage | LineKind::Cap => true,
                LineKind::Fixed | LineKind::Credits => counts == Counts::All,
                _ => false,
            }
    })
}

fn funding_line(con: &Contract, amount: Cents) -> Line {
    let currency = con.spend_currency(con.commit.as_ref().and_then(|cm| cm.currency.as_deref()));
    Line {
        kind: LineKind::CommitFunding,
        charge: "commit".into(),
        label: "Commit paid at signing".into(),
        currency: shown_currency(con, currency).map(str::to_owned),
        tenant: None,
        start: con.start,
        end: con.start,
        quantity: Qty(0),
        amount,
        how: format!(
            "{} paid at signing for future usage",
            money_words(amount, Some(currency))
        ),
    }
}

fn drawdown_line(
    con: &Contract,
    per: Period,
    run: &mut Run,
    usage: &[Line],
    currency: &str,
) -> Result<Option<Line>, Error> {
    if run.prepaid == 0 {
        return Ok(None);
    }
    let rated =
        sum(counted_lines(con, &[], usage, Counts::Usage, currency).map(|line| line.amount))?;
    let drawn = run.prepaid.min(rated).max(0);
    if drawn == 0 {
        return Ok(None);
    }
    run.prepaid -= drawn;
    Ok(Some(Line {
        kind: LineKind::CommitDrawdown,
        charge: "commit".into(),
        label: "Used from prepaid balance".into(),
        currency: shown_currency(con, currency).map(str::to_owned),
        tenant: None,
        start: per.cs,
        end: per.ce,
        quantity: Qty(0),
        amount: -drawn,
        how: format!(
            "{} covered by the signing payment, {} left for future usage",
            money_words(drawn, Some(currency)),
            money_words(run.prepaid, Some(currency))
        ),
    }))
}

/// open a period of prepaid credits: expire old grants, add this one, cut it to the most a customer may hold
fn open_credits(
    cr: &crate::contract::Credits,
    per: Period,
    idx: usize,
    run: &mut Run,
    currency: Option<&str>,
) -> Result<(Line, CreditState), Error> {
    let expired = sum(run
        .grants
        .iter()
        .filter(|gr| gr.last_period < idx)
        .map(|gr| gr.left.0))?;
    let mut state = CreditState {
        expired: Qty(expired),
        ..CreditState::default()
    };
    run.grants.retain(|gr| gr.last_period >= idx);
    let mut grant = Grant {
        left: cr.grant,
        last_period: idx.saturating_add(usize::try_from(cr.rollover).unwrap_or(usize::MAX)),
    };
    if let Some(max) = cr.max_balance {
        let held = sum(run.grants.iter().map(|gr| gr.left.0))?;
        let room = max.0.checked_sub(held).ok_or(Error::Overflow)?.max(0);
        state.forfeited = Qty((grant.left.0 - room).max(0));
        grant.left = qmin(grant.left, Qty(room));
    }
    state.granted = grant.left;
    run.grants.push(grant);
    let line = Line {
        kind: LineKind::Credits,
        charge: cr.charge.clone(),
        label: "Prepaid credits".into(),
        currency: currency.map(str::to_owned),
        tenant: None,
        start: per.cs,
        end: per.ce,
        quantity: cr.grant,
        amount: cr.price,
        how: format!(
            "a pack of {} units for {}",
            fmt_qty(cr.grant),
            money_words(cr.price, currency)
        ),
    };
    Ok((line, state))
}

/// the top-up when a period's spend is under its minimum (prorated by days for a cut period)
fn minimum_line(
    con: &Contract,
    min: &crate::contract::Minimum,
    per: Period,
    fixed: &[Line],
    usage: &[Line],
) -> Result<Option<Line>, Error> {
    let code = con.spend_currency(min.currency.as_deref());
    let currency = shown_currency(con, code);
    let spend = sum(counted_lines(con, fixed, usage, min.counts, code).map(|line| line.amount))?;
    let (used, full) = (days(per.cs, per.ce), days(per.ns, per.ne));
    let floor = if used < full {
        share(
            exact_cents(min.per_period),
            used,
            full,
            con.billing.rounding,
        )?
    } else {
        min.per_period
    };
    let short = floor.checked_sub(spend).ok_or(Error::Overflow)?;
    if short <= 0 {
        return Ok(None);
    }
    let cut = if used < full {
        format!(
            " ({used} of {full} days of {})",
            money_words(min.per_period, currency)
        )
    } else {
        String::new()
    };
    Ok(Some(Line {
        kind: LineKind::Minimum,
        charge: "minimum".into(),
        label: "Minimum top-up".into(),
        currency: currency.map(str::to_owned),
        tenant: None,
        start: per.cs,
        end: per.ce,
        quantity: Qty(0),
        amount: short,
        how: format!(
            "minimum {}{cut}, spend {}: top-up {}",
            money_words(floor, currency),
            money_words(spend, currency),
            money_words(short, currency)
        ),
    }))
}

/// a true-up line for every contract year that ends in this period and fell short of its commit
fn trueups(
    con: &Contract,
    cm: &crate::contract::Commit,
    per: Period,
    run: &Run,
    usage: &mut Vec<Line>,
    notes: &mut Vec<String>,
) -> Result<(), Error> {
    let currency = shown_currency(con, con.spend_currency(cm.currency.as_deref()));
    let mut year = 1;
    loop {
        let ys = con.year_start(year)?;
        if ys >= per.ce {
            return Ok(());
        }
        let nominal = con.year_start(year + 1)?;
        let ye = con.end.map_or(nominal, |end| end.min(nominal));
        if ye > per.cs && ye <= per.ce {
            let slot = usize::try_from(year - 1)
                .unwrap_or(usize::MAX)
                .min(cm.years.len().saturating_sub(1));
            let full = cm.years.get(slot).copied().unwrap_or(0);
            let commit = if ye < nominal {
                share(
                    exact_cents(full),
                    days(ys, ye),
                    days(ys, nominal),
                    con.billing.rounding,
                )?
            } else {
                full
            };
            let spend = run.spend.get(&year).copied().unwrap_or(0);
            let short = commit.checked_sub(spend).ok_or(Error::Overflow)?.max(0);
            let cut = if ye < nominal {
                format!(
                    " ({} of {} days of {})",
                    days(ys, ye),
                    days(ys, nominal),
                    money_words(full, currency)
                )
            } else {
                String::new()
            };
            let what = format!(
                "year {year} commit {}{cut}, spend {}",
                money_words(commit, currency),
                money_words(spend, currency)
            );
            if short > 0 {
                usage.push(Line {
                    kind: LineKind::TrueUp,
                    charge: "commit".into(),
                    label: format!("Commit true-up, year {year}"),
                    currency: currency.map(str::to_owned),
                    tenant: None,
                    start: ys,
                    end: ye,
                    quantity: Qty(0),
                    amount: short,
                    how: format!("{what}: true-up {}", money_words(short, currency)),
                });
            } else {
                notes.push(format!("The {what}: the commit is met."));
            }
        }
        year += 1;
    }
}

/// the rate a priced band sets for `charge` this period: the band the contract year to date reaches at the period's end
fn band_rate(
    con: &Contract,
    ledger: &Ledger,
    per: Period,
    charge: &str,
) -> Result<Option<crate::money::Rate>, Error> {
    let Some(bands) = &con.bands else {
        return Ok(None);
    };
    let crate::contract::BandPricing::Priced {
        charge: priced,
        rates,
    } = &bands.pricing
    else {
        return Ok(None);
    };
    if priced != charge {
        return Ok(None);
    }
    let Some(unit) = con.list.unit(&bands.unit) else {
        return Ok(None);
    };
    let last_day = per.ce.pred_opt().ok_or(Error::Date)?;
    let ys = con.year_start(con.year_of(last_day)?)?;
    Ok(rates
        .get(bands.band(ledger.qty(unit, None, ys, per.ce)?))
        .copied())
}

/// where the contract year so far stands against the bands
fn band_note(con: &Contract, ledger: &Ledger, per: Period) -> Result<Option<String>, Error> {
    let Some(bands) = &con.bands else {
        return Ok(None);
    };
    let Some(unit) = con.list.unit(&bands.unit) else {
        return Ok(None);
    };
    let last_day = per.ce.pred_opt().ok_or(Error::Date)?;
    let ys = con.year_start(con.year_of(last_day)?)?;
    let ytd = ledger.qty(unit, None, ys, per.ce)?;
    let idx = bands.band(ytd);
    let band = match bands.edges.get(idx) {
        Some(edge) => format!("in the {} {}s a year band", fmt_qty(*edge), unit.name),
        None => format!(
            "past the top band ({}+ {}s a year)",
            bands
                .edges
                .last()
                .map_or_else(String::new, |edge| fmt_qty(*edge)),
            unit.name
        ),
    };
    let tail = match &bands.pricing {
        crate::contract::BandPricing::Illustrative => {
            "Bands are a guide, not a minimum: the bill is the actual units.".to_string()
        }
        crate::contract::BandPricing::Priced { charge, rates } => format!(
            "This band sets this period's rate: {} per {}. Bands are not a minimum: the bill is the actual units.",
            rates
                .get(idx)
                .map_or_else(String::new, |r| crate::explain::rate_words(
                    *r,
                    con.list
                        .charge(charge)
                        .and_then(|ch| shown_currency(con, con.list.charge_currency(ch)))
                )),
            unit.name
        ),
    };
    Ok(Some(format!(
        "Contract year to date: {} {}s, {band}. {tail}",
        fmt_qty(ytd),
        unit.name
    )))
}

fn fixed_lines(
    c: &Contract,
    ledger: &Ledger,
    p: Period,
    segs: &[(NaiveDate, NaiveDate)],
) -> Result<Vec<Line>, Error> {
    let r = c.billing.rounding;
    let full = days(p.ns, p.ne);
    let mut out = vec![];
    let explicit_currency = c.uses_extended_billing();
    for ch in c.list.charges.iter().filter(|ch| c.list.is_fixed(ch)) {
        let currency = explicit_currency.then(|| c.list.charge_currency(ch));
        let unit = ch.unit.as_deref().and_then(|u| c.list.unit(u));
        for (a, b) in segs {
            let quote = c.quote(&ch.id, *a, None)?;
            let price = quote.shown;
            let q = match unit {
                None => Qty::units(1),
                Some(u) => match (&u.source, c.billing.fixed_fees) {
                    (Source::Seats { meter }, Timing::Advance) => Qty(ledger
                        .at(meter, *a)?
                        .checked_mul(MICRO)
                        .ok_or(Error::Overflow)?),
                    _ => ledger.qty(u, None, *a, *b)?,
                },
            };
            let select = select_qty(c, ledger, &price, None, p)?;
            let used = days(*a, *b);
            let amount = share_kept(quote.base.fixed(q, select)?, used, full, &quote.keep, r)?;
            let what = if unit.is_some() {
                format!(
                    "{} {}s at {}",
                    fmt_qty(q),
                    unit_name(&c.list, ch),
                    price_words_in(&price, currency)
                )
            } else {
                price_words_in(&price, currency)
            };
            let how = if used == full {
                what
            } else {
                format!("{what}, for {used} of {full} days")
            };
            out.push(Line {
                kind: LineKind::Fixed,
                currency: currency.map(str::to_owned),
                charge: ch.id.clone(),
                label: ch.label.clone(),
                tenant: None,
                start: *a,
                end: *b,
                quantity: q,
                amount,
                how,
            });
        }
    }
    Ok(out)
}

fn select_qty(
    c: &Contract,
    ledger: &Ledger,
    price: &Price,
    tenant: Option<&str>,
    p: Period,
) -> Result<Option<Qty>, Error> {
    match price {
        Price::Tiered {
            select_by: Some(u), ..
        } => c
            .list
            .unit(u)
            .map(|u| ledger.qty(u, tenant, p.cs, p.ce))
            .transpose(),
        _ => Ok(None),
    }
}

#[allow(clippy::too_many_lines)]
fn usage_lines(
    con: &Contract,
    ledger: &Ledger,
    per: Period,
    segs: &[(NaiveDate, NaiveDate)],
    charge: (&Charge, Option<&str>),
    run: &mut Run,
    mut credits: Option<&mut CreditState>,
) -> Result<Vec<Line>, Error> {
    let rnd = con.billing.rounding;
    let (ch, currency) = charge;
    let Some(unit) = ch.unit.as_deref().and_then(|u| con.list.unit(u)) else {
        return Ok(vec![]);
    };
    let draws = con.credits.as_ref().is_some_and(|cr| cr.charge == ch.id);
    let band_rate = band_rate(con, ledger, per, &ch.id)?;
    let groups: Vec<Option<String>> = if ch.per_tenant {
        ledger
            .tenants(&unit.meters(), per.cs, per.ce)
            .into_iter()
            .map(Some)
            .collect()
    } else {
        vec![None]
    };
    let mode = con.billing.proration;
    // rule 9: with a proration set, a `last` gauge is billed per Stripe price segment, each alone
    let alone = mode.is_some() && unit.over_time == OverTime::Last;
    // with a proration set, counters (`sum`) and `last` gauges split at the instant the Price
    // changes, each event read at its time; `max` keeps the absent rule
    let timed = mode.is_some() && unit.over_time != OverTime::Max;
    let start = midnight(per.cs);
    let runs = if timed {
        con.price_segments(&ch.id, start, midnight(per.ce))
    } else {
        vec![]
    };
    // with `none`, only usage after the period's last Price change is billed: the new Price
    // aggregates only the events after it, before any unit rounding
    let billed_from = match mode {
        Some(Proration::NewPriceOnly) if timed => runs.last().map_or(start, |r| r.0),
        _ => start,
    };
    if timed {
        // an event on the day of a swap at a time of day, with no time of its own, could be
        // on either side of it: refuse rather than guess
        for (at, _) in runs.iter().skip(1) {
            if at.time() != chrono::NaiveTime::MIN && ledger.untimed_on(&unit.meters(), at.date()) {
                return Err(Error::Invalid(format!(
                    "charge {} changes price at {at} UTC and a usage record of that day has no time; give each record on {} its time",
                    ch.id,
                    at.date()
                )));
            }
        }
        // a counter's parts are cut by day, so a Price change at a time of day on the period's
        // first day, or two on one day, cannot be a cut: refuse rather than bill at the wrong price
        if !alone && runs.windows(2).any(|w| w[0].0.date() == w[1].0.date()) {
            return Err(Error::Invalid(format!(
                "charge {} changes price twice on one day, or at a time of day on the first day of a period; a counter takes one price change a day, after its first",
                ch.id
            )));
        }
    }
    // where a part of the period ends on the timed clock: at the instant the Price changes when
    // that is on the part's last day, else at midnight
    let cut = |d: NaiveDate| {
        runs.iter()
            .map(|r| r.0)
            .find(|t| t.date() == d)
            .unwrap_or_else(|| midnight(d))
    };
    let dated: Vec<(NaiveDate, NaiveDate)>;
    let segs: &[(NaiveDate, NaiveDate)] = if alone {
        dated = runs
            .iter()
            .map(|(a, b)| {
                let end = if b.time() == chrono::NaiveTime::MIN {
                    b.date()
                } else {
                    b.date().succ_opt().ok_or(Error::Date)?
                };
                Ok((a.date(), end))
            })
            .collect::<Result<_, Error>>()?;
        &dated
    } else {
        segs
    };
    let mut out = vec![];
    for group in groups {
        let gt = group.as_deref();
        let mut qs = Vec::with_capacity(segs.len());
        if alone {
            // each segment's own last value; none reported in it is 0 (no carry-forward)
            for (a, b) in &runs {
                qs.push(if *a < billed_from {
                    Qty(0)
                } else {
                    ledger.qty_at(unit, gt, *a, *b)?
                });
            }
        } else if timed {
            // each part's units: the running total from `billed_from` at the part's end, less
            // the total before it. a part that ends before `billed_from` bills nothing
            let mut before = Qty(0);
            for (_, b) in segs {
                let to = cut(*b);
                let cum = if to <= billed_from {
                    Qty(0)
                } else {
                    ledger.qty_at(unit, gt, billed_from, to)?
                };
                qs.push(Qty(cum.0.checked_sub(before.0).ok_or(Error::Overflow)?));
                before = cum;
            }
        } else {
            // each part's units: the period's running total at the part's end, less the total before it
            let mut before = Qty(0);
            for (_, b) in segs {
                let cum = ledger.qty(unit, gt, per.cs, *b)?;
                qs.push(Qty(cum.0.checked_sub(before.0).ok_or(Error::Overflow)?));
                before = cum;
            }
        }
        // rule 9, absent proration (and `max` always): a gauge bills one count per period at one
        // price. `last` bills the period's final count at the price in effect at the period end;
        // `max` bills the period's max at the price of the part where it was reached (the earliest
        // part when tied). the allowance and prepaid credits below then come off that one count,
        // so a falling gauge never bills below zero
        if qs.len() > 1
            && (unit.over_time == OverTime::Max
                || (mode.is_none() && unit.over_time == OverTime::Last))
        {
            let count = sum(qs.iter().map(|q| q.0))?;
            let mut at = qs.len() - 1;
            if unit.over_time == OverTime::Max {
                let mut running = 0_i64;
                for (i, q) in qs.iter().enumerate() {
                    running = add(running, q.0)?;
                    if running == count {
                        at = i;
                        break;
                    }
                }
            }
            for (i, q) in qs.iter_mut().enumerate() {
                q.0 = if i == at { count } else { 0 };
            }
        }
        let allowance = match &ch.included {
            None => Qty(0),
            Some(a) => match a.times.as_deref().and_then(|t| con.list.unit(t)) {
                None => a.units,
                Some(t) => {
                    let n = ledger.qty(t, gt, per.cs, per.ce)?;
                    Qty(
                        i64::try_from(i128::from(a.units.0) * i128::from(n.0) / i128::from(MICRO))
                            .map_err(|_| Error::Overflow)?,
                    )
                }
            },
        };
        let mut left_in_period = allowance;
        let mut parts = Vec::with_capacity(segs.len());
        for ((a, _), q) in segs.iter().zip(&qs) {
            let included = match ch.included.as_ref().map(|x| x.per) {
                None => Qty(0),
                // a gauge segment priced alone takes the whole allowance off its own count
                Some(AllowancePer::Period) if alone => Qty(qmin(allowance, *q).0.max(0)),
                Some(AllowancePer::Period) => {
                    // a part whose units went down (a last or max gauge) takes nothing from the allowance
                    let take = Qty(qmin(left_in_period, *q).0.max(0));
                    left_in_period.0 -= take.0;
                    take
                }
                Some(AllowancePer::Year) => {
                    let key = (
                        ch.id.clone(),
                        con.year_of(*a)?,
                        group.clone().unwrap_or_default(),
                    );
                    let used = run.year_allowance.entry(key).or_default();
                    let take = Qty(qmin(Qty((allowance.0 - used.0).max(0)), *q).0.max(0));
                    used.0 = add(used.0, take.0)?;
                    take
                }
            };
            let mut covered = Qty(0);
            if draws {
                // never a negative draw: that would refill a grant
                let mut want = (q.0 - included.0).max(0);
                for gr in &mut run.grants {
                    let take = want.min(gr.left.0).max(0);
                    gr.left.0 -= take;
                    covered.0 = add(covered.0, take)?;
                    want -= take;
                }
                if let Some(st) = credits.as_deref_mut() {
                    st.used.0 = add(st.used.0, covered.0)?;
                }
            }
            parts.push((included, covered, Qty(q.0 - included.0 - covered.0)));
        }
        let total = Qty(sum(parts.iter().map(|x| x.2.0))?);
        let all = Qty(sum(qs.iter().map(|q| q.0))?);
        let mut sofar = Qty(0);
        let mut lines = vec![];
        let n = segs.len();
        for (i, ((a, b), (q, (included, covered, over)))) in
            segs.iter().zip(qs.iter().zip(parts)).enumerate()
        {
            // a price segment is quoted at its own start instant
            let quote = if alone {
                con.quote_at(&ch.id, runs[i].0, band_rate)?
            } else {
                con.quote(&ch.id, *a, band_rate)?
            };
            let price = quote.shown;
            let select = select_qty(con, ledger, &price, gt, per)?;
            let last = i + 1 == n;
            let ex = if alone {
                // a price segment is its own line in Stripe, rated by its own price alone
                if over.is_zero() {
                    0
                } else {
                    quote.base.slice(Qty(0), over, over, select, true)?
                }
            } else if total.is_zero() {
                0
            } else {
                quote.base.slice(sofar, over, total, select, last)?
            };
            let amount = to_cents_kept(ex, &quote.keep, rnd)?;
            sofar.0 = add(sofar.0, over.0)?;
            if q.is_zero() && amount == 0 && !(last && lines.is_empty() && group.is_none()) {
                continue;
            }
            let mut how = format!("{} {}s", fmt_qty(*q), unit.name);
            if !included.is_zero() {
                let _ = write!(how, ", {} included", fmt_qty(included));
            }
            if !covered.is_zero() {
                let _ = write!(how, ", {} from prepaid credits", fmt_qty(covered));
            }
            if !included.is_zero() || !covered.is_zero() || total.0 != all.0 {
                let _ = write!(how, ", {} billed", fmt_qty(over));
            }
            let _ = write!(
                how,
                " at {} = {}",
                price_words_in(&price, currency),
                money_words(amount, currency)
            );
            if let Some(s) = select {
                let _ = write!(
                    how,
                    " (tier picked by {} {})",
                    fmt_qty(s),
                    select_name(con, &price)
                );
            }
            lines.push(Line {
                kind: LineKind::Usage,
                currency: currency.map(str::to_owned),
                charge: ch.id.clone(),
                label: ch.label.clone(),
                tenant: group.clone(),
                start: *a,
                end: *b,
                quantity: over,
                amount,
                how,
            });
        }
        if let Some(cap) = ch.cap {
            let billed: Cents = sum(lines.iter().map(|l: &Line| l.amount))?;
            if billed > cap {
                lines.push(Line {
                    kind: LineKind::Cap,
                    currency: currency.map(str::to_owned),
                    charge: ch.id.clone(),
                    label: format!("{} cap", ch.label),
                    tenant: group.clone(),
                    start: per.cs,
                    end: per.ce,
                    quantity: Qty(0),
                    amount: cap - billed,
                    how: format!(
                        "{} is capped at {} a period",
                        money_words(billed, currency),
                        money_words(cap, currency)
                    ),
                });
            }
        }
        out.extend(lines);
    }
    Ok(out)
}

fn select_name(c: &Contract, price: &Price) -> String {
    match price {
        Price::Tiered {
            select_by: Some(u), ..
        } => c
            .list
            .unit(u)
            .map_or_else(|| u.clone(), |u| format!("{}s", u.name)),
        _ => String::new(),
    }
}
