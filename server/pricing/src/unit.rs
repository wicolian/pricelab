//! units: what a customer is billed for, and how raw usage becomes that number.
//!
//! - a raw meter: one event is one unit (api calls, tokens, tasks).
//! - a derived unit: `per` raw events make one unit, rounded by a rule, counted across
//!   all of an account's tenants (roll up) or per tenant and then added.
//! - seats: the number of seats on a day (the last or highest count in the period).
//! - active tenants: how many of an account's tenants used a meter in the period.
//! - credits: a weighted sum of several meters (credits burned per event of each).

use crate::error::Error;
use crate::money::{MICRO, Qty, Rounding, add, div_round, sum};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// one billable unit and where its number comes from
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitDef {
    pub id: String,
    /// what a person calls one, for example "unit" or "seat"
    pub name: String,
    pub source: Source,
    /// how the raw events of one period add up
    #[serde(default)]
    pub over_time: OverTime,
    /// a plain-words note for people, for example "about 750 dashboard views"
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// one raw event is one unit
    Meter { meter: String },
    /// `per` raw events make one unit
    Derived {
        meter: String,
        per: i64,
        #[serde(default)]
        rounding: UnitRounding,
        #[serde(default)]
        tenants: TenantAggregation,
        /// decimals kept by `exact` rounding (0 to 6), rounded half up
        #[serde(default = "six")]
        decimals: u32,
    },
    /// a seat count; use `over_time: last` or `max`
    Seats { meter: String },
    /// the number of tenants with any usage of `meter` in the period
    ActiveTenants { meter: String },
    /// credits burned: for each meter, credits per raw event
    Credits { burn: BTreeMap<String, Qty> },
}

fn six() -> u32 {
    6
}

/// how raw events in one period add up
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverTime {
    #[default]
    Sum,
    Max,
    /// the latest record in the period
    Last,
}

/// how a derived unit is rounded
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitRounding {
    /// keep the fraction, to `decimals` places of a unit (half up): billed on actual units
    #[default]
    Exact,
    /// every started unit counts
    Up,
    /// only whole units count
    Down,
    /// to the nearest whole unit, a half up
    Nearest,
}

/// where a derived unit is rounded when an account has tenants
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TenantAggregation {
    /// add every tenant's raw events first, then make units and round once
    #[default]
    RollUp,
    /// make and round units per tenant, then add them
    PerTenant,
}

/// one usage record: raw events of a meter on a day, for a tenant (empty when there are no tenants)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub day: NaiveDate,
    pub meter: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tenant: String,
    pub quantity: i64,
}

impl UnitDef {
    /// the raw meters this unit reads
    #[must_use]
    pub fn meters(&self) -> Vec<&str> {
        match &self.source {
            Source::Meter { meter }
            | Source::Derived { meter, .. }
            | Source::Seats { meter }
            | Source::ActiveTenants { meter } => vec![meter.as_str()],
            Source::Credits { burn } => burn.keys().map(String::as_str).collect(),
        }
    }

    #[must_use]
    pub fn is_seats(&self) -> bool {
        matches!(self.source, Source::Seats { .. })
    }
}

/// the usage records of one contract, read by date range
pub(crate) struct Ledger<'a> {
    pub usage: &'a [Usage],
}

