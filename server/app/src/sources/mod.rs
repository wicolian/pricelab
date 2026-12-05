//! where the ai cost per customer comes from, on the server: the config file,
//! the keys in the environment, reading every configured provider, and storing
//! what was matched as cost events. the types and the matching are in
//! pricelab-core; each provider reader is in pricelab-connect.

pub mod code;
pub mod demo;
pub mod mapping;
pub use pricelab_connect::providers;
pub use pricelab_core::sources::*;

use crate::{db::Db, margin, sync::Snapshot};
use anyhow::Result;
use pricelab_core::connector::{CostSource, CostSources, Unavailable, UsageBilling};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

/// the workspace's active collectors: the built-in providers with a key in the
/// env, plus the workspace's own configured adapters
pub fn configured_collectors(file: Option<&FileConfig>, extra: &CostSources) -> BTreeSet<String> {
    let mut ids: BTreeSet<String> = Provider::ALL.into_iter()
        .filter(|&provider| provider.unsupported().is_none() && provider_cred_from_env(provider, file).is_some())
        .map(|provider| provider.id().into())
        .collect();
    ids.extend(extra.ids());
    ids
}

/// the label of each source a workspace read, by id, from its own report lines
pub fn labels(views: &[SourceView]) -> BTreeMap<String, String> {
    views.iter().map(|v| (v.id.clone(), v.name.clone())).collect()
}

