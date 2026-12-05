//! readers for each ai provider's own usage and cost api. every call is a read:
//! `is_read_call` is checked before any request leaves, and each call lands in
//! the activity log (and the audit file when `pricelab init` runs).

use chrono::Datelike;
use pricelab_core::connector::{BoxFuture, CostSource};
use pricelab_core::sources::{day_of, CostLine, Dim, DimKind, Provider, SourceView, DAY};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

#[derive(Clone)]
pub struct Cred {
    pub provider: Provider,
    pub key: String,
    /// where the key came from, for the report: an env var name or "pasted"
    pub from: String,
    pub one_time: bool,
    pub base_url: Option<String>,
}

impl std::fmt::Debug for Cred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // never print the key
        write!(f, "Cred({}, from {})", self.provider.id(), self.from)
    }
}

/// the only non-GET calls pricelab may make while collecting: reads that the
/// provider happens to expose as POST
pub fn is_read_call(service: &str, method: &str, path: &str) -> bool {
    if method == "GET" {
        return true;
    }
    matches!(
        (service, method, path),
        ("openrouter", "POST", "/api/v1/analytics/query") | ("metronome", "POST", "/v1/usage") | ("metronome", "POST", "/v1/usage/groups")
    )
}

#[derive(Debug)]
pub struct CallError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.status == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{} {}", self.status, self.message)
        }
    }
}

struct Http {
    http: reqwest::Client,
    owner: String,
    service: &'static str,
    base: String,
    headers: Vec<(&'static str, String)>,
}

impl Http {
    fn new(owner: &str, p: Provider, base: &str, headers: Vec<(&'static str, String)>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent("pricelab/0.1")
            // a redirect could carry the key header to another host
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client");
        Self { http, owner: owner.into(), service: p.service(), base: base.trim_end_matches('/').into(), headers }
    }

    async fn call(&self, method: &str, path: &str, query: &[(String, String)], body: Option<Value>, why: &str) -> Result<Value, CallError> {
        if !is_read_call(self.service, method, path) {
            return Err(CallError { status: 0, message: format!("refused {method} {path}: pricelab only reads from {}", self.service) });
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let m = if method == "GET" { reqwest::Method::GET } else { reqwest::Method::POST };
            let mut req = self.http.request(m, format!("{}{path}", self.base)).query(query);
            for (k, v) in &self.headers {
                req = req.header(*k, v);
            }
            if let Some(b) = &body {
                req = req.json(b);
            }
            let started = std::time::Instant::now();
            let res = match req.send().await {
                Ok(r) => r,
                Err(e) if attempt < 3 => {
                    tracing::warn!(target: "pricelab::sources::providers", "{} network error on {path}, retrying: {e}", self.service);
                    tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
                    continue;
                }
                Err(e) => return Err(CallError { status: 0, message: format!("could not reach {}: {}", self.base, e.without_url()) }),
            };
            let status = res.status().as_u16();
            let text = res.text().await.unwrap_or_default();
            crate::activity::record(&self.owner, self.service, method, path, why, status, started.elapsed().as_millis() as u64, None);
            if (200..300).contains(&status) {
                return serde_json::from_str(&text).map_err(|_| CallError { status, message: "the answer was not JSON".into() });
            }
            if (status == 429 || status >= 500) && attempt < 4 {
                tokio::time::sleep(Duration::from_millis(800 * 2u64.pow(attempt as u32))).await;
                continue;
            }
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let msg = v["error"]["message"]
                .as_str()
                .or(v["error"].as_str())
                .or(v["message"].as_str())
                .or(v["detail"].as_str())
                .map(String::from)
                .unwrap_or_else(|| text.chars().take(200).collect());
            return Err(CallError { status, message: msg });
        }
    }

    async fn get(&self, path: &str, query: &[(String, String)], why: &str) -> Result<Value, CallError> {
        self.call("GET", path, query, None, why).await
    }
}

fn q(k: &str, v: impl ToString) -> (String, String) {
    (k.to_string(), v.to_string())
}

fn rfc3339(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

fn ymd(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

fn parse_time(s: &str) -> Option<i64> {
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp());
    }
    if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(d.and_utc().timestamp());
    }
    if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f") {
        return Some(d.and_utc().timestamp());
    }
    chrono::NaiveDate::parse_from_str(s.get(0..10)?, "%Y-%m-%d").ok().map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp())
}

