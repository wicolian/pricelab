//! price shapes and the list price book: a plan is units plus charges, a charge is a
//! unit, a price shape and its allowances and caps.
//!
//! shapes: flat, per unit, package, and tiers (graduated, volume, stair-step), optionally
//! with the tier picked by another unit (for example the number of active tenants).
//! included allowances, overage, caps, prepaid credits and commits are blocks on top.

use crate::error::Error;
use crate::money::{Cents, MICRO, Qty, Rate, Rounding, add, div_round, exact, exact_cents};
use serde::{Deserialize, Serialize};

/// a price shape
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Price {
    /// one amount per period
    Flat { amount: Cents },
    /// the same rate for every unit
    PerUnit { rate: Rate },
    /// `amount` for each started (or each full) pack of `size` units
    Package {
        size: Qty,
        amount: Cents,
        #[serde(default)]
        round_down: bool,
    },
    /// tiers by quantity
    Tiered {
        mode: TierMode,
        tiers: Vec<Tier>,
        /// pick the tier by this unit's quantity instead of the billed quantity (volume semantics)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        select_by: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierMode {
    /// each slice of units at its own tier's rate
    Graduated,
    /// every unit at the rate of the tier the total reaches
    Volume,
    /// one flat amount for the tier the total reaches
    Stair,
}

/// one tier. `up_to` is inclusive; the last tier has none
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_to: Option<Qty>,
    #[serde(default)]
    pub rate: Rate,
    /// a flat amount for reaching this tier (stair-step: the tier's price)
    #[serde(default)]
    pub flat: Cents,
}

/// free units before the price starts
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allowance {
    pub units: Qty,
    #[serde(default)]
    pub per: AllowancePer,
    /// scale the allowance by this unit's quantity, for example 1,000 tasks per seat
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowancePer {
    /// fresh each billing period
    #[default]
    Period,
    /// one pool per contract year, used up month by month
    Year,
}

/// one line of a price book
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Charge {
    pub id: String,
    pub label: String,
    /// the unit it bills; none for a flat fee
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Currency of all money on this charge. Omitted means the price book currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub price: Price,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included: Option<Allowance>,
    /// the most this charge bills in one period
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap: Option<Cents>,
    /// one line per tenant, each tenant priced on its own (its own tiers and allowance)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub per_tenant: bool,
}

/// a list price book
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    pub name: String,
    #[serde(default = "usd")]
    pub currency: String,
    #[serde(default)]
    pub units: Vec<crate::unit::UnitDef>,
    pub charges: Vec<Charge>,
}

fn usd() -> String {
    "usd".into()
}

impl Plan {
    #[must_use]
    pub fn charge_currency<'a>(&'a self, charge: &'a Charge) -> &'a str {
        charge.currency.as_deref().unwrap_or(&self.currency)
    }

    pub(crate) fn has_charge_currencies(&self) -> bool {
        self.charges.iter().any(|charge| charge.currency.is_some())
    }

    /// check the price book: unique unit and charge ids, every billed unit defined, fixed
    /// charges flat, allowances and caps only on usage, prices that make sense
    ///
    /// # Errors
    /// [`Error::Invalid`] naming the first problem
    pub fn validate(&self) -> Result<(), crate::error::Error> {
        crate::contract::check_plan(self)
    }

    #[must_use]
    pub fn unit(&self, id: &str) -> Option<&crate::unit::UnitDef> {
        self.units.iter().find(|u| u.id == id)
    }

    #[must_use]
    pub fn charge(&self, id: &str) -> Option<&Charge> {
        self.charges.iter().find(|c| c.id == id)
    }

    /// a fixed charge is a flat fee or a seat charge: it can be billed in advance and is prorated
    #[must_use]
    pub fn is_fixed(&self, c: &Charge) -> bool {
        match &c.unit {
            None => true,
            Some(u) => self.unit(u).is_some_and(crate::unit::UnitDef::is_seats),
        }
    }
}

impl Tier {
    fn top(&self) -> i64 {
        self.up_to.map_or(i64::MAX, |q| q.0)
    }
}

