use super::super::decide;
use super::{V1Error, Ws, act};
use crate::{pricing::Proposals, replay::SavedReplay};
use pricelab_core::{
    finding::{
        Confidence, Evidence, EvidenceKind, Finding, FindingAction, FindingKind, FindingStatus,
        InvoicePreview,
    },
    levers::{Basis, Finding as LeverFinding, Lever, Report, found, ledger::Discrepancy},
    snapshot::{Customer, Snapshot},
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

fn fingerprint(parts: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        let bytes = part.as_ref();
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    }
    hex::encode(digest.finalize())
}

fn id(workspace: &str, source_id: &str) -> String {
    format!("fnd_{}", fingerprint([workspace, source_id]))
}

fn evidence(
    kind: EvidenceKind,
    source: &str,
    id: &str,
    label: &str,
    amount_cents: Option<i64>,
) -> Evidence {
    Evidence {
        kind,
        source: source.into(),
        id: id.into(),
        label: label.into(),
        amount_cents,
    }
}

fn references(f: &LeverFinding, customer: Option<&Customer>) -> Vec<Evidence> {
    use EvidenceKind::{ContractClause, CostLine, InvoiceLine, Quote, UsageLine};
    let n = &f.numbers;
    let mut rows = Vec::new();
    if let Some(invoice) = n["invoice"].as_str().filter(|v| !v.is_empty()) {
        rows.push(evidence(
            InvoiceLine,
            "Stripe",
            invoice,
            "Invoice",
            n["amount_due_cents"].as_i64(),
        ));
    }
    match f.lever {
        Lever::Margin => {
            rows.push(evidence(
                InvoiceLine,
                "Billing snapshot",
                &f.id,
                "Billed across the finding window",
                n["billed_cents"].as_i64(),
            ));
            rows.push(evidence(
                CostLine,
                "Cost snapshot",
                &f.id,
                "AI cost across the finding window",
                n["cost_cents"].as_i64(),
            ));
            if let Some(c) = customer {
                rows.extend(c.months.iter().flat_map(|m| &m.invoices).map(|invoice| {
                    evidence(InvoiceLine, "Stripe", invoice, "Source invoice", None)
                }));
            }
        }
        Lever::Unbilled => {
            rows.push(evidence(
                UsageLine,
                "Usage reconciliation",
                &f.id,
                "Gap between recorded, metered and billed usage",
                None,
            ));
        }
        Lever::Unpaid => {
            rows.push(evidence(
                CostLine,
                "Cost ledger",
                &f.id,
                "AI cost since the invoice came due",
                n["cost_since_due_cents"].as_i64(),
            ));
        }
        Lever::Discounts => {
            if let Some(source) = n["term_source"].as_str() {
                rows.push(evidence(
                    ContractClause,
                    source,
                    &f.id,
                    "Discount end date used by the check",
                    None,
                ));
            }
            if let Some(preview) = n["preview"]
                .as_str()
                .or_else(|| n["preview"]["id"].as_str())
            {
                rows.push(evidence(
                    Quote,
                    "Stripe",
                    preview,
                    "Discount preview",
                    n["monthly_cents"].as_i64(),
                ));
            }
            if let Some(coupons) = n["coupons"].as_array() {
                rows.extend(
                    coupons
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(|coupon| {
                            evidence(
                                ContractClause,
                                "Stripe discount terms",
                                coupon,
                                "Applied coupon",
                                None,
                            )
                        }),
                );
            }
        }
        Lever::ModelSavings => {
            rows.push(evidence(
                CostLine,
                "Operation cost records",
                &f.id,
                "Estimated savings on this customer's operations",
                n["saving_cents"].as_i64(),
            ));
        }
    }
    rows
}

