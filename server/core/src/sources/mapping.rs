//! which stripe customer each line of provider cost belongs to. best first: a
//! customer tag on the request, a key or project that is the customer's own,
//! stripe metadata that names the key or project, a name that matches the
//! customer. anything else is shared cost, split by metered usage and labelled
//! as an estimate. a match must be unique: two candidates means no match.

use super::{day_of, Coverage, CostLine, Dim, DimKind, How, MappingCfg, Provider, Rule, RuleView, Suggestion, Unmatched, DAY};
use crate::db::CostEvent;
use crate::sync::{Customer, Snapshot};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};

#[derive(Debug, Default, Clone)]
pub struct Attributed {
    pub events: Vec<CostEvent>,
    /// last 30 days before `to`
    pub coverage: Coverage,
    /// everything that was read
    pub coverage_all: Coverage,
    /// last 30 days, by how the cost was matched (tag, own_resource, metadata, name, confirmed, allocated, unallocated)
    pub by_how: BTreeMap<String, i64>,
    /// the same over everything that was read, to sit next to the rules and unmatched lists
    pub by_how_all: BTreeMap<String, i64>,
    /// resource rules that matched cost, with what they carried over the whole range
    pub rules_used: Vec<RuleView>,
    pub unmatched: Vec<Unmatched>,
    /// customers matched through a tag on requests
    pub tag_customers: usize,
}

pub fn how_id(h: &How) -> &'static str {
    match h {
        How::Tag => "tag",
        How::OwnResource => "own_resource",
        How::Metadata => "metadata",
        How::Name => "name",
        How::Confirmed => "confirmed",
    }
}

/// metadata keys that plausibly name an ai key, project or workspace
const AI_KEYS: [&str; 11] = ["openai", "anthropic", "openrouter", "gateway", "litellm", "project", "workspace", "api_key", "apikey", "key", "ai_"];
/// words dropped from the end of a key or project name before comparing it to a customer name
const SUFFIXES: [&str; 8] = ["prod", "production", "live", "key", "api", "project", "workspace", "keys"];

fn norm_words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

fn norm_name(s: &str) -> String {
    let mut w = norm_words(s);
    while w.len() > 1 && SUFFIXES.contains(&w.last().unwrap().as_str()) {
        w.pop();
    }
    w.join(" ")
}

/// metadata keys whose value can stand for the customer on a request tag
const TAG_KEYS: [&str; 6] = ["customer", "user", "account", "tenant", "org", "external_id"];

struct Index<'a> {
    by_id: HashMap<&'a str, &'a Customer>,
    by_email: HashMap<String, Vec<&'a Customer>>,
    by_meta: HashMap<String, Vec<&'a Customer>>,
    by_name: HashMap<String, Vec<&'a Customer>>,
}

fn unique<'a>(v: Option<&Vec<&'a Customer>>) -> Option<&'a Customer> {
    match v {
        Some(v) if v.len() == 1 => Some(v[0]),
        _ => None,
    }
}

impl<'a> Index<'a> {
    fn new(customers: &'a [Customer]) -> Self {
        let mut ix = Index { by_id: HashMap::new(), by_email: HashMap::new(), by_meta: HashMap::new(), by_name: HashMap::new() };
        for c in customers {
            ix.by_id.insert(c.id.as_str(), c);
            if !c.email.is_empty() {
                ix.by_email.entry(c.email.to_lowercase()).or_default().push(c);
            }
            let n = norm_name(&c.name);
            if n.len() >= 3 {
                ix.by_name.entry(n).or_default().push(c);
            }
            let mut seen = BTreeSet::new();
            // only values under keys that name a customer or account, so "true" or "enterprise" never match
            for (k, v) in &c.metadata {
                let k = k.to_lowercase();
                if !TAG_KEYS.iter().any(|t| k.contains(t)) {
                    continue;
                }
                let v = v.trim().to_lowercase();
                if v.len() >= 4 && seen.insert(v.clone()) {
                    ix.by_meta.entry(v).or_default().push(c);
                }
            }
        }
        ix
    }

