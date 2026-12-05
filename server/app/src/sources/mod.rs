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
use pricelab_core::connector::{CostSource, Unavailable};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

/// one cost source per known provider, in the report's order: a reader for
/// each provider with a key, and for the rest a source that only says why not
pub fn provider_sources(owner: &str, creds: &[providers::Cred]) -> Vec<Box<dyn CostSource>> {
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
    out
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

/// read cost from every configured provider for [from, to)
pub async fn collect_all(owner: &str, creds: &[providers::Cred], from: i64, to: i64) -> (Vec<SourceView>, Vec<CostLine>) {
    collect_from(&provider_sources(owner, creds), from, to).await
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
        for p in touched {
            // replace only the days this source reported on, so a re-run never drops older rows it can not see
            let start = views.iter().find(|v| v.id == p.id()).and_then(|v| v.covers_from).unwrap_or(from);
            db.replace_source_costs(p.id(), start, to, by_provider.get(&p).map(|v| v.as_slice()).unwrap_or(&[]))?;
        }
        crate::sync::attach_costs(&mut snap.customers, &snap.windows, db)?;
        db.put("snapshot", &*snap)?;
        let a = margin::analyse(snap, db)?;
        db.put("analysis", &a)?;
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