/// the tier a quantity falls in: the first whose `up_to` it does not pass
pub(crate) fn tier_for(tiers: &[Tier], q: Qty) -> Option<&Tier> {
    tiers
        .iter()
        .find(|t| q.0 <= t.top())
        .or_else(|| tiers.last())
}

fn graduated(tiers: &[Tier], x: Qty) -> Result<i128, Error> {
    let mut lo = 0_i64;
    let mut sum = 0_i128;
    for t in tiers {
        if x.0 <= lo {
            break;
        }
        let hi = t.top();
        let n = x.0.min(hi).checked_sub(lo).ok_or(Error::Overflow)?;
        sum = add(sum, add(exact(Qty(n), t.rate), exact_cents(t.flat))?)?;
        lo = hi;
    }
    Ok(sum)
}

fn packs(q: Qty, size: Qty, down: bool) -> i128 {
    div_round(
        i128::from(q.0),
        i128::from(size.0.max(1)),
        if down { Rounding::Down } else { Rounding::Up },
    )
}

impl Price {
    /// the exact amount for `q` more units after `before` units this period. `total` is the
    /// period's billed total and `select` the tier-picking quantity, when the shape has one.
    /// stair-step tiers bill once, on the `last` slice
    ///
    /// # Errors
    /// [`Error::Overflow`] when the amount does not fit
    pub(crate) fn slice(
        &self,
        before: Qty,
        q: Qty,
        total: Qty,
        select: Option<Qty>,
        last: bool,
    ) -> Result<i128, Error> {
        Ok(match self {
            Price::Flat { amount } => {
                if last {
                    exact_cents(*amount)
                } else {
                    0
                }
            }
            Price::PerUnit { rate } => exact(q, *rate),
            Price::Package {
                size,
                amount,
                round_down,
            } => {
                let after = Qty(add(before.0, q.0)?);
                (packs(after, *size, *round_down) - packs(before, *size, *round_down))
                    .checked_mul(exact_cents(*amount))
                    .ok_or(Error::Overflow)?
            }
            Price::Tiered { mode, tiers, .. } => {
                let pick = select.unwrap_or(total);
                match mode {
                    TierMode::Graduated if select.is_none() => {
                        let after = Qty(add(before.0, q.0)?);
                        graduated(tiers, after)?
                            .checked_sub(graduated(tiers, before)?)
                            .ok_or(Error::Overflow)?
                    }
                    TierMode::Graduated | TierMode::Volume => match tier_for(tiers, pick) {
                        None => 0,
                        Some(t) => {
                            let flat = if before.0 == 0 && q.0 > 0 {
                                exact_cents(t.flat)
                            } else {
                                0
                            };
                            add(exact(q, t.rate), flat)?
                        }
                    },
                    TierMode::Stair => {
                        if last {
                            tier_for(tiers, pick).map_or(0, |t| exact_cents(t.flat))
                        } else {
                            0
                        }
                    }
                }
            }
        })
    }

    /// the exact amount of a fixed charge for `q` (seats, or 1 for a flat fee) for a whole period
    ///
    /// # Errors
    /// [`Error::Overflow`] when the amount does not fit
    pub(crate) fn fixed(&self, q: Qty, select: Option<Qty>) -> Result<i128, Error> {
        self.slice(Qty(0), q, q, select, true)
    }

    /// the same shape with `bps` basis points off every rate and amount
    #[must_use]
    pub fn less_bps(&self, bps: u32) -> Price {
        let amt = |c: Cents| -> Cents {
            let kept = 10_000_i128 - i128::from(bps.min(10_000));
            i64::try_from(div_round(i128::from(c) * kept, 10_000, Rounding::HalfUp)).unwrap_or(c)
        };
        match self {
            Price::Flat { amount } => Price::Flat {
                amount: amt(*amount),
            },
            Price::PerUnit { rate } => Price::PerUnit {
                rate: rate.less_bps(bps),
            },
            Price::Package {
                size,
                amount,
                round_down,
            } => Price::Package {
                size: *size,
                amount: amt(*amount),
                round_down: *round_down,
            },
            Price::Tiered {
                mode,
                tiers,
                select_by,
            } => Price::Tiered {
                mode: *mode,
                tiers: tiers
                    .iter()
                    .map(|t| Tier {
                        up_to: t.up_to,
                        rate: t.rate.less_bps(bps),
                        flat: amt(t.flat),
                    })
                    .collect(),
                select_by: select_by.clone(),
            },
        }
    }

