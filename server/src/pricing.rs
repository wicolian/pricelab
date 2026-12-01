//! three pricing models for the business: seat plus overage, unified credits,
//! and pay per output. a data-driven draft is computed first (unit costs and
//! usage percentiles per plan), then the llm tunes the numbers inside guard
//! rails and writes the reasoning in plain words.

use crate::{config::Config, margin::Analysis, sync::Snapshot};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Flat,
    PerSeat,
    Usage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Component {
    pub key: String,
    pub label: String,
    pub kind: Kind,
    /// usage source: a meter event_name or "credits"
    pub source: Option<String>,
    pub unit_label: String,
    /// flat fee or price per seat, in cents
    pub amount_cents: i64,
    /// free units per month before the unit price starts
    pub included: i64,
    /// price per unit after the included units, in cents (can be fractional)
    pub unit_cents: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tier {
    /// the current plan these customers move from
    pub plan: String,
    pub name: String,
    pub components: Vec<Component>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingModel {
    pub id: String,
    pub name: String,
    pub headline: String,
    pub reasoning: Vec<String>,
    pub risks: Vec<String>,
    /// credits burned per unit of each meter (credits model only)
    pub credit_rates: BTreeMap<String, f64>,
    pub credit_cents: f64,
    pub tiers: Vec<Tier>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proposals {
    pub generated_at: i64,
    pub source: String,
    pub recommended: String,
    pub recommendation: String,
    pub models: Vec<PricingModel>,
    pub hash: String,
}

impl PricingModel {
    pub fn tier_for(&self, plan: &str) -> Option<&Tier> {
        self.tiers.iter().find(|t| t.plan == plan).or_else(|| self.tiers.first())
    }

    /// units a component bills for one customer-month
    pub fn quantity(&self, comp: &Component, seats: i64, usage: &BTreeMap<String, f64>) -> f64 {
        match comp.kind {
            Kind::Flat => 1.0,
            Kind::PerSeat => seats.max(1) as f64,
            Kind::Usage => match comp.source.as_deref() {
                Some("credits") => self
                    .credit_rates
                    .iter()
                    .map(|(k, rate)| usage.get(k).copied().unwrap_or(0.0) * rate)
                    .sum::<f64>()
                    .round(),
                Some(src) => usage.get(src).copied().unwrap_or(0.0).round(),
                None => 0.0,
            },
        }
    }
}

fn nice_cents(c: f64) -> f64 {
    // round a unit price to something a person would print on a pricing page
    if c >= 100.0 {
        (c / 50.0).round() * 50.0
    } else if c >= 10.0 {
        c.round()
    } else if c >= 1.0 {
        (c * 2.0).round() / 2.0
    } else {
        (c * 100.0).round() / 100.0
    }
}

fn nice_units(u: f64) -> i64 {
    if u <= 0.0 {
        return 0;
    }
    let mag = 10f64.powi((u.log10().floor() as i32 - 1).max(0));
    ((u / mag).round() * mag) as i64
}

fn percentile(mut v: Vec<f64>, p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let idx = ((v.len() - 1) as f64 * p).round() as usize;
    v[idx]
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanStats {
    pub plan: String,
    pub plan_name: String,
    pub customers: usize,
    pub current_price_cents: i64,
    pub per_seat: bool,
    pub median_seats: f64,
    /// monthly units per account: (median, p75)
    pub usage: BTreeMap<String, (f64, f64)>,
    pub median_monthly_cost_cents: f64,
}

pub fn plan_stats(snap: &Snapshot) -> Vec<PlanStats> {
    let mut plans: BTreeMap<String, Vec<&crate::sync::Customer>> = BTreeMap::new();
    for c in &snap.customers {
        plans.entry(c.plan.clone()).or_default().push(c);
    }
    plans
        .into_iter()
        .map(|(plan, cs)| {
            let mut usage = BTreeMap::new();
            for m in &snap.meters {
                let per_month: Vec<f64> = cs
                    .iter()
                    .flat_map(|c| c.months.iter().map(|mo| mo.usage.get(&m.event_name).copied().unwrap_or(0.0)))
                    .collect();
                usage.insert(m.event_name.clone(), (percentile(per_month.clone(), 0.5), percentile(per_month, 0.75)));
            }
            let costs: Vec<f64> =
                cs.iter().flat_map(|c| c.months.iter().map(|m| m.cost_micros as f64 / 10_000.0)).collect();
            let per_seat = cs.iter().any(|c| c.seats > 1 && c.mrr_cents > 0 && c.mrr_cents % c.seats == 0 && c.mrr_cents / c.seats < 20_000);
            let price = cs
                .iter()
                .map(|c| if per_seat { c.mrr_cents / c.seats.max(1) } else { c.mrr_cents })
                .max()
                .unwrap_or(0);
            PlanStats {
                plan_name: cs[0].plan_name.clone(),
                customers: cs.len(),
                current_price_cents: price,
                per_seat,
                median_seats: percentile(cs.iter().map(|c| c.seats as f64).collect(), 0.5),
                usage,
                median_monthly_cost_cents: percentile(costs, 0.5),
                plan,
            }
        })
        .collect()
}

/// unit cost in cents per meter, from cost events / usage
pub fn unit_costs(a: &Analysis) -> BTreeMap<String, f64> {
    a.by_feature.iter().map(|f| (f.event.clone(), f.unit_cost_cents)).collect()
}

const TARGET_COST_SHARE: f64 = 0.33; // aim for roughly 67% gross margin on usage

pub fn draft(snap: &Snapshot, a: &Analysis) -> Vec<PricingModel> {
    let stats = plan_stats(snap);
    let uc = unit_costs(a);
    // features that cost money, most expensive first
    let mut costly: Vec<(String, f64)> = a
        .by_feature
        .iter()
        .filter(|f| f.cost_cents > 0)
        .map(|f| (f.event.clone(), f.cost_share))
        .collect();
    costly.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap());
    let free_meters: Vec<String> =
        a.by_feature
            .iter()
            .filter(|f| f.cost_cents == 0 && f.units > 0.0 && !f.event.ends_with("credits"))
            .map(|f| f.event.clone())
            .collect();
    let name_of = |ev: &str| {
        snap.meters.iter().find(|m| m.event_name == ev).map(|m| m.display_name.clone()).unwrap_or(ev.to_string())
    };
    let short = |ev: &str| ev.split('_').last().unwrap_or(ev).to_string();
    let base = |p: &PlanStats| -> Component {
        Component {
            key: if p.per_seat { "seat".into() } else { "platform".into() },
            label: if p.per_seat { "Seat".into() } else { "Platform fee".into() },
            kind: if p.per_seat { Kind::PerSeat } else { Kind::Flat },
            source: None,
            unit_label: if p.per_seat { "seat".into() } else { "month".into() },
            amount_cents: p.current_price_cents,
            included: 0,
            unit_cents: 0.0,
        }
    };

    // 1. seat plus overage: keep today's price, include a normal month, charge the excess
    let seat = PricingModel {
        id: "seat_overage".into(),
        name: "Seat plus overage".into(),
        headline: String::new(),
        reasoning: vec![],
        risks: vec![],
        credit_rates: BTreeMap::new(),
        credit_cents: 0.0,
        tiers: stats
            .iter()
            .map(|p| {
                let mut comps = vec![base(p)];
                for (ev, _) in costly.iter().filter(|(_, s)| *s >= 12.0) {
                    let (med, p75) = p.usage.get(ev).copied().unwrap_or((0.0, 0.0));
                    comps.push(Component {
                        key: short(ev),
                        label: format!("{} over the allowance", name_of(ev)),
                        kind: Kind::Usage,
                        source: Some(ev.clone()),
                        unit_label: short(ev),
                        amount_cents: 0,
                        included: nice_units((med + p75) / 2.0),
                        unit_cents: nice_cents(uc.get(ev).copied().unwrap_or(1.0) / TARGET_COST_SHARE),
                    });
                }
                Tier { plan: p.plan.clone(), name: format!("{} + usage", p.plan_name), components: comps }
            })
            .collect(),
    };

    // 2. unified credits: every action burns credits at a rate set by its real cost
    let credit_cents = 1.0;
    let mut rates = BTreeMap::new();
    for (ev, _) in &costly {
        let c = uc.get(ev).copied().unwrap_or(0.0);
        rates.insert(ev.clone(), (c / TARGET_COST_SHARE / credit_cents).ceil().max(1.0));
    }
    let credits_used = |p: &PlanStats, q: usize| -> f64 {
        rates
            .iter()
            .map(|(ev, r)| {
                let u = p.usage.get(ev).copied().unwrap_or((0.0, 0.0));
                (if q == 0 { u.0 } else { u.1 }) * r
            })
            .sum()
    };
    let credits = PricingModel {
        id: "credits".into(),
        name: "Unified credits".into(),
        headline: String::new(),
        reasoning: vec![],
        risks: vec![],
        credit_rates: rates.clone(),
        credit_cents,
        tiers: stats
            .iter()
            .map(|p| {
                let included = nice_units((credits_used(p, 0) + credits_used(p, 1)) / 2.0);
                Tier {
                    plan: p.plan.clone(),
                    name: format!("{} credits", p.plan_name),
                    components: vec![
                        base(p),
                        Component {
                            key: "credits".into(),
                            label: "Credits over the included pool".into(),
                            kind: Kind::Usage,
                            source: Some("credits".into()),
                            unit_label: "credit".into(),
                            amount_cents: 0,
                            included,
                            unit_cents: credit_cents,
                        },
                    ],
                }
            })
            .collect(),
    };

    // 3. pay per output: a small platform fee, then each verifiable output
    let total_cost: f64 = a.by_feature.iter().map(|f| f.cost_cents as f64).sum();
    let mut outputs: Vec<String> = free_meters.clone();
    // a costly meter that is itself an output (graded essay) is priced directly
    if let Some((ev, _)) = costly.iter().find(|(ev, _)| ev.contains("essay") || ev.contains("report") || ev.contains("resolved")) {
        outputs.push(ev.clone());
    }
    let output_units: f64 = a.by_feature.iter().filter(|f| outputs.contains(&f.event)).map(|f| f.units).sum();
    let outcome = PricingModel {
        id: "outcome".into(),
        name: "Pay per output".into(),
        headline: String::new(),
        reasoning: vec![],
        risks: vec![],
        credit_rates: BTreeMap::new(),
        credit_cents: 0.0,
        tiers: stats
            .iter()
            .map(|p| {
                let mut b = base(p);
                b.amount_cents = nice_cents(p.current_price_cents as f64 * 0.6) as i64;
                b.label = if p.per_seat { "Seat (lower)".into() } else { "Platform fee (lower)".into() };
                let mut comps = vec![b];
                for ev in &outputs {
                    let f = a.by_feature.iter().find(|f| &f.event == ev);
                    let units = f.map(|f| f.units).unwrap_or(0.0);
                    // spread all ai cost over outputs by volume, then price for margin
                    let cost_per = if output_units > 0.0 { total_cost * (units / output_units) / units.max(1.0) } else { 0.0 };
                    let (med, _) = p.usage.get(ev).copied().unwrap_or((0.0, 0.0));
                    comps.push(Component {
                        key: short(ev),
                        label: name_of(ev),
                        kind: Kind::Usage,
                        source: Some(ev.clone()),
                        unit_label: short(ev),
                        amount_cents: 0,
                        included: nice_units(med * 0.8),
                        unit_cents: nice_cents(cost_per / 0.4),
                    });
                }
                Tier { plan: p.plan.clone(), name: format!("{} outcomes", p.plan_name), components: comps }
            })
            .collect(),
    };
    vec![seat, credits, outcome]
}

fn fallback_text(models: &mut [PricingModel], a: &Analysis) {
    let loss = a.totals.loss_customers;
    let top = a.by_feature.first().map(|f| f.name.to_lowercase()).unwrap_or_default();
    for m in models.iter_mut() {
        let (h, r, k): (&str, Vec<String>, Vec<String>) = match m.id.as_str() {
            "seat_overage" => (
                "keep the price people know, stop giving heavy use away",
                vec![
                    format!("{loss} customers cost more than they pay today, almost all of it is {top}."),
                    "a normal month stays inside the allowance, so most customers see no change.".into(),
                    "only usage above the allowance is billed, priced at about 3x what it costs you.".into(),
                ],
                vec!["two prices on the invoice. heavy users will notice and some will push back.".into()],
            ),
            "credits" => (
                "one balance, every action burns credits at its real cost",
                vec![
                    "the invoice shows credits for work done, not tokens and model names.".into(),
                    "expensive actions burn more credits, so cost and price move together.".into(),
                    "you can change models under the hood without touching the price list.".into(),
                ],
                vec!["people need to learn what a credit buys. show a live balance in the app.".into()],
            ),
            _ => (
                "charge for work the customer can count",
                vec![
                    "a lesson completed or an essay graded is an output both sides can verify.".into(),
                    "inputs like minutes and sessions become your cost to manage, not their bill.".into(),
                    "the platform fee drops, so small schools pay less to start.".into(),
                ],
                vec!["revenue swings with how much work gets done. needs a floor for budgeting.".into()],
            ),
        };
        if m.headline.is_empty() {
            m.headline = h.into();
        }
        if m.reasoning.is_empty() {
            m.reasoning = r;
        }
        if m.risks.is_empty() {
            m.risks = k;
        }
    }
}

pub fn hash_models(models: &[PricingModel]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for m in models {
        h.update(m.id.as_bytes());
        h.update(serde_json::to_vec(&m.tiers).unwrap_or_default());
        h.update(serde_json::to_vec(&m.credit_rates).unwrap_or_default());
    }
    hex::encode(&h.finalize()[..6])
}

/// the llm may tune numbers, but only inside rails that keep the draft's margin intent:
/// it can not give away much more free usage or sell a unit below the draft by much.
fn clamp_to(draft: f64, v: f64, lo: f64, hi: f64) -> f64 {
    if !v.is_finite() || v < 0.0 {
        return draft;
    }
    if draft == 0.0 {
        return 0.0;
    }
    v.clamp(draft * lo, draft * hi)
}

pub async fn generate(ws: &str, cfg: &Config, snap: &Snapshot, a: &Analysis) -> Result<Proposals> {
    let mut models = draft(snap, a);
    let mut source = "pricelab heuristic (no llm key set)".to_string();
    let mut recommended = "credits".to_string();
    let mut recommendation = String::new();
    if let Some(key) = &cfg.llm_key {
        match ask_llm(ws, cfg, key, snap, a, &models).await {
            Ok(v) => {
                apply_llm(&mut models, &v);
                if let Some(r) = v["recommended"].as_str() {
                    if models.iter().any(|m| m.id == r) {
                        recommended = r.to_string();
                    }
                }
                recommendation = v["recommendation"].as_str().unwrap_or("").to_string();
                source = format!("{} via {}", cfg.llm_model, host(&cfg.llm_base_url));
            }
            Err(e) => {
                tracing::warn!("llm proposal failed, using the draft: {e:#}");
                source = format!("pricelab heuristic ({} failed: {})", cfg.llm_model, short_err(&e));
            }
        }
    }
    fallback_text(&mut models, a);
    if recommendation.is_empty() {
        recommendation = "unified credits fix the loss-making accounts without a price hike for normal ones, and keep model costs off the invoice.".into();
    }
    let hash = hash_models(&models);
    Ok(Proposals { generated_at: chrono::Utc::now().timestamp(), source, recommended, recommendation, models, hash })
}

fn host(url: &str) -> String {
    url.split("//").nth(1).unwrap_or(url).split('/').next().unwrap_or(url).to_string()
}
fn short_err(e: &anyhow::Error) -> String {
    let s = e.to_string();
    s.chars().take(80).collect()
}

fn apply_llm(models: &mut [PricingModel], v: &Value) {
    for lm in v["models"].as_array().cloned().unwrap_or_default() {
        let Some(m) = models.iter_mut().find(|m| Some(m.id.as_str()) == lm["id"].as_str()) else { continue };
        if let Some(n) = lm["name"].as_str().filter(|s| !s.is_empty()) {
            m.name = n.to_string();
        }
        m.headline = lm["headline"].as_str().unwrap_or("").to_string();
        m.reasoning = lm["reasoning"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        m.risks = lm["risks"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        for adj in lm["adjustments"].as_array().cloned().unwrap_or_default() {
            let plan = adj["plan"].as_str().unwrap_or("");
            let key = adj["component"].as_str().unwrap_or("");
            let Some(t) = m.tiers.iter_mut().find(|t| t.plan == plan) else { continue };
            if let Some(n) = adj["tier_name"].as_str().filter(|s| !s.is_empty()) {
                t.name = n.to_string();
            }
            let Some(c) = t.components.iter_mut().find(|c| c.key == key) else { continue };
            if let Some(x) = adj["amount_cents"].as_f64() {
                c.amount_cents = clamp_to(c.amount_cents as f64, x, 0.6, 1.6).round() as i64;
            }
            if let Some(x) = adj["included"].as_f64() {
                c.included = clamp_to(c.included as f64, x, 0.5, 1.15).round() as i64;
            }
            if let Some(x) = adj["unit_cents"].as_f64() {
                c.unit_cents = (clamp_to(c.unit_cents, x, 0.8, 2.0) * 100.0).round() / 100.0;
            }
        }
        for rate in lm["credit_rates"].as_array().cloned().unwrap_or_default() {
            if let (Some(ev), Some(x)) = (rate["meter"].as_str(), rate["credits"].as_f64()) {
                if let Some(r) = m.credit_rates.get_mut(ev) {
                    *r = clamp_to(*r, x, 0.85, 2.0).round().max(1.0);
                }
            }
        }
    }
}

async fn ask_llm(ws: &str, cfg: &Config, key: &str, snap: &Snapshot, a: &Analysis, draft: &[PricingModel]) -> Result<Value> {
    let stats = plan_stats(snap);
    let facts = json!({
        "business": format!("{}, an ai product billed on stripe. meters: {}. plans today: {}.", snap.account_name, snap.meters.iter().map(|m| m.display_name.clone()).collect::<Vec<_>>().join(", "), stats.iter().map(|p| p.plan_name.clone()).collect::<Vec<_>>().join(", ")),
        "window_days": 90,
        "totals": {
            "customers": a.totals.customers,
            "billed_usd": a.totals.billed_cents as f64 / 100.0,
            "ai_cost_usd": a.totals.cost_cents as f64 / 100.0,
            "gross_margin_pct": a.totals.margin_pct,
            "customers_costing_more_than_they_pay": a.totals.loss_customers,
        },
        "features": a.by_feature.iter().map(|f| json!({
            "meter": f.event, "name": f.name, "units_90d": f.units, "ai_cost_usd": f.cost_cents as f64 / 100.0,
            "share_of_cost_pct": f.cost_share, "cost_per_unit_cents": (f.unit_cost_cents * 100.0).round() / 100.0,
            "cost_on_loss_customers_usd": f.cost_on_loss_cents as f64 / 100.0,
        })).collect::<Vec<_>>(),
        "plans": stats.iter().map(|p| json!({
            "plan": p.plan, "name": p.plan_name, "customers": p.customers, "price_cents": p.current_price_cents,
            "per_seat": p.per_seat, "median_seats": p.median_seats,
            "monthly_usage_per_account_median_p75": p.usage,
            "median_monthly_ai_cost_cents": p.median_monthly_cost_cents,
        })).collect::<Vec<_>>(),
        "by_plan_margin": a.by_plan,
    });
    let system = "you are a pricing analyst for ai software companies. you write in short plain sentences, lowercase is fine, \
        write money in dollars like $29 or $0.12, never in cents, no jargon, no hype, no em dashes. every reasoning bullet cites a number from the facts. \
        stripe's view (blog 'why i tried to kill token billing'): token passthrough is a bad customer-facing model; \
        unified credits hide model mix behind work done; output-based pricing (countable outputs) beats vague outcomes. \
        you get a data-driven draft of three models. keep the structure, tune numbers only where the data says so \
        (you may move free allowances down or a little up, and unit prices up or a little down), and explain each model to a founder in 3 bullets plus 1 to 2 risks. \
        the headline is a one-line pitch of the idea in under 12 words, never just the model name. \
        then recommend one model for this business. judge it like a founder: it must stop the loss-making accounts \
        while changing as few normal customers' bills as possible. a model that raises most bills is a churn risk, \
        say so and do not recommend it just because its margin is highest.";
    let user = json!({"facts": facts, "draft_models": draft}).to_string();
    let schema = json!({
        "type": "object", "additionalProperties": false,
        "required": ["models", "recommended", "recommendation"],
        "properties": {
            "recommended": {"type": "string", "enum": ["seat_overage", "credits", "outcome"]},
            "recommendation": {"type": "string"},
            "models": {"type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": ["id", "name", "headline", "reasoning", "risks", "adjustments", "credit_rates"],
                "properties": {
                    "id": {"type": "string", "enum": ["seat_overage", "credits", "outcome"]},
                    "name": {"type": "string"},
                    "headline": {"type": "string"},
                    "reasoning": {"type": "array", "items": {"type": "string"}},
                    "risks": {"type": "array", "items": {"type": "string"}},
                    "adjustments": {"type": "array", "items": {
                        "type": "object", "additionalProperties": false,
                        "required": ["plan", "component", "tier_name", "amount_cents", "included", "unit_cents"],
                        "properties": {
                            "plan": {"type": "string"},
                            "component": {"type": "string"},
                            "tier_name": {"type": ["string", "null"]},
                            "amount_cents": {"type": ["number", "null"]},
                            "included": {"type": ["number", "null"]},
                            "unit_cents": {"type": ["number", "null"]}
                        }
                    }},
                    "credit_rates": {"type": "array", "items": {
                        "type": "object", "additionalProperties": false,
                        "required": ["meter", "credits"],
                        "properties": {"meter": {"type": "string"}, "credits": {"type": "number"}}
                    }}
                }
            }}
        }
    });
    let mut body = json!({
        "model": cfg.llm_model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "response_format": {"type": "json_schema", "json_schema": {"name": "pricing_models", "strict": true, "schema": schema}},
    });
    if cfg.llm_base_url.contains("api.openai.com") {
        body["reasoning_effort"] = json!("low");
    }
    let started = std::time::Instant::now();
    let res = reqwest::Client::new()
        .post(format!("{}/chat/completions", cfg.llm_base_url.trim_end_matches('/')))
        .bearer_auth(key)
        .timeout(std::time::Duration::from_secs(90))
        .json(&body)
        .send()
        .await?;
    let status = res.status();
    let v: Value = res.json().await?;
    crate::activity::record(
        ws,
        "ai",
        "POST",
        &format!("{} /chat/completions", cfg.llm_model),
        "suggest 3 pricing models from unit costs and usage, with reasons",
        status.as_u16(),
        started.elapsed().as_millis() as u64,
        v["id"].as_str().map(String::from),
    );
    if !status.is_success() {
        return Err(anyhow!("llm {}: {}", status.as_u16(), v["error"]["message"].as_str().unwrap_or("error")));
    }
    let content = v["choices"][0]["message"]["content"].as_str().ok_or_else(|| anyhow!("llm returned no content"))?;
    Ok(serde_json::from_str(content)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credits_quantity_is_usage_times_each_rate() {
        let mut rates = BTreeMap::new();
        rates.insert("sessions".to_string(), 13.0);
        rates.insert("voice".to_string(), 20.0);
        let m = PricingModel {
            id: "credits".into(),
            name: "Unified credits".into(),
            headline: String::new(),
            reasoning: vec![],
            risks: vec![],
            credit_rates: rates,
            credit_cents: 1.0,
            tiers: vec![],
        };
        let comp = |source: &str, kind: Kind| Component {
            key: "k".into(),
            label: "l".into(),
            kind,
            source: Some(source.into()),
            unit_label: "u".into(),
            amount_cents: 0,
            included: 0,
            unit_cents: 1.0,
        };
        let mut usage = BTreeMap::new();
        usage.insert("sessions".to_string(), 100.0);
        usage.insert("voice".to_string(), 10.0);
        usage.insert("essays".to_string(), 999.0); // not in the rate card, burns nothing
        assert_eq!(m.quantity(&comp("credits", Kind::Usage), 1, &usage), 1_500.0);
        assert_eq!(m.quantity(&comp("voice", Kind::Usage), 1, &usage), 10.0);
        assert_eq!(m.quantity(&comp("", Kind::PerSeat), 12, &usage), 12.0);
    }
}
