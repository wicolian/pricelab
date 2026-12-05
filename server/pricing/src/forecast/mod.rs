//! Explainable next-month forecasts. Inputs are workspace-scoped by the caller.
#![forbid(unsafe_code)]

mod billing;
pub mod finding_parts;
mod trend;

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, Months, NaiveDate};
use serde::Serialize;
use thiserror::Error;
use utoipa::ToSchema;

use crate::{Cents, Contract, OverTime, Usage};

use self::finding_parts::FindingParts;

#[derive(Debug, Error)]
pub enum Error {
    #[error("History must contain ordered, consecutive monthly windows through the snapshot date")]
    History,
    #[error("No monthly observations for meter {0}")]
    MissingMeter(String),
    #[error("The stored usage does not cover the earlier billing terms for this forecast")]
    HistoryCoverage,
    #[error("The approved contract needs usage at a level the monthly history cannot supply: {0}")]
    UsageDetail(String),
    #[error("The pricing engine could not price this forecast: {0}")]
    Engine(#[from] crate::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct Range {
    pub low: i64,
    pub mid: i64,
    pub high: i64,
}

impl Range {
    fn scenario(low_usage: i64, mid_usage: i64, high_usage: i64) -> Self {
        // Volume prices, caps, and credits can make the price nonmonotonic.
        Self {
            low: low_usage.min(mid_usage).min(high_usage),
            mid: mid_usage,
            high: low_usage.max(mid_usage).max(high_usage),
        }
    }