fn usd_to_micros(v: f64) -> i64 {
    (v * 1_000_000.0).round() as i64
}

fn num(v: &Value) -> f64 {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0)
}

fn dim(kind: DimKind, id: &Value, names: &HashMap<String, String>) -> Option<Dim> {
    let id = id.as_str().filter(|s| !s.is_empty())?;
    Some(Dim { kind, id: id.into(), name: names.get(id).cloned().unwrap_or_default() })
}

/// read one provider. never fails: a problem becomes the view's state and next step
pub async fn collect(owner: &str, c: &Cred, from: i64, to: i64) -> (SourceView, Vec<CostLine>) {
    let p = c.provider;
    let mut view = SourceView { id: p.id().into(), name: p.name().into(), ..Default::default() };
    if c.base_url.as_deref().is_some_and(crate::secret::has_userinfo) {
        view.state = "error".into();
        view.detail = "The address has a user name or password in it.".into();
        view.next = "Put the key in the key variable and use the address without it.".into();
        return (view, vec![]);
    }
    let res = match p {
        Provider::Openai => openai(owner, c, from, to).await,
        Provider::Anthropic => anthropic(owner, c, from, to).await,
        Provider::Openrouter => openrouter(owner, c, from, to).await,
        Provider::VercelAiGateway => vercel(owner, c, from, to).await,
        Provider::Litellm => litellm(owner, c, from, to).await,
        Provider::Bedrock | Provider::Vertex => Err(CallError { status: 0, message: p.unsupported().unwrap_or("").into() }),
        // a registered source brings its own CostSource; a key alone can not read it
        Provider::Other(r) => Err(CallError { status: 0, message: format!("{} has no built-in reader", r.name) }),
    };
    match res {
        Ok((lines, attribution, note)) => {
            view.state = "connected".into();
            view.one_time = c.one_time;
            view.cost_micros = lines.iter().map(|l| l.cost_micros).sum();
            view.lines = lines.len();
            view.attribution = attribution;
            if p == Provider::Openrouter && note == OPENROUTER_MONTH_ONLY {
                // the month total replaces only this month, never the days before it
                let now = chrono::Utc::now();
                view.covers_from = chrono::NaiveDate::from_ymd_opt(now.year(), now.month(), 1)
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
                    .map(|d| d.and_utc().timestamp());
            }
            let days = ((to - from) / DAY).max(1);
            view.detail = format!(
                "${:.2} over {days} days in {} rows, key from {}{}",
                view.cost_micros as f64 / 1e6,
                lines.len(),
                c.from,
                if note.is_empty() { String::new() } else { format!(". {note}") }
            );
            (view, lines)
        }
        Err(e) => {
            let denied = e.status == 401 || e.status == 403;
            view.state = if denied { "denied".into() } else { "error".into() };
            view.detail = crate::secret::redact(&format!("{} said: {e}", p.name()).replace(c.key.as_str(), "[key hidden]"));
            view.next = if denied {
                format!("Use {}.", p.key_hint())
            } else if e.status == 0 {
                "Check the address and that the service is running, then run pricelab init again.".into()
            } else {
                "Run pricelab init again. If it keeps failing, the audit log has each call.".into()
            };
            (view, vec![])
        }
    }
}

/// one provider key as a [`CostSource`]
#[derive(Clone, Debug)]
pub struct ProviderSource {
    /// workspace id, so the activity feed stays private to it
    pub owner: String,
    pub cred: Cred,
}

impl CostSource for ProviderSource {
    fn id(&self) -> &str {
        self.cred.provider.id()
    }

