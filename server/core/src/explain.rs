// SPDX-License-Identifier: Apache-2.0
//! explanations that can be checked. every number the pricing explanations may
//! use is written out first as a fact with its source (the pricing page, stripe,
//! the ai cost, a competitor page, or the proposal itself). the model only
//! quotes those facts; afterwards every number in every sentence is looked up
//! again, and a sentence with a number no source holds is removed.

use crate::{
    context::{group, Context, PageInfo, Plan},
    margin::Analysis,
    pricing::{Kind, PlanStats, PricingModel},
    snapshot::Snapshot,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Claim {
    pub text: String,
    /// source ids: page, stripe, cost, pricelab, c1..c3
    pub sources: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Source {
    pub id: String,
    /// page, stripe, cost, competitor, pricelab
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub fictional: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Fact {
    pub source: String,
    pub text: String,
}

#[derive(Default)]
pub struct Facts {
    pub sources: Vec<Source>,
    pub lines: Vec<Fact>,
}

pub fn money(d: f64) -> String {
    let a = d.abs();
    let s = if a >= 100.0 {
        group(d.round() as i64)
    } else if a >= 1.0 {
        let t = format!("{d:.2}");
        t.strip_suffix(".00").map(String::from).unwrap_or(t)
    } else if a >= 0.01 || a == 0.0 {
        format!("{d:.2}")
    } else {
        // a fraction of a cent keeps two significant digits, so $0.0002 never reads as $0.000
        let places = ((-a.log10()).floor() as usize + 2).min(6);
        let t = format!("{d:.places$}");
        t.trim_end_matches('0').to_string()
    };
    format!("${s}")
}

fn units(u: f64) -> String {
    group(u.round() as i64)
}

pub fn per_unit(p: &Plan) -> String {
    match p.unit.as_str() {
        "" | "account" => String::new(),
        u => format!(" per {u}"),
    }
}

fn period(p: &Plan) -> &str {
    match p.period.as_str() {
        "month" => " a month",
        "year" => " a year",
        "one_time" => " once",
        _ => "",
    }
}

/// a page plan's price as one line, from what the page printed
fn plan_price(p: &Plan) -> String {
    match p.price {
        Some(x) => format!("{}{}{}", money(x), per_unit(p), period(p)),
        None => "contact sales".into(),
    }
}

/// the page plan that sells the same thing as a stripe plan, matched by name
pub fn page_plan<'a>(page: &'a PageInfo, plan_name: &str, plan_key: &str) -> Option<&'a Plan> {
    let last = plan_name.split_whitespace().last().unwrap_or(plan_name).to_lowercase();
    page.plans.iter().find(|p| {
        let n = p.name.to_lowercase();
        n == last || n == plan_key.to_lowercase() || n.contains(&last) || plan_name.to_lowercase().contains(&n)
    })
}

/// credits a month of the given usage burns under a credits model
fn credits_for(m: &PricingModel, usage: &BTreeMap<String, (f64, f64)>, p75: bool) -> f64 {
    m.credit_rates.iter().map(|(ev, r)| usage.get(ev).map(|u| if p75 { u.1 } else { u.0 }).unwrap_or(0.0) * r).sum()
}

fn component_line(c: &crate::pricing::Component, meters: &BTreeMap<String, String>) -> String {
    match c.kind {
        Kind::Flat => format!("{} a month", money(c.amount_cents as f64 / 100.0)),
        Kind::PerSeat => format!("{} per seat a month", money(c.amount_cents as f64 / 100.0)),
        Kind::Usage => {
            let what = match c.source.as_deref() {
                Some("credits") => "credits".to_string(),
                Some(s) => meters.get(s).cloned().unwrap_or_else(|| c.unit_label.clone()).to_lowercase(),
                None => c.unit_label.clone(),
            };
            let unit = c.unit_cents / 100.0;
            if c.included > 0 {
                format!("{} {what} included, then {} each", units(c.included as f64), money(unit))
            } else {
                format!("{} per {}", money(unit), what.trim_end_matches('s'))
            }
        }
    }
}

pub fn build(snap: &Snapshot, a: &Analysis, stats: &[PlanStats], ctx: Option<&Context>, models: &[PricingModel]) -> Facts {
    let mut f = Facts::default();
    let meters: BTreeMap<String, String> = snap.meters.iter().map(|m| (m.event_name.clone(), m.display_name.clone())).collect();
    let mut add = |src: &str, text: String| f.lines.push(Fact { source: src.into(), text });
    let t = &a.totals;
    // stripe: who pays what, and how much they use
    add("stripe", format!("{} customers were billed {} in the last 90 days.", t.customers, money(t.billed_cents as f64 / 100.0)));
    for p in stats {
        let price = money(p.current_price_cents as f64 / 100.0);
        if p.per_seat {
            add("stripe", format!("{}: {} customers pay {price} per seat a month, a median of {} seats.", p.plan_name, p.customers, units(p.median_seats)));
        } else {
            add("stripe", format!("{}: {} customers pay {price} a month.", p.plan_name, p.customers));
        }
        for (ev, (med, p75)) in &p.usage {
            if *p75 > 0.0 {
                let name = meters.get(ev).cloned().unwrap_or(ev.clone()).to_lowercase();
                add("stripe", format!("{}: a median account uses {} {name} a month, a heavy one (75th percentile) {}.", p.plan_name, units(*med), units(*p75)));
            }
        }
    }
    // cost
    add(
        "cost",
        format!(
            "AI cost was {} in the last 90 days, a gross margin of {:.1}%. {} customers cost more in AI than they pay.",
            money(t.cost_cents as f64 / 100.0),
            t.margin_pct,
            t.loss_customers
        ),
    );
    for p in stats {
        add(
            "cost",
            format!(
                "{}: a median account burns {} of AI a month, a heavy one (75th percentile) {}, the heaviest {}.",
                p.plan_name,
                money(p.median_monthly_cost_cents / 100.0),
                money(p.p75_monthly_cost_cents / 100.0),
                money(p.max_monthly_cost_cents / 100.0)
            ),
        );
    }
    for fe in a.by_feature.iter().filter(|x| x.cost_cents > 0) {
        add("cost", format!("{} cost {} each in AI, {:.0}% of all AI cost.", fe.name, money(fe.unit_cost_cents / 100.0), fe.cost_share));
    }
    // the pricing page and the competitors, as read
    if let Some(ctx) = ctx {
        for pg in ctx.all() {
            let src = pg.id.as_str();
            if !pg.positioning.is_empty() {
                add(src, format!("{} says: \"{}\"", pg.name, pg.positioning));
            }
            if !pg.target_customer.is_empty() {
                add(src, format!("{} is for: {}", pg.name, pg.target_customer));
            }
            for p in &pg.plans {
                let mut s = format!("{} {}: {}.", pg.name, p.name, plan_price(p));
                if p.period == "year" {
                    if let Some(x) = p.price {
                        s.push_str(&format!(" That is {}{} a month.", money(x / 12.0), per_unit(p)));
                    }
                }
                if !p.included.is_empty() {
                    s.push_str(&format!(" Includes: {}.", p.included.join("; ")));
                }
                if !p.limits.is_empty() {
                    s.push_str(&format!(" Limits: {}.", p.limits.join("; ")));
                }
                if !p.overage.is_empty() {
                    s.push_str(&format!(" Past the limit: {}.", p.overage));
                }
                add(src, s);
            }
            if !pg.free_tier.is_empty() {
                add(src, format!("{} free tier: {}", pg.name, pg.free_tier));
            }
        }
    }
    // finance notes from slack: deals and price locks the pricing must respect
    if let Some(ctx) = ctx {
        for (i, n) in ctx.finance.iter().enumerate() {
            let until = n.until.as_deref().map(|u| format!(" until {u}")).unwrap_or_default();
            add(&format!("s{}", i + 1), format!("{} ({}{}): {}", n.customer, n.kind.replace('_', " "), until, n.summary));
        }
    }
    // the proposal itself
    for m in models {
        for tier in &m.tiers {
            let plan_name = stats.iter().find(|p| p.plan == tier.plan).map(|p| p.plan_name.clone()).unwrap_or(tier.plan.clone());
            let parts: Vec<String> = tier.components.iter().map(|c| component_line(c, &meters)).collect();
            add("pricelab", format!("{}, {}: {}.", m.name, plan_name, parts.join(", ")));
            if m.id == "credits" {
                if let Some(p) = stats.iter().find(|p| p.plan == tier.plan) {
                    add(
                        "pricelab",
                        format!(
                            "{}, {}: a median month burns about {} credits, a heavy month (75th percentile) about {}.",
                            m.name,
                            plan_name,
                            units(credits_for(m, &p.usage, false)),
                            units(credits_for(m, &p.usage, true))
                        ),
                    );
                }
            }
        }
        if m.id == "credits" {
            let rates: Vec<String> = m.credit_rates.iter().map(|(ev, r)| format!("{} {} credits", meters.get(ev).cloned().unwrap_or(ev.clone()).to_lowercase(), units(*r))).collect();
            add("pricelab", format!("{}: one credit is {}; {}.", m.name, money(m.credit_cents / 100.0), rates.join(", ")));
        }
    }
    let mut src = |id: &str, kind: &str, label: String, url: Option<String>, fictional: bool| {
        f.sources.push(Source { id: id.into(), kind: kind.into(), label, url, fictional });
    };
    if let Some(pg) = ctx.and_then(|c| c.page.as_ref()) {
        src("page", "page", format!("{} pricing page", pg.name), Some(pg.url.clone()), pg.fictional);
    }
    src("stripe", "stripe", "Stripe".into(), None, false);
    src("cost", "cost", "AI cost".into(), None, false);
    src("pricelab", "pricelab", "This proposal".into(), None, false);
    if let Some(ctx) = ctx {
        for c in &ctx.competitors {
            src(&c.id, "competitor", c.name.clone(), Some(c.url.clone()), c.fictional);
        }
        for (i, n) in ctx.finance.iter().enumerate() {
            src(&format!("s{}", i + 1), "slack", format!("#{}", n.channel), n.link.clone(), n.fictional);
        }
    }
    f
}

/// numbers in a sentence. `strict` is false for small counts (3 plans, 2 bullets) that need no source
pub fn numbers(s: &str) -> Vec<(f64, bool)> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let start = i;
        while i < chars.len() && (chars[i].is_ascii_digit() || ((chars[i] == ',' || chars[i] == '.') && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())) {
            i += 1;
        }
        // part of a name like gpt-6 or p75
        if prev.is_some_and(|c| c.is_alphabetic() || c == '-' || c == '_') {
            continue;
        }
        let raw: String = chars[start..i].iter().collect();
        let Ok(mut v) = raw.replace(',', "").parse::<f64>() else { continue };
        let money = prev.is_some_and(|c| matches!(c, '$' | '€' | '£'));
        let next = chars.get(i).copied();
        let after = chars.get(i + 1).copied();
        let mut pct = false;
        if matches!(next, Some('k') | Some('K')) && !after.is_some_and(|c| c.is_alphabetic()) {
            v *= 1000.0;
        } else if next == Some('%') {
            pct = true;
        }
        let strict = money || pct || v.fract() != 0.0 || v > 10.0;
        out.push((v, strict));
    }
    out
}

