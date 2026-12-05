// SPDX-License-Identifier: Apache-2.0
//! local prices: what stripe's adaptive pricing would charge in each currency, next to
//! what pricelab suggests as a manual currency price. stripe converts at its live rate and
//! the customer pays a 2 to 4% conversion fee on top. pricelab scales the us price by the
//! local price level (world bank ppp over stripe's rate), never under half the us price,
//! because the ai cost is still billed in dollars. a manual currency price overrides
//! adaptive pricing for that currency.

use crate::pricing::{Kind, Proposals};
use serde::Serialize;
use serde_json::Value;

/// world bank, ppp conversion factor, gdp (local currency per international $), indicator
/// PA.NUS.PPP, values for 2025, database last updated 2026-11-11. one country per currency;
/// the euro uses germany.
pub const DATASET: &str = "World Bank, PPP conversion factor, GDP (PA.NUS.PPP), 2025";
pub const DATASET_URL: &str = "https://data.worldbank.org/indicator/PA.NUS.PPP";
pub const DATASET_UPDATED: &str = "2026-11-11";

pub struct Place {
    pub country: &'static str,
    pub iso2: &'static str,
    pub currency: &'static str,
    /// local currency per international dollar
    pub ppp: f64,
    /// stripe zero-decimal currencies
    pub zero_decimal: bool,
}

pub const PLACES: [Place; 12] = [
    Place { country: "United Kingdom", iso2: "GB", currency: "gbp", ppp: 0.677133, zero_decimal: false },
    Place { country: "Germany (euro)", iso2: "DE", currency: "eur", ppp: 0.709983, zero_decimal: false },
    Place { country: "Canada", iso2: "CA", currency: "cad", ppp: 1.166683, zero_decimal: false },
    Place { country: "Australia", iso2: "AU", currency: "aud", ppp: 1.398943, zero_decimal: false },
    Place { country: "Japan", iso2: "JP", currency: "jpy", ppp: 97.08005, zero_decimal: true },
    Place { country: "Poland", iso2: "PL", currency: "pln", ppp: 1.969559, zero_decimal: false },
    Place { country: "Mexico", iso2: "MX", currency: "mxn", ppp: 10.328951, zero_decimal: false },
    Place { country: "Brazil", iso2: "BR", currency: "brl", ppp: 2.554408, zero_decimal: false },
    Place { country: "South Africa", iso2: "ZA", currency: "zar", ppp: 7.420297, zero_decimal: false },
    Place { country: "Philippines", iso2: "PH", currency: "php", ppp: 19.069580, zero_decimal: false },
    Place { country: "Indonesia", iso2: "ID", currency: "idr", ppp: 4720.997500, zero_decimal: false },
    Place { country: "India", iso2: "IN", currency: "inr", ppp: 20.088629, zero_decimal: false },
];

/// the lowest share of the us price pricelab suggests anywhere
pub const FLOOR: f64 = 0.5;
/// what adaptive pricing adds for the customer, per stripe's docs
pub const FEE_LOW: f64 = 0.02;
pub const FEE_HIGH: f64 = 0.04;

/// two significant figures: a price a person would set by hand
pub fn nice(v: f64) -> f64 {
    if v <= 0.0 {
        return 0.0;
    }
    let step = 10f64.powf(v.log10().floor() - 1.0);
    (v / step).round() * step
}

/// stripe's zero-decimal currencies: amounts are in whole units, not cents
pub fn zero_decimal(currency: &str) -> bool {
    matches!(currency, "bif" | "clp" | "djf" | "gnf" | "jpy" | "kmf" | "krw" | "mga" | "pyg" | "rwf" | "ugx" | "vnd" | "vuv" | "xaf" | "xof" | "xpf")
}

/// how far pricelab scales a us price for a currency: the local price level, held between
/// FLOOR and 1. a currency with no price level in the dataset keeps the converted price
pub fn factor(currency: &str, usd_per_unit: f64) -> f64 {
    PLACES.iter().find(|p| p.currency == currency).map(|p| (p.ppp * usd_per_unit).clamp(FLOOR, 1.0)).unwrap_or(1.0)
}

/// a us price in cents as pricelab's manual price in `currency`, in stripe's smallest unit
pub fn local_amount(usd_cents: i64, currency: &str, usd_per_unit: f64) -> i64 {
    let major = nice(usd_cents as f64 / 100.0 / usd_per_unit * factor(currency, usd_per_unit));
    (if zero_decimal(currency) { major } else { major * 100.0 }).round() as i64
}