    fn collect(&self, from: i64, to: i64) -> BoxFuture<'_, (SourceView, Vec<CostLine>)> {
        Box::pin(collect(&self.owner, &self.cred, from, to))
    }
}

type Got = Result<(Vec<CostLine>, Vec<String>, String), CallError>;

// ---------- openai: GET /v1/organization/costs (admin key, api.usage.read) ----------

/// every page of an openai admin list (after = the last id, while has_more), for names only: a failure gives what was read
async fn openai_list(h: &Http, path: &str, extra: &[(String, String)], why: &str) -> Vec<Value> {
    let mut out = vec![];
    let mut after: Option<String> = None;
    for _ in 0..50 {
        let mut query = vec![q("limit", 100)];
        query.extend(extra.iter().cloned());
        if let Some(a) = &after {
            query.push(q("after", a));
        }
        let Ok(v) = h.get(path, &query, why).await else { break };
        let data = v["data"].as_array().cloned().unwrap_or_default();
        after = v["last_id"].as_str().map(String::from).or_else(|| data.last().and_then(|d| d["id"].as_str()).map(String::from));
        out.extend(data);
        if !v["has_more"].as_bool().unwrap_or(false) || after.is_none() {
            break;
        }
    }
    out
}

async fn openai(owner: &str, c: &Cred, from: i64, to: i64) -> Got {
    let h = Http::new(owner, Provider::Openai, "https://api.openai.com", vec![("authorization", format!("Bearer {}", c.key))]);
    let why = "Connect your data: OpenAI cost per day, project and API key";
    let mut pages = vec![];
    let mut page: Option<String> = None;
    for _ in 0..50 {
        let mut query = vec![
            q("start_time", from),
            q("end_time", to),
            q("bucket_width", "1d"),
            q("limit", 180),
            q("group_by", "project_id"),
            q("group_by", "api_key_id"),
            q("group_by", "line_item"),
        ];
        if let Some(pg) = &page {
            query.push(q("page", pg));
        }
        let v = h.get("/v1/organization/costs", &query, why).await?;
        page = v["next_page"].as_str().map(String::from);
        let more = v["has_more"].as_bool().unwrap_or(false);
        pages.push(v);
        if !more || page.is_none() {
            break;
        }
    }
    // names for the projects and keys that have cost
    let mut names: HashMap<String, String> = HashMap::new();
    let projects = openai_list(&h, "/v1/organization/projects", &[q("include_archived", "true")], "Connect your data: OpenAI project names").await;
    for pr in &projects {
        if let (Some(id), Some(n)) = (pr["id"].as_str(), pr["name"].as_str()) {
            names.insert(id.into(), n.into());
        }
    }
    let with_cost: std::collections::BTreeSet<String> = pages
        .iter()
        .flat_map(|v| v["data"].as_array().cloned().unwrap_or_default())
        .flat_map(|b| b["results"].as_array().cloned().unwrap_or_default())
        .filter_map(|r| r["project_id"].as_str().map(String::from))
        .collect();
    for pid in with_cost.iter().take(200) {
        for k in openai_list(&h, &format!("/v1/organization/projects/{pid}/api_keys"), &[], "Connect your data: OpenAI API key names").await {
            if let (Some(id), Some(n)) = (k["id"].as_str(), k["name"].as_str()) {
                names.insert(id.into(), n.into());
            }
        }
    }
    let lines = parse_openai_costs(&pages, &names);
    Ok((lines, vec!["project".into(), "API key".into()], "OpenAI does not report the end user, so tags on requests are not visible here".into()))
}

pub fn parse_openai_costs(pages: &[Value], names: &HashMap<String, String>) -> Vec<CostLine> {
    let mut out = vec![];
    for v in pages {
        for b in v["data"].as_array().cloned().unwrap_or_default() {
            let day = day_of(b["start_time"].as_i64().unwrap_or(0));
            for r in b["results"].as_array().cloned().unwrap_or_default() {
                let micros = usd_to_micros(num(&r["amount"]["value"]));
                if micros == 0 {
                    continue;
                }
                let model = r["line_item"].as_str().map(|s| s.split(',').next().unwrap_or(s).trim().to_string()).unwrap_or_default();
                let dims: Vec<Dim> = [dim(DimKind::ApiKey, &r["api_key_id"], names), dim(DimKind::Project, &r["project_id"], names)]
                    .into_iter()
                    .flatten()
                    .collect();
                out.push(CostLine { provider: Provider::Openai, day, cost_micros: micros, model, tokens: 0, requests: 0, dims });
            }
        }
    }
    out
}

