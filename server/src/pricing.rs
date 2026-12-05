//! three pricing models for the business: seat plus overage, unified credits,
//! and pay per output. a data-driven draft is computed first (unit costs and
//! usage percentiles per plan), then the llm tunes the numbers inside guard
//! rails and writes the reasoning in plain words.

use crate::{config::Config, context::Context, explain, llm, margin::Analysis, sync::Snapshot};
use anyhow::Result;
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
    /// the explanation against the business context, each claim with its sources
    #[serde(default)]
    pub explain: Vec<explain::Claim>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proposals {
    pub generated_at: i64,
    pub source: String,
    pub recommended: String,
    pub recommendation: String,
    pub models: Vec<PricingModel>,
    pub hash: String,
    /// where the numbers in the explanations come from
    #[serde(default)]
    pub sources: Vec<explain::Source>,
    /// every number the explanations may use, with its source: the "how this was worked out" list
    #[serde(default)]
    pub facts: Vec<explain::Fact>,
    /// sentences removed because a number in them was in no source
    #[serde(default)]
    pub dropped: usize,
    /// the pricing page or competitors were part of the facts
    #[serde(default)]
    pub with_context: bool,
    /// the gross margin on ai usage these models were drafted for
    #[serde(default = "default_margin")]
    pub target_margin_pct: f64,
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
    pub p75_monthly_cost_cents: f64,
    pub max_monthly_cost_cents: f64,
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
                median_monthly_cost_cents: percentile(costs.clone(), 0.5),
                p75_monthly_cost_cents: percentile(costs.clone(), 0.75),
                max_monthly_cost_cents: costs.iter().copied().fold(0.0, f64::max),
                plan,
            }
        })
        .collect()
}

/// unit cost in cents per meter, from cost events / usage
pub fn unit_costs(a: &Analysis) -> BTreeMap<String, f64> {
    a.by_feature.iter().map(|f| (f.event.clone(), f.unit_cost_cents)).collect()
}

/// the gross margin on ai usage the drafts aim for, unless the workspace set its own
pub const DEFAULT_TARGET_MARGIN_PCT: f64 = 67.0;
pub const MIN_TARGET_MARGIN_PCT: f64 = 40.0;
pub const MAX_TARGET_MARGIN_PCT: f64 = 90.0;
/// the cost share at the default margin: today's drafts divide by this
const DEFAULT_COST_SHARE: f64 = 0.33;

fn default_margin() -> f64 {
    DEFAULT_TARGET_MARGIN_PCT
}

/// what share of the price the ai cost may be, for a target gross margin in percent.
/// 67 gives exactly 0.33, so the default keeps the drafts it always made.
pub fn cost_share(margin_pct: f64) -> f64 {
    let m = if margin_pct.is_finite() { margin_pct.clamp(MIN_TARGET_MARGIN_PCT, MAX_TARGET_MARGIN_PCT) } else { DEFAULT_TARGET_MARGIN_PCT };
    (100.0 - m) / 100.0
}

/// how many times the ai cost a unit is priced at, rounded for people: 3, 2.5, 5
pub fn markup_label(margin_pct: f64) -> String {
    let x = (10.0 / cost_share(margin_pct)).round() / 10.0;
    if x.fract() == 0.0 { format!("{x:.0}x") } else { format!("{x:.1}x") }
}