    fn cents(&self) -> Self {
        let cents = |x| x / 10_000 + i64::from(x % 10_000 >= 5_000);
        Self {
            low: cents(self.low),
            mid: cents(self.mid),
            high: cents(self.high),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Med,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    ContractClause,
    InvoiceLine,
    UsageLine,
    CostLine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub source: String,
    pub id: String,
    pub label: String,
    pub amount_cents: Option<Cents>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasonKind {
    Trend,
    SparseHistory,
    CostCoverage,
    Assumption,
    DiscountEnd,
    Ramp,
    Tier,
    Commit,
    Overage,
    MarginTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Reason {
    pub kind: ReasonKind,
    pub message: String,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MeterForecast {
    pub meter: String,
    pub tenant: Option<String>,
    pub units: Range,
    pub months: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CommitForecast {
    pub target_cents: Cents,
    pub spent_cents: Cents,
    pub burned_bps: u16,
    #[schema(value_type = Option<String>, format = Date)]
    pub runs_out_on: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Overage {
    pub cents: Range,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Forecast {
    #[schema(value_type = String, format = Date)]
    pub from: NaiveDate,
    /// Exclusive end of the forecast month.
    #[schema(value_type = String, format = Date)]
    pub to: NaiveDate,
    /// Currency of the engine-priced bill.
    pub currency: String,
    /// Always `pricelab` for this engine estimate.
    pub priced_by: &'static str,
    #[schema(value_type = String, format = Date)]
    pub as_of: NaiveDate,
    pub contract_id: String,
    /// From the number of observed months, the spread around the trend, and cost coverage.
    pub confidence: Confidence,
    /// Fixed fees opened in the month plus usage and arrears closed in the month.
    pub bill_cents: Range,
    /// USD. Absent when no cost was observed.
    pub cost_cents: Option<Range>,
    pub cost_months: usize,
    pub margin_target_bps: u16,
    pub usage: Vec<MeterForecast>,
    pub commit: Option<CommitForecast>,
    pub overage: Option<Overage>,
    pub reasons: Vec<Reason>,
    pub finding: Option<FindingParts>,
}

/// One observed month. Meter keys are (raw meter, tenant); an empty tenant
/// means the customer-level total. Omitted keys and absent cost are unknown.
pub struct Month {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub usage: BTreeMap<(String, String), i64>,
    pub cost_micros: Option<i64>,
    pub cost_estimated: bool,
    pub invoice_ids: Vec<String>,
}

pub struct Input<'a> {
    pub as_of: NaiveDate,
    pub customer_id: &'a str,
    pub contract: &'a Contract,
    pub months: &'a [Month],
    pub target_bps: u16,
}

struct Signals {
    reasons: Vec<Reason>,
    commit: Option<CommitForecast>,
    overage: Option<Overage>,
}

impl Signals {
    fn explain(&mut self, kind: ReasonKind, message: impl Into<String>, evidence: Vec<Evidence>) {
        self.reasons.push(Reason {
            kind,
            message: message.into(),
            evidence,
        });
    }
}

fn date_error() -> Error {
    crate::Error::Date.into()
}

/// The next full calendar month after the snapshot's as-of date, in UTC.
///
/// # Errors
/// Returns a date error outside the representable calendar.
pub fn next_month(as_of: NaiveDate) -> Result<(NaiveDate, NaiveDate), Error> {
    let from = as_of.with_day(1).ok_or_else(date_error)?;
    let one = Months::new(1);
    let next = from.checked_add_months(one).ok_or_else(date_error)?;
    Ok((next, next.checked_add_months(one).ok_or_else(date_error)?))
}

impl Input<'_> {
    fn evidence(
        &self,
        month: &Month,
        kind: EvidenceKind,
        label: &str,
        amount: Option<Cents>,
    ) -> Evidence {
        Evidence {
            kind,
            source: "billing_snapshot".into(),
            id: format!("{}/{}/{}/{label}", self.customer_id, month.from, month.to),
            label: format!("{label}, {} to {}", month.from, month.to),
            amount_cents: amount,
        }
    }

    fn usage_evidence(&self, key: &(String, String)) -> Vec<Evidence> {
        self.recent()
            .iter()
            .filter_map(|m| {
                let quantity = m.usage.get(key)?;
                let (meter, tenant) = key;
                let row = if tenant.is_empty() {
                    meter.clone()
                } else {
                    format!("{meter} for {tenant}")
                };
                let mut evidence = self.evidence(m, EvidenceKind::UsageLine, &row, None);
                evidence.label = format!("{quantity} units on {}", evidence.label);
                Some(evidence)
            })
            .collect()
    }

    fn recent(&self) -> &[Month] {
        let eligible = self
            .months
            .partition_point(|m| m.from < self.contract.start);
        &self.months[eligible.max(self.months.len().saturating_sub(trend::MAX_MONTHS))..]
    }

    fn clause(&self, id: &str, label: &str, amount_cents: Option<Cents>) -> Evidence {
        Evidence {
            kind: EvidenceKind::ContractClause,
            source: "approved_contract".into(),
            id: format!("{}/{id}", self.contract.id),
            label: label.into(),
            amount_cents,
        }
    }

    fn invoice_evidence(&self) -> Vec<Evidence> {
        let mut ids = BTreeSet::new();
        self.recent()
            .iter()
            .flat_map(|m| &m.invoice_ids)
            .filter_map(|id| {
                ids.insert(id).then(|| Evidence {
                    kind: EvidenceKind::InvoiceLine,
                    source: "billing_snapshot".into(),
                    id: id.clone(),
                    label: format!("Observed invoice {id}"),
                    amount_cents: None,
                })
            })
            .collect()
    }
}

fn validate(input: &Input<'_>) -> Result<(), Error> {
    input.contract.validate()?;
    if input.target_bps > 10_000
        || input.months.last().is_some_and(|m| m.to != input.as_of)
        || input
            .months
            .windows(2)
            .any(|pair| pair[0].to != pair[1].from)
        || input.months.iter().any(|m| {
            !(28..=31).contains(&(m.to - m.from).num_days())
                || m.cost_micros.is_some_and(|c| c < 0)
                || m.usage.values().any(|q| *q < 0)
        })
    {
        return Err(Error::History);
    }
    Ok(())
}

type MeterKey = (String, String);

struct Projection {
    key: MeterKey,
    aggregation: OverTime,
    fit: trend::Fit,
}

impl Projection {
    fn row(&self) -> MeterForecast {
        MeterForecast {
            meter: self.key.0.clone(),
            tenant: (!self.key.1.is_empty()).then(|| self.key.1.clone()),
            units: self.fit.range.clone(),
            months: self.fit.months,
        }
    }
}

/// Units read by the engine for this contract, including allowance and tier selectors.
pub fn units_in_use(contract: &Contract) -> Vec<&crate::UnitDef> {
    fn selector(price: &crate::Price) -> Option<&str> {
        if let crate::Price::Tiered { select_by, .. } = price {
            select_by.as_deref()
        } else {
            None
        }
    }
    let mut ids = BTreeSet::new();
    for charge in &contract.list.charges {
        ids.extend(charge.unit.as_deref());
        ids.extend(selector(&charge.price));
        ids.extend(charge.included.as_ref().and_then(|a| a.times.as_deref()));
    }
    for rule in &contract.overrides {
        if let crate::Override::Price { price, .. } = rule {
            ids.extend(selector(price));
        }
    }
    ids.extend(contract.bands.as_ref().map(|band| band.unit.as_str()));
    contract
        .list
        .units
        .iter()
        .filter(|unit| ids.contains(unit.id.as_str()))
        .collect()
}

fn project_usage(input: &Input<'_>, signals: &mut Signals) -> Result<Vec<Projection>, Error> {
    let mut meters = BTreeMap::new();
    for unit in units_in_use(input.contract) {
        for meter in unit.meters() {
            if let Some(previous) = meters.insert(meter, unit.over_time)
                && (previous == OverTime::Sum) != (unit.over_time == OverTime::Sum)
            {
                return Err(Error::UsageDetail(meter.into()));
            }
        }
    }
    let recent = input.recent();
    let mut forecasts = Vec::new();
    for (meter, aggregation) in meters {
        let keys: BTreeSet<_> = recent
            .iter()
            .flat_map(|m| m.usage.keys())
            .filter(|(raw, _)| raw == meter)
            .collect();
        if keys.is_empty() {
            return Err(Error::MissingMeter(meter.into()));
        }
        for key in keys {
            let samples: Vec<_> = recent.iter().map(|m| m.usage.get(key).copied()).collect();
            let last = samples
                .iter()
                .rev()
                .find_map(|s| *s)
                .ok_or_else(|| Error::MissingMeter(meter.into()))?;
            let fit =
                trend::fit(&samples, 1, 1).ok_or_else(|| Error::MissingMeter(meter.into()))?;
            let (kind, message) = if fit.months < 3 {
                (
                    ReasonKind::SparseHistory,
                    format!(
                        "Only {} months of usage on {meter}. The range is wide.",
                        fit.months
                    ),
                )
            } else {
                (
                    ReasonKind::Trend,
                    format!(
                        "Usage on {meter} is {} (last {} observed months).",
                        fit.trend_words(last),
                        fit.months
                    ),
                )
            };
            signals.explain(kind, message, input.usage_evidence(key));
            forecasts.push(Projection {
                key: key.clone(),
                aggregation,
                fit,
            });
        }
    }
    Ok(forecasts)
}

fn project_cost(input: &Input<'_>, signals: &mut Signals) -> (Option<Range>, usize, Confidence) {
    let recent = input.recent();
    let evidence = recent
        .iter()
        .filter_map(|month| {
            let micros = month.cost_micros?;
            let label = if month.cost_estimated {
                "Estimated cost"
            } else {
                "Observed cost"
            };
            let cents = Range {
                low: micros,
                mid: micros,
                high: micros,
            }
            .cents()
            .mid;
            Some(input.evidence(month, EvidenceKind::CostLine, label, Some(cents)))
        })
        .collect();
    let samples: Vec<_> = recent.iter().map(|m| m.cost_micros).collect();
    let Some(fit) = trend::fit(&samples, 1, 10_000) else {
        signals.explain(
            ReasonKind::CostCoverage,
            "No recorded or estimated cost in the recent history. Cost and margin are unknown.",
            vec![],
        );
        return (None, 0, Confidence::Low);
    };
    let mut confidence = fit.confidence;
    let (kind, message) = if fit.months < 3 {
        (
            ReasonKind::SparseHistory,
            format!(
                "Only {} months of cost history. The range is wide.",
                fit.months
            ),
        )
    } else {
        (
            ReasonKind::Trend,
            format!(
                "Cost is {} (last {} observed months).",
                fit.trend_words(samples.iter().rev().find_map(|s| *s).unwrap_or(0)),
                fit.months
            ),
        )
    };
    signals.explain(kind, message, evidence);
    if recent.iter().any(|m| m.cost_estimated) {
        confidence = confidence.min(Confidence::Med);
        signals.explain(
            ReasonKind::CostCoverage,
            "Some cost observations are estimates from saved unit costs.",
            vec![],
        );
    }
    (Some(fit.range.cents()), fit.months, confidence)
}

fn day_values(
    rows: &mut Vec<Usage>,
    key: &MeterKey,
    value: i64,
    aggregation: OverTime,
    span: (NaiveDate, NaiveDate),
    clip: (NaiveDate, NaiveDate),
) -> Result<(), Error> {
    let (from, to) = span;
    let (start, end) = clip;
    let span_days = i128::from((to - from).num_days());
    let mut day = start.max(from);
    while day < end.min(to) {
        let offset = i128::from((day - from).num_days());
        let value = i128::from(value);
        let quantity = if aggregation == OverTime::Sum {
            value * (offset + 1) / span_days - value * offset / span_days
        } else {
            value
        };
        // Zero gauge records still matter: they can be the last reading in a period.
        if quantity != 0 || aggregation != OverTime::Sum {
            rows.push(Usage {
                day,
                time: None,
                meter: key.0.clone(),
                tenant: key.1.clone(),
                quantity: i64::try_from(quantity).map_err(|_| crate::Error::Overflow)?,
            });
        }
        day = day.succ_opt().ok_or_else(date_error)?;
    }
    Ok(())
}

fn ledgers(
    input: &Input<'_>,
    projections: &[Projection],
    cutoff: NaiveDate,
) -> Result<[Vec<Usage>; 3], Error> {
    let mut actual = Vec::new();
    for month in input.months {
        for p in projections {
            if let Some(value) = month.usage.get(&p.key) {
                day_values(
                    &mut actual,
                    &p.key,
                    *value,
                    p.aggregation,
                    (month.from, month.to),
                    (input.contract.start, cutoff),
                )?;
            }
        }
    }
    let mut rows = [actual.clone(), actual.clone(), actual];
    let mut cursor = input.as_of.with_day(1).ok_or_else(date_error)?;
    let start = input.as_of.max(input.contract.start);
    while cursor < cutoff {
        let end = cursor
            .checked_add_months(Months::new(1))
            .ok_or_else(date_error)?;
        for p in projections {
            let Range { low, mid, high } = p.fit.range;
            for (ledger, quantity) in rows.iter_mut().zip([low, mid, high]) {
                day_values(
                    ledger,
                    &p.key,
                    quantity,
                    p.aggregation,
                    (cursor, end),
                    (start, cutoff),
                )?;
            }
        }
        cursor = end;
    }
    Ok(rows)
}

/// Price the low, middle, and high usage scenarios with the approved contract.
///
/// # Errors
/// Returns a typed error for unusable history, missing usage detail, or invalid
/// pricing inputs. A forecast never fills in a missing cost series with zero.
#[tracing::instrument(level = "debug", skip_all, fields(as_of = %input.as_of))]
pub fn forecast(input: &Input<'_>) -> Result<Forecast, Error> {
    validate(input)?;
    let month = next_month(input.as_of)?;
    let mut signals = Signals {
        reasons: vec![],
        commit: None,
        overage: None,
    };
    let projections = project_usage(input, &mut signals)?;
    let (cost_cents, cost_months, cost_confidence) = project_cost(input, &mut signals);
    let confidence = projections
        .iter()
        .map(|p| p.fit.confidence)
        .min()
        .unwrap_or(Confidence::High)
        .min(cost_confidence)
        .min(if input.recent().len() < 3 {
            Confidence::Low
        } else {
            Confidence::High
        });
    if !projections.is_empty() {
        signals.explain(ReasonKind::Assumption, "Monthly usage totals are spread evenly across days. A monthly gauge value is held steady within its month.", vec![]);
    }
    signals.explain(
        ReasonKind::Assumption,
        "Where at least three months were observed, the range uses the recent spread around a trend fitted from the median of month-to-month slopes.",
        vec![],
    );
    let bill_cents = billing::price(input, month, &projections, &mut signals)?;
    if !input.contract.list.currency.eq_ignore_ascii_case("usd") {
        signals.explain(ReasonKind::CostCoverage, "The bill and USD cost are in different currencies. A margin forecast needs costs in the same currency.", vec![]);
    } else if let Some(cost) = &cost_cents {
        let gap = finding_parts::margin_gap(bill_cents.mid, cost.mid, input.target_bps);
        if gap > 0 {
            let mut evidence = vec![input.clause(
                "billing",
                "Approved billing terms used for the forecast",
                Some(bill_cents.mid),
            )];
            evidence.extend(input.invoice_evidence());
            signals.explain(
                ReasonKind::MarginTarget,
                format!(
                    "Projected margin is below the workspace target by {}.",
                    crate::money::fmt_cents(gap),
                ),
                evidence,
            );
        }
    }
    let finding = input
        .contract
        .list
        .currency
        .eq_ignore_ascii_case("usd")
        .then(|| {
            finding_parts::finding(
                bill_cents.clone(),
                cost_cents.clone(),
                &signals,
                confidence,
                input.target_bps,
            )
        })
        .flatten();
    Ok(Forecast {
        from: month.0,
        to: month.1,
        currency: input.contract.list.currency.clone(),
        priced_by: "pricelab",
        as_of: input.as_of,
        contract_id: input.contract.id.clone(),
        confidence,
        bill_cents,
        cost_cents,
        cost_months,
        margin_target_bps: input.target_bps,
        usage: projections.iter().map(Projection::row).collect(),
        commit: signals.commit,
        overage: signals.overage,
        reasons: signals.reasons,
        finding,
    })
}
