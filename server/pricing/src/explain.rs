//! a contract in plain words, with the customer's own numbers.

use crate::bill::{Statement, statement};
use crate::contract::{Anchor, Contract, Counts, Override, Timing};
use crate::error::Error;
use crate::money::{Qty, fmt_cents, fmt_qty, fmt_rate};
use crate::price::{AllowancePer, Charge, Plan, Price, TierMode};
use crate::unit::{OverTime, Source, TenantAggregation, UnitDef, UnitRounding, Usage};
use chrono::NaiveDate;
use std::fmt::Write as _;

/// a price shape in a few words: "$0.81 per unit", "volume tiers: up to 10,000 at $0.01, ..."
#[must_use]
pub fn price_words(p: &Price) -> String {
    match p {
        Price::Flat { amount } => format!("{} a period", fmt_cents(*amount)),
        Price::PerUnit { rate } => format!("{} each", fmt_rate(*rate)),
        Price::Package {
            size,
            amount,
            round_down,
        } => {
            format!(
                "{} per {}{}",
                fmt_cents(*amount),
                fmt_qty(*size),
                if *round_down {
                    " (full packs only)"
                } else {
                    " (each started pack)"
                }
            )
        }
        Price::Tiered { mode, tiers, .. } => {
            let kind = match mode {
                TierMode::Graduated => "graduated tiers",
                TierMode::Volume => "volume tiers",
                TierMode::Stair => "stair-step tiers",
            };
            let parts: Vec<String> = tiers
                .iter()
                .map(|t| {
                    let edge = t
                        .up_to
                        .map_or_else(|| "above".into(), |q| format!("up to {}", fmt_qty(q)));
                    let mut s = edge;
                    if t.rate.0 != 0 || t.flat == 0 {
                        let _ = write!(s, " at {}", fmt_rate(t.rate));
                    }
                    if t.flat != 0 {
                        let _ = write!(
                            s,
                            " {} {}",
                            if *mode == TierMode::Stair {
                                "for"
                            } else {
                                "plus"
                            },
                            fmt_cents(t.flat)
                        );
                    }
                    s
                })
                .collect();
            format!("{kind} ({})", parts.join(", "))
        }
    }
}

fn day_before(d: NaiveDate) -> NaiveDate {
    d.pred_opt().unwrap_or(d)
}

fn meter_words(m: &str) -> String {
    m.replace('_', " ")
}

/// one unit in plain words
#[must_use]
pub fn unit_words(u: &UnitDef) -> String {
    let about = if u.about.is_empty() {
        String::new()
    } else {
        format!(" ({})", u.about)
    };
    match &u.source {
        Source::Meter { meter } => format!("1 {} = 1 {} event{about}.", u.name, meter_words(meter)),
        Source::Derived {
            meter,
            per,
            rounding,
            tenants,
            decimals,
        } => {
            let exact = format!("billed on actual units, to {decimals} decimal places of a unit");
            let round = match rounding {
                UnitRounding::Exact => exact.as_str(),
                UnitRounding::Up => "every started unit counts",
                UnitRounding::Down => "only whole units count",
                UnitRounding::Nearest => "rounded to the nearest whole unit",
            };
            let agg = match tenants {
                TenantAggregation::RollUp => "counted across all tenants together",
                TenantAggregation::PerTenant => "counted and rounded per tenant, then added",
            };
            format!(
                "1 {} = {} {}{about}, {agg}, {round}.",
                u.name,
                Qty::try_units(*per).map_or_else(|_| per.to_string(), fmt_qty),
                meter_words(meter)
            )
        }
        Source::Seats { meter } => {
            let when = match u.over_time {
                OverTime::Max => "the highest count in the period",
                _ => "the count on the billing day",
            };
            format!(
                "{}s are read from {} ({when}){about}.",
                u.name,
                meter_words(meter)
            )
        }
        Source::ActiveTenants { meter } => format!(
            "{}s = tenants with any {} in the period{about}.",
            u.name,
            meter_words(meter)
        ),
        Source::Credits { burn } => {
            let parts: Vec<String> = burn
                .iter()
                .map(|(m, q)| format!("{} per {}", fmt_qty(*q), meter_words(m)))
                .collect();
            format!("{}s burned: {}{about}.", u.name, parts.join(", "))
        }
    }
}

fn charge_words(plan: &Plan, ch: &Charge) -> String {
    let unit = ch
        .unit
        .as_deref()
        .and_then(|u| plan.unit(u))
        .map(|u| u.name.clone());
    let mut s = match &unit {
        Some(n) => format!(
            "{}: {} per {n}",
            ch.label,
            price_words(&ch.price).trim_end_matches(" each")
        ),
        None => format!("{}: {}", ch.label, price_words(&ch.price)),
    };
    if let Price::Tiered {
        select_by: Some(sel),
        ..
    } = &ch.price
    {
        let n = plan
            .unit(sel)
            .map_or_else(|| sel.clone(), |u| format!("{}s", u.name));
        let _ = write!(s, ", the tier picked by the number of {n}");
    }
    if let Some(a) = &ch.included {
        let per = match a.per {
            AllowancePer::Period => "each period",
            AllowancePer::Year => "each contract year",
        };
        let times = a
            .times
            .as_deref()
            .and_then(|t| plan.unit(t))
            .map_or_else(String::new, |t| format!(" per {}", t.name));
        let _ = write!(s, ", {} included{times} {per}", fmt_qty(a.units));
    }
    if let Some(cap) = ch.cap {
        let _ = write!(s, ", capped at {} a period", fmt_cents(cap));
    }
    if ch.per_tenant {
        s.push_str(", billed per tenant");
    }
    s.push('.');
    s
}