pub fn draft(snap: &Snapshot, a: &Analysis, margin_pct: f64) -> Vec<PricingModel> {
    let share = cost_share(margin_pct);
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
        credit_cents: 0.0,
        credit_rates: BTreeMap::new(),
        explain: vec![],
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
                        unit_cents: nice_cents(uc.get(ev).copied().unwrap_or(1.0) / share),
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
        rates.insert(ev.clone(), (c / share / credit_cents).ceil().max(1.0));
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
        explain: vec![],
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
    // a costly meter that is itself an output (a graded essay, a reviewed pull request) is priced directly
    if let Some((ev, _)) =
        costly.iter().find(|(ev, _)| ev.contains("essay") || ev.contains("report") || ev.contains("resolved") || ev.contains("review"))
    {
        outputs.push(ev.clone());
    }
    let output_units: f64 = a.by_feature.iter().filter(|f| outputs.contains(&f.event)).map(|f| f.units).sum();
    let outcome = PricingModel {
        id: "outcome".into(),
        name: "Pay per output".into(),
        headline: String::new(),
        reasoning: vec![],
        risks: vec![],
        credit_cents: 0.0,
        credit_rates: BTreeMap::new(),
        explain: vec![],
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
                        // 60% margin at the default target, moved by the same factor as the others
                        unit_cents: nice_cents(cost_per / 0.4 * (DEFAULT_COST_SHARE / share)),
                    });
                }
                Tier { plan: p.plan.clone(), name: format!("{} outcomes", p.plan_name), components: comps }
            })
            .collect(),
    };
    vec![seat, credits, outcome]
}

