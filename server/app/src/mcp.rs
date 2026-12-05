//! pricelab as an MCP server, so Claude, ChatGPT or any MCP client can ask about a
//! workspace's margin. streamable http, json responses only, six read-only tools.
//! a client reaches one workspace with that workspace's token (a bearer header, or
//! the token in the url for apps that only take a url). the public demo answers on
//! /mcp/demo with demo data only. nothing here writes to stripe or to the workspace.

use crate::{
    margin::Analysis,
    pricing::Proposals,
    replay::Replay,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// the url path segment for the public demo
pub const DEMO: &str = "demo";

pub fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.trim().as_bytes()))
}

pub fn new_token() -> String {
    format!("plm_{}{}", uuid::Uuid::new_v4().simple(), &uuid::Uuid::new_v4().simple().to_string()[..8])
}

fn usd(cents: i64) -> String {
    let neg = cents < 0;
    let c = cents.abs();
    let d = c / 100;
    let s = d.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    format!("{}${}.{:02}", if neg { "-" } else { "" }, out, c % 100)
}

/// one price component in plain words, the same in MCP and /v1
pub fn price_words(c: &crate::pricing::Component) -> String {
    match c.kind {
        crate::pricing::Kind::Usage => format!("{}: {} cents a {} after {} included a month", c.label, (c.unit_cents * 100.0).round() / 100.0, c.unit_label, c.included),
        crate::pricing::Kind::PerSeat => format!("{}: {} a seat a month", c.label, usd(c.amount_cents)),
        crate::pricing::Kind::Flat => format!("{}: {} a month", c.label, usd(c.amount_cents)),
    }
}

pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub input: fn() -> Value,
}

fn no_input() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

