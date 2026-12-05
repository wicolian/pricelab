//! how each block of a contract maps to Stripe, said honestly.
//!
//! "native" means Stripe's own objects express the block exactly, so a replay can ask
//! Stripe's invoice preview for the amount ("priced by Stripe"). where Stripe has no exact
//! shape, pricelab computes the amount itself and names the closest Stripe objects it
//! would use to bill it ("computed by pricelab, mapped to Stripe"). docs/pricing-engine.md
//! has the same table for people.

use crate::contract::{Contract, Override};
use crate::money::{MICRO, Rate, fmt_rate};
use crate::price::{AllowancePer, Charge, Plan, Price, TierMode};
use crate::unit::{OverTime, Source, TenantAggregation, UnitRounding};
use serde::{Deserialize, Serialize};

/// who works out the amount in a replay
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PricedBy {
    /// stripe's invoice preview
    #[default]
    Stripe,
    /// pricelab's engine; the stripe objects named in the mapping bill it
    #[serde(rename = "pricelab")]
    Engine,
}

impl PricedBy {
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            PricedBy::Stripe => "priced by Stripe",
            PricedBy::Engine => "computed by pricelab, mapped to Stripe",
        }
    }
}

/// one block and its Stripe objects
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mapping {
    /// the charge or contract block, for example "units" or "commit"
    pub block: String,
    pub native: bool,
    /// the Stripe objects that bill it
    pub stripe: String,
    pub note: String,
}

fn m(block: &str, native: bool, stripe: &str, note: impl Into<String>) -> Mapping {
    Mapping {
        block: block.into(),
        native,
        stripe: stripe.into(),
        note: note.into(),
    }
}

/// a per-event rate of `rate / per`, when it fits Stripe's 12 decimals of a cent
fn per_event(rate: Rate, per: i64) -> Option<Rate> {
    // a rate is in millionths of a cent; stripe takes up to 12 decimals of a cent
    let scaled = i128::from(rate.0) * i128::from(MICRO);
    let per = i128::from(per);
    (per > 0 && scaled % per == 0)
        .then(|| Rate(i64::try_from(scaled / per / i128::from(MICRO)).unwrap_or(0)))
        .filter(|r| i128::from(r.0) * per == i128::from(rate.0))
}

/// the Stripe mapping of one charge of a price book
#[must_use]
pub fn map_charge(plan: &Plan, ch: &Charge) -> Vec<Mapping> {
    let mut out = vec![];
    let unit = ch.unit.as_deref().and_then(|u| plan.unit(u));
    let id = ch.id.as_str();
    let tiered_ok = |p: &Price| {
        !matches!(
            p,
            Price::Tiered {
                select_by: Some(_),
                ..
            }
        )
    };
    match unit.map(|u| &u.source) {
        None => out.push(m(
            id,
            true,
            "a licensed price with unit_amount",
            "a flat fee, quantity 1",
        )),
        Some(Source::Seats { .. }) => out.push(m(
            id,
            tiered_ok(&ch.price),
            "a licensed price, quantity = seats",
            "stair-step tiers map to volume tiers with flat_amount and unit_amount 0",
        )),
        Some(Source::Meter { .. }) => {
            let over = unit.map_or(OverTime::Sum, |u| u.over_time);
            match over {
                OverTime::Sum => out.push(m(id, tiered_ok(&ch.price), "a billing meter (sum) and a metered price", "per unit, package (transform_quantity), graduated and volume tiers are Stripe shapes")),
                OverTime::Last => out.push(m(id, false, "a licensed price whose quantity pricelab sets each period", "Stripe's last meter bills each price segment's last value, with no carry-forward; pricelab bills the same when the contract sets billing.proration")),
                OverTime::Max => out.push(m(id, false, "a licensed price whose quantity pricelab sets each period", "Stripe Billing Meters have no max (legacy usage records only)")),
            }
        }
        Some(Source::Derived {
            per,
            rounding,
            tenants,
            decimals,
            ..
        }) => {
            let native_rate = match (&ch.price, rounding, tenants) {
                (Price::PerUnit { rate }, UnitRounding::Exact, TenantAggregation::RollUp)
                    if *decimals >= 6 =>
                {
                    per_event(*rate, *per)
                }
                _ => None,
            };
            match (native_rate, rounding, tenants, &ch.price) {
                (Some(r), ..) => out.push(m(
                    id,
                    true,
                    "a billing meter on the raw events and a metered price with unit_amount_decimal",
                    format!("billed on actual units: {} per unit is {} per raw event, which is exact", price_rate(&ch.price), fmt_rate(r)),
                )),
                (None, UnitRounding::Up | UnitRounding::Down, TenantAggregation::RollUp, Price::PerUnit { .. } | Price::Package { .. }) => {
                    out.push(m(id, true, "a metered price with transform_quantity (divide_by, round)", "Stripe divides the period's raw total and rounds once, as this unit does"));
                }
                _ => out.push(m(
                    id,
                    false,
                    "a metered price on a meter pricelab feeds with whole units",
                    "Stripe cannot divide per tenant, round to the nearest, or combine transform_quantity with tiers, so pricelab works out the units",
                )),
            }
        }
        Some(Source::ActiveTenants { .. }) => out.push(m(
            id,
            false,
            "a licensed price whose quantity pricelab sets to the active tenant count",
            "Stripe has no count of distinct tenants",
        )),
        Some(Source::Credits { .. }) => out.push(m(
            id,
            false,
            "a billing meter fed with credit-burn events by pricelab",
            "the weighted sum of several meters is worked out by pricelab",
        )),
    }
    out.extend(extras(ch));
    out
}