/// a usage rate in us cents (decimals allowed) per unit, in `currency`'s smallest unit
pub fn local_rate(usd_cents: f64, currency: &str, usd_per_unit: f64) -> f64 {
    let major = usd_cents / 100.0 / usd_per_unit * factor(currency, usd_per_unit);
    if zero_decimal(currency) {
        major
    } else {
        major * 100.0
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: String,
    pub plan: String,
    pub label: String,
    pub usd_cents: i64,
    pub per: &'static str,
}

/// the recurring prices of the recommended model: flat fees and seat prices
pub fn items(p: &Proposals) -> (String, Vec<Item>) {
    let Some(m) = p.models.iter().find(|m| m.id == p.recommended).or_else(|| p.models.first()) else { return (String::new(), vec![]) };
    let mut out = vec![];
    for t in &m.tiers {
        for c in &t.components {
            let per = match c.kind {
                Kind::Flat => "a month",
                Kind::PerSeat => "a seat a month",
                Kind::Usage => continue,
            };
            if c.amount_cents > 0 {
                out.push(Item { id: format!("{}:{}", t.name, c.key), plan: t.name.clone(), label: c.label.clone(), usd_cents: c.amount_cents, per });
            }
        }
    }
    (m.name.clone(), out)
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub country: &'static str,
    pub iso2: &'static str,
    pub currency: &'static str,
    pub zero_decimal: bool,
    /// stripe's mid-market rate: us dollars for one unit of this currency
    pub usd_per_unit: f64,
    /// local price level against the us, 1.0 = same prices
    pub price_level: f64,
    /// adaptive pricing: the us price at stripe's rate, before and with the fee
    pub converted: f64,
    pub converted_low: f64,
    pub converted_high: f64,
    /// pricelab's manual currency price
    pub suggested: f64,
    /// suggested against converted, in percent
    pub change_pct: f64,
    pub at_floor: bool,
}

/// rates: the `rates` object of an fx quote to usd (base_rate is usd per unit)
pub fn rows(usd_cents: i64, rates: &Value) -> Vec<Row> {
    let usd = usd_cents as f64 / 100.0;
    PLACES
        .iter()
        .filter_map(|p| {
            let r = rates[p.currency]["rate_details"]["base_rate"].as_f64().or_else(|| rates[p.currency]["exchange_rate"].as_f64())?;
            if r <= 0.0 {
                return None;
            }
            let converted = usd / r;
            let level = p.ppp * r;
            let factor = level.clamp(FLOOR, 1.0);
            let suggested = nice(converted * factor);
            Some(Row {
                country: p.country,
                iso2: p.iso2,
                currency: p.currency,
                zero_decimal: p.zero_decimal,
                usd_per_unit: r,
                price_level: (level * 1000.0).round() / 1000.0,
                converted,
                converted_low: converted * (1.0 + FEE_LOW),
                converted_high: converted * (1.0 + FEE_HIGH),
                suggested,
                change_pct: ((suggested / converted - 1.0) * 1000.0).round() / 10.0,
                at_floor: level < FLOOR,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_suggestion_never_goes_under_half_the_us_price_or_over_it() {
        // india's price level is about a fifth of the us; switzerland-like levels are above it
        let rates = json!({"inr": {"rate_details": {"base_rate": 0.0108}}, "gbp": {"rate_details": {"base_rate": 1.6}}});
        let r = rows(10_000, &rates);
        let inr = r.iter().find(|x| x.currency == "inr").unwrap();
        assert!(inr.at_floor);
        assert!((inr.suggested * 0.0108 - 50.0).abs() < 1.0, "india floors at half of $100, got {}", inr.suggested * 0.0108);
        let gbp = r.iter().find(|x| x.currency == "gbp").unwrap();
        assert!(gbp.suggested <= nice(gbp.converted), "never above the converted price");
    }

    #[test]
    fn local_amounts_use_stripes_smallest_unit() {
        // $50 at 150 yen to the dollar, japan's level well above the floor: whole yen, not cents
        let jpy = local_amount(5_000, "jpy", 1.0 / 150.0);
        assert!(jpy > 3_000 && jpy < 7_600 && jpy % 100 == 0, "yen, got {jpy}");
        // pounds go out in pence
        let gbp = local_amount(5_000, "gbp", 1.25);
        assert_eq!(gbp % 100, 0);
        assert!(gbp > 2_000 && gbp <= 4_000, "pence, got {gbp}");
        // a currency with no price level keeps the converted price
        assert_eq!(local_amount(5_000, "chf", 1.25), 4_000);
    }
}