    /// a tag on the request: a customer id, a unique email, or a unique metadata value
    fn tag(&self, t: &str) -> Option<&'a Customer> {
        let t = t.trim();
        if let Some(c) = self.by_id.get(t) {
            return Some(c);
        }
        let low = t.to_lowercase();
        unique(self.by_email.get(&low)).or_else(|| if low.len() >= 4 { unique(self.by_meta.get(&low)) } else { None })
    }

    /// a key, project or workspace with no rule yet
    fn resource(&self, d: &Dim) -> Option<(&'a Customer, How)> {
        // 1. stripe metadata names it: by id anywhere, or by name under an ai-ish key
        let mut cands: BTreeMap<&str, &'a Customer> = BTreeMap::new();
        for c in self.by_id.values() {
            for (k, v) in &c.metadata {
                let v = v.trim();
                let by_id = d.id.len() >= 6 && v == d.id;
                let k = k.to_lowercase();
                let by_name = !d.name.is_empty() && d.name.len() >= 3 && AI_KEYS.iter().any(|a| k.contains(a)) && v.eq_ignore_ascii_case(d.name.trim());
                if by_id || by_name {
                    cands.insert(c.id.as_str(), c);
                }
            }
        }
        if cands.len() == 1 {
            return cands.into_values().next().map(|c| (c, How::Metadata));
        }
        if cands.len() > 1 {
            return None;
        }
        // 2. the name or id carries a customer id or email
        let hay = format!("{} {}", d.id, d.name).to_lowercase();
        let mut own: BTreeMap<&str, &'a Customer> = BTreeMap::new();
        for c in self.by_id.values() {
            let id_hit = c.id.len() >= 8 && hay.contains(&c.id.to_lowercase());
            let email_hit = c.email.len() >= 6 && hay.contains(&c.email.to_lowercase());
            if id_hit || email_hit {
                own.insert(c.id.as_str(), c);
            }
        }
        if own.len() == 1 {
            return own.into_values().next().map(|c| (c, How::OwnResource));
        }
        if own.len() > 1 {
            return None;
        }
        // 3. the name matches exactly one customer name
        if d.name.is_empty() {
            return None;
        }
        unique(self.by_name.get(&norm_name(&d.name))).map(|c| (c, How::Name))
    }
}

fn how_strength(h: &How) -> u8 {
    match h {
        How::Tag => 0,
        How::Confirmed => 1,
        How::OwnResource => 2,
        How::Metadata => 3,
        How::Name => 4,
    }
}

fn dim_rank(k: DimKind) -> u8 {
    match k {
        DimKind::User => 0,
        DimKind::ApiKey => 1,
        DimKind::Project => 2,
        DimKind::Workspace => 3,
    }
}

fn short_hash<T: Hash>(t: &T) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    format!("{:012x}", h.finish() & 0xffff_ffff_ffff)
}

/// which window of the snapshot a day falls in: the one containing it, else the closest
fn window_of(snap: &Snapshot, day: i64) -> Option<usize> {
    if snap.windows.is_empty() {
        return None;
    }
    if let Some(i) = snap.windows.iter().position(|w| day >= w.start && day < w.end) {
        return Some(i);
    }
    snap.windows
        .iter()
        .enumerate()
        .min_by_key(|(_, w)| if day < w.start { w.start - day } else { day - w.end })
        .map(|(i, _)| i)
}

/// each customer's share of metered usage in a window: the mean over meters of
/// the customer's part of that meter, so a big meter does not drown a small one
pub fn usage_weights(snap: &Snapshot, wi: usize, meter: &str) -> BTreeMap<String, f64> {
    let meters: Vec<String> = if meter.is_empty() { snap.meters.iter().map(|m| m.event_name.clone()).collect() } else { vec![meter.to_string()] };
    let mut sums: BTreeMap<String, f64> = BTreeMap::new();
    let mut used = 0usize;
    for m in &meters {
        let total: f64 = snap.customers.iter().filter_map(|c| c.months.get(wi)).map(|mo| mo.usage.get(m).copied().unwrap_or(0.0).max(0.0)).sum();
        if total <= 0.0 {
            continue;
        }
        used += 1;
        for c in &snap.customers {
            let u = c.months.get(wi).and_then(|mo| mo.usage.get(m)).copied().unwrap_or(0.0).max(0.0);
            if u > 0.0 {
                *sums.entry(c.id.clone()).or_default() += u / total;
            }
        }
    }
    if used == 0 {
        return BTreeMap::new();
    }
    sums.into_iter().map(|(k, v)| (k, v / used as f64)).collect()
}

