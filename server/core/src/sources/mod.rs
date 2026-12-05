//! where the ai cost per customer comes from. pricelab reads cost from the ai
//! providers' own usage and cost apis, works out which stripe customer each line
//! belongs to, and stores it as cost events next to the ones an app reports.
//! read only: nothing is created or changed at stripe, metronome or a provider.

pub mod code;
pub mod demo;
pub mod mapping;
pub mod providers;

use crate::{db::Db, margin, sync::Snapshot};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const DAY: i64 = 86_400;
pub const CONFIG_FILE: &str = "pricelab.config.json";

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Openai,
    Anthropic,
    Openrouter,
    VercelAiGateway,
    Litellm,
    Bedrock,
    Vertex,
}

impl Provider {
    pub const ALL: [Provider; 7] = [
        Provider::Openai,
        Provider::Anthropic,
        Provider::Openrouter,
        Provider::VercelAiGateway,
        Provider::Litellm,
        Provider::Bedrock,
        Provider::Vertex,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Provider::Openai => "openai",
            Provider::Anthropic => "anthropic",
            Provider::Openrouter => "openrouter",
            Provider::VercelAiGateway => "vercel_ai_gateway",
            Provider::Litellm => "litellm",
            Provider::Bedrock => "bedrock",
            Provider::Vertex => "vertex",
        }
    }

    pub fn from_id(s: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.id() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Openai => "OpenAI",
            Provider::Anthropic => "Anthropic",
            Provider::Openrouter => "OpenRouter",
            Provider::VercelAiGateway => "Vercel AI Gateway",
            Provider::Litellm => "LiteLLM proxy",
            Provider::Bedrock => "AWS Bedrock",
            Provider::Vertex => "Google Vertex AI",
        }
    }

    /// the activity log and audit file name for this provider's calls
    pub fn service(self) -> &'static str {
        match self {
            Provider::Openai => "openai",
            Provider::Anthropic => "anthropic",
            Provider::Openrouter => "openrouter",
            Provider::VercelAiGateway => "vercel",
            Provider::Litellm => "litellm",
            Provider::Bedrock => "bedrock",
            Provider::Vertex => "vertex",
        }
    }

    /// env vars checked for the key, in order. the plain inference keys are not on
    /// this list on purpose: they cannot read usage, the admin keys can.
    pub fn key_envs(self) -> &'static [&'static str] {
        match self {
            Provider::Openai => &["OPENAI_ADMIN_KEY"],
            Provider::Anthropic => &["ANTHROPIC_ADMIN_KEY"],
            Provider::Openrouter => &["OPENROUTER_MANAGEMENT_KEY", "OPENROUTER_API_KEY"],
            Provider::VercelAiGateway => &["AI_GATEWAY_API_KEY"],
            Provider::Litellm => &["LITELLM_MASTER_KEY", "LITELLM_API_KEY"],
            Provider::Bedrock | Provider::Vertex => &[],
        }
    }

    /// what key to make, in one line
    pub fn key_hint(self) -> &'static str {
        match self {
            Provider::Openai => "an Admin key (sk-admin-...) from platform.openai.com/settings/organization/admin-keys. It needs the api.usage.read scope; give it read access only",
            Provider::Anthropic => "an Admin API key (sk-ant-admin01-...) from platform.claude.com/settings/admin-keys, with an expiry date",
            Provider::Openrouter => "a management key from openrouter.ai/settings/management-keys, read only with analytics:view. An ordinary key reads only its own spend this month",
            Provider::VercelAiGateway => "an AI Gateway API key from the AI Gateway tab of your Vercel team. Custom reporting needs a paid plan",
            Provider::Litellm => "the proxy master key, or a key allowed to read /spend endpoints. Set LITELLM_BASE_URL if the proxy is not on localhost:4000",
            Provider::Bedrock | Provider::Vertex => "",
        }
    }

    /// providers with no usable read path today, and what to do instead
    pub fn unsupported(self) -> Option<&'static str> {
        match self {
            Provider::Bedrock => Some(
                "Bedrock cost lives in AWS Cost Explorer, split by cost allocation tags on application inference profiles. pricelab does not read Cost Explorer yet. Give each customer its own tagged inference profile and send cost events, or route Bedrock through LiteLLM or the AI Gateway.",
            ),
            Provider::Vertex => Some(
                "Vertex AI cost is in the Cloud Billing export to BigQuery, not in an API pricelab can read. Route the calls through LiteLLM or the AI Gateway with the customer as the user, or send cost events.",
            ),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DimKind {
    /// a customer tag the app put on each request (user, end user, metadata)
    User,
    ApiKey,
    Project,
    Workspace,
}

impl DimKind {
    pub fn label(self) -> &'static str {
        match self {
            DimKind::User => "tag",
            DimKind::ApiKey => "API key",
            DimKind::Project => "project",
            DimKind::Workspace => "workspace",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Dim {
    pub kind: DimKind,
    pub id: String,
    /// human name when the provider has one (key or project name)
    #[serde(default)]
    pub name: String,
}

/// one row of provider cost: a day, an amount and what the provider files it under
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CostLine {
    pub provider: Provider,
    /// unix time of the utc day the cost belongs to
    pub day: i64,
    pub cost_micros: i64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub tokens: i64,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub dims: Vec<Dim>,
}

/// one connection as the report shows it
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SourceView {
    pub id: String,
    pub name: String,
    /// connected, not_set, denied, error, not_supported, demo
    pub state: String,
    pub detail: String,
    /// what to do next, empty when nothing
    #[serde(default)]
    pub next: String,
    /// what this source can attribute by: tag, api key, project, workspace
    #[serde(default)]
    pub attribution: Vec<String>,
    #[serde(default)]
    pub cost_micros: i64,
    #[serde(default)]
    pub lines: usize,
    /// the first day this source can report when that is later than the range asked for
    #[serde(skip)]
    pub covers_from: Option<i64>,
    /// the provider was read with a key supplied for this run
    #[serde(skip)]
    pub one_time: bool,
}

// ---------- the config file: plain, reviewable, no secrets ----------

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileConfig {
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default)]
    pub note: String,
    pub stripe: StripeCfg,
    #[serde(default)]
    pub metronome: Option<KeyRef>,
    #[serde(default)]
    pub sources: Vec<SourceCfg>,
    #[serde(default)]
    pub mapping: MappingCfg,
    #[serde(default)]
    pub sync: SyncCfg,
    /// the business's public pricing page and competitors, read for the pricing explanations
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<PricingCfg>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PricingCfg {
    #[serde(default)]
    pub page_url: String,
    #[serde(default)]
    pub competitors: Vec<String>,
}

fn one() -> u32 {
    1
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StripeCfg {
    pub key_env: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct KeyRef {
    pub key_env: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SourceCfg {
    pub provider: Provider,
    pub key_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum How {
    /// the request carried the customer (id, email or a metadata value)
    Tag,
    /// the key, project or workspace carries the stripe customer id or email
    OwnResource,
    /// the customer's stripe metadata names the key, project or workspace
    Metadata,
    /// the key, project or workspace has the customer's name
    Name,
    /// a suggestion the person confirmed
    Confirmed,
}

impl How {
    pub fn label(&self) -> &'static str {
        match self {
            How::Tag => "Customer tag on each request",
            How::OwnResource => "Own key or project, named with the customer id",
            How::Metadata => "Named in Stripe customer metadata",
            How::Name => "Own key or project, named like the customer",
            How::Confirmed => "Confirmed by you",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Rule {
    pub provider: Provider,
    pub kind: DimKind,
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub customer: String,
    #[serde(default)]
    pub customer_name: String,
    pub how: How,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MappingCfg {
    /// keys, projects and workspaces mapped to one stripe customer. tags on
    /// requests are matched to customers on every sync and are not listed here
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// how cost nobody can be matched with is shared out
    #[serde(default)]
    pub allocate: Allocate,
}

impl Default for MappingCfg {
    fn default() -> Self {
        Self { rules: vec![], allocate: Allocate::default() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Allocate {
    /// "metered_usage": split by each customer's share of metered usage in that
    /// 30-day window. "none": leave it unallocated
    pub by: String,
    /// one stripe meter event name to split by; empty means every meter, each
    /// weighted equally
    #[serde(default)]
    pub meter: String,
}

impl Default for Allocate {
    fn default() -> Self {
        Self { by: "metered_usage".into(), meter: String::new() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SyncCfg {
    pub every_hours: u32,
    pub backfill_days: u32,
}

impl Default for SyncCfg {
    fn default() -> Self {
        Self { every_hours: 6, backfill_days: 90 }
    }
}

/// the config next to where pricelab runs, or the one PRICELAB_CONFIG names
pub fn config_path() -> std::path::PathBuf {
    std::env::var("PRICELAB_CONFIG").map(Into::into).unwrap_or_else(|_| CONFIG_FILE.into())
}

pub fn load_config(path: &std::path::Path) -> Result<Option<FileConfig>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(serde_json::from_str(&s).map_err(|e| anyhow::anyhow!("{} is not valid: {e}", path.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn provider_cred_from_env(provider: Provider, file: Option<&FileConfig>) -> Option<providers::Cred> {
    let cfg = file.and_then(|file| file.sources.iter().find(|source| source.provider == provider));
    let names: Vec<&str> = match cfg {
        Some(source) => vec![source.key_env.as_str()],
        None => provider.key_envs().to_vec(),
    };
    let (from, key) = env_key(&names)?;
    let base_url = cfg.and_then(|source| source.base_url.clone());
    Some(providers::Cred { provider, key, from, one_time: false, base_url })
}

pub fn configured_collectors(file: Option<&FileConfig>) -> BTreeSet<String> {
    Provider::ALL.into_iter()
        .filter(|&provider| provider.unsupported().is_none() && provider_cred_from_env(provider, file).is_some())
        .map(|provider| provider.id().into())
        .collect()
}

pub fn env_key(names: &[&str]) -> Option<(String, String)> {
    names.iter().find_map(|n| {
        std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(|v| (n.to_string(), v))
    })
}

// ---------- the report the cli prints and the data sources screen shows ----------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Coverage {
    pub from: i64,
    pub to: i64,
    pub total_micros: i64,
    /// matched to one customer by a tag, own resource, metadata or confirmation
    pub exact_micros: i64,
    /// matched by the resource name looking like the customer name
    pub name_micros: i64,
    /// shared cost split by metered usage: an estimate
    pub allocated_micros: i64,
    /// shared cost with no usage to split it by: counted for nobody
    pub unallocated_micros: i64,
    pub customers_with_cost: usize,
}

impl Coverage {
    pub fn pct(&self, part: i64) -> f64 {
        if self.total_micros <= 0 {
            return 0.0;
        }
        (part as f64 / self.total_micros as f64 * 1000.0).round() / 10.0
    }

    /// "82% of the last 30 days of AI cost is matched to a customer, 18% is shared and allocated by usage."
    pub fn sentence(&self) -> String {
        if self.total_micros <= 0 {
            return "No AI cost was found in the last 30 days.".into();
        }
        let matched = self.pct(self.exact_micros + self.name_micros);
        let mut s = format!("{matched}% of the last 30 days of AI cost is matched to a customer");
        if self.allocated_micros > 0 {
            s += &format!(", {}% is shared and allocated by usage", self.pct(self.allocated_micros));
        }
        if self.unallocated_micros > 0 {
            s += &format!(", {}% is shared with no usage to split it by", self.pct(self.unallocated_micros));
        }
        s + "."
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Unmatched {
    pub provider: Provider,
    pub kind: Option<DimKind>,
    pub id: String,
    pub name: String,
    pub cost_micros: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Suggestion {
    pub rule: Rule,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RuleView {
    pub rule: Rule,
    pub cost_micros: i64,
    pub how_label: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Report {
    pub demo: bool,
    pub generated_at: i64,
    pub from: i64,
    pub to: i64,
    pub stripe: SourceView,
    pub metronome: SourceView,
    pub providers: Vec<SourceView>,
    #[serde(default)]
    pub cost_sources: BTreeMap<String, crate::db::SpendFeed>,
    /// last 30 days
    pub coverage: Coverage,
    /// the whole collected range
    pub coverage_all: Coverage,
    /// how matched cost was matched, last 30 days, in micros
    pub by_how: BTreeMap<String, i64>,
    /// the same over the whole collected range
    #[serde(default)]
    pub by_how_all: BTreeMap<String, i64>,
    pub rules: Vec<RuleView>,
    pub tag_customers: usize,
    pub unmatched: Vec<Unmatched>,
    pub suggestions: Vec<Suggestion>,
    pub gaps: Vec<String>,
    pub snippets: Vec<code::Snippet>,
    pub events: usize,
    pub schedule: String,
    pub config: Option<String>,
    #[serde(default)]
    pub note: String,
}

impl Report {
    pub fn with_cost_sources(mut self, picks: BTreeMap<String, crate::db::SpendFeed>) -> Self {
        use crate::db::SpendFeed;
        for provider in &mut self.providers {
            let id = &provider.id;
            let detail = match picks.get(id) {
                Some(SpendFeed::Collector) => format!(
                    "The {id} collector supplies all {id} spend for margin, even with partial coverage. To use AUDR spend for {id}, switch its cost source in workspace settings."
                ),
                Some(SpendFeed::Audr) => format!("AUDR supplies {id} spend for margin."),
                None => continue,
            };
            if !provider.detail.is_empty() {
                provider.detail.push(' ');
            }
            provider.detail.push_str(&detail);
        }
        if !picks.is_empty() {
            if !self.note.is_empty() {
                self.note.push(' ');
            }
            self.note.push_str("Coverage measures collector attribution. The cost sources show which feed supplies margin spend.");
        }
        self.cost_sources = picks;
        self
    }
}

/// read cost from every configured provider for [from, to)
pub async fn collect_all(
    owner: &str,
    creds: &[providers::Cred],
    from: i64,
    to: i64,
) -> (Vec<SourceView>, Vec<CostLine>) {
    let mut views = vec![];
    let mut lines = vec![];
    for p in Provider::ALL {
        if let Some(why) = p.unsupported() {
            views.push(SourceView {
                id: p.id().into(),
                name: p.name().into(),
                state: "not_supported".into(),
                detail: why.into(),
                ..Default::default()
            });
            continue;
        }
        let Some(c) = creds.iter().find(|c| c.provider == p) else {
            views.push(SourceView {
                id: p.id().into(),
                name: p.name().into(),
                state: "not_set".into(),
                detail: format!("No key. Set {} to {}.", p.key_envs()[0], p.key_hint()),
                ..Default::default()
            });
            continue;
        };
        let (view, got) = providers::collect(owner, c, from, to).await;
        views.push(view);
        lines.extend(got);
    }
    (views, lines)
}

pub fn update_spend_policy(db: &Db, policy: &crate::db::SpendPolicy) -> Result<()> {
    if let Some(mut snap) = db.get::<Snapshot>("snapshot")? {
        crate::sync::attach_costs_with_policy(&mut snap.customers, &snap.windows, db, policy)?;
        let analysis = margin::analyse_with_policy(&snap, db, policy)?;
        db.put_spend_policy(policy, Some((&snap, &analysis)))
    } else {
        db.put_spend_policy(policy, None)
    }
}

/// cost lines to cost events, then the margin analysis again from the saved
/// snapshot (local only: no stripe call). returns the attribution result.
pub fn apply(
    db: &Db,
    snap: &mut Snapshot,
    lines: &[CostLine],
    views: &[SourceView],
    cfg: &MappingCfg,
    from: i64,
    to: i64,
    write: bool,
) -> Result<mapping::Attributed> {
    let att = mapping::attribute(lines, cfg, snap, to);
    if write {
        let mut by_provider: BTreeMap<Provider, Vec<crate::db::CostEvent>> = BTreeMap::new();
        for e in &att.events {
            let p = e.id.split(':').nth(1).and_then(Provider::from_id).unwrap_or(Provider::Openai);
            by_provider.entry(p).or_default().push(e.clone());
        }
        let touched: std::collections::BTreeSet<Provider> = lines.iter().map(|l| l.provider).collect();
        let mut policy = db.spend_policy()?;
        let mut policy_changed = false;
        for p in touched {
            // replace only the days this source reported on, so a re-run never drops older rows it can not see
            let view = views.iter().find(|v| v.id == p.id());
            let start = view.and_then(|v| v.covers_from).unwrap_or(from);
            db.replace_source_costs(p.id(), start, to, by_provider.get(&p).map(|v| v.as_slice()).unwrap_or(&[]))?;
            if view.is_some_and(|v| v.one_time && v.state == "connected") {
                policy_changed |= policy.imported_collectors.insert(p.id().into());
            }
        }
        crate::sync::attach_costs_with_policy(&mut snap.customers, &snap.windows, db, &policy)?;
        let analysis = margin::analyse_with_policy(snap, db, &policy)?;
        if policy_changed {
            db.put_spend_policy(&policy, Some((snap, &analysis)))?;
        } else {
            db.put_margin(snap, &analysis)?;
        }
    }
    Ok(att)
}

/// a utc day start
pub fn day_of(t: i64) -> i64 {
    t.div_euclid(DAY) * DAY
}

fn usd(m: i64) -> String {
    let cents = (m as f64 / 1e4).round() as i64;
    let (whole, rest) = (cents.abs() / 100, cents.abs() % 100);
    let digits = whole.to_string();
    let mut grouped = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    format!("{}${grouped}.{rest:02}", if cents < 0 { "-" } else { "" })
}

/// what is still unclear and the one change that fixes it, biggest first
pub fn gaps(att: &mapping::Attributed) -> Vec<String> {
    let mut out = vec![];
    for u in att.unmatched.iter().take(6) {
        let p = u.provider.name();
        let money = usd(u.cost_micros);
        let line = match u.kind {
            None | Some(DimKind::User) => format!(
                "{p}: {money} came from requests with no customer tag pricelab could match. Tag each call with the Stripe customer id (see the code snippets)."
            ),
            Some(k) => {
                let what = if u.name.is_empty() { u.id.clone() } else { u.name.clone() };
                let fix = if att.coverage_all.allocated_micros > 0 {
                    "It is split across customers by metered usage, an estimate."
                } else {
                    "Nothing to split it by, so no customer carries it yet."
                };
                format!(
                    "{p} {} \"{what}\" ({money}) is not tied to one customer. {fix} If it serves one customer, add a rule for it in {CONFIG_FILE}; if it serves many, tag the requests instead.",
                    k.label()
                )
            }
        };
        out.push(line);
    }
    out
}

/// the report for the cli and the data sources screen
#[allow(clippy::too_many_arguments)]
pub fn make_report(
    demo: bool,
    stripe: SourceView,
    metronome: SourceView,
    providers: Vec<SourceView>,
    att: &mapping::Attributed,
    suggestions: Vec<Suggestion>,
    from: i64,
    to: i64,
    every_hours: u32,
    config: Option<String>,
) -> Report {
    let live_ids: Vec<String> = providers.iter().filter(|v| v.cost_micros > 0).map(|v| v.id.clone()).collect();
    Report {
        demo,
        generated_at: chrono::Utc::now().timestamp(),
        from,
        to,
        stripe,
        metronome,
        providers,
        cost_sources: BTreeMap::new(),
        coverage: att.coverage.clone(),
        coverage_all: att.coverage_all.clone(),
        by_how: att.by_how.clone(),
        by_how_all: att.by_how_all.clone(),
        rules: att.rules_used.clone(),
        tag_customers: att.tag_customers,
        unmatched: att.unmatched.iter().take(20).cloned().collect(),
        suggestions,
        gaps: {
            let mut g = gaps(att);
            // a litellm proxy in front of openai or anthropic reports the same spend the provider does
            let live = |id: &str| live_ids.iter().any(|v| v == id);
            if live("litellm") {
                for (id, name) in [("openai", "OpenAI"), ("anthropic", "Anthropic")] {
                    if live(id) {
                        g.insert(0, format!("LiteLLM and {name} both report cost. If the proxy calls {name} on the same account, the same spend is counted twice: keep one of them in pricelab.config.json."));
                    }
                }
            }
            g
        },
        snippets: code::snippets(),
        events: att.events.len(),
        schedule: if every_hours == 0 { "Off".into() } else { format!("Every {every_hours} hours while pricelab runs") },
        config,
        note: String::new(),
    }
}

/// stripe as a source, from a snapshot already read
pub fn stripe_view(snap: &Snapshot) -> SourceView {
    let with_meta = snap.customers.iter().filter(|c| !c.metadata.is_empty()).count();
    let subs = snap.customers.iter().filter(|c| c.subscription_id.is_some()).count();
    let invoices: usize = snap.customers.iter().flat_map(|c| c.months.iter()).map(|m| m.invoices.len()).sum();
    SourceView {
        id: "stripe".into(),
        name: "Stripe".into(),
        state: "connected".into(),
        detail: format!(
            "{}: {} customers ({with_meta} with metadata), {subs} subscriptions, {} meters, {invoices} invoices in 90 days",
            if snap.account_name.is_empty() { snap.account_id.clone() } else { snap.account_name.clone() },
            snap.customers.len(),
            snap.meters.len()
        ),
        attribution: vec!["customer id".into(), "email".into(), "metadata".into()],
        ..Default::default()
    }
}

/// metronome as a source: customers and billable metrics, read only
pub async fn metronome_view(m: Option<&crate::metronome::Metronome>, snap: &Snapshot) -> SourceView {
    let mut v = SourceView { id: "metronome".into(), name: "Metronome".into(), ..Default::default() };
    let Some(m) = m else {
        v.state = "not_set".into();
        v.detail = "No key. Set METRONOME_API_KEY to read Metronome customers and billable metrics.".into();
        return v;
    };
    let m = m.clone().read_only().why("Connect your data: Metronome customers and billable metrics");
    let customers = m.get("/v1/customers?limit=100").await;
    let metrics = m.get("/v1/billable-metrics?limit=100").await;
    match (customers, metrics) {
        (Ok(c), Ok(b)) => {
            let cs = c["data"].as_array().cloned().unwrap_or_default();
            let ids: std::collections::BTreeSet<&str> = snap.customers.iter().map(|c| c.id.as_str()).collect();
            let linked = cs
                .iter()
                .filter(|c| {
                    let ext = c["external_id"].as_str().into_iter();
                    let aliases = c["ingest_aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str());
                    ext.chain(aliases).any(|a| ids.contains(a))
                })
                .count();
            let more = if c["next_page"].is_string() { "+" } else { "" };
            v.state = "connected".into();
            v.detail = format!(
                "{}{more} {} ({linked} share an id with a Stripe customer), {} billable {}",
                cs.len(),
                if cs.len() == 1 { "customer" } else { "customers" },
                b["data"].as_array().map(|a| a.len()).unwrap_or(0),
                if b["data"].as_array().map(|a| a.len()) == Some(1) { "metric" } else { "metrics" }
            );
            v.attribution = vec!["customer alias".into()];
        }
        (Err(e), _) | (_, Err(e)) => {
            let msg = format!("{e:#}");
            v.state = if msg.contains(" 401 ") || msg.contains(" 403 ") { "denied".into() } else { "error".into() };
            v.detail = crate::init::redact(&msg);
            v.next = "Check METRONOME_API_KEY, then run pricelab init again.".into();
        }
    }
    v
}
