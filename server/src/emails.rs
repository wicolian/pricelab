//! customer emails for a price change. pricelab drafts one email per customer you
//! move, from the same numbers the switch uses: what they pay today, what they will
//! pay, the capped first bill and the renewal date. nothing is ever sent; people
//! download the drafts as .eml files or a csv and send them from their own mail.
//! every money amount in a draft is checked against the customer's numbers, and a
//! draft that quotes any other amount is replaced by the plain template.

use crate::{
    config::Config,
    llm,
    pricing::{Kind, PricingModel},
    replay::Replay,
    switch,
    sync::Snapshot,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// at most this many customers in one request, so one call stays short
pub const MAX: usize = 40;

/// what one email may say: every number in it comes from here
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Facts {
    pub customer_id: String,
    pub name: String,
    pub email: String,
    pub plan_name: String,
    pub new_plan: String,
    /// last monthly bill, cents
    pub old_cents: i64,
    /// the monthly bill on the new pricing, cents (stripe preview of the last window)
    pub new_cents: i64,
    /// the capped first bill when the rise is above the ramp
    pub first_cents: Option<i64>,
    /// yyyy-mm-dd: the new price starts at this renewal
    pub starts: String,
    /// plain lines: what the new plan charges for
    pub lines: Vec<String>,
    /// every money amount, in cents, that the email may quote
    pub amounts: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Draft {
    pub customer_id: String,
    pub name: String,
    pub email: String,
    pub subject: String,
    pub body: String,
    /// "ai" or "template"
    pub source: String,
}

/// up to 4 decimals, never fewer than 2: 0.58, 0.095, 0.0015
fn small_dollars(d: f64) -> String {
    let t = format!("{d:.4}");
    let t = t.trim_end_matches('0');
    let dot = t.find('.').unwrap_or(t.len());
    if t.len() - dot < 3 { format!("{d:.2}") } else { t.to_string() }
}

pub fn money(cents: f64) -> String {
    if cents.abs() < 100.0 && cents != 0.0 {
        // under a dollar, still in dollars: $0.58, $0.095, $0.0015 (people read prices in dollars, not cents)
        return format!("${}", small_dollars(cents / 100.0));
    }
    let d = cents / 100.0;
    let whole = d.fract().abs() < 1e-9;
    let s = if whole { format!("{:.0}", d) } else { format!("{:.2}", d) };
    let (int, frac) = s.split_once('.').map(|(a, b)| (a.to_string(), Some(b.to_string()))).unwrap_or((s.clone(), None));
    let neg = int.starts_with('-');
    let digits: Vec<char> = int.trim_start_matches('-').chars().collect();
    let mut out = String::new();
    for (i, ch) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*ch);
    }
    format!("{}${}{}", if neg { "-" } else { "" }, out, frac.map(|f| format!(".{f}")).unwrap_or_default())
}

/// the facts for each picked customer that has a replay row for the model
pub fn facts(snap: &Snapshot, replay: &Replay, model: &PricingModel, picked: &[String]) -> Vec<Facts> {
    snap.customers
        .iter()
        .filter(|c| picked.iter().any(|p| p == &c.id))
        .filter_map(|c| {
            let row = replay.rows.iter().find(|r| r.customer == c.id)?;
            let new_cents = *row.models.get(&model.id)?.last()?;
            let old_cents = row.actual_cents.last().copied().unwrap_or(c.mrr_cents);
            let first = switch::ramp_for(Some(replay), &model.id, c).map(|r| r.2);
            let tier = model.tiers.iter().find(|t| t.plan == c.plan);
            let mut amounts = vec![old_cents as f64, new_cents as f64];
            if let Some(f) = first {
                amounts.push(f as f64);
            }
            let mut lines = vec![];
            for comp in tier.map(|t| t.components.as_slice()).unwrap_or(&[]) {
                match comp.kind {
                    Kind::Flat => {
                        lines.push(format!("{}: {} a month", comp.label, money(comp.amount_cents as f64)));
                        amounts.push(comp.amount_cents as f64);
                    }
                    Kind::PerSeat => {
                        lines.push(format!("{}: {} a seat a month", comp.label, money(comp.amount_cents as f64)));
                        amounts.push(comp.amount_cents as f64);
                    }
                    Kind::Usage => {
                        let incl = if comp.included > 0 { format!(", the first {} included each month", crate::emails::count(comp.included)) } else { String::new() };
                        lines.push(format!("{}: {} a {}{incl}", comp.label, money(comp.unit_cents), comp.unit_label));
                        amounts.push(comp.unit_cents);
                    }
                }
            }
            let starts = chrono::DateTime::from_timestamp(c.period_end, 0).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
            Some(Facts {
                customer_id: c.id.clone(),
                name: c.name.clone(),
                email: c.email.clone(),
                plan_name: c.plan_name.clone(),
                new_plan: tier.map(|t| t.name.clone()).unwrap_or_else(|| model.name.clone()),
                old_cents,
                new_cents,
                first_cents: first,
                starts,
                lines,
                amounts,
            })
        })
        .collect()
}

