//! the contract layer: one customer's deal on top of a list price book.
//!
//! a contract has a term (start, optional end, optional initial term), a billing rhythm
//! (every n months, calendar or anniversary periods, fixed fees in advance or arrears, a
//! rounding rule), overrides on list price (a discount, a fixed rate, custom tiers, a fixed
//! amount, each for a date window: a ramp is several windows, a step-up is a window that
//! ends), and optional blocks: an annual commit with a true-up, prepaid credits with
//! rollover, illustrative volume bands, and the account's own tenants.

use crate::error::Error;
use crate::money::{Cents, Keep, Qty, Rate, Rounding};
use crate::price::{Plan, Price, TierMode};
use crate::unit::Source;
use chrono::{Datelike, Months, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// a charge's price on one day: the shape before discounts, the same shape with the discounts
/// rounded in (for words), and the discounts as an exact factor (for amounts)
pub(crate) struct Quote {
    pub base: Price,
    pub shown: Price,
    pub keep: Keep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contract {
    pub id: String,
    /// who the contract is with, as people know them
    pub customer: String,
    /// the list price book this contract starts from
    pub list: Plan,
    pub start: NaiveDate,
    /// the day after the last day of service; none while it runs on
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<NaiveDate>,
    /// when the initial term ends (the day after its last day)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_term_end: Option<NaiveDate>,
    pub billing: Billing,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<Override>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<Commit>,
    /// a minimum spend each billing period; a shortfall is billed as a top-up
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<Minimum>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits: Option<Credits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bands: Option<Bands>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Billing {
    /// 1 monthly, 3 quarterly, 6, or 12 yearly
    #[serde(default = "one")]
    pub every_months: u32,
    #[serde(default)]
    pub anchor: Anchor,
    /// when flat fees and seats are billed. usage is always billed after the period
    #[serde(default)]
    pub fixed_fees: Timing,
    #[serde(default)]
    pub rounding: Rounding,
    /// how a usage charge is billed when its price changes mid-period, as Stripe's
    /// `proration_behavior` on the price change. absent: pricelab's own rule 9 (a `last` gauge
    /// bills its final count at the period-end price), which is not Stripe's default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proration: Option<Proration>,
}

/// what Stripe does with metered usage when a price changes mid-period (a price swap or a
/// schedule phase). it changes only usage charges: fixed fees stay prorated by days.
/// sources: <https://docs.stripe.com/billing/subscriptions/usage-based/manage-billing-setup.md>
/// ("Update prices mid-cycle") and <https://docs.stripe.com/api/subscriptions/update.md>
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proration {
    /// Stripe's default, flexible billing mode: usage before the change is billed at the old
    /// price, usage after it at the new one. a `last` gauge bills each price segment's last
    /// value reported inside that segment, at that segment's price, and 0 for a segment with
    /// no value (nothing is carried forward). `always_invoice` bills the same amounts
    CreateProrations,
    /// Stripe's `none`, and every price change on classic billing mode: usage before the
    /// last change in the period is not billed; only usage after it, at the new price
    #[serde(rename = "none")]
    NewPriceOnly,
}

impl Proration {
    /// the behaviour of a real Stripe price change: `proration_behavior` of the update or
    /// schedule phase, and the subscription's `billing_mode.type`. nothing in this crate reads
    /// Stripe subscriptions into contracts; a reader that does must set `billing.proration`
    /// with this. classic billing ignores
    /// usage before the change whatever the behaviour; a missing behaviour is Stripe's
    /// default `create_prorations`, and a missing mode is flexible (the default since API
    /// version 2025-09-30.clover)
    #[must_use]
    pub fn from_stripe(proration_behavior: Option<&str>, billing_mode: Option<&str>) -> Self {
        match (billing_mode, proration_behavior) {
            (Some("classic"), _) | (_, Some("none")) => Proration::NewPriceOnly,
            _ => Proration::CreateProrations,
        }
    }
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    /// periods start on the 1st of the month (of the quarter, of the year)
    #[default]
    Calendar,
    /// periods start on the contract's start day
    Anniversary,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Timing {
    /// at the start of the period
    #[default]
    Advance,
    /// at the end of the period
    Arrears,
}

/// a change to list price for one charge (or, for a discount, every charge) for a date window
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Override {
    /// `bps` basis points off (1000 = 10%)
    Discount {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        charge: Option<String>,
        bps: u32,
        #[serde(flatten)]
        window: Window,
    },
    /// a fixed rate on a per-unit charge
    Rate {
        charge: String,
        rate: Rate,
        #[serde(flatten)]
        window: Window,
    },
    /// a whole new shape, for example custom tiers negotiated by sales
    Price {
        charge: String,
        price: Price,
        #[serde(flatten)]
        window: Window,
    },
    /// a fixed amount on a flat fee
    Amount {
        charge: String,
        amount: Cents,
        #[serde(flatten)]
        window: Window,
    },
}

/// `[from, until)`; an open side has no limit
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<NaiveDate>,
    /// the time of day, UTC, at which the window starts on `from`, as a Stripe price swap
    /// happens at an instant. read only when the contract sets `billing.proration`; every
    /// other rule counts the window from the start of `from`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_time: Option<NaiveTime>,
    /// the time of day, UTC, at which the window ends on `until`; read as `from_time` is
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_time: Option<NaiveTime>,
}

impl Window {
    #[must_use]
    pub fn contains(&self, d: NaiveDate) -> bool {
        self.from.is_none_or(|f| d >= f) && self.until.is_none_or(|u| d < u)
    }

    /// the instant the window starts: `from` at `from_time` (midnight when none)
    #[must_use]
    pub fn starts_at(&self) -> Option<NaiveDateTime> {
        self.from
            .map(|f| f.and_time(self.from_time.unwrap_or(NaiveTime::MIN)))
    }

    /// the instant the window ends: `until` at `until_time` (midnight when none)
    #[must_use]
    pub fn ends_at(&self) -> Option<NaiveDateTime> {
        self.until
            .map(|u| u.and_time(self.until_time.unwrap_or(NaiveTime::MIN)))
    }

    /// whether the window holds an instant, with its times of day
    #[must_use]
    pub fn contains_at(&self, t: NaiveDateTime) -> bool {
        self.starts_at().is_none_or(|f| t >= f) && self.ends_at().is_none_or(|u| t < u)
    }
}

impl Override {
    #[must_use]
    pub fn window(&self) -> &Window {
        match self {
            Override::Discount { window, .. }
            | Override::Rate { window, .. }
            | Override::Price { window, .. }
            | Override::Amount { window, .. } => window,
        }
    }

    #[must_use]
    pub fn charge(&self) -> Option<&str> {
        match self {
            Override::Discount { charge, .. } => charge.as_deref(),
            Override::Rate { charge, .. }
            | Override::Price { charge, .. }
            | Override::Amount { charge, .. } => Some(charge),
        }
    }
}

/// a minimum spend for each billing period, for example at least $500 a month of usage. a
/// period the term cuts short has the minimum prorated by days. the top-up does not count
/// toward a yearly commit
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Minimum {
    pub per_period: Cents,
    /// Counts spend in this currency. Defaults to the price book currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default)]
    pub counts: Counts,
}

/// a yearly minimum spend. a shortfall is billed as a true-up at the end of each contract year
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    /// the commit for contract year 1, 2, ...; later years keep the last one (a ramp when they grow)
    pub years: Vec<Cents>,
    /// Currency of the annual targets and signing payment. Defaults to the price book currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// Money paid once at signing and applied to usage in this currency over the term.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepaid: Option<Cents>,
    #[serde(default)]
    pub counts: Counts,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Counts {
    /// only usage charges count toward the commit
    #[default]
    Usage,
    /// every charge counts
    All,
}

/// prepaid credits: a pack each period, drawn down by one usage charge, the rest billed as overage
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credits {
    /// the usage charge the credits pay for
    pub charge: String,
    /// units granted at the start of each period
    pub grant: Qty,
    /// Must match the covered charge currency, which is also the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// what one pack costs, billed with the fixed fees
    pub price: Cents,
    /// how many more periods unused credits stay usable (0: they expire at period end)
    #[serde(default)]
    pub rollover: u32,
    /// the most credits a customer can hold; a grant above it is cut
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_balance: Option<Qty>,
}

/// yearly volume bands, for example 500, 2,000, 5,000 and 10,000+ units a year. a band is
/// never a minimum: the bill is the actual units. whether a band changes the price is a
/// contract parameter: illustrative (the default) or priced
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bands {
    pub unit: String,
    pub edges: Vec<Qty>,
    #[serde(default)]
    pub pricing: BandPricing,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BandPricing {
    /// a guide for people: the bands never change the price
    #[default]
    Illustrative,
    /// the band the contract year to date reaches at a period's end sets that period's rate
    /// for `charge`: one rate per band, plus one past the top edge
    Priced { charge: String, rates: Vec<Rate> },
}

impl Bands {
    /// the index of the band a year-to-date quantity is in (`edges.len()` past the top)
    #[must_use]
    pub fn band(&self, ytd: Qty) -> usize {
        self.edges
            .iter()
            .position(|e| ytd.0 <= e.0)
            .unwrap_or(self.edges.len())
    }
}

/// the customer's account and the tenants it embeds pricelab's customer's product for
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub tenants: Vec<Tenant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tenant {
    pub id: String,
    pub name: String,
}

pub(crate) fn add_months(d: NaiveDate, m: u32) -> Result<NaiveDate, Error> {
    d.checked_add_months(Months::new(m)).ok_or(Error::Date)
}

impl Contract {
    /// the list shape of a charge with every override for `day` applied: replacements first, then discounts
    ///
    /// # Errors
    /// [`Error::Invalid`] when the charge is not in the price book
    pub fn price_on(&self, charge: &str, day: NaiveDate) -> Result<Price, Error> {
        self.quote(charge, day, None).map(|q| q.shown)
    }

    /// as [`Contract::price_on`], starting from `band_rate` instead of the list shape when a
    /// priced band sets it, with the discounts kept apart as an exact factor: the bill takes them
    /// off the exact line amount, so a line is rounded once (a rounded discounted rate is only
    /// for people to read)
    pub(crate) fn quote(
        &self,
        charge: &str,
        day: NaiveDate,
        band_rate: Option<Rate>,
    ) -> Result<Quote, Error> {
        self.quote_when(charge, |w| w.contains(day), band_rate)
    }

    /// a charge's price at an instant, each window read with its times of day
    pub(crate) fn quote_at(
        &self,
        charge: &str,
        at: NaiveDateTime,
        band_rate: Option<Rate>,
    ) -> Result<Quote, Error> {
        self.quote_when(charge, |w| w.contains_at(at), band_rate)
    }

    fn quote_when(
        &self,
        charge: &str,
        live: impl Fn(&Window) -> bool,
        band_rate: Option<Rate>,
    ) -> Result<Quote, Error> {
        let c = self
            .list
            .charge(charge)
            .ok_or_else(|| Error::Invalid(format!("no charge {charge}")))?;
        let mut p = band_rate.map_or_else(|| c.price.clone(), |rate| Price::PerUnit { rate });
        for o in self.overrides.iter().filter(|o| live(o.window())) {
            match o {
                Override::Rate {
                    charge: ch, rate, ..
                } if ch == charge => p = Price::PerUnit { rate: *rate },
                Override::Price {
                    charge: ch, price, ..
                } if ch == charge => p = price.clone(),
                Override::Amount {
                    charge: ch, amount, ..
                } if ch == charge => p = Price::Flat { amount: *amount },
                _ => {}
            }
        }
        let mut shown = p.clone();
        let mut keep = Keep::ALL;
        for o in self.overrides.iter().filter(|o| live(o.window())) {
            if let Override::Discount {
                charge: ch, bps, ..
            } = o
                && ch.as_deref().is_none_or(|x| x == charge)
            {
                shown = shown.less_bps(*bps);
                keep = keep.less_bps(*bps);
            }
        }
        Ok(Quote {
            base: p,
            shown,
            keep,
        })
    }

    /// which Stripe Price bills a charge at an instant: the override that sets its price
    /// (the last one when several hold), `None` for the list price. a discount is a coupon on
    /// the same Price, so it is not part of the answer; two overrides with equal terms are
    /// two Prices
    fn price_of(&self, charge: &str, at: NaiveDateTime) -> Option<usize> {
        self.overrides.iter().rposition(|o| {
            !matches!(o, Override::Discount { .. })
                && o.charge() == Some(charge)
                && o.window().contains_at(at)
        })
    }

    /// a charge's Stripe price segments in `[from, to)`: cut at each instant its Price
    /// changes (an override that sets its price starts or ends), not where only a discount
    /// changes. one segment when its Price does not change
    pub(crate) fn price_segments(
        &self,
        charge: &str,
        from: NaiveDateTime,
        to: NaiveDateTime,
    ) -> Vec<(NaiveDateTime, NaiveDateTime)> {
        let mut cuts = vec![from, to];
        for o in &self.overrides {
            if !matches!(o, Override::Discount { .. }) && o.charge() == Some(charge) {
                cuts.extend(o.window().starts_at());
                cuts.extend(o.window().ends_at());
            }
        }
        cuts.retain(|t| *t >= from && *t <= to);
        cuts.sort_unstable();
        cuts.dedup();
        let mut out: Vec<((NaiveDateTime, NaiveDateTime), Option<usize>)> = vec![];
        for w in cuts.windows(2) {
            let price = self.price_of(charge, w[0]);
            match out.last_mut() {
                Some((seg, p)) if *p == price => seg.1 = w[1],
                _ => out.push(((w[0], w[1]), price)),
            }
        }
        out.into_iter().map(|x| x.0).collect()
    }

    /// the start of contract year `y` (1 is the first)
    ///
    /// # Errors
    /// [`Error::Date`] past the calendar's end
    pub fn year_start(&self, y: u32) -> Result<NaiveDate, Error> {
        add_months(self.start, 12 * y.saturating_sub(1))
    }

    /// the contract year a day falls in
    ///
    /// # Errors
    /// [`Error::Date`] past the calendar's end
    pub fn year_of(&self, d: NaiveDate) -> Result<u32, Error> {
        let mut y = 1;
        while d >= self.year_start(y + 1)? {
            y += 1;
        }
        Ok(y)
    }

    /// the nominal start of period `k`
    ///
    /// # Errors
    /// [`Error::Date`] past the calendar's end
    pub fn boundary(&self, k: u32) -> Result<NaiveDate, Error> {
        let m = self.billing.every_months;
        let anchor = match self.billing.anchor {
            Anchor::Anniversary => self.start,
            Anchor::Calendar => {
                let first = self.start.with_day(1).ok_or(Error::Date)?;
                first
                    .checked_sub_months(Months::new(first.month0() % m))
                    .ok_or(Error::Date)?
            }
        };
        add_months(anchor, k.checked_mul(m).ok_or(Error::Date)?)
    }

    /// check that the contract holds together before pricing it
    ///
    /// # Errors
    /// [`Error::Invalid`] naming the first thing to fix
    pub fn validate(&self) -> Result<(), Error> {
        let bad = |m: String| Err(Error::Invalid(m));
        if ![1, 3, 6, 12].contains(&self.billing.every_months) {
            return bad("billing.every_months must be 1, 3, 6 or 12".into());
        }
        if self.end.is_some_and(|e| e <= self.start) {
            return bad("the contract must end after it starts".into());
        }
        check_plan(&self.list)?;
        for o in &self.overrides {
            let w = o.window();
            if let (Some(f), Some(u)) = (w.starts_at(), w.ends_at())
                && u <= f
            {
                return bad("an override window must end after it starts".into());
            }
            if (w.from_time.is_some() && w.from.is_none())
                || (w.until_time.is_some() && w.until.is_none())
            {
                return bad("an override window has a time of day but no day for it".into());
            }
            if let Some(ch) = o.charge() {
                let Some(c) = self.list.charge(ch) else {
                    return bad(format!(
                        "an override names charge {ch}, which is not in the price book"
                    ));
                };
                match o {
                    Override::Rate { .. } if !matches!(c.price, Price::PerUnit { .. }) => {
                        return bad(format!(
                            "a rate override needs a per unit charge; use a price override for {ch}"
                        ));
                    }
                    Override::Amount { .. } if !matches!(c.price, Price::Flat { .. }) => {
                        return bad(format!(
                            "an amount override needs a flat charge; {ch} is not"
                        ));
                    }
                    Override::Price { price, .. } => check_price(&self.list, ch, price)?,
                    _ => {}
                }
            }
            if let Override::Discount { bps, .. } = o
                && *bps > 10_000
            {
                return bad("a discount is at most 10000 basis points (100%)".into());
            }
            match o {
                Override::Rate { rate, charge, .. } if rate.0 < 0 => {
                    return bad(format!(
                        "charge {charge}: a rate override cannot be negative"
                    ));
                }
                Override::Amount { amount, charge, .. } if *amount < 0 => {
                    return bad(format!(
                        "charge {charge}: an amount override cannot be negative"
                    ));
                }
                _ => {}
            }
        }
        self.check_blocks()
    }

    /// The effective currencies of charges and spend blocks on the agreement.
    #[must_use]
    pub fn currencies(&self) -> BTreeSet<&str> {
        let mut currencies: BTreeSet<_> = self
            .list
            .charges
            .iter()
            .map(|charge| self.list.charge_currency(charge))
            .collect();
        currencies.extend(
            self.minimum
                .iter()
                .map(|block| self.spend_currency(block.currency.as_deref())),
        );
        currencies.extend(
            self.commit
                .iter()
                .map(|block| self.spend_currency(block.currency.as_deref())),
        );
        if currencies.is_empty() {
            currencies.insert(&self.list.currency);
        }
        currencies
    }

    pub(crate) fn spend_currency<'a>(&'a self, currency: Option<&'a str>) -> &'a str {
        currency.unwrap_or(&self.list.currency)
    }

    pub(crate) fn credits_currency(&self, credits: &Credits) -> &str {
        self.list
            .charge(&credits.charge)
            .map_or(&self.list.currency, |charge| {
                self.list.charge_currency(charge)
            })
    }

    /// Whether the agreement uses monetary prepayment or attaches currency to a charge or block.
    #[must_use]
    pub fn uses_extended_billing(&self) -> bool {
        self.has_explicit_currencies()
            || self
                .commit
                .as_ref()
                .is_some_and(|commit| commit.prepaid.is_some())
    }

    fn has_explicit_currencies(&self) -> bool {
        self.list.has_charge_currencies()
            || self
                .minimum
                .as_ref()
                .is_some_and(|minimum| minimum.currency.is_some())
            || self
                .commit
                .as_ref()
                .is_some_and(|commit| commit.currency.is_some())
            || self
                .credits
                .as_ref()
                .is_some_and(|credits| credits.currency.is_some())
    }

    fn check_blocks(&self) -> Result<(), Error> {
        let bad = |m: String| Err(Error::Invalid(m));
        if self.minimum.as_ref().is_some_and(|m| m.per_period < 0) {
            return bad("minimum.per_period cannot be negative".into());
        }
        if let Some(cm) = &self.commit
            && (cm.years.is_empty() || cm.years.iter().any(|y| *y < 0))
        {
            return bad("a commit needs one amount (0 or more) per contract year".into());
        }
        if let Some(cm) = &self.commit {
            check_currency(cm.currency.as_deref())?;
            if cm.prepaid.is_some_and(|prepaid| prepaid < 0) {
                return bad("commit.prepaid cannot be negative".into());
            }
        }
        if let Some(min) = &self.minimum {
            check_currency(min.currency.as_deref())?;
        }
        if self.uses_extended_billing() {
            check_currency(Some(&self.list.currency))?;
        }
        if let Some(cr) = &self.credits {
            check_currency(cr.currency.as_deref())?;
            if cr
                .currency
                .as_deref()
                .is_some_and(|currency| currency != self.credits_currency(cr))
            {
                return bad("credits.currency must match the covered charge currency".into());
            }
            match self.list.charge(&cr.charge) {
                Some(c) if !self.list.is_fixed(c) => {}
                _ => {
                    return bad(format!(
                        "credits pay for {}, which must be a usage charge",
                        cr.charge
                    ));
                }
            }
            if cr.grant.0 <= 0 || cr.price < 0 {
                return bad(
                    "a credit pack needs a grant above zero and a price of 0 or more".into(),
                );
            }
        }
        if let Some(b) = &self.bands {
            if self.list.unit(&b.unit).is_none() {
                return bad(format!(
                    "the bands count unit {}, which is not defined",
                    b.unit
                ));
            }
            if b.edges.is_empty() || b.edges.windows(2).any(|w| w[0] >= w[1]) {
                return bad("band edges must go up".into());
            }
            if let BandPricing::Priced { charge, rates } = &b.pricing {
                if rates.len() != b.edges.len() + 1 || rates.iter().any(|r| r.0 < 0) {
                    return bad(
                        "priced bands need one rate per band plus one past the top edge".into(),
                    );
                }
                match self.list.charge(charge) {
                    Some(c)
                        if matches!(c.price, Price::PerUnit { .. })
                            && c.unit.as_deref() == Some(b.unit.as_str()) => {}
                    _ => {
                        return bad(format!(
                            "priced bands set the rate of {charge}, which must be a per unit charge on unit {}",
                            b.unit
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

fn check_currency(code: Option<&str>) -> Result<(), Error> {
    if let Some(code) = code
        && (code.len() != 3 || !code.bytes().all(|c| c.is_ascii_lowercase()))
    {
        return Err(Error::Invalid(
            "Use a three-letter lowercase currency code, such as usd or eur".into(),
        ));
    }
    Ok(())
}

pub(crate) fn check_plan(plan: &Plan) -> Result<(), Error> {
    let bad = |m: String| Err(Error::Invalid(m));
    let mut ids = BTreeSet::new();
    for u in &plan.units {
        if !ids.insert(u.id.as_str()) {
            return bad(format!("unit {} appears twice", u.id));
        }
        if let Source::Derived { per, .. } = u.source
            && per <= 0
        {
            return bad(format!("unit {}: per must be above zero", u.id));
        }
        if let Source::Credits { burn } = &u.source
            && burn.values().any(|q| q.0 < 0)
        {
            return bad(format!("unit {}: a credit burn cannot be negative", u.id));
        }
    }
    let mut charge_ids = BTreeSet::new();
    if plan.has_charge_currencies() {
        check_currency(Some(&plan.currency))?;
    }
    for c in &plan.charges {
        check_currency(c.currency.as_deref())?;
        if !charge_ids.insert(c.id.as_str()) {
            return bad(format!("charge {} appears twice", c.id));
        }
        let fixed = plan.is_fixed(c);
        if let Some(u) = &c.unit
            && plan.unit(u).is_none()
        {
            return bad(format!(
                "charge {} bills unit {u}, which is not defined",
                c.id
            ));
        }
        if c.unit.is_none() && !matches!(c.price, Price::Flat { .. }) {
            return bad(format!(
                "charge {} has no unit, so it must be a flat price",
                c.id
            ));
        }
        if c.cap.is_some() && fixed {
            return bad(format!("charge {}: a cap is only for usage charges", c.id));
        }
        if c.cap.is_some_and(|cap| cap < 0) {
            return bad(format!("charge {}: a cap cannot be negative", c.id));
        }
        if let Some(a) = &c.included {
            if fixed {
                return bad(format!(
                    "charge {}: an allowance is only for usage charges",
                    c.id
                ));
            }
            if a.times.as_ref().is_some_and(|t| plan.unit(t).is_none()) {
                return bad(format!(
                    "charge {}: the allowance scales by an unknown unit",
                    c.id
                ));
            }
            if a.units.0 < 0 {
                return bad(format!("charge {}: the allowance cannot be negative", c.id));
            }
        }
        check_price(plan, &c.id, &c.price)?;
    }
    Ok(())
}

fn check_price(plan: &Plan, charge: &str, p: &Price) -> Result<(), Error> {
    let bad = |m: String| Err(Error::Invalid(m));
    match p {
        Price::Flat { amount } if *amount < 0 => {
            bad(format!("charge {charge}: a price cannot be negative"))
        }
        Price::PerUnit { rate } if rate.0 < 0 => {
            bad(format!("charge {charge}: a rate cannot be negative"))
        }
        Price::Package { size, amount, .. } if size.0 <= 0 || *amount < 0 => bad(format!(
            "charge {charge}: a package needs a size above zero"
        )),
        Price::Tiered {
            tiers,
            select_by,
            mode,
        } => {
            if tiers.is_empty() {
                return bad(format!("charge {charge}: tiers are empty"));
            }
            let last = tiers.len() - 1;
            let mut prev = -1_i64;
            for (i, t) in tiers.iter().enumerate() {
                match t.up_to {
                    None if i != last => {
                        return bad(format!("charge {charge}: only the last tier can be open"));
                    }
                    Some(q) if q.0 <= prev => {
                        return bad(format!("charge {charge}: tier edges must go up"));
                    }
                    Some(q) => prev = q.0,
                    None => {}
                }
                if t.rate.0 < 0 || t.flat < 0 {
                    return bad(format!("charge {charge}: a tier cannot be negative"));
                }
            }
            if let Some(u) = select_by {
                if plan.unit(u).is_none() {
                    return bad(format!(
                        "charge {charge}: tiers are picked by unit {u}, which is not defined"
                    ));
                }
                if *mode == TierMode::Graduated {
                    return bad(format!(
                        "charge {charge}: tiers picked by another unit must be volume or stair"
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
