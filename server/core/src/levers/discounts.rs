//! L5 + L11: discounts, coupons and trials past their term.
//!
//! three rules, each per customer month:
//! - a discount still on after the term it was agreed for (the term comes from the business
//!   map, or from `pricelab_term_end` written on the Stripe customer or subscription). the
//!   dollars are Stripe's own invoice preview without the discount minus the preview with it
//! - a 100% coupon with no end on a customer who uses AI, past a normal trial length
//! - a trial past its end, or longer than a normal trial
//!
//! a discount that never ends and has no term anywhere is not judged: it is listed in the
//! status notes so a person can add its term.

use super::{finding_id, label, money, Action, Basis, Facts, Finding, Lever, Settings, Status, Terms};
use crate::engine::Cents;
use crate::snapshot::{Snapshot, Window, DAY};
use serde_json::json;
use std::fmt::Write as _;

pub struct Out {
    pub findings: Vec<Finding>,
    pub status: Status,
}

fn date(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%-d %b %Y").to_string()).unwrap_or_default()
}

/// the part of `monthly` that falls in `w` after `from`, to the cent
fn prorate(monthly: Cents, w: &Window, from: i64) -> Cents {
    prorate_between(monthly, w, from, None)
}

/// the part of `monthly` that falls in `w` from `from` until `to` (none: no end), to the cent
fn prorate_between(monthly: Cents, w: &Window, from: i64, to: Option<i64>) -> Cents {
    let len = w.end - w.start;
    let end = to.map_or(w.end, |t| t.min(w.end));
    let start = from.max(w.start);
    if len <= 0 || start >= end {
        return 0;
    }
    i64::try_from(super::div_half_up(i128::from(monthly) * i128::from(end - start), i128::from(len))).unwrap_or(0)
}