fn same(t: f64, f: f64) -> bool {
    (t - f).abs() <= 0.006 || (t - f.round()).abs() < 1e-9 || (f != 0.0 && ((t - f) / f).abs() <= 0.01)
}

pub struct Checker {
    by_source: BTreeMap<String, Vec<f64>>,
}

impl Checker {
    pub fn new(f: &Facts) -> Self {
        let mut by_source: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for l in &f.lines {
            by_source.entry(l.source.clone()).or_default().extend(numbers(&l.text).into_iter().map(|x| x.0));
        }
        for s in &f.sources {
            by_source.entry(s.id.clone()).or_default();
        }
        Self { by_source }
    }

    /// the claim with its sources made right, or None when a number in it has no source
    pub fn claim(&self, c: &Claim) -> Option<Claim> {
        let mut sources: Vec<String> = c.sources.iter().filter(|s| self.by_source.contains_key(*s)).cloned().collect();
        for (n, strict) in numbers(&c.text) {
            if !strict {
                continue;
            }
            let holds = |id: &String| self.by_source.get(id).is_some_and(|v| v.iter().any(|f| same(n, *f)));
            if sources.iter().any(holds) {
                continue;
            }
            let id = self.by_source.keys().find(|id| holds(id))?;
            sources.push(id.clone());
        }
        sources.dedup();
        Some(Claim { text: strip_ids(c.text.trim()), sources })
    }

