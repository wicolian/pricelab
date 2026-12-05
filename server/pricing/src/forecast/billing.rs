//! Invoice scenarios, contract changes, and spend signals from engine lines.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, Months, NaiveDate};

use crate::{
    Cents, Contract, Line, LineKind, Override, Price, Qty, Statement, Timing,
    bill::{commit_limit, counts_for_commit},
    money::{fmt_cents, fmt_qty, sum},
    price::tier_for,
};

use super::{
    CommitForecast, Error, Evidence, EvidenceKind, Input, Overage, Projection, Range, ReasonKind,
    Signals, date_error, ledgers, units_in_use,
};

type Span = (NaiveDate, NaiveDate);

fn billable_lines<'a>(
    statement: &'a Statement,
    contract: &Contract,
    (from, to): Span,
) -> impl Iterator<Item = &'a Line> {
    let advance = contract.billing.fixed_fees == Timing::Advance;
    statement.invoices.iter().flat_map(move |invoice| {
        invoice.lines.iter().filter(move |line| {
            let issue = invoice.issued_on;
            if advance && matches!(line.kind, LineKind::Fixed | LineKind::Credits) {
                issue >= from && issue < to
            } else {
                // Usage and arrears on the closing boundary belong to the month that closed.
                issue > from && issue <= to
            }
        })
    })
}

fn amount(statement: &Statement, contract: &Contract, month: Span) -> Result<Cents, Error> {
    Ok(sum(
        billable_lines(statement, contract, month).map(|l| l.amount)
    )?)
}

/// Returns the first billing window relevant to a bill line in the target month,
/// and the cutoff needed to issue all its lines, including fixed fees in advance.
fn billing_window(c: &Contract, month: Span) -> Result<Span, Error> {
    let mut first = None;
    for period in 0..=2_400 {
        let from = c.boundary(period)?.max(c.start);
        let nominal_close = c.boundary(period + 1)?;
        let close = c.end.map_or(nominal_close, |end| end.min(nominal_close));
        if from >= month.1 || c.end.is_some_and(|end| from >= end) {
            return Ok((first.unwrap_or(from), month.1));
        }
        if close > month.0 {
            first.get_or_insert(from);
            if close >= month.1 {
                return Ok((first.unwrap_or(from), close));
            }
        }
    }
    Err(crate::Error::Invalid("more than 200 years of periods".into()).into())
}

fn require_history(
    input: &Input<'_>,
    projections: &[Projection],
    earliest_period: NaiveDate,
    month: Span,
) -> Result<(), Error> {
    if projections.is_empty() || input.contract.end.is_some_and(|d| d <= month.0) {
        return Ok(());
    }
    let c = input.contract;
    let year = c.year_of(earliest_period)?;
    let year_start = c.year_start(year)?;
    let year_end = c.year_start(year + 1)?;
    let year_end = c.end.map_or(year_end, |end| end.min(year_end));
    let year_allowance = c.list.charges.iter().any(|ch| {
        ch.included
            .as_ref()
            .is_some_and(|a| a.per == crate::AllowancePer::Year)
    });
    let priced_bands = c
        .bands
        .as_ref()
        .is_some_and(|b| matches!(b.pricing, crate::BandPricing::Priced { .. }));
    let trueup = c.commit.is_some() && year_end > month.0 && year_end <= month.1;
    let mut required = if year_allowance || priced_bands || trueup {
        year_start
    } else {
        earliest_period
    };
    if c.credits
        .as_ref()
        .is_some_and(|credits| credits.rollover > 0)
    {
        // Earlier grants may affect which grants were used, even if the earlier
        // grants themselves have expired by this period.
        required = c.start;
    }
    if required >= input.as_of {
        return Ok(());
    }
    let history_covers = input.months.first().is_some_and(|m| m.from <= required)
        && input
            .months
            .iter()
            .filter(|m| m.to > required)
            .all(|m| projections.iter().all(|p| m.usage.contains_key(&p.key)));
    if history_covers {
        Ok(())
    } else {
        Err(Error::HistoryCoverage)
    }
}

