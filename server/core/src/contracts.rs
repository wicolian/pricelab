//! a customer's contract against what their ai usage costs: the margin it earns, and what a
//! different contract would have earned on the same usage. every amount is the engine's
//! (pricelab-pricing): this module only adds cost and sums.

use crate::engine::{self, Contract, PricedBy, Statement, Usage};
use crate::margin::pct;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// what one contract billed for some usage, and what that usage cost
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContractMargin {
    pub contract: String,
    pub customer: String,
    pub revenue_cents: i64,
    pub cost_cents: i64,
    pub margin_pct: f64,
    pub invoices: usize,
    /// who would price it in a replay: Stripe, or pricelab's engine mapped to Stripe
    pub priced_by: PricedBy,
    /// "priced by Stripe" or "computed by pricelab, mapped to Stripe"
    pub priced_by_words: String,
    /// the contract and its invoices in plain words, with the customer's numbers
    pub words: Vec<String>,
    pub statement: Statement,
}

/// one contract against another on the same usage and cost
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WhatIf {
    pub current: ContractMargin,
    pub proposed: ContractMargin,
    /// proposed revenue less current revenue
    pub change_cents: i64,
    /// that change as a share of current revenue (0 when current revenue is 0)
    pub change_pct: f64,
}

/// the margin of `contract` on `usage` billed through `to`, against `cost_cents` of ai cost
/// over the same time
///
/// # Errors
/// the engine's error when the contract or its usage is not valid
pub fn margin(contract: &Contract, usage: &[Usage], cost_cents: i64, to: NaiveDate) -> Result<ContractMargin, engine::Error> {
    let statement = engine::statement(contract, usage, to)?;
    let priced_by = engine::priced_by(&engine::map(contract));
    let revenue = statement.total;
    let profit = revenue.checked_sub(cost_cents).ok_or(engine::Error::Overflow)?;
    Ok(ContractMargin {
        contract: contract.id.clone(),
        customer: contract.customer.clone(),
        revenue_cents: revenue,
        cost_cents,
        margin_pct: pct(profit, revenue),
        invoices: statement.invoices.len(),
        priced_by,
        priced_by_words: priced_by.words().into(),
        words: engine::explain(contract, usage, to)?,
        statement,
    })
}

/// what `proposed` would have billed against what `current` billed, on the same usage and cost
///
/// # Errors
/// the engine's error when either contract or the usage is not valid
pub fn what_if(current: &Contract, proposed: &Contract, usage: &[Usage], cost_cents: i64, to: NaiveDate) -> Result<WhatIf, engine::Error> {
    let a = margin(current, usage, cost_cents, to)?;
    let b = margin(proposed, usage, cost_cents, to)?;
    let change = b.revenue_cents.checked_sub(a.revenue_cents).ok_or(engine::Error::Overflow)?;
    Ok(WhatIf { change_pct: pct(change, a.revenue_cents), change_cents: change, current: a, proposed: b })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fixtures::{self, day};

    #[test]
    fn the_enterprise_contract_earns_its_billed_units_less_their_cost() {
        let m = margin(&fixtures::enterprise(), &fixtures::enterprise_usage(), 20_000, day(2026, 5, 1)).unwrap();
        // 500.823 units x $0.81 = $405.67 billed, $200.00 of ai cost
        assert_eq!((m.revenue_cents, m.cost_cents), (40_567, 20_000));
        assert_eq!(m.margin_pct, pct(20_567, 40_567));
        assert_eq!(m.priced_by_words, "computed by pricelab, mapped to Stripe");
    }

    #[test]
    fn list_price_instead_of_the_discount_shows_the_change_on_the_same_usage() {
        let current = fixtures::enterprise();
        let mut list = fixtures::enterprise();
        list.overrides.clear();
        let w = what_if(&current, &list, &fixtures::enterprise_usage(), 20_000, day(2026, 5, 1)).unwrap();
        // 500.823 x $0.90 = $450.7407 -> $450.74, against $405.67
        assert_eq!((w.proposed.revenue_cents, w.change_cents), (45_074, 4_507));
    }
}
