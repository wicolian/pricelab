//! Read the operation-cost ledger against the last workspace margin snapshot.
#![forbid(unsafe_code)]

use super::{Access, App, R, Reads, bad, v1};
use crate::{margin, platform::flags::Flag, sync::Snapshot};
use axum::{Json, extract::State, http::StatusCode};
use pricelab_core::levers::RunStore;
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

#[derive(Serialize)]
struct Spend {
    name: String,
    cost_cents: i64,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum MetronomeSpend {
    Disconnected,
    NotConfigured,
    Unavailable,
    Read { by_model: Vec<Spend> },
}

async fn metronome_spend(ws: &super::Ws, from: i64, to: i64) -> anyhow::Result<MetronomeSpend> {
    let Some(source) = &ws.metronome else {
        return Ok(MetronomeSpend::Disconnected);
    };
    let Some((metric, customer)) = ws.db.get::<(String, String)>("metronome_ledger")? else {
        return Ok(MetronomeSpend::NotConfigured);
    };
    // The connector includes the UTC day containing its last argument.
    let source = source
        .clone()
        .read_only()
        .why("Compare model totals in the workspace ledger");
    let Ok(Ok(rows)) = tokio::time::timeout(
        Duration::from_secs(5),
        source.cost_by_model(&customer, &metric, from, to - 1),
    )
    .await
    else {
        tracing::warn!(target: "pricelab::ledger", workspace = %crate::platform::handle(&ws.id), "could not read Metronome totals");
        return Ok(MetronomeSpend::Unavailable);
    };
    let by_model = rows
        .into_iter()
        .map(|(name, micros)| {
            let rounded = (micros / 10_000.0).round();
            if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&rounded) {
                return None;
            }
            #[expect(clippy::cast_possible_truncation, reason = "rounded and checked against the i64 bounds")]
            let cost_cents = rounded as i64;
            Some(Spend { name, cost_cents })
        })
        .collect::<Option<Vec<_>>>();
    Ok(by_model.map_or(MetronomeSpend::Unavailable, |by_model| MetronomeSpend::Read { by_model }))
}

#[derive(Serialize)]
struct Customer {
    id: String,
    name: String,
    billed_cents: i64,
    margin_pct: Option<f64>,
    recorded_margin_pct: Option<f64>,
    recorded_cost_cents: Option<i64>,
    margin_cost_cents: i64,
    cost_difference_cents: Option<i64>,
    stripe_usage: BTreeMap<String, f64>,
}

fn cents(micros: i128) -> anyhow::Result<i64> {
    Ok(i64::try_from((micros + 5_000) / 10_000)?)
}