/// what the discounts take off a month, when Stripe has no preview: list price times percent,
/// or the amount off
fn discount_month(t: &Terms) -> Cents {
    t.discounts
        .iter()
        .map(|d| match (d.percent_off_bps, d.amount_off_cents) {
            (Some(bps), _) => i64::try_from(super::div_half_up(i128::from(t.list_month_cents) * i128::from(bps), 10_000)).unwrap_or(0),
            (None, Some(a)) => a,
            _ => 0,
        })
        .sum::<Cents>()
        .min(t.list_month_cents.max(0))
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn detect(snap: &Snapshot, facts: &Facts, s: &Settings) -> Out {
    let lever = Lever::Discounts;
    if !facts.terms_read {
        return Out {
            findings: vec![],
            status: Status::no_data(
                lever,
                "Subscription discounts and trials were not read from Stripe in this run",
                "Run the levers again; pricelab reads subscriptions, coupons and trials read only",
            ),
        };
    }
    let mut findings = vec![];
    let mut no_term = vec![];
    let mut unpriced = vec![];
    // a plan that bills every quarter or year: Stripe's next invoice preview is a whole period,
    // so a month of its discount is not known from it. listed, never counted as a month
    let mut not_monthly = vec![];
    let mut push = |t: &Terms, wi: usize, cents: Cents, basis: Basis, detail: &str, words: String, numbers: serde_json::Value, action: Action| {
        if cents <= 0 {
            return;
        }
        let name = snap.customers.iter().find(|c| c.id == t.customer).map_or_else(|| t.customer.clone(), |c| c.name.clone());
        findings.push(Finding {
            id: finding_id(lever, &t.customer, &snap.windows, wi, detail),
            lever,
            customer: t.customer.clone(),
            customer_name: name,
            month: wi,
            month_label: label(&snap.windows, wi),
            found_cents: cents,
            basis,
            explanation: words,
            action,
            numbers,
        });
    };
    let remove = || Action {
        kind: "remove_discount_at_renewal".into(),
        steps: "Draft the discount's removal at the next renewal, replay the next invoice without it first, and send the customer the email pricelab drafts. A named approver confirms before Stripe changes.".into(),
        route: "POST /api/replay, POST /api/emails/stream; the change goes through POST /api/switch with an approver".into(),
        needs_approval: true,
    };

    for t in &facts.terms {
        let Some(c) = snap.customers.iter().find(|c| c.id == t.customer) else { continue };
        let ai = |wi: usize| c.months.get(wi).map_or(0, |m| m.cost_micros);
        let active: Vec<_> = t.discounts.iter().filter(|d| d.end.is_none_or(|e| e > snap.as_of)).collect();

        // rule 1: a discount still on after its agreed term
        if let (Some(until), false) = (t.discount_until, active.is_empty())
            && until <= snap.as_of
        {
            if let Some(every) = &t.not_monthly {
                let coupon = active.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
                not_monthly.push(format!("{} ({coupon}): billed {every}; not counted yet", c.name));
                continue;
            }
            let (monthly, basis, how) = match t.preview {
                Some(p) => (p.without_discount_cents - p.with_discount_cents, Basis::Confirmed, "Stripe's invoice preview with and without the discount"),
                None => (discount_month(t), Basis::Estimate, "list price times the discount, Stripe preview not available"),
            };
            // counted only while every active discount is on and past the term: from the later
            // of the term end and the last discount's start, to the first discount's end
            let started = active.iter().map(|d| d.start).max().unwrap_or(until);
            let from = until.max(started);
            let to = active.iter().filter_map(|d| d.end).min();
            for (wi, w) in snap.windows.iter().enumerate() {
                let cents = prorate_between(monthly, w, from, to);
                let source = t.term_source.clone().unwrap_or_else(|| "the business map".into());
                let coupon = active.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ");
                let mut words = format!(
                    "The discount on {} ({coupon}) was agreed until {} ({source}) and is still on. That is {} a month by {how}; {} of it in {}.",
                    c.name,
                    date(until),
                    money(monthly),
                    money(cents),
                    w.label
                );
                if from > until {
                    let _ = write!(words, " It started on {}, after the term, so only the time from then counts.", date(from));
                }
                push(t, wi, cents, basis, "term", words, json!({"discount_until": until, "monthly_cents": monthly, "term_source": source, "coupons": active.iter().map(|d| &d.coupon).collect::<Vec<_>>(), "preview": t.preview}), remove());
            }
            continue;
        }

        // rule 2: a 100% coupon that never ends (`forever`: a `once` coupon also has no end
        // date, but it is used up on the first invoice), on a customer who uses AI
        if let Some(free) = active.iter().find(|d| d.percent_off_bps == Some(10_000) && d.end.is_none() && d.duration == "forever") {
            let normal_end = free.start + s.max_trial_days * DAY;
            if let Some(every) = &t.not_monthly {
                if (0..snap.windows.len()).any(|wi| ai(wi) > 0) {
                    not_monthly.push(format!("{} ({}): billed {every}; not counted yet", c.name, free.name));
                }
                continue;
            }
            // what the coupon takes off: Stripe's preview without it minus with it. a coupon
            // limited to some products leaves the rest billed, so the list price of the whole
            // plan is not the coupon; with no preview it is not priced
            let Some(p) = t.preview else {
                if (0..snap.windows.len()).any(|wi| ai(wi) > 0) {
                    unpriced.push(format!("{} ({})", c.name, free.name));
                }
                continue;
            };
            let monthly = p.without_discount_cents - p.with_discount_cents;
            for (wi, w) in snap.windows.iter().enumerate() {
                if ai(wi) <= 0 {
                    continue;
                }
                let cents = prorate(monthly, w, normal_end);
                let ai_cents = super::micros_to_cents(i128::from(ai(wi))).unwrap_or(0);
                let words = format!(
                    "{} has been on a 100% coupon ({}) with no end since {} and used {} of AI in {}. The coupon takes {} a month off (Stripe's invoice preview with and without it); {} of it in {} is past a {}-day trial.",
                    c.name,
                    free.name,
                    date(free.start),
                    money(ai_cents),
                    w.label,
                    money(monthly),
                    money(cents),
                    w.label,
                    s.max_trial_days
                );
                push(t, wi, cents, Basis::Confirmed, "free", words, json!({"coupon": free.coupon, "since": free.start, "monthly_cents": monthly, "ai_cents": ai_cents, "preview": p}), remove());
            }
            continue;
        }

        // rule 3: a trial past its end, or far longer than a normal trial
        if t.status == "trialing"
            && let (Some(ts), Some(te)) = (t.trial_start, t.trial_end)
        {
            let long = te - ts > s.max_trial_days * DAY;
            let stale = te <= snap.as_of;
            if long || stale {
                let normal_end = te.min(ts + s.max_trial_days * DAY);
                for (wi, w) in snap.windows.iter().enumerate() {
                    let cents = prorate(t.list_month_cents, w, normal_end);
                    let ai_cents = super::micros_to_cents(i128::from(ai(wi))).unwrap_or(0);
                    let why = if stale {
                        format!("its trial end, {}, has passed and it is still trialing", date(te))
                    } else {
                        format!("the trial runs {} days to {}, longer than a {}-day trial", (te - ts) / DAY, date(te), s.max_trial_days)
                    };
                    let words = format!(
                        "{} has been on a free trial since {}: {why}. It used {} of AI in {}. A month of the plan is {}; {} of it in {} is past a normal trial.",
                        c.name,
                        date(ts),
                        money(ai_cents),
                        w.label,
                        money(t.list_month_cents),
                        money(cents),
                        w.label
                    );
                    push(
                        t,
                        wi,
                        cents,
                        Basis::Estimate,
                        "trial",
                        words,
                        json!({"trial_start": ts, "trial_end": te, "list_month_cents": t.list_month_cents, "ai_cents": ai_cents}),
                        Action {
                            kind: "end_trial".into(),
                            steps: "Draft ending the trial at the next period, replay the first bill, and send the customer a note. A named approver confirms before Stripe changes.".into(),
                            route: "POST /api/replay; the change goes through POST /api/switch with an approver".into(),
                            needs_approval: true,
                        },
                    );
                }
            }
        }

        // a discount with no end and no term: not judged, listed for a person
        for d in active.iter().filter(|d| d.end.is_none() && d.percent_off_bps != Some(10_000)) {
            if t.discount_until.is_none() {
                no_term.push(format!("{} ({})", c.name, d.name));
            }
        }
    }
    let mut notes = vec![];
    if !no_term.is_empty() {
        notes.push(format!(
            "{} discounts never end and have no term in the business map, so they were not judged: {}. Add the agreed term to check them",
            no_term.len(),
            no_term.join(", ")
        ));
    }
    if !unpriced.is_empty() {
        notes.push(format!(
            "A 100% coupon that never ends, on a customer who uses AI, with no Stripe invoice preview to price what it takes off, so it is not counted: {}",
            unpriced.join(", ")
        ));
    }
    if !not_monthly.is_empty() {
        notes.push(format!(
            "A discount past its term or a 100% coupon on a plan that does not bill every month. Stripe's invoice preview prices a whole period, not a month, so it is not counted: {}",
            not_monthly.join(", ")
        ));
    }
    if findings.is_empty() && (!unpriced.is_empty() || !not_monthly.is_empty()) {
        // it saw a discount it could not price to the month: never show that as $0 checked
        let mut st = Status::no_data(
            lever,
            "A discount past its term or a 100% coupon on a customer who uses AI was found, but it could not be priced to the month. pricelab uses Stripe's invoice preview only when the plan bills every month and each invoice since the term took off the same amount; a discount that changes with usage, tax on the invoice, or a plan billed every quarter or year keeps it out",
            "Check the customers in the notes by hand: the discount on their past invoices, before tax, month by month. Running the levers again gives the same answer until their invoices take off the same amount each month",
        );
        st.notes = notes;
        return Out { findings, status: st };
    }
    let status = Status::looked(lever, &findings, "No discount, coupon or trial is past its term", notes);
    Out { findings, status }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_month_is_prorated_by_the_seconds_after_the_term() {
        let w = Window { start: 0, end: 30 * DAY, label: "m".into() };
        assert_eq!(prorate(3_000, &w, 0), 3_000);
        assert_eq!(prorate(3_000, &w, 10 * DAY), 2_000);
        assert_eq!(prorate(3_000, &w, -5), 3_000);
        assert_eq!(prorate(3_000, &w, 30 * DAY), 0);
    }
}