fn summary(f: &LeverFinding) -> (FindingKind, &'static str, &'static str) {
    match f.lever {
        Lever::Margin if f.found_cents > 0 => (
            FindingKind::Margin,
            "AI cost exceeds billing",
            "Review a pricing draft and replay it on this customer's past usage.",
        ),
        Lever::Margin => (
            FindingKind::Margin,
            "Below margin target",
            "Review the cost and billing evidence before drafting a different price.",
        ),
        Lever::Unbilled => (
            FindingKind::Leak,
            "Usage missing from billing",
            "Compare the recorded usage with Stripe before drafting an invoice adjustment.",
        ),
        Lever::Discounts => (
            FindingKind::Leak,
            "Discount still applied",
            "Review the discount end date before planning a renewal change.",
        ),
        Lever::Unpaid => (
            FindingKind::Leak,
            "AI cost on an overdue account",
            "Review the overdue invoice and follow up on payment.",
        ),
        Lever::ModelSavings => (
            FindingKind::Upside,
            "Lower-cost model available",
            "Check whether the lower-cost model meets this feature's needs.",
        ),
    }
}

fn over_billed(
    workspace: &str,
    report: &Report,
    gap: &Discrepancy,
    customer: Option<&Customer>,
    months: i64,
) -> Finding {
    let key = format!(
        "over_billed:{}:{}:{}:{}",
        gap.customer, gap.meter, gap.from, gap.to
    );
    Finding {
        id: id(workspace, &key),
        customer_id: gap.customer.clone(),
        customer_name: customer.map_or_else(|| gap.customer.clone(), |c| c.name.clone()),
        title: "Usage billed above records".into(),
        description: format!(
            "The invoice counts {} more units than the usage records. Review the records before deciding whether to issue a credit.",
            pricelab_core::engine::money::fmt_qty(gap.units)
        ),
        period: report
            .windows
            .get(gap.month)
            .map_or_else(String::new, |w| w.label.clone()),
        monthly_cents: -(gap.cents.unwrap_or_default() / months),
        kind: FindingKind::Leak,
        confidence: if gap.cents.is_some() {
            Confidence::Med
        } else {
            Confidence::Low
        },
        forecast_range: None,
        evidence: vec![evidence(
            EvidenceKind::UsageLine,
            "Usage reconciliation",
            &key,
            "Invoiced units above recorded usage",
            gap.cents,
        )],
        action: None,
        status: FindingStatus::Open,
        next_step: Some("Review the meter and invoice before recording a credit.".into()),
        switch_proposal_id: None,
    }
}

pub(super) fn from_report(
    ws: &Ws,
    snap: &Snapshot,
    report: &Report,
    marks: &BTreeMap<String, found::Mark>,
) -> Result<Vec<Finding>, V1Error> {
    // Attribute overlapping dollars once. Status only gates the headline; dismissing a
    // finding must not move its dollars into a different open finding.
    let attributed =
        found::attribute(&report.findings, &BTreeMap::new()).map_err(V1Error::internal)?;
    let legacy = |source: &str| match marks.get(source).map(|mark| mark.state) {
        Some(found::State::Dismissed) => FindingStatus::Dismissed,
        Some(found::State::Recovered) => FindingStatus::Resolved,
        _ => FindingStatus::Open,
    };
    let months = i64::try_from(report.windows.len().max(1)).map_err(V1Error::internal)?;
    let mut trailing = BTreeMap::<(Lever, &str), i128>::new();
    let mut apportioned = HashMap::new();
    // Carry cents across the rows in a customer/lever group so their sum has the same
    // rounding as the existing monthly lever total.
    for c in &attributed {
        let sum = trailing.entry((c.lever, &c.customer)).or_default();
        let divisor = i128::from(months);
        let before = *sum / divisor;
        *sum += i128::from(c.counted_cents);
        apportioned.insert(
            c.id.as_str(),
            i64::try_from(*sum / divisor - before).map_err(V1Error::internal)?,
        );
    }
    let customers: HashMap<_, _> = snap.customers.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut rows: Vec<_> = report
        .findings
        .iter()
        .map(|f| {
            let (kind, title, next) = summary(f);
            Finding {
                id: id(&ws.id, &f.id),
                customer_id: f.customer.clone(),
                customer_name: f.customer_name.clone(),
                title: title.into(),
                description: f.explanation.clone(),
                period: f.month_label.clone(),
                monthly_cents: apportioned.get(f.id.as_str()).copied().unwrap_or_default(),
                kind,
                confidence: if f.basis == Basis::Confirmed {
                    Confidence::High
                } else {
                    Confidence::Med
                },
                forecast_range: None,
                evidence: references(f, customers.get(f.customer.as_str()).copied()),
                action: None,
                status: legacy(&f.id),
                next_step: Some(next.into()),
                switch_proposal_id: None,
            }
        })
        .collect();
    rows.extend(report.over_billed.iter().map(|gap| {
        over_billed(
            &ws.id,
            report,
            gap,
            customers.get(gap.customer.as_str()).copied(),
            months,
        )
    }));
    Ok(rows)
}