    /// keep only the sentences whose numbers all have a source
    pub fn text(&self, s: &str) -> (String, usize) {
        let mut kept = vec![];
        let mut dropped = 0;
        for sentence in split_sentences(s) {
            if self.claim(&Claim { text: sentence.clone(), sources: vec![] }).is_some() {
                kept.push(sentence);
            } else {
                dropped += 1;
            }
        }
        (kept.join(" "), dropped)
    }
}

/// a model sometimes writes its source ids into the sentence too: "... a month. [page, cost]". the chips show them
fn strip_ids(t: &str) -> String {
    let mut t = t.to_string();
    loop {
        let trimmed = t.trim_end().trim_end_matches('.').trim_end();
        let Some(open) = trimmed.rfind(['[', '(']) else { break };
        let inner = &trimmed[open + 1..];
        let Some(inner) = inner.strip_suffix(']').or_else(|| inner.strip_suffix(')')) else { break };
        let ids = inner.split(',').map(str::trim).all(|w| matches!(w, "page" | "stripe" | "cost" | "pricelab" | "c1" | "c2" | "c3"));
        if !ids || inner.trim().is_empty() {
            break;
        }
        let end = if t.trim_end().ends_with('.') && !trimmed[..open].trim_end().ends_with('.') { "." } else { "" };
        t = format!("{}{end}", trimmed[..open].trim_end());
    }
    t
}

