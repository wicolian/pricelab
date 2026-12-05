//! L4 + L7: usage your records saw that Stripe did not bill.
//!
//! three counts of the same thing, compared like for like (same customer, same meter, same
//! time bucket, same unit):
//! - your records: per operation records (AUDR), one record is one unit of the meter whose
//!   event name is the record's feature. only meters that add events up (`sum`, `count`) qualify
//! - the Stripe meter: the daily meter event summaries
//! - the invoice: the quantity on the invoice line of the meter's usage price
//!
//! the bucket is the invoice line's billing period when there is one, else the snapshot month.
//! the gap is reported as an observed discrepancy with all three counts, never as "duplicates".
//! usage billed above the records is reported too, but never counted as money found.

use super::{
    days, finding_id, label, money, units_cost, window_of, Action, Basis, Facts, Finding, Lever, LeverError, RunRow,
    Settings, Status,
};
use crate::engine::{money::fmt_qty, Cents, Qty, Rate};
use crate::snapshot::Snapshot;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// one compared bucket where the counts do not agree
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discrepancy {
    pub customer: String,
    pub meter: String,
    pub month: usize,
    pub from: i64,
    pub to: i64,
    pub recorded: Option<Qty>,
    pub metered: Option<Qty>,
    pub invoiced: Option<Qty>,
    /// the units billed above the records (positive)
    pub units: Qty,
    pub cents: Option<Cents>,
}

pub struct Out {
    pub findings: Vec<Finding>,
    pub over_billed: Vec<Discrepancy>,
    pub status: Status,
}

struct Bucket {
    customer: String,
    meter: String,
    from: i64,
    to: i64,
    recorded: Option<Qty>,
    metered: Option<Qty>,
    invoiced: Option<Qty>,
    rate: Option<Rate>,
    invoice: Option<String>,
}

fn date(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%-d %b %Y").to_string()).unwrap_or_default()
}

/// customer, meter, period start, period end
type LineKey = (String, String, i64, i64);

fn qty_from_f64(v: f64) -> Qty {
    #[allow(clippy::cast_possible_truncation)]
    let q = (v * 1_000_000.0).round() as i64;
    Qty(q)
}

fn sum_qty<I: Iterator<Item = Qty>>(mut it: I) -> Result<Qty, LeverError> {
    it.try_fold(Qty(0), |a, q| a.0.checked_add(q.0).map(Qty).ok_or(LeverError::Overflow))
}