fn window_words(w: &crate::contract::Window) -> String {
    // a window with a time of day starts or ends at that instant, so it reads as one
    let from = w.from.map(|f| match w.from_time {
        Some(t) => format!("from {f} at {t} UTC"),
        None => format!("from {f}"),
    });
    let until = w.until.map(|u| match w.until_time {
        Some(t) => format!("until {u} at {t} UTC"),
        None => match from {
            Some(_) => format!("to {}", day_before(u)),
            None => format!("until {}", day_before(u)),
        },
    });
    match (from, until) {
        (None, None) => "for the whole contract".into(),
        (Some(f), None) => f,
        (None, Some(u)) => u,
        (Some(f), Some(u)) => format!("{f} {u}"),
    }
}

/// the commit, credits, bands and tenants in plain words
fn block_words(c: &Contract) -> Vec<String> {
    let mut out = vec![];
    if let Some(m) = &c.minimum {
        let what = match m.counts {
            Counts::Usage => "of usage",
            Counts::All => "in all",
        };
        out.push(format!(
            "Minimum: at least {} {what} each billing period; a shortfall is billed as a top-up.",
            fmt_cents(m.per_period)
        ));
    }
    match &c.commit {
        None if c.minimum.is_none() => {
            out.push("No minimum: they pay only for what they use.".into());
        }
        None => {}
        Some(cm) => {
            let years: Vec<String> = cm
                .years
                .iter()
                .enumerate()
                .map(|(i, a)| format!("year {} {}", i + 1, fmt_cents(*a)))
                .collect();
            let counts = match cm.counts {
                Counts::Usage => "usage",
                Counts::All => "everything billed",
            };
            out.push(format!(
                "Annual commit ({}; later years keep the last amount). {counts} counts toward it, and a shortfall is billed as a true-up at the end of each contract year.",
                years.join(", ")
            ));
        }
    }
    if let Some(cr) = &c.credits {
        let roll = match cr.rollover {
            0 => "unused credits expire at period end".to_string(),
            1 => "unused credits roll over for 1 more period".to_string(),
            n => format!("unused credits roll over for {n} more periods"),
        };
        let max = cr.max_balance.map_or_else(String::new, |m| {
            format!(", at most {} held at once", fmt_qty(m))
        });
        out.push(format!(
            "Prepaid credits: {} units each period for {}, used first for {}; {roll}{max}. Usage past the credits is billed at the {} price.",
            fmt_qty(cr.grant),
            fmt_cents(cr.price),
            cr.charge,
            cr.charge
        ));
    }
    if let Some(b) = &c.bands {
        let name = c
            .list
            .unit(&b.unit)
            .map_or_else(|| b.unit.clone(), |u| u.name.clone());
        let edges: Vec<String> = b.edges.iter().map(|e| fmt_qty(*e)).collect();
        out.push(match &b.pricing {
            crate::contract::BandPricing::Illustrative => {
                format!("Illustrative tiers: {}+ {name}s a year. They are not a minimum commitment and do not change the price: the bill is the actual units.", edges.join(", "))
            }
            crate::contract::BandPricing::Priced { charge, rates } => {
                let r: Vec<String> = rates.iter().map(|x| fmt_rate(*x)).collect();
                format!(
                    "Priced tiers: {}+ {name}s a year, at {} per {name} for {charge}. The band the contract year reaches by a period's end sets that period's rate. They are not a minimum commitment.",
                    edges.join(", "),
                    r.join(", ")
                )
            }
        });
    }
    if let Some(a) = &c.account {
        let per_tenant = c.list.charges.iter().any(|ch| ch.per_tenant);
        out.push(format!(
            "{} embeds the product for {} tenants; usage is {}.",
            a.name,
            a.tenants.len(),
            if per_tenant {
                "billed per tenant"
            } else {
                "rolled up into one bill"
            }
        ));
    }
    out
}

/// a price book in plain words: its units, then each charge
#[must_use]
pub fn plan_words(plan: &Plan) -> Vec<String> {
    let mut out: Vec<String> = plan.units.iter().map(unit_words).collect();
    out.extend(
        plan.charges
            .iter()
            .map(|ch| format!("{}, {}", plan.name, charge_words(plan, ch))),
    );
    out
}

