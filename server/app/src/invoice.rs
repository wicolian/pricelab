//! invoices customers can question before they pay. the owner (and, through a private link,
//! the customer) sees the next invoice as stripe will make it, from stripe's invoice preview,
//! with every line explained in plain words. the customer can ask about a line; the owner can
//! answer with a credit, which goes on as a pending invoice item, so it lands on the draft
//! before it is final. every amount is stripe's; the ai only writes the explanation.

use crate::{
    config::Config,
    db::Db,
    llm,
    stripe::{i, s, Form, Stripe},
    sync::Customer,
};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_QUESTION: usize = 500;
pub const MAX_OPEN: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Line {
    /// stable for one preview: the line's position and description
    pub key: String,
    pub description: String,
    pub amount: i64,
    pub quantity: i64,
    pub period_start: i64,
    pub period_end: i64,
    /// plan, usage, proration, credit, discount, tax or other
    pub kind: String,
    pub explain: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Question {
    pub id: String,
    pub customer: String,
    pub line_key: String,
    pub line: String,
    pub text: String,
    pub at: i64,
    /// open, credited
    pub status: String,
    pub credit_cents: i64,
    pub credit_id: Option<String>,
    pub reply: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Preview {
    pub customer: String,
    pub name: String,
    pub plan: String,
    pub currency: String,
    pub period_start: i64,
    pub period_end: i64,
    /// when stripe will make the invoice final and charge it
    pub bills_at: i64,
    pub lines: Vec<Line>,
    pub subtotal: i64,
    pub discount: i64,
    pub tax: i64,
    pub total: i64,
    /// who wrote the explanations: the model, or the plain template and why
    pub explain_source: String,
    pub questions: Vec<Question>,
    pub link: Option<String>,
}

fn kind_of(l: &Value) -> String {
    let desc = s(&l["description"]).to_lowercase();
    let amount = i(&l["amount"]);
    let proration = l["parent"]["subscription_item_details"]["proration"].as_bool().or(l["proration"].as_bool()).unwrap_or(false);
    let metered = l["pricing"]["price_details"]["price"].is_string() && desc.contains(" × ") && l["quantity"].is_null();
    if proration || desc.contains("unused time") || desc.contains("remaining time") {
        "proration"
    } else if amount < 0 {
        "credit"
    } else if desc.contains("tier") || metered || desc.contains("usage") {
        "usage"
    } else if l["parent"]["type"].as_str() == Some("invoice_item_details") {
        "other"
    } else {
        "plan"
    }
    .into()
}

pub fn money(cents: i64, cur: &str) -> String {
    let v = cents as f64 / 100.0;
    let sym = match cur {
        "usd" => "$",
        "gbp" => "£",
        "eur" => "€",
        "inr" => "₹",
        _ => "",
    };
    let sign = if v < 0.0 { "-" } else { "" };
    if sym.is_empty() {
        format!("{sign}{:.2} {}", v.abs(), cur.to_uppercase())
    } else if (v.fract()).abs() < 0.005 {
        format!("{sign}{sym}{:.0}", v.abs())
    } else {
        format!("{sign}{sym}{:.2}", v.abs())
    }
}

fn date(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%b %-d").to_string()).unwrap_or_default()
}

/// the explanation when there is no model: honest and short, from the line's own numbers
pub fn template(l: &Line, cur: &str, plan: &str) -> String {
    let span = if l.period_start > 0 && l.period_end > l.period_start { format!(" for {} to {}", date(l.period_start), date(l.period_end)) } else { String::new() };
    match l.kind.as_str() {
        "plan" => format!("Your {plan} subscription{span}. This is the regular monthly charge, {}.", money(l.amount, cur)),
        "usage" => format!("What you used{span}, priced by your plan's usage rates: {}.", money(l.amount, cur)),
        "proration" if l.amount < 0 => format!("A credit for the part of the month you had already paid on your old plan: {}.", money(l.amount, cur)),
        "proration" => format!("The new plan for the rest of the current month, after a plan change: {}.", money(l.amount, cur)),
        "credit" => format!("A credit from the team, taken off this invoice: {}.", money(l.amount, cur)),
        _ => format!("A one-off charge on this invoice: {}.", money(l.amount, cur)),
    }
}

/// the next invoice as stripe will make it
pub async fn preview(st: &Stripe, c: &Customer) -> Result<Preview> {
    let st = st.why("Invoice preview: the next invoice for one customer, line by line");
    let sub = c.subscription_id.as_deref().ok_or_else(|| anyhow!("{} has no subscription, so there is no next invoice", c.name))?;
    let v = st
        .post("/v1/invoices/create_preview", &Form::new().set("customer", &c.id).set("subscription", sub).set("expand[]", "lines.data.pricing.price_details.price"))
        .await?;
    let cur = v["currency"].as_str().unwrap_or("usd").to_string();
    let mut lines = vec![];
    for (n, l) in v["lines"]["data"].as_array().into_iter().flatten().enumerate() {
        let mut line = Line {
            key: format!("{n}:{}", s(&l["description"])),
            description: s(&l["description"]),
            amount: i(&l["amount"]),
            quantity: l["quantity"].as_i64().unwrap_or(0),
            period_start: i(&l["period"]["start"]),
            period_end: i(&l["period"]["end"]),
            kind: kind_of(l),
            explain: String::new(),
        };
        line.explain = template(&line, &cur, &c.plan_name);
        lines.push(line);
    }
    let discount: i64 = v["total_discount_amounts"].as_array().into_iter().flatten().map(|d| i(&d["amount"])).sum();
    let tax: i64 = v["total_taxes"].as_array().into_iter().flatten().map(|t| i(&t["amount"])).sum::<i64>() + i(&v["tax"]);
    Ok(Preview {
        customer: c.id.clone(),
        name: c.name.clone(),
        plan: c.plan_name.clone(),
        currency: cur,
        period_start: i(&v["period_start"]),
        period_end: i(&v["period_end"]),
        bills_at: v["next_payment_attempt"].as_i64().or(v["automatically_finalizes_at"].as_i64()).unwrap_or(c.period_end),
        lines,
        subtotal: i(&v["subtotal"]),
        discount,
        tax,
        total: i(&v["total"]),
        explain_source: "Plain template".into(),
        ..Default::default()
    })
}

fn hash(p: &Preview) -> String {
    let mut h: u64 = 1469598103934665603;
    for l in &p.lines {
        for b in format!("{}|{}|{}", l.description, l.amount, l.kind).bytes() {
            h = (h ^ b as u64).wrapping_mul(1099511628211);
        }
    }
    format!("{h:016x}")
}

/// explanations from the model, cached per customer and invoice so a page reload costs nothing.
/// on any failure the template stays and the source says why
pub async fn explain(p: &mut Preview, ws: &str, cfg: &Config, key: Option<&str>, db: &Db, company: &str) {
    let k = format!("inv_explain:{}:{}", p.customer, hash(p));
    if let Ok(Some((source, texts))) = db.get::<(String, Vec<String>)>(&k) {
        if texts.len() == p.lines.len() {
            for (l, t) in p.lines.iter_mut().zip(texts) {
                l.explain = t;
            }
            p.explain_source = source;
            return;
        }
    }
    let Some(key) = key else {
        p.explain_source = "Plain template (no AI key here)".into();
        return;
    };
    let lines: Vec<Value> = p
        .lines
        .iter()
        .map(|l| {
            json!({"description": l.description, "amount": money(l.amount, &p.currency), "kind": l.kind,
                "quantity": l.quantity, "from": date(l.period_start), "to": date(l.period_end)})
        })
        .collect();
    let schema = json!({"type": "object", "additionalProperties": false, "required": ["lines"],
        "properties": {"lines": {"type": "array", "items": {"type": "string"}}}});
    let r = llm::stream_json(
        llm::Call {
            ws,
            cfg,
            key,
            purpose: "Invoice: explain each line of a customer's next invoice in plain words",
            system: "you explain the lines of a software invoice to the business customer who will pay it. one explanation per line, \
                in the same order. one or two short sentences each, plain words, second person, sentence case, no markdown. \
                say what the line is for and why it has this amount. use only the numbers given; never invent a number, \
                a discount, a reason or a promise. a negative amount is a credit. a proration line is a plan change part way \
                through the month.",
            user: json!({"company": company, "customer": p.name, "plan": p.plan, "total": money(p.total, &p.currency), "lines": lines}).to_string(),
            schema_name: "invoice_lines",
            schema,
        },
        |_| {},
    )
    .await;
    match r {
        Ok(v) => {
            let texts: Vec<String> = v["lines"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
            if texts.len() == p.lines.len() && texts.iter().all(|t| !t.trim().is_empty()) {
                for (l, t) in p.lines.iter_mut().zip(&texts) {
                    l.explain = t.clone();
                }
                p.explain_source = format!("Written by {}", cfg.llm_model);
                let _ = db.put(&k, &(p.explain_source.clone(), texts));
            } else {
                p.explain_source = "Plain template (the model answered with the wrong number of lines)".into();
            }
        }
        Err(e) => p.explain_source = format!("Plain template ({} failed: {})", cfg.llm_model, crate::pricing::short_err(&e)),
    }
}

pub fn questions(db: &Db, customer: Option<&str>) -> Vec<Question> {
    let all: Vec<Question> = db.get("inv_questions").ok().flatten().unwrap_or_default();
    let mut v: Vec<Question> = all.into_iter().filter(|q| customer.is_none_or(|c| q.customer == c)).collect();
    v.sort_by_key(|q| -q.at);
    v
}

pub fn ask(db: &Db, customer: &str, line_key: &str, line: &str, text: &str) -> Result<Question> {
    let text = text.trim();
    if text.is_empty() {
        return Err(anyhow!("Write your question first"));
    }
    if text.chars().count() > MAX_QUESTION {
        return Err(anyhow!("Keep it under {MAX_QUESTION} characters"));
    }
    let mut all: Vec<Question> = db.get("inv_questions")?.unwrap_or_default();
    if all.iter().filter(|q| q.customer == customer && q.status == "open").count() >= MAX_OPEN {
        return Err(anyhow!("There are already {MAX_OPEN} open questions on this invoice"));
    }
    let q = Question {
        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
        customer: customer.into(),
        line_key: line_key.into(),
        line: line.into(),
        text: text.into(),
        at: chrono::Utc::now().timestamp(),
        status: "open".into(),
        ..Default::default()
    };
    all.push(q.clone());
    all.retain(|x| chrono::Utc::now().timestamp() - x.at < 30 * 86_400);
    db.put("inv_questions", &all)?;
    Ok(q)
}

/// a credit on the next invoice: a negative pending invoice item on the subscription, so it is on the
/// draft before stripe makes it final
pub async fn credit(st: &Stripe, db: &Db, c: &Customer, cents: i64, currency: &str, reason: &str, question: Option<&str>) -> Result<String> {
    if cents <= 0 {
        return Err(anyhow!("A credit must be more than zero"));
    }
    if cents > c.mrr_cents.max(1).saturating_mul(2).max(100_000) {
        return Err(anyhow!("That credit is more than this customer pays, check the amount"));
    }
    let reason = reason.trim();
    let desc = if reason.is_empty() { "Credit from the team".to_string() } else { format!("Credit: {}", reason.chars().take(120).collect::<String>()) };
    let st = st.why("Invoice credit: take an amount off the customer's next invoice before it is final");
    let mut f = Form::new()
        .set("customer", &c.id)
        .set("amount", -cents)
        .set("currency", currency)
        .set("description", &desc)
        .set("metadata[pricelab_role]", "invoice_credit");
    if let Some(sub) = &c.subscription_id {
        f.push("subscription", sub);
    }
    if let Some(q) = question {
        f.push("metadata[pricelab_question]", q);
    }
    let item = st.post("/v1/invoiceitems", &f).await?;
    let id = s(&item["id"]);
    if let Some(qid) = question {
        let mut all: Vec<Question> = db.get("inv_questions")?.unwrap_or_default();
        if let Some(q) = all.iter_mut().find(|q| q.id == qid) {
            q.status = "credited".into();
            q.credit_cents = cents;
            q.credit_id = Some(id.clone());
            q.reply = Some(format!("{} credited on this invoice. {}", money(cents, currency), reason));
        }
        db.put("inv_questions", &all)?;
    }
    Ok(id)
}