// ---------- anthropic: GET /v1/organizations/analytics/cost (admin key, beta) ----------

async fn anthropic(owner: &str, c: &Cred, from: i64, to: i64) -> Got {
    let h = Http::new(
        owner,
        Provider::Anthropic,
        "https://api.anthropic.com",
        vec![
            ("x-api-key", c.key.clone()),
            ("anthropic-version", "2026-10-21".into()),
            ("anthropic-beta", "analytics-usage-cost-2026-08-24".into()),
        ],
    );
    // the api starts on 2026-01-01, keeps 365 days and takes at most 31 days per call
    let floor = 1_767_225_600i64.max(chrono::Utc::now().timestamp() - 364 * DAY);
    let mut start = day_of(from.max(floor));
    let mut pages = vec![];
    while start < to {
        let end = (start + 31 * DAY).min(to);
        let mut page: Option<String> = None;
        for _ in 0..50 {
            let mut query = vec![
                q("starting_at", rfc3339(start)),
                q("ending_at", rfc3339(end)),
                q("time_bucket_width", "1d"),
                q("group_by[]", "workspace_id"),
                q("group_by[]", "api_key_id"),
                q("group_by[]", "model"),
                q("order_by", "time"),
                q("order", "asc"),
                q("limit", 1000),
            ];
            if let Some(pg) = &page {
                query.push(q("page", pg));
            }
            let v = h.get("/v1/organizations/analytics/cost", &query, "Connect your data: Anthropic cost per day, workspace, API key and model").await?;
            page = v["next_page"].as_str().map(String::from);
            let more = v["has_more"].as_bool().unwrap_or(false);
            pages.push(v);
            if !more || page.is_none() {
                break;
            }
        }
        start = end;
    }
    let mut names = HashMap::new();
    for (path, why) in [
        ("/v1/organizations/workspaces", "Connect your data: Anthropic workspace names"),
        ("/v1/organizations/api_keys", "Connect your data: Anthropic API key names"),
    ] {
        let mut after: Option<String> = None;
        for _ in 0..20 {
            let mut query = vec![q("limit", 100)];
            if path.ends_with("workspaces") {
                query.push(q("include_default", "true"));
            }
            if let Some(a) = &after {
                query.push(q("after_id", a));
            }
            let Ok(v) = h.get(path, &query, why).await else { break };
            for x in v["data"].as_array().cloned().unwrap_or_default() {
                if let (Some(id), Some(n)) = (x["id"].as_str(), x["name"].as_str()) {
                    names.insert(id.to_string(), n.to_string());
                }
            }
            after = v["last_id"].as_str().map(String::from);
            if !v["has_more"].as_bool().unwrap_or(false) || after.is_none() {
                break;
            }
        }
    }
    Ok((parse_anthropic_cost(&pages, &names), vec!["API key".into(), "workspace".into()], "Anthropic does not report the end user, so tags on requests are not visible here".into()))
}

pub fn parse_anthropic_cost(pages: &[Value], names: &HashMap<String, String>) -> Vec<CostLine> {
    let mut out = vec![];
    for v in pages {
        for r in v["data"].as_array().cloned().unwrap_or_default() {
            let Some(day) = r["starting_at"].as_str().and_then(parse_time).map(day_of) else { continue };
            // amounts are cents as decimal strings: "41280.000000" is $412.80
            let micros = (num(&r["cost"]["amount"]) * 10_000.0).round() as i64;
            if micros == 0 {
                continue;
            }
            let g = &r["group"];
            let dims: Vec<Dim> = [dim(DimKind::ApiKey, &g["api_key_id"], names), dim(DimKind::Workspace, &g["workspace_id"], names)]
                .into_iter()
                .flatten()
                .collect();
            let requests = r["cost"]["requests"].as_i64().unwrap_or(0);
            out.push(CostLine {
                provider: Provider::Anthropic,
                day,
                cost_micros: micros,
                model: g["model"].as_str().unwrap_or("").into(),
                tokens: 0,
                requests,
                dims,
            });
        }
    }
    out
}

