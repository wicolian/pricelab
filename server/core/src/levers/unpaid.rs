//! L10: customers whose invoice is past due or unpaid, and who keep using AI. the dollars are
//! the AI cost they used after the invoice was due, per customer month, read from the cost store.

use super::{days, finding_id, money, micros_to_cents, Action, Basis, Facts, Finding, Lever, Settings, Status};
use crate::cost::CostStore;
use crate::snapshot::Snapshot;
use serde_json::json;

pub struct Out {
    pub findings: Vec<Finding>,
    pub status: Status,
}

fn date(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%-d %b %Y").to_string()).unwrap_or_default()
}

/// # Errors
/// when the cost store can not be read
pub fn detect(snap: &Snapshot, facts: &Facts, store: &dyn CostStore, s: &Settings) -> anyhow::Result<Out> {
    let lever = Lever::Unpaid;
    let any_cost = snap.customers.iter().any(|c| c.months.iter().any(|m| m.cost_micros > 0));
    if !any_cost {
        return Ok(Out {
            findings: vec![],
            status: Status::no_data(
                lever,
                "No AI cost on any customer yet, so cost after a missed payment can not be counted",
                "Send cost events or AUDR records with the SDK, or add a provider cost key on the data sources page",
            ),
        });
    }
    let mut findings = vec![];
    let mut notes = vec![];
    let late: Vec<_> = snap.customers.iter().filter(|c| c.sub_status == "past_due" || c.sub_status == "unpaid").collect();
    if !facts.overdue_read && !late.is_empty() {
        return Ok(Out {
            findings,
            status: Status::no_data(
                lever,
                format!("{} customers are past due, but their open invoices were not read in this run", late.len()),
                "Run the levers again; pricelab reads open invoices read only",
            ),
        });
    }
    let unread = late.iter().filter(|c| !facts.overdue.iter().any(|o| o.customer == c.id)).count();
    if unread > 0 {
        notes.push(format!("{unread} past due customers have no open invoice in this read, so their cost since the due date was not counted"));
    }
    for o in &facts.overdue {
        let Some(c) = snap.customers.iter().find(|c| c.id == o.customer) else { continue };
        for (wi, w) in snap.windows.iter().enumerate() {
            if w.end <= o.due {
                continue;
            }
            let from = w.start.max(o.due);
            let rows = store.costs_between(from, w.end)?;
            let micros: i64 = rows.iter().filter(|r| r.customer == o.customer).map(|r| r.cost_micros).sum();
            let cents = micros_to_cents(i128::from(micros))?;
            if cents <= 0 {
                continue;
            }
            let late_days = days(snap.as_of - o.due).max(0);
            let words = format!(
                "{} is {late_days} days past due on {} (due {}) and used {} of AI in {} after that date.",
                c.name,
                money(o.amount_due_cents),
                date(o.due),
                money(cents),
                w.label
            );
            findings.push(Finding {
                id: finding_id(lever, &c.id, &snap.windows, wi, &o.invoice),
                lever,
                customer: c.id.clone(),
                customer_name: c.name.clone(),
                month: wi,
                month_label: w.label.clone(),
                found_cents: cents,
                basis: if s.cost_exact && !c.months.get(wi).is_some_and(|m| m.cost_estimated) { Basis::Confirmed } else { Basis::Estimate },
                explanation: words,
                action: Action {
                    kind: "harness_cap".into(),
                    steps: "Cap this customer's AI until the invoice is paid with a harness rule in log mode first, then on with an approval, and tell the owner.".into(),
                    route: "POST /api/harness/rule".into(),
                    needs_approval: true,
                },
                numbers: json!({
                    "status": o.status,
                    "invoice": o.invoice,
                    "due": o.due,
                    "days_past_due": late_days,
                    "amount_due_cents": o.amount_due_cents,
                    "cost_since_due_cents": cents,
                }),
            });
        }
    }
    let clean = if late.is_empty() && facts.overdue.is_empty() { "No past due or unpaid subscriptions" } else { "Past due customers used no AI after their invoice was due" };
    let status = Status::looked(lever, &findings, clean, notes);
    Ok(Out { findings, status })
}