/// the blocks on top of a charge: a tier picked by another unit, allowances, caps, tenants
fn extras(ch: &Charge) -> Vec<Mapping> {
    let mut out = vec![];
    let id = ch.id.as_str();
    if let Price::Tiered {
        select_by: Some(_), ..
    } = &ch.price
    {
        out.push(m(id, false, "subscription schedule phases, one per band change", "Stripe picks a tier by the billed quantity only; a tier picked by tenants is pricelab's"));
    }
    if let Some(a) = &ch.included {
        match (a.per, &a.times, &ch.price) {
            (AllowancePer::Period, None, Price::PerUnit { .. } | Price::Tiered { mode: TierMode::Graduated, select_by: None, .. }) => {
                out.push(m(id, true, "a first graduated tier at 0", "the included units"));
            }
            (AllowancePer::Period, Some(_), _) => out.push(m(id, false, "a first graduated tier at 0, its edge set by pricelab each period", "an allowance per seat changes with the seat count")),
            (AllowancePer::Year, ..) => out.push(m(
                id,
                false,
                "a billing credit grant worth the allowance, expiring at the contract year end",
                "Stripe tiers reset each period; credit grants are money, so a rate change mid-year changes what the grant covers",
            )),
            _ => out.push(m(id, false, "a credit grant or a first tier at 0", "an allowance in front of volume or stair tiers has no Stripe shape")),
        }
    }
    if ch.cap.is_some() {
        out.push(m(
            id,
            false,
            "a negative invoice item for the amount over the cap",
            "Stripe has no cap on a metered price",
        ));
    }
    if ch.per_tenant {
        out.push(m(
            id,
            false,
            "one invoice item per tenant",
            "Stripe bills a customer, not the tenants inside it",
        ));
    }
    out
}

fn price_rate(p: &Price) -> String {
    p.rate().map_or_else(String::new, fmt_rate)
}

/// the Stripe mapping of every block of a contract
#[must_use]
#[tracing::instrument(level = "debug", skip_all, fields(contract = %c.id))]
pub fn map(c: &Contract) -> Vec<Mapping> {
    let mut out: Vec<Mapping> = c
        .list
        .charges
        .iter()
        .flat_map(|ch| map_charge(&c.list, ch))
        .collect();
    let boundaries: Vec<chrono::NaiveDate> = (0..2_400)
        .map_while(|k| c.boundary(k).ok())
        .take_while(|d| c.end.is_none_or(|e| *d <= e))
        .collect();
    let aligned =
        |d: Option<chrono::NaiveDate>| d.is_none_or(|d| d <= c.start || boundaries.contains(&d));
    for o in &c.overrides {
        let w = o.window();
        let edges_ok = aligned(w.from) && aligned(w.until);
        let block = o.charge().unwrap_or("every charge");
        let (stripe, note) = match o {
            Override::Discount { .. } => (
                "a coupon with duration repeating (duration_in_months), or subscription schedule phases",
                "a discount for part of the term",
            ),
            Override::Rate { .. } | Override::Price { .. } | Override::Amount { .. } => (
                "subscription schedule phases with the contract price",
                "a contract price for a date window; a ramp or step-up is the next phase",
            ),
        };
        out.push(if edges_ok {
            m(block, true, stripe, note)
        } else {
            m(block, false, stripe, format!("{note}; it starts or ends mid-period, and pricelab splits that period at the exact day, where Stripe would prorate"))
        });
    }
    if c.currencies().len() > 1 {
        out.push(m(
            "currencies",
            false,
            "separate billing documents by currency",
            "pricelab prices the currencies separately on one statement",
        ));
    }
    if c.minimum.is_some() {
        out.push(m(
            "minimum",
            false,
            "a one-off invoice item for the top-up each period",
            "Stripe has no minimum spend on a subscription period",
        ));
    }
    if c.commit.is_some() {
        out.push(m(
            "commit",
            false,
            "a one-off invoice item for the true-up at each contract year end",
            "Stripe Billing has no yearly usage minimum on a subscription",
        ));
    }
    if c.commit.as_ref().is_some_and(|cm| cm.prepaid.is_some()) {
        out.push(m(
            "prepaid_commit",
            false,
            "a signing invoice item and currency-specific usage offsets",
            "pricelab tracks the signing balance and works out what is due after each draw",
        ));
    }
    if c.credits.is_some() {
        out.push(m(
            "credits",
            false,
            "billing credit grants with expires_at, one per period, and a licensed price for the pack",
            "Stripe credit grants hold money, not units, and do not cap a balance; pricelab tracks units, rollover and the cap",
        ));
    }
    if c.bands.is_some() {
        out.push(m(
            "bands",
            true,
            "subscription metadata only",
            "a guide for people; nothing is billed for a band",
        ));
    }
    out.push(m("billing", true, "billing_cycle_anchor (calendar or anniversary), licensed prices in advance, metered in arrears", "Stripe prorates by the second; pricelab by the day, so a prorated line can differ by a cent"));
    out
}

/// who prices a replay of these mappings: Stripe only when every block is native
#[must_use]
pub fn priced_by(maps: &[Mapping]) -> PricedBy {
    if maps.iter().all(|x| x.native) {
        PricedBy::Stripe
    } else {
        PricedBy::Engine
    }
}