/// the contract's terms in plain words
#[must_use]
pub fn contract_words(c: &Contract) -> Vec<String> {
    let mut out = vec![];
    let term = match c.end {
        Some(e) => format!("from {} to {}", c.start, day_before(e)),
        None => format!("from {}, running until cancelled", c.start),
    };
    out.push(format!("{} is on {} {term}.", c.customer, c.list.name));
    if let Some(i) = c.initial_term_end {
        out.push(format!("The initial term ends on {}.", day_before(i)));
    }
    for u in &c.list.units {
        out.push(unit_words(u));
    }
    for ch in &c.list.charges {
        out.push(format!("List price, {}", charge_words(&c.list, ch)));
    }
    out.extend(c.overrides.iter().map(|o| override_words(c, o)));
    let every = match c.billing.every_months {
        1 => "monthly".to_string(),
        3 => "quarterly".to_string(),
        12 => "yearly".to_string(),
        n => format!("every {n} months"),
    };
    let anchor = match c.billing.anchor {
        Anchor::Calendar => "on calendar periods (from the 1st)",
        Anchor::Anniversary => "on periods from the contract's start day",
    };
    let fixed = match c.billing.fixed_fees {
        Timing::Advance => "fixed fees in advance",
        Timing::Arrears => "fixed fees in arrears",
    };
    let has_fixed = c.list.charges.iter().any(|ch| c.list.is_fixed(ch)) || c.credits.is_some();
    out.push(if has_fixed {
        format!("Billed {every} {anchor}: {fixed}, usage in arrears on actual usage at period end.")
    } else {
        format!("Billed {every} {anchor}, in arrears, on actual usage at period end.")
    });
    match c.billing.proration {
        None => {}
        Some(crate::contract::Proration::CreateProrations) => out.push(
            "When a usage price changes mid-period, usage before the change is billed at the old price and usage after it at the new one; a last-value count bills the last value reported in each price segment, and 0 for a segment with none (Stripe proration_behavior create_prorations).".to_string(),
        ),
        Some(crate::contract::Proration::NewPriceOnly) => out.push(
            "When a usage price changes mid-period, only usage after the change is billed, at the new price (Stripe proration_behavior none, or classic billing).".to_string(),
        ),
    }
    out.extend(block_words(c));
    out
}

fn override_words(c: &Contract, o: &Override) -> String {
    let w = window_words(o.window());
    let after = |ch: &str| {
        if o.window().until.is_some() {
            c.list.charge(ch).map_or_else(String::new, |x| {
                format!(
                    " After that the list price applies ({}).",
                    price_words(&x.price)
                )
            })
        } else {
            String::new()
        }
    };
    match o {
        Override::Discount { charge, bps, .. } => {
            let pct = format!("{}%", fmt_qty(Qty(i64::from(*bps) * 10_000)));
            match charge.as_deref() {
                Some(ch) => {
                    let list = c.list.charge(ch).map(|x| &x.price);
                    let now = list
                        .map(|p| price_words(&p.less_bps(*bps)))
                        .unwrap_or_default();
                    let was = list.map(price_words).unwrap_or_default();
                    format!(
                        "Contract price for {ch}: {now}, which is {pct} off the {was} list price, {w}.{}",
                        after(ch)
                    )
                }
                None => format!("{pct} off every charge, {w}."),
            }
        }
        Override::Rate { charge, rate, .. } => format!(
            "Contract rate for {charge}: {} each, {w}.{}",
            fmt_rate(*rate),
            after(charge)
        ),
        Override::Price { charge, price, .. } => format!(
            "Custom price for {charge}, agreed for this contract: {}, {w}.{}",
            price_words(price),
            after(charge)
        ),
        Override::Amount { charge, amount, .. } => format!(
            "Contract amount for {charge}: {} a period, {w}.{}",
            fmt_cents(*amount),
            after(charge)
        ),
    }
}

/// a statement's invoices in plain words
#[must_use]
pub fn statement_words(s: &Statement) -> Vec<String> {
    let mut out = vec![];
    for inv in &s.invoices {
        let mut lines: Vec<String> = inv
            .lines
            .iter()
            .map(|l| {
                let who = l
                    .tenant
                    .as_deref()
                    .map_or_else(String::new, |t| format!(" (tenant {t})"));
                format!(
                    "{}{who}, {} to {}: {}",
                    l.label,
                    l.start,
                    day_before(l.end),
                    l.how
                )
            })
            .collect();
        lines.extend(
            inv.notes
                .iter()
                .map(|n| n.trim_end_matches('.').to_string()),
        );
        out.push(format!(
            "Invoice of {}: {}. Total {}.",
            inv.issued_on,
            lines.join("; "),
            fmt_cents(inv.total)
        ));
    }
    out.push(format!("All invoices: {}.", fmt_cents(s.total)));
    out
}

/// the contract in plain words, then what it bills for this customer's usage up to `to`
///
/// # Errors
/// as [`statement`]
#[tracing::instrument(level = "debug", skip_all, fields(contract = %c.id, to = %to))]
pub fn explain(c: &Contract, usage: &[Usage], to: NaiveDate) -> Result<Vec<String>, Error> {
    let mut out = contract_words(c);
    out.extend(statement_words(&statement(c, usage, to)?));
    Ok(out)
}
