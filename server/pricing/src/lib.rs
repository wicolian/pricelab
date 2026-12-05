//! pricelab's pricing engine: the one place pricing math lives.
//!
//! composable blocks, priced with integer money (no floats in billing math):
//! - [`unit`]: raw meters, derived units (ratio, rounding, per tenant), seats, active tenants, credits
//! - [`price`]: flat, per unit, package, graduated, volume and stair-step tiers, allowances, caps
//! - [`contract`]: a customer's deal on list price: discounts, rates, custom tiers, term, ramps,
//!   step-ups, advance or arrears, calendar or anniversary, commits, prepaid credits, tenants
//! - [`bill`]: the invoices a contract makes for its usage, to the cent
//! - [`explain`]: a contract and its invoices in plain words
//! - [`stripe`]: which blocks Stripe prices natively, and how pricelab maps the rest
//!
//! pure: no io, no clock, no network. every input error is an [`Error`], never a panic.
#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod agent_quote;
pub mod bill;
pub mod contract;
pub mod error;
pub mod explain;
pub mod fixtures;
pub mod forecast;
pub mod money;
pub mod price;
pub mod stripe;
pub mod unit;

pub use bill::{CreditState, Invoice, Line, LineKind, Statement, price_window, statement};
pub use contract::{
    Account, Anchor, BandPricing, Bands, Billing, Commit, Contract, Counts, Credits, Minimum,
    Override, Proration, Tenant, Timing, Window,
};
pub use error::Error;
pub use explain::{contract_words, explain, plan_words, price_words, statement_words, unit_words};
pub use money::{Cents, Qty, Rate, Rounding};
pub use price::{Allowance, AllowancePer, Charge, Plan, Price, Tier, TierMode};
pub use stripe::{Mapping, PricedBy, map, map_charge, priced_by};
pub use unit::{OverTime, Source, TenantAggregation, UnitDef, UnitRounding, Usage};