impl Ledger<'_> {
    fn records<'s>(
        &'s self,
        meter: &'s str,
        tenant: Option<&'s str>,
        from: NaiveDate,
        to: NaiveDate,
    ) -> impl Iterator<Item = &'s Usage> + 's {
        self.usage.iter().filter(move |u| {
            u.meter == meter && u.day >= from && u.day < to && tenant.is_none_or(|t| u.tenant == t)
        })
    }

    /// the tenants with any usage of `meter` in `[from, to)`
    pub fn tenants(&self, meters: &[&str], from: NaiveDate, to: NaiveDate) -> BTreeSet<String> {
        self.usage
            .iter()
            .filter(|u| {
                meters.contains(&u.meter.as_str()) && u.day >= from && u.day < to && u.quantity != 0
            })
            .map(|u| u.tenant.clone())
            .collect()
    }

    /// raw events of one meter in `[from, to)`. max and last are taken per tenant, then added.
    /// with `carry` (seat counts), each tenant starts from its count as of `from`, so a count
    /// that did not change in the range still counts
    ///
    /// # Errors
    /// [`Error::Overflow`] when the events do not add up in an `i64`
    pub fn raw(
        &self,
        meter: &str,
        tenant: Option<&str>,
        from: NaiveDate,
        to: NaiveDate,
        over: OverTime,
        carry: bool,
    ) -> Result<i64, Error> {
        if over == OverTime::Sum {
            return sum(self.records(meter, tenant, from, to).map(|u| u.quantity));
        }
        let mut per: BTreeMap<&str, (NaiveDate, i64)> = if carry {
            self.latest(meter, tenant, from)
        } else {
            BTreeMap::new()
        };
        for u in self.records(meter, tenant, from, to) {
            let e = per.entry(u.tenant.as_str()).or_insert((u.day, u.quantity));
            match over {
                OverTime::Max => e.1 = e.1.max(u.quantity),
                _ if u.day >= e.0 => *e = (u.day, u.quantity),
                _ => {}
            }
        }
        sum(per.values().map(|v| v.1))
    }

    /// per tenant, the last record of `meter` on or before `day`
    fn latest<'s>(
        &'s self,
        meter: &str,
        tenant: Option<&str>,
        day: NaiveDate,
    ) -> BTreeMap<&'s str, (NaiveDate, i64)> {
        let mut per: BTreeMap<&str, (NaiveDate, i64)> = BTreeMap::new();
        for u in self
            .usage
            .iter()
            .filter(|u| u.meter == meter && u.day <= day && tenant.is_none_or(|t| u.tenant == t))
        {
            let e = per.entry(u.tenant.as_str()).or_insert((u.day, u.quantity));
            if u.day >= e.0 {
                *e = (u.day, u.quantity);
            }
        }
        per
    }

    /// the last record of `meter` on or before `day`, per tenant, added: a seat count "as of" a day
    ///
    /// # Errors
    /// [`Error::Overflow`] when the counts do not add up in an `i64`
    pub fn at(&self, meter: &str, day: NaiveDate) -> Result<i64, Error> {
        sum(self.latest(meter, None, day).values().map(|v| v.1))
    }

    /// the quantity of `unit` in `[from, to)`, for one tenant or the whole account. a seat
    /// count is carried in from before `from` when no new count is recorded in the range
    ///
    /// # Errors
    /// [`Error::Overflow`] when the quantity does not fit in a [`Qty`]
    pub fn qty(
        &self,
        unit: &UnitDef,
        tenant: Option<&str>,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Qty, Error> {
        let micro = |raw: i64| i128::from(raw) * i128::from(MICRO);
        let v: i128 = match &unit.source {
            Source::Meter { meter } => {
                micro(self.raw(meter, tenant, from, to, unit.over_time, false)?)
            }
            Source::Seats { meter } => {
                micro(self.raw(meter, tenant, from, to, unit.over_time, true)?)
            }
            Source::Derived {
                meter,
                per,
                rounding,
                tenants,
                decimals,
            } => match (tenants, tenant) {
                (TenantAggregation::PerTenant, None) => {
                    let mut total = 0_i128;
                    for t in self.tenants(&[meter.as_str()], from, to) {
                        let raw = self.raw(meter, Some(&t), from, to, unit.over_time, false)?;
                        total = add(total, derive(raw, *per, *rounding, *decimals))?;
                    }
                    total
                }
                _ => derive(
                    self.raw(meter, tenant, from, to, unit.over_time, false)?,
                    *per,
                    *rounding,
                    *decimals,
                ),
            },
            Source::ActiveTenants { meter } => {
                let mut active = self.tenants(&[meter.as_str()], from, to);
                if let Some(t) = tenant {
                    active.retain(|x| x == t);
                }
                micro(i64::try_from(active.len()).map_err(|_| Error::Overflow)?)
            }
            Source::Credits { burn } => {
                let mut total = 0_i128;
                for (m, per_event) in burn {
                    let raw = self.raw(m, tenant, from, to, unit.over_time, false)?;
                    let burned = i128::from(raw)
                        .checked_mul(i128::from(per_event.0))
                        .ok_or(Error::Overflow)?;
                    total = add(total, burned)?;
                }
                total
            }
        };
        i64::try_from(v).map(Qty).map_err(|_| Error::Overflow)
    }
}

/// `raw / per` units, in millionths, rounded by `r` (`exact` keeps `decimals` places)
fn derive(raw: i64, per: i64, r: UnitRounding, decimals: u32) -> i128 {
    let per = i128::from(per.max(1));
    let raw = i128::from(raw);
    let m = i128::from(MICRO);
    match r {
        UnitRounding::Exact => {
            let keep = decimals.min(6);
            div_round(raw * 10_i128.pow(keep), per, Rounding::HalfUp) * 10_i128.pow(6 - keep)
        }
        UnitRounding::Up => div_round(raw, per, Rounding::Up) * m,
        UnitRounding::Down => div_round(raw, per, Rounding::Down) * m,
        UnitRounding::Nearest => div_round(raw, per, Rounding::HalfUp) * m,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 4, d).unwrap()
    }

    fn rec(d: u32, tenant: &str, q: i64) -> Usage {
        Usage {
            day: day(d),
            meter: "api_requests".into(),
            tenant: tenant.into(),
            quantity: q,
        }
    }

    fn unit(rounding: UnitRounding, tenants: TenantAggregation) -> UnitDef {
        UnitDef {
            id: "unit".into(),
            name: "unit".into(),
            source: Source::Derived {
                meter: "api_requests".into(),
                per: 15_000,
                rounding,
                tenants,
                decimals: 4,
            },
            over_time: OverTime::Sum,
            about: String::new(),
        }
    }

    #[test]
    fn rounding_per_tenant_counts_each_started_unit_once_per_tenant() {
        let usage = [rec(3, "a", 7_500), rec(4, "b", 7_500)];
        let l = Ledger { usage: &usage };
        let q = |r, t| l.qty(&unit(r, t), None, day(1), day(30)).unwrap();
        assert_eq!(
            q(UnitRounding::Up, TenantAggregation::RollUp),
            Qty::units(1)
        );
        assert_eq!(
            q(UnitRounding::Up, TenantAggregation::PerTenant),
            Qty::units(2)
        );
        assert_eq!(
            q(UnitRounding::Exact, TenantAggregation::RollUp),
            Qty::units(1)
        );
        assert_eq!(q(UnitRounding::Down, TenantAggregation::PerTenant), Qty(0));
    }
}