pub(super) fn preview(
    snap: &Snapshot,
    proposals: &Proposals,
    replay: &crate::replay::Replay,
    row: &crate::replay::Row,
    customer: &Customer,
    model_id: &str,
) -> Option<FindingAction> {
    if customer.subscription_id.is_none()
        || customer.items != 1
        || customer.currency != "usd"
        || row.currency != "usd"
        || replay.status != "done"
        || replay.proposals_hash != proposals.hash
    {
        return None;
    }
    let model = proposals.models.iter().find(|m| m.id == model_id)?;
    if model.priced_by() != pricelab_core::engine::PricedBy::Stripe
        || model.tier_for(&customer.plan).is_none()
    {
        return None;
    }
    let id = row
        .previews
        .get(model_id)?
        .last()
        .filter(|id| !id.is_empty())?;
    let billed_cents = *row.actual_cents.last()?;
    let proposed_cents = *row.models.get(model_id)?.last()?;
    let period = &snap.windows.last()?.label;
    let binding = crate::replay::switch_binding(snap, customer, model)?;
    let version = fingerprint([
        model_id,
        proposals.hash.as_str(),
        &decide::replay_id(replay),
        id,
        period,
        &billed_cents.to_string(),
        &proposed_cents.to_string(),
        &binding,
    ]);
    Some(FindingAction {
        model_id: model_id.into(),
        proposed_change: format!("Move to {} at renewal", model.name),
        invoice_preview: InvoicePreview {
            id: id.clone(),
            period: period.clone(),
            billed_cents,
            proposed_cents,
        },
        version,
    })
}

pub(super) fn add_actions(ws: &Ws, snap: &Snapshot, rows: &mut [Finding]) -> Result<(), V1Error> {
    let Some(p) = ws.db.get::<Proposals>("proposals")? else {
        return Ok(());
    };
    let Some(saved) = ws.db.get::<SavedReplay>("replay")? else {
        return Ok(());
    };
    let Some(model) = p.models.iter().find(|m| m.id == p.recommended) else {
        return Ok(());
    };
    let customers: HashMap<_, _> = snap.customers.iter().map(|c| (c.id.as_str(), c)).collect();
    let replayed: HashMap<_, _> = saved
        .replay
        .rows
        .iter()
        .map(|r| (r.customer.as_str(), r))
        .collect();
    for f in rows.iter_mut().filter(|f| {
        f.kind == FindingKind::Margin && f.monthly_cents > 0 && f.status == FindingStatus::Open
    }) {
        let (Some(customer), Some(row)) = (
            customers.get(f.customer_id.as_str()),
            replayed.get(f.customer_id.as_str()),
        ) else {
            continue;
        };
        let expected = saved
            .switch_bindings
            .get(&f.customer_id)
            .and_then(|models| models.get(&model.id));
        if expected.is_none()
            || crate::replay::switch_binding(snap, customer, model).as_ref() != expected
        {
            continue;
        }
        if let Some(action) = preview(snap, &p, &saved.replay, row, customer, &model.id) {
            f.evidence.push(evidence(
                EvidenceKind::Quote,
                "Stripe",
                &action.invoice_preview.id,
                "Invoice preview",
                Some(action.invoice_preview.proposed_cents),
            ));
            f.action = Some(action);
        }
    }
    Ok(())
}

pub(in crate::api::v1) fn matches_plan(finding: &Finding, plan: &act::Execution) -> bool {
    let Some(action) = &finding.action else {
        return false;
    };
    let Some(customer) = plan
        .snapshot
        .customers
        .iter()
        .find(|c| c.id == finding.customer_id)
    else {
        return false;
    };
    let Some(row) = plan
        .replay
        .rows
        .iter()
        .find(|r| r.customer == finding.customer_id)
    else {
        return false;
    };
    preview(
        &plan.snapshot,
        &plan.proposals,
        &plan.replay,
        row,
        customer,
        &action.model_id,
    )
    .as_ref()
        == Some(action)
}