pub fn count(v: i64) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn long_date(ymd: &str) -> String {
    chrono::NaiveDate::parse_from_str(ymd, "%Y-%m-%d").map(|d| d.format("%-d %B %Y").to_string()).unwrap_or_else(|_| ymd.to_string())
}

/// the plain email, written from the numbers only. used without an AI key, and for any draft that fails the check
pub fn template(f: &Facts, company: &str) -> Draft {
    let start = long_date(&f.starts);
    let change = if f.new_cents > f.old_cents {
        format!("Your monthly bill moves from {} to about {}.", money(f.old_cents as f64), money(f.new_cents as f64))
    } else if f.new_cents < f.old_cents {
        format!("Your monthly bill goes down, from {} to about {}.", money(f.old_cents as f64), money(f.new_cents as f64))
    } else {
        format!("At your current use, your monthly bill stays at {}.", money(f.old_cents as f64))
    };
    let first = f.first_cents.map(|c| format!("\n\nTo make the change gradual, your first bill on the new plan is capped at {}.", money(c as f64))).unwrap_or_default();
    let lines = if f.lines.is_empty() { String::new() } else { format!("\n\nThe new plan, {}:\n{}", f.new_plan, f.lines.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")) };
    Draft {
        customer_id: f.customer_id.clone(),
        name: f.name.clone(),
        email: f.email.clone(),
        subject: format!("Your {company} pricing from {start}"),
        body: format!(
            "Hi {name} team,\n\nWe are changing how {company} prices AI use, so the price follows the work our AI does for you. Nothing changes before your renewal on {start}; you finish the month you paid for on your current plan, {plan}.\n\n{change}{first}{lines}\n\nIf you have questions, or want to talk about your plan, reply to this email.\n\nThe {company} team",
            name = f.name,
            plan = f.plan_name,
        ),
        source: "template".into(),
    }
}

/// every money amount the text quotes, in cents. "$1,299.50" and "13c" both count
pub fn amounts_in(text: &str) -> Vec<f64> {
    let b: Vec<char> = text.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let dollar = b[i] == '$';
        let start = if dollar { i + 1 + usize::from(b.get(i + 1) == Some(&' ')) } else { i };
        let boundary = i == 0 || !b[i - 1].is_alphanumeric();
        if (dollar || boundary) && b.get(start).is_some_and(|c| c.is_ascii_digit()) {
            let mut j = start;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == ',' || (b[j] == '.' && b.get(j + 1).is_some_and(|c| c.is_ascii_digit()))) {
                j += 1;
            }
            let num: String = b[start..j].iter().filter(|c| **c != ',').collect();
            let rest: String = b[j..b.len().min(j + 6)].iter().collect();
            let unit_c = !dollar && (rest.starts_with("c ") || rest.starts_with("c.") || rest.starts_with("c,") || rest == "c" || rest.starts_with(" cents") || rest.starts_with("cents"));
            if let Ok(v) = num.trim_end_matches('.').parse::<f64>() {
                if dollar {
                    out.push(v * 100.0);
                } else if unit_c {
                    out.push(v);
                }
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    out
}

/// true when every amount in the draft is one of the customer's own numbers
pub fn checked(d: &Draft, f: &Facts) -> bool {
    amounts_in(&format!("{}\n{}", d.subject, d.body)).iter().all(|a| f.amounts.iter().any(|b| (a - b).abs() < 0.6))
}

/// the model writes every email in one call; partial drafts arrive while it writes
pub async fn write(ws: &str, cfg: &Config, key: &str, company: &str, model: &PricingModel, facts: &[Facts], on_partial: impl FnMut(&Value)) -> Result<Vec<Draft>> {
    let customers: Vec<Value> = facts
        .iter()
        .map(|f| {
            json!({
                "customer_id": f.customer_id, "name": f.name, "current_plan": f.plan_name, "new_plan": f.new_plan,
                "monthly_bill_today": money(f.old_cents as f64), "monthly_bill_after": money(f.new_cents as f64),
                "first_bill_capped_at": f.first_cents.map(|c| money(c as f64)),
                "new_price_starts": long_date(&f.starts), "new_plan_charges": f.lines,
            })
        })
        .collect();
    let item = json!({
        "type": "object", "additionalProperties": false,
        "required": ["customer_id", "subject", "body"],
        "properties": {"customer_id": {"type": "string"}, "subject": {"type": "string"}, "body": {"type": "string"}}
    });
    let schema = json!({"type": "object", "additionalProperties": false, "required": ["emails"], "properties": {"emails": {"type": "array", "items": item}}});
    let v = llm::stream_json(
        llm::Call {
            ws,
            cfg,
            key,
            purpose: "Customer emails: draft the price change notice for each customer you move",
            system: "you write short, honest emails from a software company to its business customers about a price change. \
                one email per customer in the list, in the same order. plain text, no markdown, no emojis, sentence case. \
                say what changes, when (the new price starts at their renewal, they keep the month they paid for), and what they will pay. \
                quote money only as written in the customer's numbers; never invent a number, a discount or a promise. \
                mention the capped first bill when there is one. 90 to 160 words. greet the customer's team by company name, \
                and sign off as the company's team. the subject is under 70 characters.",
            user: json!({"company": company, "pricing_model": model.name, "why": model.headline, "customers": customers}).to_string(),
            schema_name: "customer_emails",
            schema,
        },
        on_partial,
    )
    .await?;
    let got = v["emails"].as_array().cloned().unwrap_or_default();
    Ok(facts
        .iter()
        .map(|f| {
            let ai = got.iter().find(|e| e["customer_id"].as_str() == Some(f.customer_id.as_str())).map(|e| Draft {
                customer_id: f.customer_id.clone(),
                name: f.name.clone(),
                email: f.email.clone(),
                subject: e["subject"].as_str().unwrap_or("").trim().to_string(),
                body: strip_subject(e["body"].as_str().unwrap_or("")),
                source: "ai".into(),
            });
            match ai {
                Some(d) if !d.subject.is_empty() && !d.body.is_empty() && checked(&d, f) => d,
                _ => template(f, company),
            }
        })
        .collect())
}

/// the model sometimes repeats the subject as the first line of the body
fn strip_subject(body: &str) -> String {
    let b = body.trim();
    match b.split_once('\n') {
        Some((first, rest)) if first.trim_start().to_lowercase().starts_with("subject:") => rest.trim().to_string(),
        _ => b.to_string(),
    }
}

/// stops visitors on the shared demo from running up the model bill: a few written sets an hour, then the template
pub fn demo_budget() -> bool {
    use std::sync::Mutex;
    static CALLS: Mutex<Vec<i64>> = Mutex::new(Vec::new());
    let now = chrono::Utc::now().timestamp();
    let mut c = CALLS.lock().unwrap();
    c.retain(|t| now - t < 3600);
    if c.len() >= 12 {
        return false;
    }
    c.push(now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            customer_id: "cus_1".into(),
            name: "Acme".into(),
            email: "billing@acme.test".into(),
            plan_name: "Team".into(),
            new_plan: "Team credits".into(),
            old_cents: 53_900,
            new_cents: 62_356,
            first_cents: Some(59_290),
            starts: "2027-01-02".into(),
            lines: vec![],
            amounts: vec![53_900.0, 62_356.0, 59_290.0, 89_900.0, 13.0],
        }
    }

    #[test]
    fn a_draft_that_quotes_a_number_the_customer_does_not_have_is_refused() {
        let f = facts();
        let ok = Draft { customer_id: "cus_1".into(), name: "Acme".into(), email: String::new(), subject: "New pricing".into(), body: "From $539 to $623.56, first bill capped at $592.90, extra sessions 13c each, platform $899.".into(), source: "ai".into() };
        assert!(checked(&ok, &f));
        let made_up = Draft { body: "From $539 to $623.56, and a 20% discount: $499.".into(), ..ok.clone() };
        assert!(!checked(&made_up, &f));
        // the template only ever quotes the customer's own numbers
        assert!(checked(&template(&f, "tutorly"), &f));
    }
}
