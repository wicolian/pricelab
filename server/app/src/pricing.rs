//! pricing proposals on the server: the draft math is pricelab_core::pricing,
//! here the llm tunes it inside the rails and writes the reasoning.

use crate::{config::Config, context::Context, explain, llm, margin::Analysis, sync::Snapshot};
use anyhow::Result;
pub use pricelab_core::pricing::*;
use serde_json::{json, Value};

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

pub fn short_err(e: &anyhow::Error) -> String {
    let s = e.to_string();
    s.chars().take(80).collect()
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
