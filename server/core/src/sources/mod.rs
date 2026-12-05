// SPDX-License-Identifier: Apache-2.0
//! where the ai cost per customer comes from. pricelab reads cost from the ai
//! providers' own usage and cost apis, works out which stripe customer each line
//! belongs to, and stores it as cost events next to the ones an app reports.
//! read only: nothing is created or changed at stripe, metronome or a provider.

pub mod mapping;

use crate::snapshot::Snapshot;
use serde::{Deserialize, Serialize};

pub const DAY: i64 = 86_400;
pub const CONFIG_FILE: &str = "pricelab.config.json";

/// where a cost line comes from: one of the built-in providers, or a source a
/// connector named with [`Provider::register`]. written as its id
/// (`openai`, `acme_ai`) in json, the config file and cost event ids.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Provider {
    Openai,
    Anthropic,
    Openrouter,
    VercelAiGateway,
    Litellm,
    Bedrock,
    Vertex,
    /// a source registered at startup; sorts after every built-in, in the order registered
    Other(&'static Registered),
}

/// the identity of a registered cost source
#[derive(PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Registered {
    /// registration order, so registered sources sort the way they were added
    order: usize,
    pub id: &'static str,
}

/// the ids of registered sources. only ids live here, never a display name: two
/// workspaces can register the same id with their own adapters, and each report
/// and cost event takes its label from the workspace's own adapter. which sources
/// a workspace reads is its own [`crate::connector::CostSources`].
static REGISTERED: std::sync::Mutex<Vec<&'static Registered>> = std::sync::Mutex::new(Vec::new());

fn registered() -> Vec<&'static Registered> {
    REGISTERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

impl Serialize for Provider {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Provider, D::Error> {
        let id = String::deserialize(d)?;
        Provider::from_id(&id).ok_or_else(|| serde::de::Error::unknown_variant(&id, &BUILT_IN_IDS))
    }
}

const BUILT_IN_IDS: [&str; 7] = ["openai", "anthropic", "openrouter", "vercel_ai_gateway", "litellm", "bedrock", "vertex"];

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
            Provider::Other(r) => r.id,
        }
    }

    /// a built-in provider or a registered source, by id
    pub fn from_id(s: &str) -> Option<Provider> {
        Provider::all().into_iter().find(|p| p.id() == s)
    }

    /// the built-in providers in report order, then the registered sources in the order they were added
    #[must_use]
    pub fn all() -> Vec<Provider> {
        Provider::ALL.into_iter().chain(registered().into_iter().map(Provider::Other)).collect()
    }

    /// give a cost source pricelab does not ship an id, so its cost lines, rules and
    /// cost events can name it. this reads nothing: a workspace reads a source only
    /// when it is in that workspace's [`crate::connector::CostSources`], and the
    /// source's label comes from that adapter's report line. `id` follows the same
    /// rule as a billing source id in the spend settings, and is not a built-in id.
    /// registering the same id again returns the first registration.
    ///
    /// # Errors
    ///
    /// when `id` is not a valid billing source id, or names a built-in provider (its id or an AUDR spelling of it).
    pub fn register(id: &str) -> anyhow::Result<Provider> {
        if !crate::audr::valid_billing_source(id) {
            anyhow::bail!("a source id is 1 to 64 lowercase letters, digits, - or _, starting with a letter or digit: {id:?}");
        }
        // a built-in id, or a spelling AUDR reads as one, would count the same charge twice
        let built_in = crate::audr::canonical_billing_source(id);
        if BUILT_IN_IDS.contains(&built_in) {
            anyhow::bail!("{id} names the built-in provider {built_in}");
        }
        let mut list = REGISTERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(r) = list.iter().find(|r| r.id == id) {
            return Ok(Provider::Other(r));
        }
        // a registered id lives as long as the process, like the built-in ones
        let r: &'static Registered = Box::leak(Box::new(Registered {
            order: list.len(),
            id: Box::leak(id.to_string().into_boxed_str()),
        }));
        list.push(r);
        Ok(Provider::Other(r))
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
            // the label is the workspace adapter's: see [`Provider::register`]
            Provider::Other(r) => r.id,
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
            Provider::Other(r) => r.id,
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
            Provider::Bedrock | Provider::Vertex | Provider::Other(_) => &[],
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
            Provider::Bedrock | Provider::Vertex | Provider::Other(_) => "",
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