fn date_reasons(
    input: &Input<'_>,
    month: Span,
    mid_usage: &[crate::Usage],
    cutoff: NaiveDate,
    mid_bill: Cents,
    signals: &mut Signals,
) -> Result<(), Error> {
    for (i, rule) in input.contract.overrides.iter().enumerate() {
        let source = format!("overrides/{i}");
        if let Override::Discount { window, bps, .. } = rule
            && let Some(day) = window.until.filter(|day| *day >= month.0 && *day < month.1)
        {
            let mut continued = input.contract.clone();
            if let Override::Discount { window, .. } = &mut continued.overrides[i] {
                window.until = None;
                window.until_time = None;
            }
            let kept = crate::statement(&continued, mid_usage, cutoff)?;
            let delta = mid_bill
                .checked_sub(amount(&kept, &continued, month)?)
                .ok_or(crate::Error::Overflow)?;
            let term = if input.contract.initial_term_end == Some(day) {
                "Initial-term discount"
            } else {
                "Discount"
            };
            let impact = if delta > 0 {
                format!(
                    " The projected bill rises by {}.",
                    money(input.contract, delta)
                )
            } else {
                String::new()
            };
            signals.explain(
                ReasonKind::DiscountEnd,
                format!("{term} ends on {day}.{impact}"),
                vec![input.clause(
                    &source,
                    &format!("Discount of {bps} basis points ends on {day}"),
                    Some(delta),
                )],
            );
        } else if !matches!(rule, Override::Discount { .. })
            && let Some(day) = rule
                .window()
                .from
                .filter(|day| *day >= month.0 && *day < month.1)
        {
            let charge = rule.charge().unwrap_or_default();
            signals.explain(
                ReasonKind::Ramp,
                format!("A scheduled price step for {charge} starts on {day}."),
                vec![input.clause(
                    &source,
                    &format!("Price step for {charge} starts on {day}"),
                    None,
                )],
            );
        }
    }
    if let Some(commit) = &input.contract.commit {
        let c = input.contract;
        let year = c.year_of(month.0)?;
        let year = if c.year_start(year)? < month.0 {
            year + 1
        } else {
            year
        };
        let day = c.year_start(year)?;
        if year > 1 && day >= month.0 && day < month.1 && c.end.is_none_or(|end| day < end) {
            let previous = input.contract.year_start(year.saturating_sub(1))?;
            let previous_end = day;
            let current_end = input.contract.year_start(year + 1)?;
            let old = commit_limit(
                input.contract,
                commit,
                year.saturating_sub(1),
                previous,
                previous_end,
                previous_end,
            )?;
            let new = commit_limit(input.contract, commit, year, day, current_end, current_end)?;
            if old != new {
                signals.explain(
                    ReasonKind::Ramp,
                    format!("The annual commit changes to {} on {day}.", money(c, new)),
                    vec![input.clause("commit", "Scheduled annual commit", Some(new))],
                );
            }
        }
    }
    Ok(())
}

fn money(contract: &Contract, cents: Cents) -> String {
    if contract.list.currency.eq_ignore_ascii_case("usd") {
        fmt_cents(cents)
    } else {
        format!("{cents} minor units of {}", contract.list.currency)
    }
}

fn overage_lines<'a>(
    c: &'a Contract,
    statement: &'a Statement,
    month: Span,
) -> impl Iterator<Item = &'a Line> {
    billable_lines(statement, c, month).filter(|line| {
        c.list.charge(&line.charge).is_some_and(|charge| {
            (charge.included.is_some()
                || c.credits.as_ref().is_some_and(|cr| cr.charge == charge.id))
                && matches!(line.kind, LineKind::Usage | LineKind::Cap)
        })
    })
}

fn projected_line(c: &Contract, line: &Line, scenario: &str) -> Evidence {
    let kind = if line.kind == LineKind::Cap {
        "cap"
    } else {
        "usage"
    };
    Evidence {
        kind: EvidenceKind::InvoiceLine,
        source: "pricing_engine".into(),
        id: format!(
            "{}/{scenario}/{}/{}/{kind}/{}/{}",
            c.id,
            line.charge,
            line.tenant.as_deref().unwrap_or_default(),
            line.start,
            line.end,
        ),
        label: format!(
            "Projected {scenario} usage scenario, {}: {}",
            line.label, line.how
        ),
        amount_cents: Some(line.amount),
    }
}

fn overage(
    input: &Input<'_>,
    statements: &[Statement; 3],
    month: Span,
    signals: &mut Signals,
) -> Result<(), Error> {
    let [low, mid, high] = statements;
    let c = input.contract;
    let amount = |statement| sum(overage_lines(c, statement, month).map(|line| line.amount));
    let cents = Range::scenario(amount(low)?, amount(mid)?, amount(high)?);
    if cents.high > 0 {
        let mut evidence: Vec<_> = input
            .contract
            .list
            .charges
            .iter()
            .filter(|ch| {
                ch.included.is_some()
                    || input
                        .contract
                        .credits
                        .as_ref()
                        .is_some_and(|cr| cr.charge == ch.id)
            })
            .flat_map(|ch| {
                let mut evidence = vec![input.clause(
                    &format!("charges/{}", ch.id),
                    &format!("Included usage or prepaid credits for {}", ch.label),
                    None,
                )];
                if let Some(unit) = ch.unit.as_deref().and_then(|u| input.contract.list.unit(u)) {
                    for meter in unit.meters() {
                        for key in usage_keys(input, meter) {
                            evidence.extend(input.usage_evidence(key));
                        }
                    }
                }
                evidence
            })
            .collect();
        for (scenario, statement) in [("middle", mid), ("high", high)] {
            evidence.extend(
                overage_lines(c, statement, month)
                    .filter(|line| line.amount != 0)
                    .map(|line| projected_line(c, line, scenario)),
            );
        }
        signals.explain(ReasonKind::Overage, format!(
            "Usage may exceed included units or prepaid credits. The projected overage is {} and can reach {}.",
            money(input.contract, cents.mid), money(input.contract, cents.high),
        ), evidence);
        signals.overage = Some(Overage { cents });
    }
    Ok(())
}