// ---------- openrouter: analytics with a management key, or one key's own spend ----------

/// an ordinary openrouter key reports one total for the current month, nothing older
pub const OPENROUTER_MONTH_ONLY: &str = "An ordinary key reads only its own spend this month. A management key reads every key by day";

async fn openrouter(owner: &str, c: &Cred, from: i64, to: i64) -> Got {
    let h = Http::new(owner, Provider::Openrouter, "https://openrouter.ai", vec![("authorization", format!("Bearer {}", c.key))]);
    let me = h.get("/api/v1/key", &[], "Connect your data: what this OpenRouter key can read").await?;
    let d = &me["data"];
    let management = d["is_management_key"].as_bool().unwrap_or(false) || d["is_provisioning_key"].as_bool().unwrap_or(false);
    if !management {
        let label = d["label"].as_str().unwrap_or("this key").to_string();
        let lines = parse_openrouter_key(&me, chrono::Utc::now().timestamp());
        return Ok((
            lines.into_iter().filter(|l| l.day < to).map(|mut l| {
                l.dims = vec![Dim { kind: DimKind::ApiKey, id: label.clone(), name: label.clone() }];
                l
            }).collect(),
            vec!["API key".into()],
            OPENROUTER_MONTH_ONLY.into(),
        ));
    }
    // daily totals by key and model; the api_key_id dimension comes back as the key name
    let mut rows = vec![];
    let mut start = day_of(from);
    while start < to {
        let end = (start + 90 * DAY).min(day_of(to + DAY - 1));
        if end <= start {
            break;
        }
        let v = h
            .call(
                "POST",
                "/api/v1/analytics/query",
                &[],
                Some(json!({
                    "metrics": ["total_usage", "request_count", "tokens_total"],
                    "dimensions": ["api_key_id", "model"],
                    "granularity": "day",
                    "time_range": {"start": rfc3339(start), "end": rfc3339(end)},
                    "limit": 10000
                })),
                "Connect your data: OpenRouter spend per day, API key and model",
            )
            .await?;
        rows.push(v);
        start = end;
    }
    let truncated = rows.iter().any(|v| v["data"]["metadata"]["truncated"].as_bool().unwrap_or(false));
    Ok((
        parse_openrouter_analytics(&rows),
        vec!["API key".into()],
        if truncated { "OpenRouter cut the answer short: some rows are missing".into() } else { String::new() },
    ))
}

pub fn parse_openrouter_analytics(pages: &[Value]) -> Vec<CostLine> {
    let mut out = vec![];
    for v in pages {
        for r in v["data"]["data"].as_array().cloned().unwrap_or_default() {
            let day = r["date__day"].as_str().or(r["created_at__day"].as_str()).and_then(parse_time).map(day_of);
            let Some(day) = day else { continue };
            let micros = usd_to_micros(num(&r["total_usage"]));
            if micros == 0 {
                continue;
            }
            let key = r["api_key_id"].as_str().unwrap_or("").to_string();
            let dims = if key.is_empty() { vec![] } else { vec![Dim { kind: DimKind::ApiKey, id: key.clone(), name: key }] };
            out.push(CostLine {
                provider: Provider::Openrouter,
                day,
                cost_micros: micros,
                model: r["model"].as_str().unwrap_or("").into(),
                tokens: num(&r["tokens_total"]) as i64,
                requests: num(&r["request_count"]) as i64,
                dims,
            });
        }
    }
    out
}