/// split micros by weights; the parts add up to the whole (largest remainder)
pub fn split(total: i64, weights: &BTreeMap<String, f64>) -> Vec<(String, i64)> {
    let sum: f64 = weights.values().sum();
    if total <= 0 || sum <= 0.0 {
        return vec![];
    }
    let mut parts: Vec<(String, i64, f64)> = weights
        .iter()
        .map(|(k, w)| {
            let exact = total as f64 * w / sum;
            (k.clone(), exact.floor() as i64, exact - exact.floor())
        })
        .collect();
    let mut left = total - parts.iter().map(|p| p.1).sum::<i64>();
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by(|a, b| parts[*b].2.partial_cmp(&parts[*a].2).unwrap().then(parts[*a].0.cmp(&parts[*b].0)));
    for i in order {
        if left <= 0 {
            break;
        }
        parts[i].1 += 1;
        left -= 1;
    }
    parts.into_iter().filter(|p| p.1 > 0).map(|(k, v, _)| (k, v)).collect()
}

/// match every cost line to a customer (or share it out) and build cost events
pub fn attribute(lines: &[CostLine], cfg: &MappingCfg, snap: &Snapshot, to: i64) -> Attributed {
    let ix = Index::new(&snap.customers);
    let rules: HashMap<(Provider, DimKind, &str), &Rule> = cfg.rules.iter().map(|r| ((r.provider, r.kind, r.id.as_str()), r)).collect();
    let recent_from = to - 30 * DAY;
    let from_all = lines.iter().map(|l| l.day).min().unwrap_or(recent_from).min(recent_from);
    let mut out = Attributed::default();
    let mut events: BTreeMap<String, CostEvent> = BTreeMap::new();
    let mut used: BTreeMap<(Provider, DimKind, String), RuleView> = BTreeMap::new();
    let mut unmatched: BTreeMap<(Provider, Option<DimKind>, String), Unmatched> = BTreeMap::new();
    let mut tagged: BTreeSet<String> = BTreeSet::new();
    // shared cost by window, provider and day
    let mut shared: BTreeMap<(usize, Provider, i64), i64> = BTreeMap::new();
    let mut unallocated_lines: Vec<(i64, i64)> = vec![];
    let mut cov = [Coverage { from: recent_from, to, ..Default::default() }, Coverage { from: from_all, to, ..Default::default() }];
    let mut cust_recent: BTreeSet<String> = BTreeSet::new();
    let mut cust_all: BTreeSet<String> = BTreeSet::new();

    let clamp_ts = |day: i64| day.max(from_all).min(to - 1);

    for l in lines {
        if l.cost_micros <= 0 {
            continue;
        }
        let recent = l.day >= day_of(recent_from) && l.day < to;
        let mut dims: Vec<&Dim> = l.dims.iter().collect();
        dims.sort_by_key(|d| dim_rank(d.kind));
        // 1. a tag on the request, 2. a rule the person set on any of the line's resources,
        // 3. an automatic match, strongest signal first (own resource, metadata, then a name)
        let mut hit: Option<(&Customer, How, Option<&Dim>)> = dims
            .iter()
            .filter(|d| d.kind == DimKind::User)
            .find_map(|d| ix.tag(&d.id).map(|c| (c, How::Tag, None)));
        if hit.is_none() {
            for d in dims.iter().filter(|d| d.kind != DimKind::User) {
                if let Some(r) = rules.get(&(l.provider, d.kind, d.id.as_str())) {
                    // a rule for a customer that is not in stripe any more matches nothing
                    if let Some(c) = ix.by_id.get(r.customer.as_str()) {
                        hit = Some((c, r.how.clone(), Some(*d)));
                    }
                    break;
                }
            }
        }
        let ruled = dims.iter().any(|d| d.kind != DimKind::User && rules.contains_key(&(l.provider, d.kind, d.id.as_str())));
        if hit.is_none() && !ruled {
            hit = dims
                .iter()
                .filter(|d| d.kind != DimKind::User)
                .filter_map(|d| ix.resource(d).map(|(c, how)| (c, how, Some(*d))))
                .min_by_key(|(_, how, d)| (how_strength(how), d.map(|d| dim_rank(d.kind)).unwrap_or(9)));
        }
        match hit {
            Some((c, how, res)) => {
                let key = (l.provider, res.map(|d| (d.kind, d.id.clone())), l.model.clone(), c.id.clone());
                let id = format!("src:{}:{}:{}", l.provider.id(), l.day, short_hash(&key));
                let e = events.entry(id.clone()).or_insert_with(|| CostEvent {
                    id,
                    customer: c.id.clone(),
                    feature: l.provider.name().to_string(),
                    model: if l.model.is_empty() { "unknown".into() } else { l.model.clone() },
                    input_tokens: 0,
                    output_tokens: 0,
                    cost_micros: 0,
                    ts: clamp_ts(l.day),
                });
                e.cost_micros += l.cost_micros;
                e.input_tokens += l.tokens;
                if how == How::Tag {
                    tagged.insert(c.id.clone());
                }
                if let Some(d) = res {
                    let rv = used.entry((l.provider, d.kind, d.id.clone())).or_insert_with(|| RuleView {
                        rule: Rule {
                            provider: l.provider,
                            kind: d.kind,
                            id: d.id.clone(),
                            name: d.name.clone(),
                            customer: c.id.clone(),
                            customer_name: c.name.clone(),
                            how: how.clone(),
                        },
                        cost_micros: 0,
                        how_label: how.label().into(),
                    });
                    rv.cost_micros += l.cost_micros;
                }
                for (i, on) in [recent, true].into_iter().enumerate() {
                    if !on {
                        continue;
                    }
                    cov[i].total_micros += l.cost_micros;
                    if how == How::Name {
                        cov[i].name_micros += l.cost_micros;
                    } else {
                        cov[i].exact_micros += l.cost_micros;
                    }
                }
                *out.by_how_all.entry(how_id(&how).into()).or_default() += l.cost_micros;
                if recent {
                    *out.by_how.entry(how_id(&how).into()).or_default() += l.cost_micros;
                    cust_recent.insert(c.id.clone());
                }
                cust_all.insert(c.id.clone());
            }
            None => {
                let top = dims.iter().find(|d| d.kind != DimKind::User).or(dims.first()).copied();
                let k = (l.provider, top.map(|d| d.kind), top.map(|d| d.id.clone()).unwrap_or_default());
                let u = unmatched.entry(k).or_insert_with(|| Unmatched {
                    provider: l.provider,
                    kind: top.map(|d| d.kind),
                    id: top.map(|d| d.id.clone()).unwrap_or_default(),
                    name: top.map(|d| d.name.clone()).unwrap_or_else(|| "Requests with no customer tag".into()),
                    cost_micros: 0,
                });
                u.cost_micros += l.cost_micros;
                match (cfg.allocate.by.as_str(), window_of(snap, l.day)) {
                    ("metered_usage", Some(wi)) => *shared.entry((wi, l.provider, l.day)).or_default() += l.cost_micros,
                    _ => unallocated_lines.push((l.day, l.cost_micros)),
                }
            }
        }
    }

    // share out what nobody could be matched with
    let mut weights: BTreeMap<usize, BTreeMap<String, f64>> = BTreeMap::new();
    for ((wi, p, day), micros) in shared {
        let w = weights.entry(wi).or_insert_with(|| usage_weights(snap, wi, &cfg.allocate.meter));
        let parts = split(micros, w);
        let recent = day >= day_of(recent_from) && day < to;
        if parts.is_empty() {
            unallocated_lines.push((day, micros));
            continue;
        }
        for (cust, m) in parts {
            let id = format!("src:{}:{}:shared:a:{}", p.id(), day, cust);
            events.insert(
                id.clone(),
                CostEvent {
                    id,
                    customer: cust.clone(),
                    feature: format!("{} (shared)", p.name()),
                    model: "allocated".into(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cost_micros: m,
                    ts: clamp_ts(day),
                },
            );
            if recent {
                cust_recent.insert(cust.clone());
            }
            cust_all.insert(cust);
        }
        for (i, on) in [recent, true].into_iter().enumerate() {
            if on {
                cov[i].total_micros += micros;
                cov[i].allocated_micros += micros;
            }
        }
        *out.by_how_all.entry("allocated".into()).or_default() += micros;
        if recent {
            *out.by_how.entry("allocated".into()).or_default() += micros;
        }
    }
    for (day, micros) in unallocated_lines {
        let recent = day >= day_of(recent_from) && day < to;
        for (i, on) in [recent, true].into_iter().enumerate() {
            if on {
                cov[i].total_micros += micros;
                cov[i].unallocated_micros += micros;
            }
        }
        *out.by_how_all.entry("unallocated".into()).or_default() += micros;
        if recent {
            *out.by_how.entry("unallocated".into()).or_default() += micros;
        }
    }
    cov[0].customers_with_cost = cust_recent.len();
    cov[1].customers_with_cost = cust_all.len();
    let [c0, c1] = cov;
    out.coverage = c0;
    out.coverage_all = c1;
    out.events = events.into_values().collect();
    out.rules_used = used.into_values().collect();
    out.rules_used.sort_by(|a, b| b.cost_micros.cmp(&a.cost_micros));
    out.unmatched = unmatched.into_values().collect();
    out.unmatched.sort_by(|a, b| b.cost_micros.cmp(&a.cost_micros));
    out.tag_customers = tagged.len();
    out
}

/// ask the model which customer an unmatched key, project or workspace belongs
/// to. only names and ids go out (no emails, no money), to the person's own llm
/// provider. every answer is checked against real ids; anything else is dropped.
pub async fn suggest(owner: &str, base_url: &str, model: &str, key: &str, unmatched: &[Unmatched], customers: &[Customer]) -> Result<Vec<Suggestion>> {
    let open: Vec<&Unmatched> = unmatched.iter().filter(|u| u.kind.is_some_and(|k| k != DimKind::User) && !u.id.is_empty()).take(40).collect();
    if open.is_empty() || customers.is_empty() {
        return Ok(vec![]);
    }
    let resources: Vec<Value> = open
        .iter()
        .enumerate()
        .map(|(i, u)| json!({"ref": i, "provider": u.provider.name(), "kind": u.kind.map(|k| k.label()), "name": u.name, "id": u.id}))
        .collect();
    let custs: Vec<Value> = customers.iter().take(500).map(|c| json!({"id": c.id, "name": c.name})).collect();
    let system = "you match ai provider api keys, projects and workspaces to the customer they serve. \
        answer only when the name makes the customer clear. a key named for an environment, a feature or a team \
        (prod, staging, voice, backend) is shared: leave it out. never guess between two similar customers. \
        the reason is one short plain sentence.";
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["matches"],
        "properties": {"matches": {"type": "array", "items": {
            "type": "object", "additionalProperties": false, "required": ["ref", "customer", "reason"],
            "properties": {"ref": {"type": "integer"}, "customer": {"type": "string"}, "reason": {"type": "string"}}
        }}}
    });
    let mut body = json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": json!({"resources": resources, "customers": custs}).to_string()}],
        "response_format": {"type": "json_schema", "json_schema": {"name": "mapping", "strict": true, "schema": schema}},
    });
    if base_url.contains("api.openai.com") {
        body["reasoning_effort"] = json!("low");
    }
    let started = std::time::Instant::now();
    let res = reqwest::Client::new()
        .post(format!("{}/chat/completions", base_url.trim_end_matches('/')))
        .bearer_auth(key)
        .timeout(std::time::Duration::from_secs(90))
        .json(&body)
        .send()
        .await?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    crate::activity::record(
        owner,
        "ai",
        "POST",
        &format!("{model} /chat/completions mapping"),
        "suggest which customer an unmatched key or project belongs to",
        status.as_u16(),
        started.elapsed().as_millis() as u64,
        v["id"].as_str().map(String::from),
    );
    if !status.is_success() {
        return Err(anyhow!("LLM {}: {}", status.as_u16(), v["error"]["message"].as_str().unwrap_or("error")));
    }
    let content = v["choices"][0]["message"]["content"].as_str().ok_or_else(|| anyhow!("LLM returned no content"))?;
    let parsed: Value = serde_json::from_str(content)?;
    Ok(validate_suggestions(&parsed, &open, customers))
}