pub fn env_key(names: &[&str]) -> Option<(String, String)> {
    names.iter().find_map(|n| {
        std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(|v| (n.to_string(), v))
    })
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

/// one cost source per known provider, in the report's order: a reader for
/// each provider with a key, and for the rest a source that only says why not.
/// the workspace's own registered sources come last, in the order registered.
pub fn provider_sources(owner: &str, creds: &[providers::Cred], extra: &CostSources) -> Vec<Box<dyn CostSource>> {
    let mut out: Vec<Box<dyn CostSource>> = vec![];
    for p in Provider::ALL {
        if let Some(why) = p.unsupported() {
            out.push(Box::new(Unavailable(SourceView {
                id: p.id().into(),
                name: p.name().into(),
                state: "not_supported".into(),
                detail: why.into(),
                ..Default::default()
            })));
            continue;
        }
        let Some(c) = creds.iter().find(|c| c.provider == p) else {
            out.push(Box::new(Unavailable(SourceView {
                id: p.id().into(),
                name: p.name().into(),
                state: "not_set".into(),
                detail: format!("No key. Set {} to {}.", p.key_envs()[0], p.key_hint()),
                ..Default::default()
            })));
            continue;
        };
        out.push(Box::new(providers::ProviderSource { owner: owner.to_string(), cred: c.clone() }));
    }
    // then this workspace's own registered sources
    out.extend(extra.iter().map(|s| Box::new(s.clone()) as Box<dyn CostSource>));
    out
}

/// the cost sources a workspace reads besides the built-in providers, built from
/// that workspace's own config and keys when it is created (visitor workspaces
/// too). register a new connector's source here, from `cfg`; pricelab ships none
/// today, so this is empty and the report lists the built-in providers only.
pub fn workspace_sources(_ws_id: &str, _cfg: &crate::config::Config) -> CostSources {
    CostSources::default()
}

/// read every source for [from, to), one after the other
pub async fn collect_from(sources: &[Box<dyn CostSource>], from: i64, to: i64) -> (Vec<SourceView>, Vec<CostLine>) {
    let mut views = vec![];
    let mut lines = vec![];
    for source in sources {
        let (view, got) = source.collect(from, to).await;
        views.push(view);
        lines.extend(got);
    }
    (views, lines)
}

/// read cost from every configured provider and the workspace's own registered sources for [from, to)
pub async fn collect_all(owner: &str, creds: &[providers::Cred], extra: &CostSources, from: i64, to: i64) -> (Vec<SourceView>, Vec<CostLine>) {
    collect_from(&provider_sources(owner, creds, extra), from, to).await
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
    let att = mapping::attribute_labelled(lines, cfg, snap, to, &labels(views));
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

/// the usage billing source (metronome) in the report: how many customers it has,
/// how many share an id with a stripe customer, and how many billable metrics
pub async fn metronome_view(m: Option<&dyn UsageBilling>, snap: &Snapshot) -> SourceView {
    let mut v = SourceView { id: "metronome".into(), name: "Metronome".into(), ..Default::default() };
    let Some(m) = m else {
        v.state = "not_set".into();
        v.detail = "No key. Set METRONOME_API_KEY to read Metronome customers and billable metrics.".into();
        return v;
    };
    match m.read().await {
        Ok(acct) => {
            let cs = &acct.customers;
            let ids: std::collections::BTreeSet<&str> = snap.customers.iter().map(|c| c.id.as_str()).collect();
            let linked = cs.iter().filter(|c| c.ids.iter().any(|a| ids.contains(a.as_str()))).count();
            let more = if acct.more { "+" } else { "" };
            v.state = "connected".into();
            v.detail = format!(
                "{}{more} {} ({linked} share an id with a Stripe customer), {} billable {}",
                cs.len(),
                if cs.len() == 1 { "customer" } else { "customers" },
                acct.metrics,
                if acct.metrics == 1 { "metric" } else { "metrics" }
            );
            v.attribution = vec!["customer alias".into()];
        }
        Err(e) => {
            let msg = format!("{e:#}");
            v.state = if msg.contains(" 401 ") || msg.contains(" 403 ") { "denied".into() } else { "error".into() };
            v.detail = crate::init::redact(&msg);
            v.next = "Check METRONOME_API_KEY, then run pricelab init again.".into();
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use pricelab_core::connector::{BoxFuture, UsageAccount, UsageCustomer};
    use serde_json::json;
    use std::sync::Arc;

    /// a cost source pricelab does not ship, with its own label: one line for one customer, no network
    struct Fake(Provider, &'static str);

    impl CostSource for Fake {
        fn id(&self) -> &str {
            self.0.id()
        }

        fn collect(&self, _from: i64, _to: i64) -> BoxFuture<'_, (SourceView, Vec<CostLine>)> {
            let (p, label) = (self.0, self.1);
            Box::pin(async move {
                let view = SourceView { id: p.id().into(), name: label.into(), state: "connected".into(), cost_micros: 7_000, lines: 1, ..Default::default() };
                let line = CostLine {
                    provider: p,
                    day: 10 * DAY,
                    cost_micros: 7_000,
                    model: "acme-1".into(),
                    tokens: 0,
                    requests: 1,
                    dims: vec![Dim { kind: DimKind::User, id: "cus_A0000001".into(), name: String::new() }],
                };
                (view, vec![line])
            })
        }
    }

    fn snapshot() -> Snapshot {
        serde_json::from_value(json!({
            "account_id": "acct", "account_name": "test", "as_of": 30 * DAY, "synced_at": 0, "stripe_calls": 0, "took_ms": 0,
            "meters": [], "windows": [{"start": 0, "end": 30 * DAY, "label": "w"}],
            "customers": [{
                "id": "cus_A0000001", "name": "Northwind", "email": "", "country": "", "plan": "", "plan_name": "",
                "price_id": "", "seats": 1, "quantity": 1, "items": 1, "mrr_cents": 0, "currency": "usd",
                "subscription_id": null, "subscription_item_id": null, "sub_status": "active", "period_end": 0,
                "test_clock": null, "discount_coupon": null, "schedule_id": null, "months": [{"billed_cents": 0, "paid_cents": 0,
                "failed": false, "invoices": [], "usage": {}, "cost_micros": 0, "cost_by_feature": {}, "cost_by_model": {}, "tokens": 0}]
            }]
        }))
        .unwrap()
    }

    /// what the data sources screen does for one workspace, with no provider keys:
    /// set the active collectors from the workspace's configured sources, then read them
    async fn read_sources(owner: &str, extra: &CostSources, db: &Db, snap: &mut Snapshot) -> Report {
        let mut policy = db.spend_policy().unwrap();
        let configured = configured_collectors(None, extra);
        if configured != policy.collectors {
            policy.collectors = configured;
            update_spend_policy(db, &policy).unwrap();
        }
        let (from, to) = (0, 30 * DAY);
        let (views, lines) = collect_all(owner, &[], extra, from, to).await;
        let att = apply(db, snap, &lines, &views, &MappingCfg::default(), from, to, true).unwrap();
        make_report(false, stripe_view(snap), SourceView::default(), views, &att, vec![], from, to, 0, None)
    }

    fn stored(db: &Db, source: &str) -> Vec<(String, i64)> {
        let prefix = format!("src:{source}:");
        db.costs_raw(0).unwrap().into_iter().filter(|e| e.id.starts_with(&prefix)).map(|e| (e.customer, e.cost_micros)).collect()
    }

    #[tokio::test]
    async fn a_registered_cost_source_is_read_after_the_built_in_providers_and_its_cost_is_stored() {
        let acme = Provider::register("acme_ai").unwrap();
        let mut mine = CostSources::default();
        mine.register(Arc::new(Fake(acme, "Acme AI")));
        let db = Db::open(":memory:").unwrap();
        let mut snap = snapshot();

        let r = read_sources("ws_a", &mine, &db, &mut snap).await;

        let ids: Vec<&str> = r.providers.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["openai", "anthropic", "openrouter", "vercel_ai_gateway", "litellm", "bedrock", "vertex", "acme_ai"]);
        assert_eq!(stored(&db, "acme_ai"), vec![("cus_A0000001".to_string(), 7_000)]);
        assert_eq!(snap.customers[0].months[0].cost_micros, 7_000);
    }

    #[tokio::test]
    async fn one_workspaces_registered_source_never_reaches_another_workspace() {
        let acme = Provider::register("acme_ai").unwrap();
        let mut a_sources = CostSources::default();
        a_sources.register(Arc::new(Fake(acme, "Acme AI")));
        // workspace b is built the way every workspace is, after a registered its source
        let b_sources = workspace_sources("ws_b", &crate::config::Config::from_env().unwrap());
        let (db_a, db_b) = (Db::open(":memory:").unwrap(), Db::open(":memory:").unwrap());
        let (mut snap_a, mut snap_b) = (snapshot(), snapshot());

        let report_a = read_sources("ws_a", &a_sources, &db_a, &mut snap_a).await;
        let report_b = read_sources("ws_b", &b_sources, &db_b, &mut snap_b).await;

        assert!(report_a.providers.iter().any(|v| v.id == "acme_ai"));
        assert_eq!(stored(&db_a, "acme_ai").len(), 1);
        assert!(report_b.providers.iter().all(|v| v.id != "acme_ai"), "workspace b's report lists workspace a's source");
        assert!(stored(&db_b, "acme_ai").is_empty(), "workspace b stored workspace a's cost");
        assert_eq!(snap_b.customers[0].months[0].cost_micros, 0);
    }

    #[tokio::test]
    async fn each_workspace_labels_a_shared_source_id_with_its_own_adapters_name() {
        let id = Provider::register("shared_ai").unwrap();
        let (mut a_sources, mut b_sources) = (CostSources::default(), CostSources::default());
        a_sources.register(Arc::new(Fake(id, "Northwind gateway")));
        b_sources.register(Arc::new(Fake(id, "Contoso proxy")));
        let (db_a, db_b) = (Db::open(":memory:").unwrap(), Db::open(":memory:").unwrap());
        let (mut snap_a, mut snap_b) = (snapshot(), snapshot());

        read_sources("ws_a", &a_sources, &db_a, &mut snap_a).await;
        let report_b = read_sources("ws_b", &b_sources, &db_b, &mut snap_b).await;

        let view_b = report_b.providers.iter().find(|v| v.id == "shared_ai").unwrap();
        assert_eq!(view_b.name, "Contoso proxy");
        let features: Vec<String> = db_b.costs_raw(0).unwrap().into_iter().filter(|e| e.id.starts_with("src:shared_ai:")).map(|e| e.feature).collect();
        assert_eq!(features, ["Contoso proxy"], "workspace b's cost is labelled with workspace a's adapter");
        assert_eq!(snap_b.customers[0].months[0].cost_by_feature.keys().collect::<Vec<_>>(), ["Contoso proxy"]);
    }

    #[tokio::test]
    async fn removing_a_configured_adapters_import_holds_after_its_next_read() {
        let kept = Provider::register("kept_ai").unwrap();
        let mut mine = CostSources::default();
        mine.register(Arc::new(Fake(kept, "Kept AI")));
        let db = Db::open(":memory:").unwrap();
        // at start-up the workspace's active collectors come from its configured adapters
        let mut policy = db.spend_policy().unwrap();
        policy.collectors = configured_collectors(None, &mine);
        update_spend_policy(&db, &policy).unwrap();
        let mut snap = snapshot();
        read_sources("ws", &mine, &db, &mut snap).await;

        // the spend settings remove the import, as PUT /api/sources/spend remove_imports does
        let mut policy = db.spend_policy().unwrap();
        policy.imported_collectors.retain(|id| id != "kept_ai");
        update_spend_policy(&db, &policy).unwrap();
        // the next scheduled read
        read_sources("ws", &mine, &db, &mut snap).await;

        let policy = db.spend_policy().unwrap();
        assert!(!policy.imported_collectors.contains("kept_ai"), "the removed import came back on the next read");
        assert!(policy.collectors.contains("kept_ai"));
        assert_eq!(snap.customers[0].months[0].cost_micros, 7_000);
    }

    #[test]
    fn a_source_id_registers_only_when_the_spend_settings_accept_it() {
        assert!(Provider::register("_acme").is_err(), "the spend settings refuse an id that starts with _");
        assert!(Provider::register("acme-ai").is_ok(), "the spend settings accept an id with -");
    }

    #[test]
    fn a_built_in_billing_sources_audr_spelling_can_not_be_registered_as_a_new_source() {
        // AUDR counts these spellings as vercel_ai_gateway, so a second collector under them would count one charge twice
        for alias in ["vercel-ai-gateway", "gateway"] {
            assert!(Provider::register(alias).is_err(), "{alias} registered as a new source");
        }
    }

    /// a usage billing system that is not the metronome client
    struct Usage;

    impl UsageBilling for Usage {
        fn id(&self) -> &str {
            "usage"
        }

        fn name(&self) -> &str {
            "Usage"
        }

        fn read(&self) -> BoxFuture<'_, Result<UsageAccount>> {
            Box::pin(async {
                Ok(UsageAccount {
                    customers: vec![
                        UsageCustomer { ids: vec!["ext_9".into(), "cus_A0000001".into()] },
                        UsageCustomer { ids: vec!["ext_10".into()] },
                    ],
                    more: true,
                    metrics: 1,
                })
            })
        }
    }

    #[tokio::test]
    async fn the_usage_billing_report_reads_through_the_trait() {
        let v = metronome_view(Some(&Usage), &snapshot()).await;
        assert_eq!(v.state, "connected");
        assert_eq!(v.detail, "2+ customers (1 share an id with a Stripe customer), 1 billable metric");
    }
}