fn split_sentences(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        cur.push(*c);
        if matches!(c, '.' | '!' | '?') && chars.get(i + 1).is_none_or(|n| n.is_whitespace()) {
            out.push(cur.trim().to_string());
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// the plan that loses the most: heavy ai cost against its price
pub fn focus_plan(stats: &[PlanStats]) -> Option<&PlanStats> {
    stats
        .iter()
        .filter(|p| p.current_price_cents > 0)
        .max_by(|a, b| (a.p75_monthly_cost_cents / a.current_price_cents as f64).total_cmp(&(b.p75_monthly_cost_cents / b.current_price_cents as f64)))
}

/// the competitor plan that sells the most comparable thing: per head against per head, flat against flat
fn comparable<'a>(ctx: &'a Context, per_seat: bool) -> Option<(&'a PageInfo, &'a Plan)> {
    let flat = |p: &Plan| matches!(p.unit.as_str(), "" | "account" | "school" | "team");
    ctx.competitors
        .iter()
        .flat_map(|c| c.plans.iter().map(move |p| (c, p)))
        .filter(|(_, p)| p.price.is_some_and(|x| x > 0.0) && flat(p) != per_seat)
        .max_by(|a, b| a.1.price.unwrap_or(0.0).total_cmp(&b.1.price.unwrap_or(0.0)))
}

/// explanations written from the facts alone, for when no model key is set
pub fn fallback(m: &PricingModel, snap: &Snapshot, stats: &[PlanStats], ctx: Option<&Context>) -> Vec<Claim> {
    let Some(p) = focus_plan(stats) else { return vec![] };
    let meters: BTreeMap<String, String> = snap.meters.iter().map(|m| (m.event_name.clone(), m.display_name.clone())).collect();
    let short = p.plan_name.split_whitespace().last().unwrap_or(&p.plan_name).to_string();
    let price = money(p.current_price_cents as f64 / 100.0);
    let per = if p.per_seat { " per seat" } else { "" };
    let mut out = vec![];
    let c = |text: String, s: &[&str]| Claim { text, sources: s.iter().map(|x| x.to_string()).collect() };
    let page = ctx.and_then(|c| c.page.as_ref());
    match page.and_then(|pg| page_plan(pg, &p.plan_name, &p.plan).map(|pp| (pg, pp))) {
        Some((pg, pp)) => {
            let promise = pp.included.iter().find(|i| i.to_lowercase().contains("unlimited")).or(pp.included.first()).cloned().unwrap_or(pg.positioning.clone());
            out.push(c(format!("{short} costs {price}{per} a month today, and the pricing page sells it as \"{}\".", promise.trim_end_matches('.')), &["stripe", "page"]));
        }
        None => out.push(c(format!("{short} costs {price}{per} a month today for {} customers.", p.customers), &["stripe"])),
    }
    out.push(c(
        format!(
            "A heavy {short} account burns {} of AI a month, the heaviest {}.",
            money(p.p75_monthly_cost_cents / 100.0),
            money(p.max_monthly_cost_cents / 100.0)
        ),
        &["cost"],
    ));
    let tier = m.tiers.iter().find(|t| t.plan == p.plan);
    let new_price = tier.and_then(|t| t.components.first()).map(|b| money(b.amount_cents as f64 / 100.0)).unwrap_or(price.clone());
    if let Some(t) = tier {
        match m.id.as_str() {
            "credits" => {
                if let Some(cc) = t.components.iter().find(|c| c.source.as_deref() == Some("credits")) {
                    out.push(c(
                        format!(
                            "A pool of {} credits keeps the promise for a normal month; a heavy month burns about {}, and each credit past the pool is {}.",
                            units(cc.included as f64),
                            units(credits_for(m, &p.usage, true)),
                            money(cc.unit_cents / 100.0)
                        ),
                        &["pricelab"],
                    ));
                }
            }
            "seat_overage" => {
                if let Some(cc) = t.components.iter().find(|c| c.kind == Kind::Usage) {
                    let ev = cc.source.clone().unwrap_or_default();
                    let name = meters.get(&ev).cloned().unwrap_or(cc.unit_label.clone()).to_lowercase();
                    let heavy = p.usage.get(&ev).map(|u| u.1).unwrap_or(0.0);
                    out.push(c(
                        format!(
                            "The price stays {new_price}{per} with {} {name} included; a heavy month uses {}, and each one past that is {}.",
                            units(cc.included as f64),
                            units(heavy),
                            money(cc.unit_cents / 100.0)
                        ),
                        &["pricelab", "stripe"],
                    ));
                }
            }
            _ => {
                let outs: Vec<String> = t
                    .components
                    .iter()
                    .filter(|c| c.kind == Kind::Usage)
                    .map(|c| format!("{} {}", meters.get(c.source.as_deref().unwrap_or("")).cloned().unwrap_or(c.unit_label.clone()).to_lowercase(), money(c.unit_cents / 100.0)))
                    .collect();
                out.push(c(format!("The fee drops to {new_price}{per} a month and the bill follows the work done: {}.", outs.join(", ")), &["pricelab"]));
            }
        }
    }
    if let Some((comp, cp)) = ctx.and_then(|ctx| comparable(ctx, p.per_seat)) {
        out.push(c(format!("{} {} is {}; this model's {short} is {new_price}{per} a month.", comp.name, cp.name, plan_price(cp), ), &[comp.id.as_str(), "pricelab"]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            sources: vec![],
            lines: vec![
                Fact { source: "page".into(), text: "tutorly School: $899 a month. Includes: Unlimited AI for classrooms.".into() },
                Fact { source: "cost".into(), text: "tutorly School: a median account burns $412.50 of AI a month, a heavy one (75th percentile) $1,240, the heaviest $2,310.".into() },
                Fact { source: "pricelab".into(), text: "Unified credits, tutorly School: $899 a month, 120,000 credits included, then $0.01 each.".into() },
            ],
        }
    }

    #[test]
    fn a_sentence_with_a_number_no_source_holds_is_removed() {
        let ch = Checker::new(&facts());
        let ok = ch.claim(&Claim { text: "School costs $899 a month, and heavy schools burn $1,240 of AI.".into(), sources: vec!["page".into()] }).unwrap();
        assert_eq!(ok.sources, ["page", "cost"], "the cost source is added for $1,240");
        assert!(ch.claim(&Claim { text: "Heavy schools burn $1,900 of AI.".into(), sources: vec!["cost".into()] }).is_none());
        assert!(ch.claim(&Claim { text: "A pool of 120k credits covers it.".into(), sources: vec![] }).is_some());
        assert!(ch.claim(&Claim { text: "Margins fall to 12% on schools.".into(), sources: vec![] }).is_none());
        assert!(ch.claim(&Claim { text: "All 3 models keep the price.".into(), sources: vec![] }).is_some(), "small counts need no source");
        let (kept, dropped) = ch.text("Start with credits. School burns $1,240 at the 75th percentile. It saves $5,000 a year.");
        assert_eq!(dropped, 1);
        assert!(kept.ends_with("75th percentile."));
        let c = ch.claim(&Claim { text: "School costs $899 a month. [page, cost]".into(), sources: vec!["page".into()] }).unwrap();
        assert_eq!(c.text, "School costs $899 a month.");
    }

    #[test]
    fn numbers_are_read_like_a_person_writes_them() {
        let n: Vec<f64> = numbers("$1,240 and $0.012, 120k credits, 67.5% on gpt-6 at p75").into_iter().map(|x| x.0).collect();
        assert_eq!(n, [1240.0, 0.012, 120_000.0, 67.5]);
    }
}
