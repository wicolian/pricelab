//! The minimum whole-cent USD price that meets a target gross margin.

use crate::{Cents, Error};

/// Price one billable unit from its expected cost in USD millionths and margin in basis points.
///
/// # Errors
/// Cost must be positive and the margin must be below 100%. The result must fit in cents.
pub fn price(expected_cost_micros: i64, target_bps: u32) -> Result<Cents, Error> {
    if expected_cost_micros <= 0 || target_bps >= 10_000 {
        return Err(Error::Invalid(
            "Expected cost must be positive and target margin must be below 100%".into(),
        ));
    }
    // One cent is 10,000 microdollars. That factor cancels the basis-point denominator.
    let denominator = i64::from(10_000 - target_bps);
    let whole = expected_cost_micros / denominator;
    Ok(whole + i64::from(expected_cost_micros % denominator != 0))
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
