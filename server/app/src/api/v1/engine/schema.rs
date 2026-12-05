//! Schema projections for engine types that live outside the HTTP crate.
#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::collections::BTreeMap;
use utoipa::ToSchema;

#[derive(ToSchema)]
pub(super) struct InlineContract {
    id: String,
    customer: String,
    #[schema(format = Date)]
    start: String,
    #[schema(value_type = Object)]
    billing: (),
    list: PriceBook,
    commit: Option<Commit>,
    minimum: Option<Minimum>,
    credits: Option<Credits>,
}

#[derive(ToSchema)]
struct PriceBook {
    id: String,
    name: String,
    /// Default lowercase currency code for charges and monetary blocks.
    currency: Option<String>,
    charges: Vec<Charge>,
}

#[derive(ToSchema)]
struct Charge {
    id: String,
    label: String,
    /// Lowercase currency code for the price and any cap on this charge.
    currency: Option<String>,
    #[schema(value_type = Object)]
    price: (),
}

#[derive(ToSchema)]
struct Commit {
    /// Annual targets in minor units. Subsequent years repeat the last value.
    years: Vec<i64>,
    /// Currency of the signing payment and annual spend target.
    currency: Option<String>,
    /// Amount paid once at signing, in minor units. Usage in this currency draws it down.
    #[schema(minimum = 0)]
    prepaid: Option<i64>,
}

#[derive(ToSchema)]
struct Minimum {
    per_period: i64,
    /// Currency of the minimum and the spend it counts.
    currency: Option<String>,
}

#[derive(ToSchema)]
struct Credits {
    charge: String,
    grant: i64,
    price: i64,
    /// Currency of the pack. Must match the covered charge, which is also the default.
    currency: Option<String>,
}

#[derive(ToSchema)]
pub(super) struct Statement {
    contract: String,
    /// Present on single-currency agreements.
    currency: Option<String>,
    invoices: Vec<Invoice>,
    /// Present on single-currency agreements, in minor units.
    total: Option<i64>,
    /// Present on mixed-currency agreements. Amounts are never converted.
    totals_by_currency: Option<BTreeMap<String, i64>>,
}

#[derive(ToSchema)]
struct Invoice {
    #[schema(format = Date)]
    issued_on: String,
    lines: Vec<Line>,
    /// Present on single-currency agreements, in minor units.
    total: Option<i64>,
    /// Present on mixed-currency agreements, in each currency's minor units.
    totals_by_currency: Option<BTreeMap<String, i64>>,
    notes: Option<Vec<String>>,
    #[schema(value_type = Option<Object>)]
    credits: Option<()>,
}

#[derive(ToSchema)]
struct Line {
    /// `fixed`, `usage`, `credits`, `cap`, `true_up`, `minimum`, `commit_funding` or `commit_drawdown`.
    kind: String,
    charge: String,
    label: String,
    tenant: Option<String>,
    /// Currency of this line, present on extended-billing agreements.
    currency: Option<String>,
    #[schema(format = Date)]
    start: String,
    #[schema(format = Date)]
    end: String,
    quantity: i64,
    amount: i64,
    how: String,
}

#[derive(ToSchema)]
pub(super) struct CurrencyChange {
    cost_cents: i64,
    current: CurrencyMargin,
    proposed: CurrencyMargin,
    change_cents: i64,
    change_pct: f64,
}

#[derive(ToSchema)]
struct CurrencyMargin {
    revenue_cents: i64,
    profit_cents: i64,
    margin_pct: f64,
}