/// # Errors
/// amounts that overflow
#[allow(clippy::too_many_lines)]
pub fn detect(snap: &Snapshot, facts: &Facts, runs: &[RunRow], s: &Settings) -> Result<Out, LeverError> {
    let lever = Lever::Unbilled;
    if runs.is_empty() && facts.usage_lines.is_empty() {
        return Ok(Out {
            findings: vec![],
            over_billed: vec![],
            status: Status::no_data(
                lever,
                "No per operation usage records (AUDR) and no usage priced invoice lines yet, so there is nothing to compare with the Stripe meter",
                "Send one AUDR record per AI operation with the SDK, with feature set to the Stripe meter's event name",
            ),
        });
    }
    let rules: BTreeMap<&str, &super::MeterRule> = facts.meters.iter().map(|m| (m.event_name.as_str(), m)).collect();
    let mut notes = vec![];
    if !facts.lines_read {
        notes.push("Invoice lines of usage prices were not read in this run, so only your records and the Stripe meter were compared".to_string());
    }
    let mut skipped_formula = BTreeSet::new();
    let comparable = |meter: &str, skipped: &mut BTreeSet<String>| -> bool {
        match rules.get(meter) {
            Some(r) if r.formula == "sum" || r.formula == "count" => true,
            Some(_) => {
                skipped.insert(meter.to_string());
                false
            }
            None => false,
        }
    };

    let recorded_between = |customer: &str, meter: &str, from: i64, to: i64| -> Option<Qty> {
        let rows: Vec<&RunRow> = runs.iter().filter(|r| r.customer == customer && r.feature == meter).collect();
        if rows.is_empty() {
            return None;
        }
        let n: i64 = rows.iter().filter(|r| r.day >= from && r.day < to).map(|r| r.runs).sum();
        Some(Qty::units(n))
    };

    let mut buckets: Vec<Bucket> = vec![];
    // 1. buckets from invoice lines of usage prices: the billing period is the bucket
    let mut by_line: BTreeMap<LineKey, (Qty, Option<Rate>, String)> = BTreeMap::new();
    for l in &facts.usage_lines {
        let e = by_line.entry((l.customer.clone(), l.meter.clone(), l.period_start, l.period_end)).or_insert((Qty(0), l.rate, l.invoice.clone()));
        e.0 = Qty(e.0 .0.checked_add(l.quantity.0).ok_or(LeverError::Overflow)?);
    }
    let mut lined: BTreeSet<(String, String)> = BTreeSet::new();
    for ((customer, meter, from, to), (qty, rate, invoice)) in by_line {
        lined.insert((customer.clone(), meter.clone()));
        if !comparable(&meter, &mut skipped_formula) {
            continue;
        }
        let days_of_pair: Vec<_> = facts.meter_days.iter().filter(|d| d.customer == customer && d.meter == meter).collect();
        let metered = if days_of_pair.is_empty() { None } else { Some(sum_qty(days_of_pair.iter().filter(|d| d.day >= from && d.day < to).map(|d| d.value))?) };
        let recorded = recorded_between(&customer, &meter, from, to);
        buckets.push(Bucket { customer, meter, from, to, recorded, metered, invoiced: Some(qty), rate, invoice: Some(invoice) });
    }
    // 2. records with no invoice line: the snapshot month is the bucket, and the snapshot's
    // own meter totals (the same daily summaries, added up per month) are the meter count
    let pairs: BTreeSet<(String, String)> = runs.iter().map(|r| (r.customer.clone(), r.feature.clone())).collect();
    let mut unnamed = 0usize;
    for (customer, meter) in pairs {
        if lined.contains(&(customer.clone(), meter.clone())) {
            continue;
        }
        let Some(c) = snap.customers.iter().find(|c| c.id == customer) else { continue };
        if !rules.contains_key(meter.as_str()) {
            unnamed += 1;
            continue;
        }
        if !comparable(&meter, &mut skipped_formula) {
            continue;
        }
        for (wi, w) in snap.windows.iter().enumerate() {
            let recorded = recorded_between(&customer, &meter, w.start, w.end);
            let metered = c.months.get(wi).map(|m| qty_from_f64(m.usage.get(&meter).copied().unwrap_or(0.0)));
            buckets.push(Bucket {
                customer: customer.clone(),
                meter: meter.clone(),
                from: w.start,
                to: w.end,
                recorded,
                metered,
                invoiced: None,
                rate: rules.get(meter.as_str()).and_then(|r| r.rate),
                invoice: None,
            });
        }
    }
    if unnamed > 0 {
        notes.push(format!("{unnamed} customer and feature pairs in your records name no Stripe meter, so they were not compared. Set feature to the meter's event name"));
    }
    for m in &skipped_formula {
        notes.push(format!("Meter {m} does not add events up (sum or count), so one record is not one unit; not compared"));
    }

    let mut findings = vec![];
    let mut over_billed = vec![];
    let mut unpriced = 0usize;
    let mut compared = 0usize;
    for b in buckets {
        // the truth is the records when there are some, else the meter; billed is the invoice
        // when there is a line, else the meter
        let (truth, billed) = match (b.recorded, b.metered, b.invoiced) {
            (Some(r), _, Some(i)) => (r, i),
            (Some(r), Some(m), None) => (r, m),
            (None, Some(m), Some(i)) => (m, i),
            _ => continue,
        };
        compared += 1;
        let tolerance = Qty(((i128::from(truth.0) * i128::from(s.min_gap_bps)) / 10_000).try_into().unwrap_or(i64::MAX).max(1_000_000));
        let Some(month) = window_of(&snap.windows, b.from).or_else(|| (b.from < snap.windows.first().map_or(0, |w| w.start)).then_some(0)) else { continue };
        let name = snap.customers.iter().find(|c| c.id == b.customer).map_or_else(|| b.customer.clone(), |c| c.name.clone());
        let counts = format!(
            "your records {}, Stripe meter {}, invoiced {}",
            b.recorded.map_or_else(|| "not sent".to_string(), fmt_qty),
            b.metered.map_or_else(|| "not read".to_string(), fmt_qty),
            b.invoiced.map_or_else(|| "no invoice line yet".to_string(), fmt_qty)
        );
        let gap = truth.0 - billed.0;
        if gap >= tolerance.0 {
            let units = Qty(gap);
            let Some(rate) = b.rate else {
                unpriced += 1;
                continue;
            };
            let cents = units_cost(units, rate)?;
            if cents <= 0 {
                continue;
            }
            let closed = b.invoice.is_some();
            let words = format!(
                "Meter {}, {name}, {} to {}: {counts}. Gap {} units, {} at {} a unit, not billed. This is an observed discrepancy between the counts, not a list of duplicate events.",
                b.meter,
                date(b.from),
                date(b.to - 1),
                fmt_qty(units),
                money(cents),
                crate::engine::money::fmt_rate(rate)
            );
            findings.push(Finding {
                id: finding_id(lever, &b.customer, &snap.windows, month, &format!("{}:{}", b.meter, b.from)),
                lever,
                customer: b.customer.clone(),
                customer_name: name,
                month,
                month_label: label(&snap.windows, month),
                found_cents: cents,
                basis: if b.recorded.is_some() && closed { Basis::Confirmed } else { Basis::Estimate },
                explanation: words,
                action: if closed {
                    Action {
                        kind: "draft_invoice_item".into(),
                        steps: "Draft an invoice item for the missing units for a named approver. A past period is reported first and never billed without that approval.".into(),
                        route: "planned: POST /v1/invoice-items/requests (api layer, behind lever_invoice_items)".into(),
                        needs_approval: true,
                    }
                } else {
                    Action {
                        kind: "notify_developer".into(),
                        steps: "Tell the developer before the invoice is final: these operations never reached the Stripe meter. Check the meter events the app sends.".into(),
                        route: "planned: webhook ledger.gap_found (api layer)".into(),
                        needs_approval: false,
                    }
                },
                numbers: json!({
                    "meter": b.meter,
                    "from": b.from,
                    "to": b.to,
                    "recorded": b.recorded.map(fmt_qty),
                    "metered": b.metered.map(fmt_qty),
                    "invoiced": b.invoiced.map(fmt_qty),
                    "gap_units": fmt_qty(units),
                    "rate": crate::engine::money::fmt_rate(rate),
                    "invoice": b.invoice,
                    "days": days(b.to - b.from),
                }),
            });
        } else if -gap >= tolerance.0 {
            let units = Qty(-gap);
            let cents = b.rate.map(|r| units_cost(units, r)).transpose()?;
            over_billed.push(Discrepancy {
                customer: b.customer,
                meter: b.meter,
                month,
                from: b.from,
                to: b.to,
                recorded: b.recorded,
                metered: b.metered,
                invoiced: b.invoiced,
                units,
                cents,
            });
        }
    }
    if unpriced > 0 {
        notes.push(format!("{unpriced} gaps are on meters with no flat per unit price on the customer's plan, so they have no dollar value here"));
    }
    if !over_billed.is_empty() {
        notes.push(format!("{} buckets show Stripe billed more than your records; listed under over_billed, never counted as money found", over_billed.len()));
    }
    if compared == 0 {
        let mut st = Status::no_data(
            lever,
            "Your records and Stripe's usage name no meter in common, so nothing could be compared",
            "Send AUDR records whose feature is the Stripe meter's event name, on a meter that adds events up",
        );
        st.notes = notes;
        return Ok(Out { findings, over_billed, status: st });
    }
    let status = Status::looked(lever, &findings, "Your records, the Stripe meter and the invoices agree for every compared customer, meter and period", notes);
    Ok(Out { findings, over_billed, status })
}
