//! business context on the server: fetch a pricing page and have the model read
//! it into plans, or fall back to the plain parser in pricelab_core::context.

use crate::{config::Config, fetch, llm};
use anyhow::{bail, Result};
pub use pricelab_core::context::*;
use serde_json::{json, Value};

const SYSTEM: &str = "you read a software company's public pricing page and copy its plans into structured data. \
    copy, never invent: every field comes from the page text. price is the number the page prints for one period, \
    null when the page says contact sales or shows no number. currency is the iso code (usd, eur, gbp). \
    period is month, year, one_time or custom; a price printed per month but billed annually is a month price. unit is what one price buys, in one word: account, seat, user, \
    developer, student, learner, team, school. included and limits are short phrases copied from the page (at most 6 each). \
    overage is what happens past a limit, empty when the page says nothing. price_text is the price exactly as printed. \
    positioning is one sentence close to the page's own words about what it sells. target_customer is who the page addresses. \
    free_tier describes a free plan or trial, empty when there is none. name is the company or product name. \
    write in sentence case, no em dashes.";

fn schema() -> Value {
    let s = json!({"type": "string"});
    let arr = json!({"type": "array", "items": {"type": "string"}});
    json!({
        "type": "object", "additionalProperties": false,
        "required": ["name", "positioning", "target_customer", "free_tier", "plans"],
        "properties": {
            "name": s, "positioning": s, "target_customer": s, "free_tier": s,
            "plans": {"type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": ["name", "price", "currency", "period", "unit", "price_text", "included", "limits", "overage"],
                "properties": {
                    "name": s,
                    "price": {"type": ["number", "null"]},
                    "currency": s,
                    "period": {"type": "string", "enum": ["month", "year", "one_time", "custom"]},
                    "unit": s, "price_text": s, "included": arr, "limits": arr, "overage": s
                }
            }}
        }
    })
}

/// read one fetched page into plans. `on_partial` sees the plans as the model writes them
pub async fn extract(ws: &str, cfg: &Config, id: &str, page: &fetch::Page, on_partial: &mut (dyn FnMut(&PageInfo) + Send)) -> Result<PageInfo> {
    let mut info = match &cfg.llm_key {
        Some(key) => {
            let user = format!("page address: {}\npage title: {}\n\npage text:\n{}", page.url, page.title, page.text);
            let call = llm::Call { ws, cfg, key, purpose: "read the plans on a pricing page", system: SYSTEM, user, schema_name: "pricing_page", schema: schema() };
            match llm::stream_json(call, |p| on_partial(&from_value(id, &page.url, &page.title, p))).await {
                Ok(v) => {
                    let mut i = from_value(id, &page.url, &page.title, &v);
                    i.source = format!("{} via {}", cfg.llm_model, crate::pricing::host(&cfg.llm_base_url));
                    i
                }
                // the model is down or the key is wrong: read the page with the parser instead of failing
                Err(e) => {
                    tracing::warn!("llm page read failed, using the parser: {e:#}");
                    let mut i = parse(id, &page.url, &page.title, &page.text);
                    i.source = format!("pricelab parser ({} failed: {})", cfg.llm_model, crate::pricing::short_err(&e));
                    i
                }
            }
        }
        None => {
            let mut i = parse(id, &page.url, &page.title, &page.text);
            i.source = "pricelab parser (no LLM key set)".into();
            i
        }
    };
    if info.plans.is_empty() {
        bail!("No plans or prices found on that page. If the prices load with JavaScript, enter the plans by hand");
    }
    if info.name.is_empty() {
        info.name = page.title.split(['|', '-', ':']).next().unwrap_or("").trim().to_string();
    }
    verify(&mut info, &page.text);
    info.read_at = chrono::Utc::now().timestamp();
    on_partial(&info);
    Ok(info)
}

/// the demo's context, read from the pages above without any network call
pub async fn demo(ws: &str, cfg: &Config, public_url: &str) -> Result<Context> {
    let mut ctx = Context::default();
    for (k, p) in demo_pages().into_iter().enumerate() {
        let html = demo_html(p.slug).unwrap_or_default();
        let (title, text) = fetch::readable(&html);
        let page = fetch::Page { url: format!("{}{}", public_url.trim_end_matches('/'), demo_path(p.slug)), title, text };
        let id = if k == 0 { "page".to_string() } else { format!("c{k}") };
        let mut info = extract(ws, cfg, &id, &page, &mut |_| {}).await?;
        info.fictional = true;
        info.name = p.name.into();
        if k == 0 {
            ctx.page = Some(info);
        } else {
            ctx.competitors.push(info);
        }
    }
    Ok(ctx)
}