fn usage_keys<'a>(input: &'a Input<'_>, meter: &str) -> BTreeSet<&'a super::MeterKey> {
    input
        .recent()
        .iter()
        .flat_map(|m| m.usage.keys())
        .filter(|(name, _)| name == meter)
        .collect()
}

fn tier_of(
    c: &Contract,
    statement: &Statement,
    month: Span,
) -> Result<BTreeMap<String, (usize, Qty)>, Error> {
    let mut grouped = BTreeMap::<(&str, Option<&str>), Vec<&Line>>::new();
    for line in billable_lines(statement, c, month).filter(|l| l.kind == LineKind::Usage) {
        grouped
            .entry((&line.charge, line.tenant.as_deref()))
            .or_default()
            .push(line);
    }
    let mut reached = BTreeMap::new();
    for ((charge, tenant), lines) in grouped {
        let Some(first) = lines.first() else { continue };
        let Price::Tiered {
            tiers,
            select_by: None,
            ..
        } = c.price_on(charge, first.start)?
        else {
            continue;
        };
        let mut stable = true;
        for line in &lines {
            match c.price_on(charge, line.start)? {
                Price::Tiered {
                    tiers: later,
                    select_by: None,
                    ..
                } if later
                    .iter()
                    .map(|t| t.up_to)
                    .eq(tiers.iter().map(|t| t.up_to)) => {}
                _ => stable = false,
            }
        }
        if !stable {
            continue;
        }
        let quantity = Qty(sum(lines.iter().map(|l| l.quantity.0))?);
        if let Some(tier) = tier_for(&tiers, quantity)
            && let Some(i) = tiers.iter().position(|t| std::ptr::eq(t, tier))
            && let Some(edge) = i.checked_sub(1).and_then(|i| tiers[i].up_to)
        {
            reached.insert(
                tenant.map_or_else(|| charge.into(), |t| format!("{charge} for {t}")),
                (i + 1, edge),
            );
        }
    }
    Ok(reached)
}

fn tier_reasons(
    input: &Input<'_>,
    statements: &[Statement; 3],
    month: Span,
    signals: &mut Signals,
) -> Result<(), Error> {
    if input.contract.billing.proration.is_some() {
        return Ok(());
    }
    let [low, mid, high] = statements;
    let lo = tier_of(input.contract, low, month)?;
    let last_full_end = input.as_of.with_day(1).ok_or_else(date_error)?;
    let last_full_start = last_full_end
        .checked_sub_months(Months::new(1))
        .ok_or_else(date_error)?;
    let previous = if input
        .months
        .first()
        .is_some_and(|m| m.from <= last_full_start)
        && input.contract.start <= last_full_start
    {
        Some(tier_of(
            input.contract,
            mid,
            (last_full_start, last_full_end),
        )?)
    } else {
        None
    };
    let hi = tier_of(input.contract, high, month)?;
    let median = tier_of(input.contract, mid, month)?;
    for (charge, (tier, edge)) in hi
        .iter()
        .chain(median.iter().filter(|(ch, _)| !hi.contains_key(*ch)))
    {
        let crosses_range = lo.get(charge).is_none_or(|(n, _)| n < tier);
        let crosses_previous = previous
            .as_ref()
            .is_some_and(|prior| prior.get(charge).is_none_or(|(n, _)| n < tier));
        if !crosses_range && !crosses_previous {
            continue;
        }
        let verb = if median.get(charge).is_some_and(|(n, _)| n >= tier) {
            "is projected to reach"
        } else {
            "can reach"
        };
        let message = format!(
            "{charge} {verb} tier {tier} above {} billed units.",
            fmt_qty(*edge)
        );
        let mut evidence = vec![input.clause("tiers", &message, None)];
        for meter in input
            .contract
            .list
            .units
            .iter()
            .flat_map(crate::UnitDef::meters)
        {
            for key in usage_keys(input, meter) {
                evidence.extend(input.usage_evidence(key));
            }
        }
        signals.explain(ReasonKind::Tier, message, evidence);
    }
    Ok(())
}