fn breakdown(values: BTreeMap<String, i128>) -> anyhow::Result<Vec<Spend>> {
    let mut rows = values
        .into_iter()
        .map(|(name, micros)| {
            Ok(Spend {
                name,
                cost_cents: cents(micros)?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    rows.sort_by(|a, b| b.cost_cents.cmp(&a.cost_cents).then(a.name.cmp(&b.name)));
    Ok(rows)
}

/// Get a read-only projection. A missing cost remains null, so incomplete reporting
/// cannot look like verified zero spend. Stripe meter counts retain their own units.
pub(super) async fn get(State(app): State<App>, access: Access<Reads>) -> R<Value> {
    let ws = &access.ws;
    if !app.gov.flag_on(Flag::LedgerCheck, &ws.id).await {
        return Err(bad(
            StatusCode::FORBIDDEN,
            "Ledger check is off for this workspace.",
        ));
    }
    let guard = ws.syncing.try_lock().map_err(|_| {
        bad(
            StatusCode::SERVICE_UNAVAILABLE,
            "Stripe is still being read. Try again when the margin check finishes.",
        )
    })?;
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| {
        bad(
            StatusCode::CONFLICT,
            "Check margin to read Stripe before comparing cost records.",
        )
    })?;
    let analysis: margin::Analysis = ws.db.get("analysis")?.ok_or_else(|| {
        bad(
            StatusCode::CONFLICT,
            "Check margin before comparing cost records.",
        )
    })?;

    if snap.as_of != analysis.as_of {
        return Err(bad(
            StatusCode::CONFLICT,
            "Run a margin check for the current Stripe snapshot.",
        ));
    }
    let mut customers = BTreeMap::<String, i128>::new();
    let mut by_feature = BTreeMap::new();
    let mut by_model = BTreeMap::new();
    let mut trend = Vec::with_capacity(snap.windows.len());
    for window in &snap.windows {
        let mut window_cost = None::<i128>;
        for row in ws.db.runs_between(window.start, window.end)? {
            let cost = i128::from(row.cost_micros);
            *window_cost.get_or_insert(0) += cost;
            *customers.entry(row.customer).or_default() += cost;
            *by_feature.entry(row.feature).or_default() += cost;
            *by_model.entry(row.model).or_default() += cost;
        }
        trend.push(serde_json::json!({
            "name": window.label,
            "cost_cents": window_cost.map(cents).transpose()?,
        }));
    }

    let rows = analysis
        .customers
        .into_iter()
        .map(|row| {
            let recorded = customers.get(&row.id).copied().map(cents).transpose()?;
            let billed = row.billed_cents;
            Ok(Customer {
                id: row.id,
                name: row.name,
                billed_cents: billed,
                margin_pct: (billed > 0).then_some(row.margin_pct),
                recorded_margin_pct: recorded
                    .filter(|_| billed > 0)
                    .map(|cost| margin::pct(billed.saturating_sub(cost), billed)),
                recorded_cost_cents: recorded,
                margin_cost_cents: row.cost_cents,
                cost_difference_cents: recorded.map(|cost| cost.saturating_sub(row.cost_cents)),
                stripe_usage: row.usage,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let meta = v1::Meta {
        as_of: v1::rfc3339(snap.as_of),
        window: "last 90 days".into(),
        basis: "billed".into(),
        sync_complete: true,
        coverage: v1::coverage_short(ws),
        demo_data: super::is_demo(&app, ws),
    };
    drop(guard);
    let metronome = match (snap.windows.first(), snap.windows.last()) {
        (Some(first), Some(last)) if first.start < last.end => {
            metronome_spend(ws, first.start, last.end).await?
        }
        _ => MetronomeSpend::Unavailable,
    };
    tracing::debug!(target: "pricelab::ledger", workspace = %crate::platform::handle(&ws.id), customers = rows.len(), "read cost ledger");
    Ok(Json(serde_json::json!({
        "meta": meta,
        "customers": rows,
        "trend": trend,
        "by_model": breakdown(by_model)?,
        "by_feature": breakdown(by_feature)?,
        "metronome": metronome,
    })))
}

#[cfg(test)]
mod tests {
    use super::super::{
        key_tests::{Fx, Opts, fixture, send},
        *,
    };
    use crate::platform::{
        audit::Actor,
        flags::{Flag, Scope},
    };

    #[tokio::test]
    async fn ledger_compares_only_the_authorized_workspaces_priced_records() {
        let fx = Fx::start(Opts::default()).await;
        let now = chrono::Utc::now().timestamp();
        let snapshot = crate::playground::to_snapshot(&serde_json::from_value(json!({
            "customers": [
                {"id":"cus_fixture", "name":"Aster Workshop", "plan":"pro", "seats":1},
                {"id":"cus_other", "name":"Birch Workshop", "plan":"pro", "seats":1}
            ],
            "bills":[{"customer":"cus_fixture", "month":3, "billed_usd":20.0}],
            "usage":[{"customer":"cus_fixture", "month":3, "meter":"chat", "units":100.0, "ai_cost_usd":10.0}]
        })).unwrap(), now).unwrap();
        let analysis = crate::margin::analyse(&snapshot, &fx.b.db).unwrap();
        fx.b.db.put("snapshot", &snapshot).unwrap();
        fx.b.db.put("analysis", &analysis).unwrap();
        let reader = fixture::mint(&fx, Some(fx.cookie()), Some(&["read"])).await;
        let outsider = fixture::mint(&fx, None, Some(&["read"])).await;
        assert_eq!(
            fx.get("/api/ledger", Some(&reader), None).await.0,
            StatusCode::FORBIDDEN
        );
        fx.app
            .gov
            .set_flag(
                Flag::LedgerCheck,
                Scope::Workspace(fx.b.id.clone()),
                true,
                Actor::system("test"),
            )
            .await
            .unwrap();

        let (status, receipt) = send(fx.req(reqwest::Method::POST, "/api/audr", None)
            .header("cookie", fx.cookie()).json(&json!({
                "spec_version":"1.0.0", "record_id":uuid::Uuid::new_v4().to_string(),
                "emitter":{"component":"harness", "name":"fixture", "version":"1"},
                "timing":{"event_time":v1::rfc3339(snapshot.windows[2].end - 3600)},
                "resource":{"provider":"openai", "type":"model", "name":"fixture-model", "operation":"generation", "modality":"text"},
                "run":{"run_id":"first-run-123", "span_id":"call"},
                "attribution":{"environment":"production", "account_id":"cus_fixture", "labels":{"feature":"chat"}},
                "usage":{"llm":{"input_tokens":100, "output_tokens":10}},
                "cost":{"total_cost":12.0, "currency":"USD"}
            }))).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        let (status, ledger) = fx.get("/api/ledger", Some(&reader), None).await;
        assert_eq!(status, StatusCode::OK, "{ledger}");
        let rows = ledger["customers"].as_array().unwrap();
        let a = rows.iter().find(|c| c["id"] == "cus_fixture").unwrap();
        let b = rows.iter().find(|c| c["id"] == "cus_other").unwrap();
        assert_eq!(a["recorded_cost_cents"], 1200);
        assert_eq!(a["cost_difference_cents"], 200);
        assert_eq!(a["recorded_margin_pct"], 40.0);
        assert_eq!(a["stripe_usage"]["chat"], 100.0);
        assert!(b["recorded_cost_cents"].is_null());
        assert!(b["recorded_margin_pct"].is_null());
        assert_eq!(ledger["by_model"][0]["cost_cents"], 1200);
        assert_eq!(ledger["trend"][2]["cost_cents"], 1200);
        assert_eq!(
            fx.get("/api/ledger", Some(&outsider), Some(fx.cookie()))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
}