/// an ordinary key: its credit spend this utc month, filed on the first of the month
pub fn parse_openrouter_key(v: &Value, now: i64) -> Vec<CostLine> {
    let micros = usd_to_micros(num(&v["data"]["usage_monthly"]) + num(&v["data"]["byok_usage_monthly"]));
    if micros == 0 {
        return vec![];
    }
    let month_start = chrono::DateTime::from_timestamp(now, 0)
        .and_then(|d| chrono::NaiveDate::from_ymd_opt(d.year_ce().1 as i32, d.month0() + 1, 1))
        .map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp())
        .unwrap_or(day_of(now));
    vec![CostLine { provider: Provider::Openrouter, day: month_start, cost_micros: micros, model: String::new(), tokens: 0, requests: 0, dims: vec![] }]
}

// ---------- vercel ai gateway: GET /v1/report ----------

async fn vercel(owner: &str, c: &Cred, from: i64, to: i64) -> Got {
    let base = c.base_url.clone().unwrap_or_else(|| "https://ai-gateway.vercel.sh".into());
    let h = Http::new(owner, Provider::VercelAiGateway, &base, vec![("authorization", format!("Bearer {}", c.key))]);
    let last = day_of(to - 1);
    let first = day_of(from);
    // daily totals in one call, then one call per day grouped by the tagged user
    let totals = h
        .get(
            "/v1/report",
            &[q("start_date", ymd(first)), q("end_date", ymd(last)), q("group_by", "day")],
            "Connect your data: AI Gateway spend per day",
        )
        .await?;
    let days: Vec<i64> = totals["results"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|r| num(&r["total_cost"]) > 0.0)
        .filter_map(|r| r["day"].as_str().and_then(parse_time))
        .collect();
    let h = &h;
    let per_day: Vec<(i64, Result<Value, CallError>)> = futures::StreamExt::collect(futures::StreamExt::buffer_unordered(
        futures::stream::iter(days.into_iter().map(|d| async move {
            let r = h
                .get(
                    "/v1/report",
                    &[q("start_date", ymd(d)), q("end_date", ymd(d)), q("group_by", "user")],
                    "Connect your data: AI Gateway spend per tagged user, one day",
                )
                .await;
            (d, r)
        })),
        6,
    ))
    .await;
    let mut by_day = BTreeMap::new();
    for (d, r) in per_day {
        by_day.insert(d, r?);
    }
    Ok((parse_vercel(&totals, &by_day), vec!["tag".into()], String::new()))
}

/// per-user rows become tagged lines; whatever the day's total has on top is untagged
pub fn parse_vercel(totals: &Value, by_day: &BTreeMap<i64, Value>) -> Vec<CostLine> {
    let mut out = vec![];
    for r in totals["results"].as_array().cloned().unwrap_or_default() {
        let Some(day) = r["day"].as_str().and_then(parse_time).map(day_of) else { continue };
        let total = usd_to_micros(num(&r["total_cost"]));
        let mut tagged = 0;
        if let Some(v) = by_day.get(&day) {
            for u in v["results"].as_array().cloned().unwrap_or_default() {
                let micros = usd_to_micros(num(&u["total_cost"]));
                let user = u["user"].as_str().unwrap_or("").to_string();
                if micros == 0 || user.is_empty() {
                    continue;
                }
                tagged += micros;
                out.push(CostLine {
                    provider: Provider::VercelAiGateway,
                    day,
                    cost_micros: micros,
                    model: String::new(),
                    tokens: (num(&u["input_tokens"]) + num(&u["output_tokens"])) as i64,
                    requests: num(&u["request_count"]) as i64,
                    dims: vec![Dim { kind: DimKind::User, id: user, name: String::new() }],
                });
            }
        }
        if total - tagged > 0 {
            out.push(CostLine {
                provider: Provider::VercelAiGateway,
                day,
                cost_micros: total - tagged,
                model: String::new(),
                tokens: 0,
                requests: 0,
                dims: vec![],
            });
        }
    }
    out
}

// ---------- litellm proxy: GET /spend/logs/v2 ----------