fn spend(lines: &[&Line], before: NaiveDate) -> Result<Cents, Error> {
    let cents: i128 = lines
        .iter()
        .map(|line| {
            let total = i128::from(line.amount);
            if before <= line.start {
                0
            } else if before >= line.end || matches!(line.kind, LineKind::Fixed | LineKind::Credits)
            {
                total
            } else {
                total * i128::from((before - line.start).num_days())
                    / i128::from((line.end - line.start).num_days())
            }
        })
        .sum();
    i64::try_from(cents).map_err(|_| crate::Error::Overflow.into())
}

fn commit_signal(
    input: &Input<'_>,
    mid: &Statement,
    month: Span,
    signals: &mut Signals,
) -> Result<(), Error> {
    let c = input.contract;
    let Some(commit) = &c.commit else {
        return Ok(());
    };
    let from = input.as_of.max(c.start);
    if from >= month.1 || c.end.is_some_and(|d| d <= from) {
        return Ok(());
    }
    let year = c.year_of(from)?;
    let year_start = c.year_start(year)?;
    let nominal_end = c.year_start(year + 1)?;
    let end = c.end.map_or(nominal_end, |e| e.min(nominal_end));
    let target = commit_limit(c, commit, year, year_start, end, nominal_end)?;
    if target <= 0 {
        return Ok(());
    }
    let mut evidence = vec![input.clause("commit", "Annual minimum spend", Some(target))];
    let meters: BTreeSet<_> = units_in_use(c)
        .into_iter()
        .flat_map(crate::UnitDef::meters)
        .collect();
    if !meters.is_empty()
        && year_start < from
        && (input.months.first().is_none_or(|m| m.from > year_start)
            || input.months.iter().filter(|m| m.to > year_start).any(|m| {
                meters
                    .iter()
                    .any(|meter| !m.usage.keys().any(|(name, _)| name == meter))
            }))
    {
        signals.explain(ReasonKind::Commit, "The available history starts after this commit year began. The burn-down date is unknown.", evidence);
        return Ok(());
    }
    let lines: Vec<_> = mid
        .invoices
        .iter()
        .flat_map(|i| &i.lines)
        .filter(|line| {
            counts_for_commit(commit.counts, line.kind)
                && line.start >= year_start
                && line.start < end
        })
        .collect();
    let spent = spend(&lines, from)?.max(0);
    let burned_bps = u16::try_from((i128::from(spent) * 10_000 / i128::from(target)).min(10_000))
        .map_err(|_| crate::Error::Overflow)?;
    let mut runs_out_on = None;
    if spent < target {
        let mut day = from;
        while day < end.min(month.1) {
            let tomorrow = day.succ_opt().ok_or_else(date_error)?;
            if spend(&lines, tomorrow)? >= target {
                runs_out_on = Some(day);
                break;
            }
            day = tomorrow;
        }
    }
    let ends = if let Some(day) = runs_out_on {
        format!(
            " It is projected to run out on {day}, spreading projected usage charges over their service days."
        )
    } else if spent >= target {
        " It has already been met.".into()
    } else {
        " Projected spend stays below the commit through the forecast month or term end.".into()
    };
    evidence.extend(input.invoice_evidence());
    for meter in c.list.units.iter().flat_map(crate::UnitDef::meters) {
        for key in usage_keys(input, meter) {
            evidence.extend(input.usage_evidence(key));
        }
    }
    signals.explain(
        ReasonKind::Commit,
        format!("Commit {}% burned.{ends}", burned_bps / 100),
        evidence,
    );
    signals.commit = Some(CommitForecast {
        target_cents: target,
        spent_cents: spent,
        burned_bps,
        runs_out_on,
    });
    Ok(())
}

pub(super) fn price(
    input: &Input<'_>,
    month: Span,
    projections: &[Projection],
    signals: &mut Signals,
) -> Result<Range, Error> {
    let c = input.contract;
    let (earliest, cutoff) = billing_window(c, month)?;
    require_history(input, projections, earliest, month)?;
    let [low, mid, high] = ledgers(input, projections, cutoff)?;
    let statements = [
        crate::statement(c, &low, cutoff)?,
        crate::statement(c, &mid, cutoff)?,
        crate::statement(c, &high, cutoff)?,
    ];
    let bill = Range::scenario(
        amount(&statements[0], c, month)?,
        amount(&statements[1], c, month)?,
        amount(&statements[2], c, month)?,
    );
    date_reasons(input, month, &mid, cutoff, bill.mid, signals)?;
    overage(input, &statements, month, signals)?;
    tier_reasons(input, &statements, month, signals)?;
    commit_signal(input, &statements[1], month, signals)?;
    Ok(bill)
}