fn fallback_text(models: &mut [PricingModel], a: &Analysis, margin_pct: f64) {
    let markup = markup_label(margin_pct);
    let loss = a.totals.loss_customers;
    let top = a.by_feature.first().map(|f| f.name.to_lowercase()).unwrap_or_default();
    for m in models.iter_mut() {
        let (h, r, k): (&str, Vec<String>, Vec<String>) = match m.id.as_str() {
            "seat_overage" => (
                "Keep the price people know, stop giving heavy use away",
                vec![
                    format!("{loss} customers cost more than they pay today, almost all of it is {top}."),
                    "A normal month stays inside the allowance, so most customers see no change.".into(),
                    format!("Only usage above the allowance is billed, priced at about {markup} what it costs you."),
                ],
                vec!["Two prices on the invoice. Heavy users will notice and some will push back.".into()],
            ),
            "credits" => (
                "One balance, every action burns credits at its real cost",
                vec![
                    "The invoice shows credits for work done, not tokens and model names.".into(),
                    "Expensive actions burn more credits, so cost and price move together.".into(),
                    "You can change models under the hood without touching the price list.".into(),
                ],
                vec!["People need to learn what a credit buys. Show a live balance in the app.".into()],
            ),
            _ => (
                "Charge for work the customer can count",
                vec![
                    "A pull request reviewed or a task resolved is an output both sides can verify.".into(),
                    "Inputs like tokens and agent minutes become your cost to manage, not their bill.".into(),
                    "The platform fee drops, so small teams pay less to start.".into(),
                ],
                vec!["Revenue swings with how much work gets done. Needs a floor for budgeting.".into()],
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

pub async fn generate(
    ws: &str,
    cfg: &Config,
    snap: &Snapshot,
    a: &Analysis,
    ctx: Option<&Context>,
    margin_pct: f64,
    on_partial: &mut (dyn FnMut(&Value) + Send),
) -> Result<Proposals> {
    let ctx = ctx.filter(|c| !c.is_empty());
    let stats = plan_stats(snap);
    let mut models = draft(snap, a, margin_pct);
    let mut source = "pricelab heuristic (no LLM key set)".to_string();
    let mut recommended = "credits".to_string();
    let mut recommendation = String::new();
    let mut dropped = 0;
    let mut written: Option<Value> = None;
    if let Some(key) = &cfg.llm_key {
        let draft_facts = explain::build(snap, a, &stats, ctx, &models);
        match ask_llm(ws, cfg, key, snap, a, &models, &draft_facts, ctx.is_some(), on_partial).await {
            Ok(v) => {
                apply_llm(&mut models, &v);
                if let Some(r) = v["recommended"].as_str() {
                    if models.iter().any(|m| m.id == r) {
                        recommended = r.to_string();
                    }
                }
                source = format!("{} via {}", cfg.llm_model, host(&cfg.llm_base_url));
                written = Some(v);
            }
            Err(e) => {
                tracing::warn!("llm proposal failed, using the draft: {e:#}");
                source = format!("pricelab heuristic ({} failed: {})", cfg.llm_model, short_err(&e));
            }
        }
    }
    // the facts with the final numbers: a sentence that quotes a number the rails changed is removed
    let facts = explain::build(snap, a, &stats, ctx, &models);
    let check = explain::Checker::new(&facts);
    if let Some(v) = &written {
        let (r, d) = check.text(v["recommendation"].as_str().unwrap_or(""));
        recommendation = r;
        dropped += d;
        for lm in v["models"].as_array().cloned().unwrap_or_default() {
            let Some(m) = models.iter_mut().find(|m| Some(m.id.as_str()) == lm["id"].as_str()) else { continue };
            for c in lm["explain"].as_array().cloned().unwrap_or_default() {
                let claim: explain::Claim = serde_json::from_value(c).unwrap_or_default();
                match check.claim(&claim) {
                    Some(ok) if !ok.text.is_empty() => m.explain.push(ok),
                    Some(_) => {}
                    None => dropped += 1,
                }
            }
            let (h, d) = check.text(&m.headline);
            m.headline = h;
            dropped += d;
            let mut risks = vec![];
            for r in std::mem::take(&mut m.risks) {
                let (t, d) = check.text(&r);
                dropped += d;
                if !t.is_empty() {
                    risks.push(t);
                }
            }
            m.risks = risks;
        }
    }
    for m in models.iter_mut() {
        if m.explain.is_empty() {
            m.explain = explain::fallback(m, snap, &stats, ctx).into_iter().filter_map(|c| check.claim(&c)).collect();
        }
        if m.reasoning.is_empty() {
            m.reasoning = m.explain.iter().map(|c| c.text.clone()).collect();
        }
    }
    fallback_text(&mut models, a, margin_pct);
    if recommendation.is_empty() {
        recommendation = "Unified credits fix the loss-making accounts without a price hike for normal ones, and keep model costs off the invoice.".into();
    }
    let hash = hash_models(&models);
    Ok(Proposals {
        generated_at: chrono::Utc::now().timestamp(),
        source,
        recommended,
        recommendation,
        models,
        hash,
        sources: facts.sources,
        facts: facts.lines,
        dropped,
        with_context: ctx.is_some(),
        target_margin_pct: margin_pct,
    })
}

pub fn host(url: &str) -> String {
    url.split("//").nth(1).unwrap_or(url).split('/').next().unwrap_or(url).to_string()
}
pub(crate) fn short_err(e: &anyhow::Error) -> String {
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

#[allow(clippy::too_many_arguments)]
async fn ask_llm(
    ws: &str,
    cfg: &Config,
    key: &str,
    snap: &Snapshot,
    a: &Analysis,
    draft: &[PricingModel],
    facts: &explain::Facts,
    with_context: bool,
    on_partial: &mut (dyn FnMut(&Value) + Send),
) -> Result<Value> {
    let stats = plan_stats(snap);
    let business = format!(
        "{}, an ai product billed on stripe. meters: {}. plans today: {}.",
        snap.account_name,
        snap.meters.iter().map(|m| m.display_name.clone()).collect::<Vec<_>>().join(", "),
        stats.iter().map(|p| p.plan_name.clone()).collect::<Vec<_>>().join(", ")
    );
    let ids: Vec<String> = facts.sources.iter().map(|s| s.id.clone()).collect();
    let system = format!(
        "you are a pricing analyst for ai software companies. you write in short plain sentences in sentence case, \
        write money in dollars like $29 or $0.12, never in cents, no jargon, no hype, no em dashes. \
        stripe's view (blog 'why i tried to kill token billing'): token passthrough is a bad customer-facing model; \
        unified credits hide model mix behind work done; output-based pricing (countable outputs) beats vague outcomes. \
        you get a data-driven draft of three models and a list of facts, each with a source id ({ids}). \
        keep the structure, tune numbers only where the data says so (you may move free allowances down or a little up, \
        and unit prices up or a little down). if you change a number, quote the changed number. \
        explain each model to a founder in 2 to 4 claims. each claim is one sentence; put the ids of the sources it uses in its sources list, never in the text. \
        numbers: quote them exactly as the facts write them. never work out a new number (no sums, differences, ratios or \
        percentages of your own): a sentence with a number that is not in the facts is removed. {context}\
        add 1 to 2 risks. the headline is a one-line pitch of the idea in under 12 words, never just the model name. \
        then recommend one model for this business in 2 sentences. judge it like a founder: it must stop the loss-making accounts \
        while changing as few normal customers' bills as possible. a model that raises most bills is a churn risk, \
        say so and do not recommend it just because its margin is highest. \
        finance notes from slack (sources s1, s2 and so on) can say a customer has a price lock, a custom deal, a discount, \
        an exception or a renewal date. when a model would change the bill of such a customer before that date, say so in one \
        claim with that source, for example 'skip acme for now: they have a price lock until march, per #finance'.",
        ids = ids.join(", "),
        context = if with_context {
            "explain against the business's own words: what the pricing page promises for the plan that loses most \
            (for example 'the page sells Business as unlimited AI for every engineer'), what heavy accounts on that plan burn in AI, \
            and how this model's price keeps the promise and the margin. when competitors are given, say where the new price \
            sits against the most comparable competitor plan, with both prices. "
        } else {
            "explain with the stripe and cost facts: what the plan that loses most costs today, what heavy accounts burn, \
            and how this model's price fixes it. "
        }
    );
    let user = json!({
        "business": business,
        "facts": facts.lines.iter().map(|f| json!({"source": f.source, "fact": f.text})).collect::<Vec<_>>(),
        "draft_models": draft.iter().map(|m| json!({"id": m.id, "name": m.name, "credit_rates": m.credit_rates, "credit_cents": m.credit_cents, "tiers": m.tiers})).collect::<Vec<_>>(),
        "by_plan_margin": a.by_plan,
    })
    .to_string();
    let claim = json!({
        "type": "object", "additionalProperties": false,
        "required": ["text", "sources"],
        "properties": {"text": {"type": "string"}, "sources": {"type": "array", "items": {"type": "string", "enum": ids}}}
    });
    let schema = json!({
        "type": "object", "additionalProperties": false,
        "required": ["recommended", "recommendation", "models"],
        "properties": {
            "recommended": {"type": "string", "enum": ["seat_overage", "credits", "outcome"]},
            "recommendation": {"type": "string"},
            "models": {"type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": ["id", "name", "adjustments", "credit_rates", "headline", "explain", "risks"],
                "properties": {
                    "id": {"type": "string", "enum": ["seat_overage", "credits", "outcome"]},
                    "name": {"type": "string"},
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
                    }},
                    "headline": {"type": "string"},
                    "explain": {"type": "array", "items": claim},
                    "risks": {"type": "array", "items": {"type": "string"}}
                }
            }}
        }
    });
    let call = llm::Call { ws, cfg, key, purpose: "suggest 3 pricing models and explain them against the business context", system: &system, user, schema_name: "pricing_models", schema };
    llm::stream_json(call, |p| on_partial(p)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// one plan, two customers, two costly meters and one free output meter
    fn margin_fixture() -> (Snapshot, Analysis) {
        let month = serde_json::json!({"billed_cents": 4000, "paid_cents": 4000, "failed": false, "invoices": [],
            "usage": {"pipwick_reviews": 300.0, "pipwick_tokens": 40000.0, "pipwick_prs": 120.0},
            "cost_micros": 0, "cost_by_feature": {}, "cost_by_model": {}, "tokens": 0});
        let customer = |id: &str| serde_json::json!({"id": id, "name": id, "email": "", "country": "US", "plan": "team",
            "plan_name": "Team", "price_id": "price_team", "seats": 1, "quantity": 1, "mrr_cents": 4000, "currency": "usd",
            "subscription_id": null, "subscription_item_id": null, "sub_status": "active", "period_end": 0,
            "test_clock": null, "discount_coupon": null, "schedule_id": null, "months": [month.clone(), month.clone()]});
        let snap: Snapshot = serde_json::from_value(serde_json::json!({"account_id": "acct", "account_name": "a", "as_of": 0,
            "windows": [], "customers": [customer("c1"), customer("c2")], "synced_at": 0, "stripe_calls": 0, "took_ms": 0,
            "meters": [
                {"id": "m1", "event_name": "pipwick_reviews", "display_name": "Reviews"},
                {"id": "m2", "event_name": "pipwick_tokens", "display_name": "Tokens"},
                {"id": "m3", "event_name": "pipwick_prs", "display_name": "Pull requests"}]}))
        .unwrap();
        let feature = |ev: &str, units: f64, cost: i64, share: f64, unit: f64| serde_json::json!({"event": ev, "name": ev,
            "units": units, "cost_cents": cost, "cost_share": share, "unit_cost_cents": unit, "cost_on_loss_cents": 0});
        let a: Analysis = serde_json::from_value(serde_json::json!({"as_of": 0, "windows": [], "customers": [],
            "totals": {"customers": 2, "mrr_cents": 8000, "billed_cents": 16000, "paid_cents": 16000, "cost_cents": 3335,
                "margin_pct": 79.0, "loss_customers": 0, "failed_payments": 0, "tokens": 0},
            "by_feature": [feature("pipwick_reviews", 1200.0, 2844, 85.0, 2.37), feature("pipwick_tokens", 160000.0, 491, 15.0, 0.0123),
                feature("pipwick_prs", 480.0, 0, 0.0, 0.0)],
            "by_plan": [], "by_model": [], "cost_by_window": [], "billed_by_window": [],
            "alarm": {"level": "ok", "headline": "", "detail": "", "week_start": 0, "week_end": 0, "flagged": [],
                "leak_per_month_cents": 0, "checked_at": 0}}))
        .unwrap();
        (snap, a)
    }

    fn usage_prices(models: &[PricingModel]) -> Vec<(String, f64)> {
        let mut out = vec![];
        for m in models {
            for t in &m.tiers {
                for c in t.components.iter().filter(|c| c.kind == Kind::Usage && c.source.as_deref() != Some("credits")) {
                    out.push((format!("{}/{}", m.id, c.key), c.unit_cents));
                }
            }
            for (ev, r) in &m.credit_rates {
                out.push((format!("{}/rate/{ev}", m.id), *r));
            }
        }
        out
    }

    #[test]
    fn higher_target_margin_drafts_higher_usage_prices_and_default_keeps_todays() {
        let (snap, a) = margin_fixture();
        let today = usage_prices(&draft(&snap, &a, DEFAULT_TARGET_MARGIN_PCT));
        let price = |k: &str| today.iter().find(|(n, _)| n == k).map(|(_, v)| *v).unwrap();
        // the default is today's fixed 0.33 cost share: 2.37c / 0.33, 0.0123c / 0.33, credits ceil(2.37 / 0.33)
        assert_eq!(price("seat_overage/reviews"), 7.0);
        assert_eq!(price("seat_overage/tokens"), 0.04);
        assert_eq!(price("credits/rate/pipwick_reviews"), 8.0);
        assert_eq!(price("credits/rate/pipwick_tokens"), 1.0);

        let higher = usage_prices(&draft(&snap, &a, 80.0));
        assert_eq!(higher.len(), today.len());
        for ((k, lo), (k2, hi)) in today.iter().zip(&higher) {
            assert_eq!(k, k2);
            assert!(hi >= lo, "{k} fell from {lo} to {hi} at a higher margin");
        }
        let sum = |v: &[(String, f64)]| v.iter().map(|(_, x)| x).sum::<f64>();
        assert!(sum(&higher) > sum(&today));
        let h = |k: &str| higher.iter().find(|(n, _)| n == k).map(|(_, v)| *v).unwrap();
        assert_eq!(h("seat_overage/reviews"), 12.0);
        assert!(h("outcome/reviews") > price("outcome/reviews"));
        assert_eq!(markup_label(DEFAULT_TARGET_MARGIN_PCT), "3x");
        assert_eq!(markup_label(80.0), "5x");
    }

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
            explain: vec![],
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