async fn litellm(owner: &str, c: &Cred, from: i64, to: i64) -> Got {
    let base = c.base_url.clone().unwrap_or_else(|| "http://localhost:4000".into());
    let h = Http::new(owner, Provider::Litellm, &base, vec![("authorization", format!("Bearer {}", c.key))]);
    let fmt = |t: i64| chrono::DateTime::from_timestamp(t, 0).unwrap().format("%Y-%m-%d %H:%M:%S").to_string();
    let mut pages = vec![];
    let mut truncated = false;
    for page in 1..=500 {
        let v = h
            .get(
                "/spend/logs/v2",
                &[q("start_date", fmt(from)), q("end_date", fmt(to - 1)), q("page", page), q("page_size", 100)],
                "Connect your data: LiteLLM spend logs with the end user on each request",
            )
            .await?;
        let total_pages = v["total_pages"].as_i64().unwrap_or(1);
        pages.push(v);
        if page >= total_pages {
            break;
        }
        if page == 500 {
            truncated = true;
        }
    }
    Ok((
        parse_litellm(&pages),
        vec!["tag".into(), "API key".into()],
        if truncated { "Read the first 50,000 requests only".into() } else { String::new() },
    ))
}

pub fn parse_litellm(pages: &[Value]) -> Vec<CostLine> {
    let mut agg: BTreeMap<(i64, Vec<Dim>, String), (i64, i64, i64)> = BTreeMap::new();
    for v in pages {
        for r in v["data"].as_array().cloned().unwrap_or_default() {
            let Some(t) = r["startTime"].as_str().and_then(parse_time) else { continue };
            let micros = usd_to_micros(num(&r["spend"]));
            if micros == 0 {
                continue;
            }
            let mut dims = vec![];
            if let Some(u) = r["end_user"].as_str().filter(|s| !s.is_empty()) {
                dims.push(Dim { kind: DimKind::User, id: u.into(), name: String::new() });
            }
            if let Some(k) = r["api_key"].as_str().filter(|s| !s.is_empty()) {
                let alias = r["metadata"]["user_api_key_alias"].as_str().unwrap_or("").to_string();
                dims.push(Dim { kind: DimKind::ApiKey, id: k.into(), name: alias });
            }
            let e = agg.entry((day_of(t), dims, r["model"].as_str().unwrap_or("").to_string())).or_default();
            e.0 += micros;
            e.1 += r["total_tokens"].as_i64().unwrap_or(0);
            e.2 += 1;
        }
    }
    agg.into_iter()
        .map(|((day, dims, model), (micros, tokens, requests))| CostLine {
            provider: Provider::Litellm,
            day,
            cost_micros: micros,
            model,
            tokens,
            requests,
            dims,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    //! response shapes copied from each provider's api reference (december 2026)
    use super::*;

    #[test]
    fn only_reads_leave_the_machine() {
        assert!(is_read_call("openai", "GET", "/v1/organization/costs"));
        assert!(is_read_call("openrouter", "POST", "/api/v1/analytics/query"));
        assert!(is_read_call("metronome", "POST", "/v1/usage"));
        assert!(!is_read_call("openrouter", "POST", "/api/v1/keys"));
        assert!(!is_read_call("metronome", "POST", "/v1/ingest"));
        assert!(!is_read_call("openai", "DELETE", "/v1/organization/projects/p/api_keys/k"));
    }

    #[test]
    fn openai_costs_keep_project_key_and_model() {
        let page = json!({"object": "page", "has_more": false, "next_page": null, "data": [{
            "object": "bucket", "start_time": 1730419200, "end_time": 1730505600,
            "results": [
                {"object": "organization.costs.result", "amount": {"value": 1.25, "currency": "usd"},
                 "line_item": "gpt-6.2-astra, input", "project_id": "proj_acme", "api_key_id": "key_1", "quantity": null},
                {"object": "organization.costs.result", "amount": {"value": 0.0, "currency": "usd"},
                 "line_item": "gpt-6.2-astra, output", "project_id": "proj_acme", "api_key_id": null}
            ]}]});
        let names = HashMap::from([("proj_acme".to_string(), "acme-prod".to_string())]);
        let lines = parse_openai_costs(&[page], &names);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].cost_micros, 1_250_000);
        assert_eq!(lines[0].model, "gpt-6.2-astra");
        assert_eq!(lines[0].day, 1730419200);
        assert_eq!(lines[0].dims[1], Dim { kind: DimKind::Project, id: "proj_acme".into(), name: "acme-prod".into() });
    }

    #[test]
    fn anthropic_amounts_are_cents_with_six_decimals() {
        let page = json!({"has_more": false, "next_page": null, "data_refreshed_at": "2026-09-18T16:02:11Z", "data": [{
            "starting_at": "2026-09-03T00:00:00Z", "ending_at": "2026-09-04T00:00:00Z",
            "group": {"model": "claude-opus-5", "workspace_id": "wrkspc_01", "api_key_id": "apikey_01"},
            "cost": {"currency": "USD", "amount": "41280.000000", "list_amount": "51600.000000", "requests": 12}}]});
        let lines = parse_anthropic_cost(&[page], &HashMap::new());
        assert_eq!(lines[0].cost_micros, 412_800_000);
        assert_eq!(lines[0].model, "claude-opus-5");
        assert_eq!(lines[0].dims.len(), 2);
    }

    #[test]
    fn openrouter_rows_accept_either_time_key() {
        let page = json!({"data": {"data": [
            {"date__day": "2026-11-02", "api_key_id": "acme key", "model": "openai/gpt-6", "total_usage": 2.5, "request_count": "6"},
            {"created_at__day": "2026-11-03", "api_key_id": "acme key", "model": "openai/gpt-6", "total_usage": 1.0}
        ], "metadata": {"truncated": false}}});
        let lines = parse_openrouter_analytics(&[page]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].requests, 6);
        assert_eq!(lines[1].day - lines[0].day, DAY);
    }

    #[test]
    fn vercel_untagged_remainder_is_kept_as_shared_cost() {
        let totals = json!({"results": [{"day": "2026-01-15", "total_cost": 10.0, "request_count": 25}]});
        let day = parse_time("2026-01-15").unwrap();
        let by_day = BTreeMap::from([(day, json!({"results": [
            {"user": "cus_A", "total_cost": 7.5, "input_tokens": 100, "output_tokens": 50, "request_count": 20}
        ]}))]);
        let lines = parse_vercel(&totals, &by_day);
        let tagged: i64 = lines.iter().filter(|l| !l.dims.is_empty()).map(|l| l.cost_micros).sum();
        let shared: i64 = lines.iter().filter(|l| l.dims.is_empty()).map(|l| l.cost_micros).sum();
        assert_eq!((tagged, shared), (7_500_000, 2_500_000));
    }

    #[test]
    fn litellm_logs_group_by_day_end_user_and_key() {
        let page = json!({"total_pages": 1, "data": [
            {"request_id": "a", "spend": 0.002, "end_user": "cus_A", "model": "gpt-6", "startTime": "2026-11-02T10:00:00.000000", "total_tokens": 10, "api_key": "88dc", "metadata": {"user_api_key_alias": "prod"}},
            {"request_id": "b", "spend": 0.003, "end_user": "cus_A", "model": "gpt-6", "startTime": "2026-11-02T11:00:00", "total_tokens": 5, "api_key": "88dc", "metadata": {"user_api_key_alias": "prod"}},
            {"request_id": "c", "spend": 0.001, "end_user": "", "model": "gpt-6", "startTime": "2026-11-02 12:00:00", "total_tokens": 5, "api_key": "88dc", "metadata": {}}
        ]});
        let lines = parse_litellm(&[page]);
        assert_eq!(lines.len(), 2);
        let tagged = lines.iter().find(|l| l.dims.iter().any(|d| d.kind == DimKind::User)).unwrap();
        assert_eq!((tagged.cost_micros, tagged.requests), (5_000, 2));
    }
}
