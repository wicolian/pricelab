//! The minimum whole-cent USD price that meets a target gross margin.

use crate::{Cents, Error, Rounding, money};

/// Price one billable unit from its expected cost in USD millionths and margin in basis points.
///
/// # Errors
/// Cost must be positive and the margin must be below 100%. The result must fit in cents.
pub fn price(expected_cost_micros: i64, target_bps: u32) -> Result<Cents, Error> {
    // One cent is 10,000 microdollars. That factor cancels the basis-point denominator.
    price_with_retained(expected_cost_micros, 1, 10_000 - i128::from(target_bps))
}

/// Price one unit against the decimal percentage approved in the ontology.
///
/// # Errors
/// The target must be a decimal percentage in [0, 100) with up to 16 decimal places,
/// the cost must be positive, and the resulting cents must fit in 64 bits.
pub fn price_at_margin_pct(expected_cost_micros: i64, target_pct: &str) -> Result<Cents, Error> {
    // This scale preserves the full round-trip decimal of every approved margin (40% to 90%).
    const DECIMALS: u32 = 16;
    const SCALE: i128 = 10_i128.pow(DECIMALS);
    let target = i128::from(money::parse_fixed(target_pct, DECIMALS)?);
    if target < 0 {
        return Err(Error::Invalid("Target margin must be nonnegative".into()));
    }
    // Convert percent to a fraction and cents to microdollars before dividing.
    price_with_retained(expected_cost_micros, SCALE, 100 * (100 * SCALE - target))
}

fn price_with_retained(cost_micros: i64, scale: i128, retained: i128) -> Result<Cents, Error> {
    if cost_micros <= 0 || retained <= 0 {
        return Err(Error::Invalid(
            "Expected cost must be positive and target margin must be below 100%".into(),
        ));
    }
    let cents = money::div_round(i128::from(cost_micros) * scale, retained, Rounding::Up);
    i64::try_from(cents).map_err(|_| Error::Overflow)
}

/// Expected gross margin of simulated receipts. The returned percentage is for display.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn expected_margin_pct(revenue_cents: i128, expected_cost_micros: i128) -> f64 {
    let revenue_micros = revenue_cents as f64 * 10_000.0;
    if revenue_micros > 0.0 {
        (revenue_micros - expected_cost_micros as f64) / revenue_micros * 100.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_quote_meets_the_target_and_one_cent_less_does_not(cost in 1..=i64::MAX, bps in 0..10_000u32) {
            let cents = i128::from(price(cost, bps).unwrap());
            let cost = i128::from(cost);
            let retained = i128::from(10_000 - bps);
            prop_assert!(cents * retained >= cost);
            prop_assert!((cents - 1) * retained < cost);
        }
    }
}