/// keep only answers that point at a real unmatched resource and a real customer, one per resource
pub fn validate_suggestions(v: &Value, open: &[&Unmatched], customers: &[Customer]) -> Vec<Suggestion> {
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for m in v["matches"].as_array().cloned().unwrap_or_default() {
        let Some(i) = m["ref"].as_u64().map(|i| i as usize) else { continue };
        let Some(u) = open.get(i) else { continue };
        let Some(c) = customers.iter().find(|c| Some(c.id.as_str()) == m["customer"].as_str()) else { continue };
        let Some(kind) = u.kind else { continue };
        if !seen.insert(i) {
            continue;
        }
        out.push(Suggestion {
            rule: Rule {
                provider: u.provider,
                kind,
                id: u.id.clone(),
                name: u.name.clone(),
                customer: c.id.clone(),
                customer_name: c.name.clone(),
                how: How::Confirmed,
            },
            reason: m["reason"].as_str().unwrap_or("").chars().take(200).collect(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{Meter, Month, Window};

    fn cust(id: &str, name: &str, email: &str, meta: &[(&str, &str)], usage: f64) -> Customer {
        let mut c: Customer = serde_json::from_value(json!({
            "id": id, "name": name, "email": email, "country": "", "plan": "", "plan_name": "", "price_id": "",
            "seats": 1, "quantity": 1, "items": 1, "mrr_cents": 0, "currency": "usd", "subscription_id": null,
            "subscription_item_id": null, "sub_status": "active", "period_end": 0, "test_clock": null,
            "discount_coupon": null, "schedule_id": null, "months": []
        }))
        .unwrap();
        c.metadata = meta.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let mut m = Month::default();
        m.usage.insert("sessions".into(), usage);
        c.months = vec![m];
        c
    }

    fn snap(customers: Vec<Customer>) -> Snapshot {
        serde_json::from_value(json!({
            "account_id": "acct", "account_name": "test", "as_of": 30 * DAY, "synced_at": 0, "stripe_calls": 0, "took_ms": 0,
            "windows": [Window { start: 0, end: 30 * DAY, label: "w".into() }],
            "meters": [Meter { id: "m".into(), event_name: "sessions".into(), display_name: "Sessions".into() }],
            "customers": customers,
        }))
        .unwrap()
    }

    fn line(cost: i64, dims: Vec<Dim>) -> CostLine {
        CostLine { provider: Provider::Openai, day: 10 * DAY, cost_micros: cost, model: "m".into(), tokens: 0, requests: 0, dims }
    }

    fn d(kind: DimKind, id: &str, name: &str) -> Dim {
        Dim { kind, id: id.into(), name: name.into() }
    }

    #[test]
    fn similar_names_or_shared_metadata_never_pick_a_customer() {
        let s = snap(vec![
            cust("cus_acme0001", "Acme", "ops@acme.test", &[("team", "growth")], 1.0),
            cust("cus_acme0002", "Acme", "it@acme2.test", &[("team", "growth")], 1.0),
        ]);
        let a = attribute(
            &[line(100, vec![d(DimKind::Project, "proj_1", "acme-prod")]), line(50, vec![d(DimKind::User, "growth", "")])],
            &MappingCfg::default(),
            &s,
            30 * DAY,
        );
        assert!(a.events.iter().all(|e| e.model == "allocated"), "ambiguous cost must be shared, not given to one customer");
        assert_eq!(a.coverage.exact_micros + a.coverage.name_micros, 0);
        assert_eq!(a.unmatched.len(), 2);
    }

    #[test]
    fn best_signal_wins_and_matches_are_exact() {
        let s = snap(vec![
            cust("cus_A0000001", "Northwind", "a@nw.test", &[("openai_project", "proj_nw_1")], 3.0),
            cust("cus_B0000002", "Contoso", "b@co.test", &[], 1.0),
        ]);
        let lines = vec![
            // a tag beats the key: the request said who it was for
            line(10, vec![d(DimKind::User, "cus_B0000002", ""), d(DimKind::ApiKey, "key_x", "northwind")]),
            line(20, vec![d(DimKind::Project, "proj_nw_1", "")]),
            line(30, vec![d(DimKind::ApiKey, "key_y", "contoso production key")]),
            line(40, vec![]),
        ];
        let a = attribute(&lines, &MappingCfg::default(), &s, 30 * DAY);
        let to = |c: &str| a.events.iter().filter(|e| e.customer == c && e.model != "allocated").map(|e| e.cost_micros).sum::<i64>();
        assert_eq!(to("cus_B0000002"), 10 + 30);
        assert_eq!(to("cus_A0000001"), 20);
        assert_eq!((a.coverage.exact_micros, a.coverage.name_micros, a.coverage.allocated_micros), (30, 30, 40));
        // shared 40 split 3:1 by usage
        let shared: Vec<_> = a.events.iter().filter(|e| e.model == "allocated").map(|e| (e.customer.as_str(), e.cost_micros)).collect();
        assert_eq!(shared, vec![("cus_A0000001", 30), ("cus_B0000002", 10)]);
    }

    #[test]
    fn a_rule_for_a_deleted_customer_matches_nothing() {
        let s = snap(vec![cust("cus_A0000001", "Northwind", "a@nw.test", &[], 1.0)]);
        let cfg = MappingCfg {
            rules: vec![Rule {
                provider: Provider::Openai,
                kind: DimKind::Project,
                id: "proj_old".into(),
                name: "".into(),
                customer: "cus_gone".into(),
                customer_name: "".into(),
                how: How::Confirmed,
            }],
            ..Default::default()
        };
        let a = attribute(&[line(100, vec![d(DimKind::Project, "proj_old", "")])], &cfg, &s, 30 * DAY);
        assert!(a.events.iter().all(|e| e.customer != "cus_gone"));
    }

    #[test]
    fn a_rule_on_the_project_beats_a_name_guess_on_its_key() {
        let s = snap(vec![
            cust("cus_A0000001", "Northwind", "a@nw.test", &[], 1.0),
            cust("cus_B0000002", "Contoso", "b@co.test", &[], 1.0),
        ]);
        let cfg = MappingCfg {
            rules: vec![Rule {
                provider: Provider::Openai,
                kind: DimKind::Project,
                id: "proj_shared".into(),
                name: "".into(),
                customer: "cus_B0000002".into(),
                customer_name: "".into(),
                how: How::Confirmed,
            }],
            ..Default::default()
        };
        // the key is named like Northwind, but the person said this project is Contoso's
        let a = attribute(&[line(100, vec![d(DimKind::ApiKey, "key_1", "Northwind"), d(DimKind::Project, "proj_shared", "")])], &cfg, &s, 30 * DAY);
        assert_eq!(a.events.iter().filter(|e| e.customer == "cus_B0000002").map(|e| e.cost_micros).sum::<i64>(), 100);
    }

    #[test]
    fn no_usage_leaves_shared_cost_unallocated() {
        let s = snap(vec![cust("cus_A0000001", "Northwind", "a@nw.test", &[], 0.0)]);
        let a = attribute(&[line(100, vec![])], &MappingCfg::default(), &s, 30 * DAY);
        assert!(a.events.is_empty());
        assert_eq!(a.coverage.unallocated_micros, 100);
    }

    #[test]
    fn split_adds_up_exactly() {
        let w: BTreeMap<String, f64> = [("a".to_string(), 1.0), ("b".to_string(), 1.0), ("c".to_string(), 1.0)].into();
        let parts = split(100, &w);
        assert_eq!(parts.iter().map(|p| p.1).sum::<i64>(), 100);
    }

    #[test]
    fn model_suggestions_must_point_at_real_ids() {
        let custs = vec![cust("cus_A0000001", "Northwind", "a@nw.test", &[], 1.0)];
        let u = Unmatched { provider: Provider::Anthropic, kind: Some(DimKind::Workspace), id: "wrk_1".into(), name: "nw".into(), cost_micros: 5 };
        let v = json!({"matches": [
            {"ref": 0, "customer": "cus_A0000001", "reason": "named for the customer"},
            {"ref": 0, "customer": "cus_A0000001", "reason": "twice"},
            {"ref": 3, "customer": "cus_A0000001", "reason": "no such resource"},
            {"ref": 0, "customer": "cus_invented", "reason": "no such customer"}
        ]});
        let s = validate_suggestions(&v, &[&u], &custs);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].rule.customer, "cus_A0000001");
    }
}