fn limit_input() -> Value {
    json!({"type": "object", "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "How many customers to return, worst first. Default 20."}}, "additionalProperties": false})
}

pub const TOOLS: [Tool; 6] = [
    Tool {
        name: "margin_summary",
        title: "Margin summary",
        description: "Gross margin for the last 90 days: what customers were billed, what their AI cost, margin by plan and by feature, and this week's alarm. Read only.",
        input: no_input,
    },
    Tool {
        name: "losing_customers",
        title: "Customers losing money",
        description: "Customers whose AI cost is higher than what they pay, worst first, with plan, billed, cost, margin and the feature that costs most. Read only.",
        input: limit_input,
    },
    Tool {
        name: "replay_results",
        title: "Replay results",
        description: "How each drafted pricing model would have billed the last 90 days, priced by Stripe invoice previews: revenue, AI cost, margin, customers losing money, who pays more or less. Read only.",
        input: no_input,
    },
    Tool {
        name: "pricing_models",
        title: "Pricing models",
        description: "The drafted pricing models with their tiers and prices, the recommended one, and why. Read only.",
        input: no_input,
    },
    Tool {
        name: "data_sources_coverage",
        title: "Data sources coverage",
        description: "Where the AI cost comes from (Stripe, Metronome, AI providers), the state of each source, and how much of the cost is matched to a customer exactly, by name, split by usage, or not at all. Read only.",
        input: no_input,
    },
    Tool {
        name: ONTOLOGY_TOOL,
        title: "Pricing ontology",
        description: "The business's pricing map: plans, features and their units, what counts as a resolved task, the cost basis and the margin target, with its version and whether it is approved or still a draft. Read only.",
        input: no_input,
    },
];

/// answered by the server from the workspace database (see `ontology_answer`), not by `call`
pub const ONTOLOGY_TOOL: &str = "pricing_ontology";

/// the pricing_ontology answer: the approved version, else the draft, said plainly
pub fn ontology_answer(business: &str, demo: bool, approved: bool, saved: bool, ontology: Value) -> Value {
    let status = match (approved, saved) {
        (true, _) => "approved",
        (false, true) => "draft, not approved yet",
        (false, false) => "draft built just now from Stripe, not saved and not approved",
    };
    json!({"business": business, "demo_data": demo, "status": status, "ontology": ontology})
}

pub fn tools_list() -> Value {
    json!({"tools": TOOLS.iter().map(|t| json!({
        "name": t.name, "title": t.title, "description": t.description, "inputSchema": (t.input)(),
        "annotations": {"title": t.title, "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
    })).collect::<Vec<_>>()})
}

/// what one workspace holds, read from its database
pub struct Data {
    pub demo: bool,
    pub business: String,
    pub analysis: Option<Analysis>,
    pub replay: Option<Replay>,
    pub proposals: Option<Proposals>,
    pub sources: Option<crate::sources::Report>,
}

fn missing(what: &str, step: &str) -> Value {
    json!({"ready": false, "message": format!("No {what} yet. Run {step} in pricelab first.")})
}

pub fn call(d: &Data, name: &str, args: &Value) -> Option<Value> {
    let head = json!({"business": d.business, "demo_data": d.demo});
    let body = match name {
        "margin_summary" => match &d.analysis {
            None => missing("margin check", "Check margin"),
            Some(a) => json!({
                "as_of": chrono::DateTime::from_timestamp(a.as_of, 0).map(|t| t.format("%Y-%m-%d").to_string()),
                "window": "last 90 days",
                "customers": a.totals.customers,
                "billed": usd(a.totals.billed_cents),
                "ai_cost": usd(a.totals.cost_cents),
                "gross_margin_pct": a.totals.margin_pct,
                "customers_losing_money": a.totals.loss_customers,
                "failed_payments": a.totals.failed_payments,
                "alarm": {"level": a.alarm.level, "headline": a.alarm.headline, "detail": a.alarm.detail, "leak_per_month": usd(a.alarm.leak_per_month_cents)},
                "by_plan": a.by_plan.iter().map(|p| json!({"plan": p.plan_name, "customers": p.customers, "billed": usd(p.billed_cents), "ai_cost": usd(p.cost_cents), "margin_pct": p.margin_pct, "losing_money": p.loss_customers})).collect::<Vec<_>>(),
                "by_feature": a.by_feature.iter().map(|f| json!({"feature": f.name, "units": f.units, "ai_cost": usd(f.cost_cents), "share_of_cost_pct": f.cost_share, "cost_per_unit_cents": (f.unit_cost_cents * 100.0).round() / 100.0, "cost_on_losing_customers": usd(f.cost_on_loss_cents)})).collect::<Vec<_>>(),
            }),
        },
        "losing_customers" => match &d.analysis {
            None => missing("margin check", "Check margin"),
            Some(a) => {
                let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
                let mut losing: Vec<_> = a.customers.iter().filter(|c| c.loss).collect();
                losing.sort_by_key(|c| c.margin_cents);
                json!({
                    "window": "last 90 days",
                    "total_losing": losing.len(),
                    "customers": losing.iter().take(limit).map(|c| json!({
                        "name": c.name, "plan": c.plan_name, "billed": usd(c.billed_cents), "ai_cost": usd(c.cost_cents),
                        "margin": usd(c.margin_cents), "margin_pct": c.margin_pct, "costliest_feature": a.by_feature.iter().find(|f| f.event == c.top_feature).map(|f| f.name.clone()).unwrap_or_else(|| c.top_feature.clone()), "failed_payment": c.failed_payment,
                    })).collect::<Vec<_>>(),
                })
            }
        },
        "replay_results" => match &d.replay {
            Some(r) if r.status == "done" => {
                use pricelab_core::{engine::PricedBy, replay::PricingSource};

                let row = |m: &crate::replay::ModelResult, source: PricingSource| {
                    let mut result = json!({
                    "model": m.name, "revenue": usd(m.revenue_cents), "ai_cost": usd(m.cost_cents), "margin_pct": m.margin_pct,
                    "customers_losing_money": m.loss_customers, "pay_more": m.pay_more, "pay_less": m.pay_less, "same": m.same,
                    "median_change_pct": m.median_change_pct, "biggest_rise": m.biggest_rise.as_ref().map(|(n, p)| json!({"customer": n, "pct": p})),
                    });
                    if m.priced_by == PricedBy::Engine {
                        result["priced_by"] = json!(source.as_str());
                        if let Some(words) = source.words() {
                            result["priced_by_words"] = json!(words);
                        }
                    }
                    result
                };
                let models: Vec<_> = r.results.iter().map(|m| row(m, r.pricing_source(m))).collect();
                let window = if models.iter().any(|m| m.get("priced_by_words").is_some()) {
                    "last 90 days, using the pricing source shown on each model"
                } else {
                    "last 90 days, each customer and month priced by a Stripe invoice preview"
                };
                json!({
                    "window": window,
                    "stripe_previews": r.stripe_previews,
                    "today": row(&r.baseline, PricingSource::Stripe),
                    "models": models,
                })
            }
            _ => missing("finished replay", "Replay"),
        },
        "pricing_models" => match &d.proposals {
            None => missing("pricing models", "Pricing"),
            Some(p) => json!({
                "recommended": p.models.iter().find(|m| m.id == p.recommended).map(|m| m.name.clone()),
                "why": p.recommendation,
                "target_margin_pct": p.target_margin_pct,
                "usage_priced_at": format!("about {} the AI cost of a unit", crate::pricing::markup_label(p.target_margin_pct)),
                "models": p.models.iter().map(|m| json!({
                    "id": m.id, "name": m.name, "headline": m.headline, "reasoning": m.reasoning, "risks": m.risks,
                    "tiers": m.tiers.iter().map(|t| json!({
                        "replaces_plan": t.plan, "name": t.name,
                        "prices": t.components.iter().map(price_words).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            }),
        },
        "data_sources_coverage" => match &d.sources {
            None => missing("data source read", "Data, then Read sources,"),
            Some(r) => {
                let c = &r.coverage;
                let pct = |v: i64| if c.total_micros > 0 { (v as f64 / c.total_micros as f64 * 1000.0).round() / 10.0 } else { 0.0 };
                let src = |s: &crate::sources::SourceView| json!({"source": s.name, "state": s.state, "detail": s.detail, "next": s.next, "cost": usd(s.cost_micros / 10_000)});
                json!({
                    "window": "last 30 days",
                    "total_ai_cost": usd(c.total_micros / 10_000),
                    "matched_exactly_pct": pct(c.exact_micros),
                    "matched_by_name_pct": pct(c.name_micros),
                    "split_by_usage_pct": pct(c.allocated_micros),
                    "not_matched_pct": pct(c.unallocated_micros),
                    "customers_with_cost": c.customers_with_cost,
                    "sources": std::iter::once(&r.stripe).chain(std::iter::once(&r.metronome)).chain(r.providers.iter()).map(src).collect::<Vec<_>>(),
                })
            }
        },
        _ => return None,
    };
    let mut out = head;
    if let (Some(o), Some(b)) = (out.as_object_mut(), body.as_object()) {
        o.extend(b.clone());
    }
    Some(out)
}

pub fn instructions(demo: bool) -> String {
    let base = "pricelab checks whether each customer of an AI product pays more than the AI they use costs. Use these read-only tools to answer questions about margin, customers losing money, drafted pricing models and how they would have billed. Money values are in US dollars.";
    if demo {
        format!("{base} This is the public demo: pipwick, a made-up AI coding assistant in a Stripe sandbox. Say so when you answer.")
    } else {
        base.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_listed_read_only_and_unknown_tools_are_refused() {
        let l = tools_list();
        let tools = l["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6);
        assert!(tools.iter().all(|t| t["annotations"]["readOnlyHint"] == json!(true)));
        let d = Data { demo: true, business: "tutorly".into(), analysis: None, replay: None, proposals: None, sources: None };
        assert_eq!(call(&d, "margin_summary", &json!({})).unwrap()["ready"], json!(false));
        assert!(call(&d, "delete_everything", &json!({})).is_none());
        assert_ne!(hash("plm_a"), hash("plm_b"));
    }
}