    /// the one rate of a per-unit shape
    #[must_use]
    pub fn rate(&self) -> Option<Rate> {
        match self {
            Price::PerUnit { rate } => Some(*rate),
            _ => None,
        }
    }
}

/// whole units in a quantity, for checks
#[must_use]
pub fn whole(q: Qty) -> i64 {
    q.0 / MICRO
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::to_cents;

    fn tiers() -> Vec<Tier> {
        vec![
            Tier {
                up_to: Some(Qty::units(10_000)),
                rate: Rate::dollars("0.010").unwrap(),
                flat: 0,
            },
            Tier {
                up_to: Some(Qty::units(100_000)),
                rate: Rate::dollars("0.008").unwrap(),
                flat: 0,
            },
            Tier {
                up_to: None,
                rate: Rate::dollars("0.006").unwrap(),
                flat: 0,
            },
        ]
    }

    fn cents(p: &Price, q: i64) -> Cents {
        let q = Qty::units(q);
        to_cents(p.slice(Qty(0), q, q, None, true).unwrap(), Rounding::HalfUp).unwrap()
    }

    #[test]
    fn volume_prices_every_unit_at_the_reached_tier_and_graduated_slices_them() {
        let vol = Price::Tiered {
            mode: TierMode::Volume,
            tiers: tiers(),
            select_by: None,
        };
        let grad = Price::Tiered {
            mode: TierMode::Graduated,
            tiers: tiers(),
            select_by: None,
        };
        // exactly at the edge: the first tier
        assert_eq!(cents(&vol, 10_000), 10_000);
        // one past the edge: all 10,001 at $0.008 = $80.008
        assert_eq!(cents(&vol, 10_001), 8_001);
        assert_eq!(cents(&grad, 10_001), 10_001);
        assert_eq!(cents(&vol, 250_000), 150_000);
        assert_eq!(cents(&grad, 250_000), 10_000 + 72_000 + 90_000);
        assert_eq!(cents(&vol, 0), 0);
    }

    #[test]
    fn packages_round_up_by_default() {
        let p = Price::Package {
            size: Qty::units(1_000),
            amount: 1_000,
            round_down: false,
        };
        assert_eq!(cents(&p, 2_001), 3_000);
        assert_eq!(cents(&p, 2_000), 2_000);
        let down = Price::Package {
            size: Qty::units(1_000),
            amount: 1_000,
            round_down: true,
        };
        assert_eq!(cents(&down, 2_999), 2_000);
    }

    #[test]
    fn stair_step_bills_the_step_reached_once() {
        let p = Price::Tiered {
            mode: TierMode::Stair,
            tiers: vec![
                Tier {
                    up_to: Some(Qty::units(10)),
                    rate: Rate(0),
                    flat: 9_900,
                },
                Tier {
                    up_to: Some(Qty::units(50)),
                    rate: Rate(0),
                    flat: 29_900,
                },
                Tier {
                    up_to: None,
                    rate: Rate(0),
                    flat: 99_900,
                },
            ],
            select_by: None,
        };
        assert_eq!(
            to_cents(p.fixed(Qty::units(10), None).unwrap(), Rounding::HalfUp).unwrap(),
            9_900
        );
        assert_eq!(
            to_cents(p.fixed(Qty::units(11), None).unwrap(), Rounding::HalfUp).unwrap(),
            29_900
        );
        assert_eq!(
            to_cents(p.fixed(Qty::units(51), None).unwrap(), Rounding::HalfUp).unwrap(),
            99_900
        );
    }
}
