//! business context for pricing: what the business's own pricing page promises,
//! and what one to three competitors charge. pages are fetched safely
//! (fetch.rs), and turned into plans by the model, or by a plain parser when no
//! model key is set. every price is checked against the page text, so a price
//! the page does not show is marked for the person to check.

use crate::{config::Config, fetch, llm};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub name: String,
    /// null for "contact sales"
    pub price: Option<f64>,
    pub currency: String,
    /// month, year, one_time or custom
    pub period: String,
    /// what one price buys: account, seat, developer, student, learner
    pub unit: String,
    pub included: Vec<String>,
    pub limits: Vec<String>,
    pub overage: String,
    /// the price as the page prints it
    pub price_text: String,
    /// the price was found in the page text
    #[serde(default)]
    pub verified: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PageInfo {
    /// "page" for the business's own page, "c1".."c3" for competitors
    pub id: String,
    pub url: String,
    pub name: String,
    pub title: String,
    pub positioning: String,
    pub target_customer: String,
    pub free_tier: String,
    pub plans: Vec<Plan>,
    /// how the plans were read: the model and host, or the plain parser
    pub source: String,
    pub read_at: i64,
    /// a made-up page served by pricelab itself for the demo
    #[serde(default)]
    pub fictional: bool,
    /// the person corrected what was read
    #[serde(default)]
    pub edited: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Context {
    pub page: Option<PageInfo>,
    pub competitors: Vec<PageInfo>,
    /// finance notes from slack, added at the moment pricing is explained. never stored here
    #[serde(skip)]
    pub finance: Vec<crate::finance::Note>,
}

impl Context {
    pub fn is_empty(&self) -> bool {
        self.page.is_none() && self.competitors.is_empty() && self.finance.is_empty()
    }
    pub fn all(&self) -> impl Iterator<Item = &PageInfo> {
        self.page.iter().chain(self.competitors.iter())
    }
}

/// the price as the page could print it, to check that it is really on the page
fn price_on_page(text: &str, p: f64) -> bool {
    let whole = p.round() == p;
    let mut forms = vec![format!("{p:.2}")];
    if whole {
        let n = p as i64;
        forms.push(n.to_string());
        forms.push(group(n));
    }
    let t = text.replace('\u{a0}', " ");
    forms.iter().any(|f| {
        t.match_indices(f.as_str()).any(|(i, _)| {
            let before = t[..i].chars().next_back();
            let after = t[i + f.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_digit() || c == '.' || c == ',') && !after.is_some_and(|c| c.is_ascii_digit() || (c == '.' && whole && t[i + f.len() + 1..].starts_with(|d: char| d.is_ascii_digit() && d != '0')))
        })
    })
}

pub fn group(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

pub fn verify(info: &mut PageInfo, text: &str) {
    for p in &mut info.plans {
        p.verified = match p.price {
            Some(x) => price_on_page(text, x),
            None => true,
        };
    }
}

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

fn from_value(id: &str, url: &str, title: &str, v: &Value) -> PageInfo {
    let strs = |x: &Value| -> Vec<String> { x.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default() };
    let st = |x: &Value| x.as_str().unwrap_or("").to_string();
    PageInfo {
        id: id.into(),
        url: url.into(),
        title: title.into(),
        name: st(&v["name"]),
        positioning: st(&v["positioning"]),
        target_customer: st(&v["target_customer"]),
        free_tier: st(&v["free_tier"]),
        plans: v["plans"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|p| p["name"].as_str().is_some_and(|n| !n.is_empty()))
                    .map(|p| Plan {
                        name: st(&p["name"]),
                        price: p["price"].as_f64().filter(|x| x.is_finite() && *x >= 0.0),
                        currency: st(&p["currency"]).to_lowercase(),
                        period: st(&p["period"]),
                        unit: st(&p["unit"]).to_lowercase(),
                        included: strs(&p["included"]),
                        limits: strs(&p["limits"]),
                        overage: st(&p["overage"]),
                        price_text: st(&p["price_text"]),
                        verified: false,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        ..Default::default()
    }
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

fn find_price(line: &str) -> Option<(String, f64, usize, usize)> {
    for (i, c) in line.char_indices() {
        let cur = match c {
            '$' => "usd",
            '€' => "eur",
            '£' => "gbp",
            _ => continue,
        };
        let rest = &line[i + c.len_utf8()..];
        let rest_t = rest.trim_start();
        let skip = rest.len() - rest_t.len();
        let num: String = rest_t.chars().take_while(|ch| ch.is_ascii_digit() || *ch == ',' || *ch == '.').collect();
        let num = num.trim_end_matches(['.', ',']);
        if let Ok(v) = num.replace(',', "").parse::<f64>() {
            return Some((cur.into(), v, i, i + c.len_utf8() + skip + num.len()));
        }
    }
    None
}

fn is_name(l: &str) -> bool {
    l.len() <= 28 && l.split_whitespace().count() <= 3 && find_price(l).is_none() && !l.ends_with(':') && l.chars().next().is_some_and(|c| c.is_alphabetic())
}

/// the plain parser, for when no model key is set: a price line, the short line above it as the name,
/// the lines below it as what is included
pub fn parse(id: &str, url: &str, title: &str, text: &str) -> PageInfo {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let is_extra = |l: &str| {
        let w = l.to_lowercase();
        ["each", "extra", "then", "additional", "over ", "per extra"].iter().any(|k| w.contains(k))
    };
    let price_at: Vec<usize> = (0..lines.len()).filter(|&i| find_price(lines[i]).is_some() && lines[i].len() <= 60 && !is_extra(lines[i])).collect();
    // each plan: the short line just above its price is the name
    let mut found: Vec<(usize, usize)> = vec![];
    for (k, &i) in price_at.iter().enumerate() {
        let floor = if k == 0 { 0 } else { price_at[k - 1] + 1 };
        if let Some(j) = (1..=3).filter_map(|d| i.checked_sub(d)).filter(|&j| j >= floor).find(|&j| is_name(lines[j])) {
            found.push((j, i));
        }
    }
    let mut plans = vec![];
    for (k, &(n, i)) in found.iter().enumerate() {
        let (currency, price, _, end) = find_price(lines[i]).unwrap();
        let name = lines[n];
        let stop = found.get(k + 1).map(|f| f.0).unwrap_or(lines.len());
        let tail = lines[i][end..].to_lowercase();
        let after: Vec<&str> = lines[i + 1..stop]
            .iter()
            .copied()
            .filter(|l| {
                let w = l.to_lowercase();
                !(w.starts_with("per ") || w.starts_with('/') || w.starts_with("billed") || (l.ends_with('.') && l.split_whitespace().count() > 6))
            })
            .collect();
        let around = format!("{tail} {}", lines.get(i + 1).map(|s| s.to_lowercase()).unwrap_or_default());
        let period = if around.contains("month") || around.contains("/mo") {
            "month"
        } else if around.contains("year") || around.contains("/yr") || around.contains("annual") {
            "year"
        } else {
            "custom"
        };
        let unit = ["seat", "user", "developer", "student", "learner", "teacher", "member"]
            .into_iter()
            .find(|u| around.contains(&format!("per {u}")) || around.contains(&format!("/ {u}")) || around.contains(&format!("/{u}")))
            .unwrap_or("account");
        let mut included = vec![];
        let mut limits = vec![];
        let mut overage = String::new();
        for l in after.iter().take(8) {
            let low = l.to_lowercase();
            if l.len() > 140 || low.starts_with("billed") {
                continue;
            }
            if find_price(l).is_some() && (low.contains("then") || low.contains("extra") || low.contains("over") || low.contains("each additional")) {
                overage = l.to_string();
            } else if !low.starts_with("unlimited") && (low.contains("up to") || low.starts_with("limit") || low.contains(" limit") || low.contains("fair use") || low.contains(" a month") || low.contains(" per month")) {
                limits.push(l.to_string());
            } else if find_price(l).is_none() {
                included.push(l.to_string());
            }
        }
        plans.push(Plan {
            name: name.to_string(),
            price: Some(price),
            currency,
            period: period.into(),
            unit: unit.into(),
            included: included.into_iter().take(6).collect(),
            limits: limits.into_iter().take(6).collect(),
            overage,
            price_text: lines[i].to_string(),
            verified: false,
        });
    }
    let positioning = lines.iter().find(|l| l.split_whitespace().count() >= 5 && l.len() <= 140 && find_price(l).is_none()).map(|s| s.to_string()).unwrap_or_default();
    let target = lines.iter().find(|l| l.to_lowercase().starts_with("for ") && l.len() <= 120).map(|s| s.to_string()).unwrap_or_default();
    let free = lines.iter().find(|l| { let w = l.to_lowercase(); (w.contains("free") && (w.contains("trial") || w.contains("plan") || w.contains("tier"))) && l.len() <= 120 }).map(|s| s.to_string()).unwrap_or_default();
    PageInfo {
        id: id.into(),
        url: url.into(),
        title: title.into(),
        name: title.split(['|', '-', ':']).next().unwrap_or("").trim().to_string(),
        positioning,
        target_customer: target,
        free_tier: free,
        plans,
        ..Default::default()
    }
}

// ---------- the demo's pages ----------

/// fictional pages pricelab serves itself, so the demo needs no outside site
pub struct DemoPage {
    pub slug: &'static str,
    pub name: &'static str,
    pub html: &'static str,
}

const NOTE: &str = r#"<p class="fiction">Fictional company. This page is part of the pricelab demo and is not a real offer.</p>"#;

pub fn demo_pages() -> [DemoPage; 3] {
    [
        DemoPage { slug: "pipwick", name: "pipwick", html: PIPWICK },
        DemoPage { slug: "larkhook", name: "Larkhook", html: LARKHOOK },
        DemoPage { slug: "mossbyte", name: "Mossbyte", html: MOSSBYTE },
    ]
}

pub fn demo_html(slug: &str) -> Option<String> {
    demo_pages().into_iter().find(|p| p.slug == slug).map(|p| render(p.html))
}

fn render(html: &str) -> String {
    html.replace("{{NOTE}}", NOTE).replace("{{STYLE}}", STYLE)
}

pub fn demo_path(slug: &str) -> String {
    format!("/demo/{slug}/pricing")
}

const STYLE: &str = r#"<style>
:root{color-scheme:light dark;--ink:#17181a;--soft:#5d6168;--line:#e3e4e8;--card:#fff;--bg:#f6f6f4;--accent:#2f5bd3}
@media (prefers-color-scheme:dark){:root{--ink:#ececee;--soft:#a3a6ad;--line:#2b2d31;--card:#1b1c1f;--bg:#121315;--accent:#7fa2ff}}
*{box-sizing:border-box}body{margin:0;font:16px/1.55 system-ui,sans-serif;color:var(--ink);background:var(--bg)}
main{max-width:1040px;margin:0 auto;padding:48px 20px 64px}h1{font-size:40px;line-height:1.1;margin:0 0 12px;letter-spacing:-.02em}
.lead{color:var(--soft);font-size:19px;max-width:640px;margin:0 0 8px}.fiction{display:inline-block;margin:16px 0 36px;padding:6px 12px;border:1px solid var(--line);border-radius:999px;font-size:13px;color:var(--soft)}
.plans{display:grid;grid-template-columns:repeat(auto-fit,minmax(260px,1fr));gap:16px}.plan{background:var(--card);border:1px solid var(--line);border-radius:16px;padding:24px}
.plan h3{margin:0 0 4px;font-size:20px}.plan .for{color:var(--soft);margin:0 0 16px;font-size:14px}.price{font-size:34px;font-weight:650;margin:0}.per{color:var(--soft);font-size:14px;margin:0 0 16px}
ul{padding-left:18px;margin:0}li{margin:4px 0}.small{color:var(--soft);font-size:14px;margin-top:28px}
</style>"#;

const PIPWICK: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>pipwick pricing</title>{{STYLE}}</head><body><main>
<h1>An AI pair programmer for every engineer</h1>
<p class="lead">For solo developers, startup teams and whole engineering orgs. One price, no meters, no surprise bills.</p>
{{NOTE}}
<div class="plans">
<div class="plan"><h3>Pro</h3><p class="for">One developer</p><p class="price">$20</p><p class="per">per month</p><ul><li>Unlimited code completions</li><li>Unlimited chat</li><li>Coding agents included</li></ul></div>
<div class="plan"><h3>Team</h3><p class="for">Startups and product teams</p><p class="price">$40</p><p class="per">per seat per month</p><ul><li>Everything in Pro for every seat</li><li>Unlimited agent runs</li><li>AI review on every pull request</li><li>Shared rules and repo context</li></ul></div>
<div class="plan"><h3>Business</h3><p class="for">A whole engineering org</p><p class="price">$1,900</p><p class="per">per month</p><ul><li>Unlimited seats</li><li>Unlimited AI for every engineer</li><li>Agents, chat and PR reviews</li><li>SSO and audit log</li></ul></div>
</div>
<p class="small">Free 14 day trial on every plan. Prices in US dollars.</p>
</main></body></html>"#;

const LARKHOOK: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Larkhook pricing</title>{{STYLE}}</head><body><main>
<h1>Coding agents your finance team can budget for</h1>
<p class="lead">For teams who want a clear monthly number and a fair price for heavy use.</p>
{{NOTE}}
<div class="plans">
<div class="plan"><h3>Hobby</h3><p class="for">Side projects</p><p class="price">$12</p><p class="per">per developer per month</p><ul><li>Up to 400 agent requests a month</li><li>Unlimited completions</li><li>Extra requests $0.05 each</li></ul></div>
<div class="plan"><h3>Team</h3><p class="for">Product teams</p><p class="price">$30</p><p class="per">per seat per month</p><ul><li>Up to 500 agent requests per seat a month</li><li>PR reviews</li><li>Extra requests $0.04 each</li></ul></div>
<div class="plan"><h3>Enterprise</h3><p class="for">Large engineering orgs</p><p class="price">$45</p><p class="per">per seat per month, billed annually</p><ul><li>Pooled requests across teams</li><li>Single sign on</li><li>Usage reports for every team</li></ul></div>
</div>
</main></body></html>"#;

const MOSSBYTE: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Mossbyte pricing</title>{{STYLE}}</head><body><main>
<h1>A coding agent that never sleeps</h1>
<p class="lead">For developers and the companies that hire them.</p>
{{NOTE}}
<div class="plans">
<div class="plan"><h3>Free</h3><p class="for">Try it out</p><p class="price">$0</p><p class="per">per month</p><ul><li>Up to 50 chat messages a day</li><li>Completions only, no agents</li></ul></div>
<div class="plan"><h3>Pro</h3><p class="for">One developer</p><p class="price">$30</p><p class="per">per month</p><ul><li>Unlimited chat, fair use 2,000 requests a month</li><li>Background agents</li><li>PR reviews</li></ul></div>
<div class="plan"><h3>Scale</h3><p class="for">Growing engineering teams</p><p class="price">$2,500</p><p class="per">per month</p><ul><li>Up to 100 developers</li><li>Up to 5,000 AI credits per developer a month</li><li>Extra credits $0.01 each</li></ul></div>
</div>
</main></body></html>"#;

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

#[cfg(test)]
mod tests {
    use super::*;

    // the demo business before pipwick: kept here as parser fixtures
    const TUTORLY: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>tutorly pricing</title>{{STYLE}}</head><body><main>
<h1>Unlimited AI tutoring for every learner</h1>
<p class="lead">For parents, tutoring teams and schools. One price, no meters, no surprise bills.</p>
{{NOTE}}
<div class="plans">
<div class="plan"><h3>Solo</h3><p class="for">One learner at home</p><p class="price">$29</p><p class="per">per month</p><ul><li>Unlimited AI tutor sessions</li><li>Essay feedback</li><li>Voice tutoring</li></ul></div>
<div class="plan"><h3>Team</h3><p class="for">Tutoring centres and small teams</p><p class="price">$49</p><p class="per">per seat per month</p><ul><li>Unlimited AI tutoring for every seat</li><li>Essay grading with rubrics</li><li>Voice tutoring</li><li>Shared lesson library</li></ul></div>
<div class="plan"><h3>School</h3><p class="for">A whole school, every classroom</p><p class="price">$899</p><p class="per">per month</p><ul><li>Unlimited seats</li><li>Unlimited AI for classrooms</li><li>Essay grading and voice tutoring</li><li>Admin dashboard and rostering</li></ul></div>
</div>
<p class="small">Free 14 day trial on every plan. Prices in US dollars.</p>
</main></body></html>"#;

    const LUMEN: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Lumen Tutor pricing</title>{{STYLE}}</head><body><main>
<h1>AI tutoring that schools can budget for</h1>
<p class="lead">For districts and families who want a clear monthly number.</p>
{{NOTE}}
<div class="plans">
<div class="plan"><h3>Family</h3><p class="for">Up to 3 learners</p><p class="price">$19</p><p class="per">per learner per month</p><ul><li>Up to 300 AI tutor sessions a month</li><li>Essay feedback</li><li>Extra sessions $0.05 each</li></ul></div>
<div class="plan"><h3>Classroom</h3><p class="for">Teachers and tutoring centres</p><p class="price">$8</p><p class="per">per student per month</p><ul><li>Up to 60 AI tutor sessions per student a month</li><li>Essay grading</li><li>Extra sessions $0.04 each</li></ul></div>
<div class="plan"><h3>District</h3><p class="for">Many schools</p><p class="price">$6</p><p class="per">per student per month, billed annually</p><ul><li>Pooled sessions across schools</li><li>Single sign on</li><li>Usage reports for every school</li></ul></div>
</div>
</main></body></html>"#;

    #[test]
    fn the_parser_reads_the_demo_pages() {
        let (title, text) = fetch::readable(&render(TUTORLY));
        let mut p = parse("page", "u", &title, &text);
        verify(&mut p, &text);
        let names: Vec<&str> = p.plans.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["Solo", "Team", "School"]);
        let school = &p.plans[2];
        assert_eq!(school.price, Some(899.0));
        assert_eq!(school.period, "month");
        assert!(school.included.iter().any(|i| i == "Unlimited AI for classrooms"));
        assert_eq!(p.plans[1].unit, "seat");
        assert!(p.plans.iter().all(|x| x.verified));
        let (title, text) = fetch::readable(&render(LUMEN));
        let l = parse("c1", "u", &title, &text);
        assert_eq!(l.plans[1].unit, "student");
        assert_eq!(l.plans[2].period, "month", "per student per month, billed annually is a monthly price");
        assert!(l.plans[0].overage.contains("$0.05"));
    }

    #[test]
    fn a_price_the_page_does_not_show_is_not_verified() {
        let text = "School\n$899 per month\nTeam $49";
        assert!(price_on_page(text, 899.0));
        assert!(price_on_page(text, 49.0));
        assert!(!price_on_page(text, 89.0));
        assert!(!price_on_page(text, 99.0));
        assert!(price_on_page("Campus $1,200 per month", 1200.0));
    }
}
