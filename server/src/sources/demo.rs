//! the data sources screen for the view-only demo. stripe and metronome are the
//! real sandbox accounts. the demo business has no ai provider accounts, so the
//! provider side is a labelled example: the seeded ai cost, filed the way an ai
//! gateway and an openai project would report it, run through the same mapping
//! engine as a real run. nothing here is written to the cost table.

use super::{mapping, CostLine, Dim, DimKind, MappingCfg, Provider, Report, SourceView, DAY};
use crate::{db::Db, sync::Snapshot};
use anyhow::Result;
use std::collections::BTreeMap;

const AGENT: &str = "pipwick_agent_run";
const SHARED_PROJECT: &str = "proj_demo_pipwick_agents";

/// seeded cost events to provider cost lines, the way the providers would file them:
/// completions, chat and reviews go through the gateway tagged with the stripe id; agent
/// runs use one shared openai project, except the two biggest agent customers, who have their own
pub fn lines(snap: &Snapshot, db: &Db) -> Result<Vec<CostLine>> {
    let from = snap.windows.first().map(|w| w.start).unwrap_or(0);
    let events = db.costs_raw(from)?;
    let mut agent: BTreeMap<&str, i64> = BTreeMap::new();
    for e in events.iter().filter(|e| e.feature == AGENT) {
        *agent.entry(e.customer.as_str()).or_default() += e.cost_micros;
    }
    let mut top: Vec<(&str, i64)> = agent.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let own: BTreeMap<&str, String> = top
        .iter()
        .take(2)
        .filter_map(|(id, _)| snap.customers.iter().find(|c| c.id == *id))
        .map(|c| (c.id.as_str(), c.name.clone()))
        .collect();
    let mut out = vec![];
    for e in &events {
        let day = e.ts.div_euclid(DAY) * DAY;
        let (provider, dims) = if e.feature == AGENT {
            let dim = match own.get(e.customer.as_str()) {
                Some(name) => Dim {
                    kind: DimKind::Project,
                    id: format!("proj_demo_{}", e.customer.trim_start_matches("cus_").to_lowercase()),
                    name: format!("{name} prod"),
                },
                None => Dim { kind: DimKind::Project, id: SHARED_PROJECT.into(), name: "pipwick-agents".into() },
            };
            (Provider::Openai, vec![dim])
        } else {
            (Provider::VercelAiGateway, vec![Dim { kind: DimKind::User, id: e.customer.clone(), name: String::new() }])
        };
        out.push(CostLine {
            provider,
            day,
            cost_micros: e.cost_micros,
            model: e.model.clone(),
            tokens: e.input_tokens + e.output_tokens,
            requests: 0,
            dims,
        });
    }
    Ok(out)
}

pub fn report(snap: &Snapshot, db: &Db, metronome: SourceView) -> Result<Report> {
    let lines = lines(snap, db)?;
    let to = snap.as_of;
    let from = snap.windows.first().map(|w| w.start).unwrap_or(to - 90 * DAY);
    let cfg = MappingCfg::default();
    let att = mapping::attribute(&lines, &cfg, snap, to);
    let mut views = vec![];
    for p in Provider::ALL {
        let got: Vec<&CostLine> = lines.iter().filter(|l| l.provider == p).collect();
        let mut v = SourceView { id: p.id().into(), name: p.name().into(), ..Default::default() };
        if let Some(why) = p.unsupported() {
            v.state = "not_supported".into();
            v.detail = why.into();
        } else if got.is_empty() {
            v.state = "not_set".into();
            v.detail = format!("Not used by this business. A real run reads it with {}.", p.key_hint());
        } else {
            v.state = "demo".into();
            v.cost_micros = got.iter().map(|l| l.cost_micros).sum();
            v.lines = got.len();
            v.attribution = match p {
                Provider::VercelAiGateway => vec!["tag".into()],
                _ => vec!["project".into(), "API key".into()],
            };
            v.detail = match p {
                Provider::VercelAiGateway => "Example data: completions, chat and PR reviews, each request tagged with the Stripe customer id".into(),
                _ => "Example data: agent runs on one shared project, two large customers on their own project".into(),
            };
        }
        views.push(v);
    }
    let mut r = super::make_report(true, super::stripe_view(snap), metronome, views, &att, vec![], from, to, 6, None);
    r.note = "Stripe and Metronome are the live sandbox accounts. The AI provider side is example data built from this business's seeded AI cost: no provider account is connected.".into();
    Ok(r)
}
