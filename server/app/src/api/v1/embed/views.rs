use super::{App, Authorized, V1Error, Ws, data, denied, scoped_workspace};
use crate::{levers, platform::flags::Flag};
use axum::{
    Extension,
    extract::{Path, State},
    response::Response,
};
use pricelab_core::levers::Lever;
use serde_json::{Value, json};

/// Read one view for an embedded workspace dashboard.
#[utoipa::path(get, path = "/v1/embed/{workspace}/{view}", tag = "embed",
    params(("workspace" = String, Path, description = "Workspace handle returned at issuance"),
        ("view" = String, Path, description = "margin, ledger, ontology, pricing, or harness"),
        ("x-pricelab-embed-audience" = String, Header, description = "The exact origin bound to this token")),
    responses((status = 200, description = "Requested workspace view", body = Object),
        (status = 401, body = super::super::error::ErrorBody), (status = 403, body = super::super::error::ErrorBody),
        (status = 404, body = super::super::error::ErrorBody), (status = 409, body = super::super::error::ErrorBody),
        (status = 503, body = super::super::error::ErrorBody)),
    security(("embed_token" = [])))]
pub(in crate::api::v1) async fn admin(
    State(app): State<App>,
    Extension(access): Extension<Authorized>,
    Path((workspace, view)): Path<(String, String)>,
) -> Result<Response, V1Error> {
    scoped_workspace(&access.ws, &workspace)?;
    let ws = &access.ws;
    let demo = super::super::is_demo(&app, ws);
    let out = match view.as_str() {
        "margin" => margin(ws, demo),
        "ledger" => {
            if !access.finance {
                return Err(denied());
            }
            super::super::need_flag(&app, ws, Flag::LedgerCheck).await?;
            // Saved findings are the money levers' output: GET /v1/levers needs this flag too.
            super::super::need_flag(&app, ws, Flag::MoneyLevers).await?;
            ledger(ws, demo)
        }
        "ontology" => ontology(ws, demo),
        "pricing" => pricing(ws, demo),
        "harness" => harness(&app, ws, demo).await,
        _ => Err(V1Error::not_found("No such embed view")),
    }?;
    Ok(data(ws, out))
}

fn margin(ws: &Ws, demo: bool) -> Result<Value, V1Error> {
    let mut analysis = super::super::see::analysis(ws)?;
    let meta = super::super::meta(ws, demo);
    let snapshot = ws
        .db
        .get::<crate::sync::Snapshot>("snapshot")?
        .ok_or_else(|| V1Error::not_ready("Sync customers in pricelab first"))?;
    if snapshot
        .customers
        .iter()
        .any(|customer| !customer.currency.eq_ignore_ascii_case("usd"))
    {
        return Err(V1Error::not_ready(
            "USD billing is required to compare invoices with USD AI costs",
        ));
    }
    let series = analysis
        .windows
        .iter()
        .enumerate()
        .filter_map(|(i, w)| {
            Some(json!({
                "label": w.label,
                "billed": analysis.billed_by_window.get(i)?,
                "cost": analysis.cost_by_window.get(i)?,
            }))
        })
        .collect::<Vec<_>>();
    analysis
        .customers
        .sort_unstable_by(|a, b| a.margin_cents.cmp(&b.margin_cents).then(a.id.cmp(&b.id)));
    let customers = analysis.customers.iter().take(8).map(|c| json!({
        "name": c.name, "plan": c.plan_name, "billed_cents": c.billed_cents,
        "cost_cents": c.cost_cents, "margin_cents": c.margin_cents, "margin_pct": c.margin_pct,
    })).collect::<Vec<_>>();
    Ok(json!({
        "meta": meta, "currency": "usd", "totals": analysis.totals,
        "loss_per_month_cents": analysis.alarm.leak_per_month_cents, "series": series,
        "customers": customers, "features": analysis.by_feature.iter().take(8).collect::<Vec<_>>(),
        "models": analysis.by_model.iter().take(8).collect::<Vec<_>>(),
    }))
}

fn ledger(ws: &Ws, demo: bool) -> Result<Value, V1Error> {
    // A visitor opening a read-only card must not run a scan, persist new
    // findings, or trigger webhooks. Show the last check and its timestamp.
    let stored: levers::Stored = ws
        .db
        .get(levers::KEY)?
        .ok_or_else(|| V1Error::not_ready("Run a ledger check in pricelab first"))?;
    let status = stored
        .report
        .statuses
        .iter()
        .find(|s| s.lever == Lever::Unbilled)
        .ok_or_else(|| V1Error::not_ready("No ledger check is saved"))?;
    let findings = stored
        .report
        .findings
        .iter()
        .filter(|f| f.lever == Lever::Unbilled);
    let gap_count = findings.clone().count();
    Ok(json!({
        "meta": super::super::meta(ws, demo),
        "checked_at": stored.run_at, "synced_at": stored.synced_at,
        "status": status, "gap_count": gap_count, "over_billed_count": stored.report.over_billed.len(),
        "findings": findings.take(8).map(|f| json!({
            "name": f.customer_name, "explanation": f.explanation, "period": f.month_label,
        })).collect::<Vec<_>>(),
    }))
}

fn ontology(ws: &Ws, demo: bool) -> Result<Value, V1Error> {
    let (document, approved, saved) = crate::api::current_ontology(ws)?;
    Ok(json!({
        "meta": super::super::meta(ws, demo),
        "version": document["version"],
        "status": if approved { "approved" } else if saved { "draft" } else { "preview" },
        "plans": document["plans"].as_array().into_iter().flatten().take(12).collect::<Vec<_>>(),
        "features": document["features"].as_array().into_iter().flatten().take(12).collect::<Vec<_>>(),
    }))
}

fn pricing(ws: &Ws, demo: bool) -> Result<Value, V1Error> {
    let proposals: crate::pricing::Proposals = ws
        .db
        .get("proposals")?
        .ok_or_else(|| V1Error::not_ready("Make a pricing draft in pricelab first"))?;
    let drafts = proposals.models.iter().take(8).map(|model| json!({
        "id": model.id, "name": model.name, "headline": model.headline,
        "prices": model.tiers.iter().take(8).map(|tier| json!({
            "name": tier.name, "parts": tier.components.iter().map(crate::mcp::price_words).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })).collect::<Vec<_>>();
    let replay = ws.db.get::<crate::replay::Replay>("replay")?;
    let results = replay
        .as_ref()
        .filter(|r| r.status == "done" && r.proposals_hash == proposals.hash)
        .map(|r| {
            let out = super::super::decide::replay_out(ws, r);
            out.today
                .into_iter()
                .chain(out.drafts)
                .take(9)
                .map(|m| {
                    json!({
                        "id": m.id, "name": m.name, "margin_pct": m.margin_pct,
                        "loss_customers": m.customers_losing_money, "priced_by": m.priced_by,
                    })
                })
                .collect::<Vec<_>>()
        });
    Ok(json!({
        "meta": super::super::meta(ws, demo),
        "recommended": proposals.recommended, "drafts": drafts, "results": results,
    }))
}

async fn harness(app: &App, ws: &Ws, demo: bool) -> Result<Value, V1Error> {
    let saved = crate::harness::rule(&ws.db)?;
    let (runs, with_outcome) = ws.db.audr_run_outcomes()?;
    Ok(json!({
        "meta": super::super::meta(ws, demo),
        "rule": saved,
        "enforcing": app.gov.flag_on(Flag::HarnessEnforce, &ws.id).await,
        "runs": runs, "with_outcome": with_outcome,
    }))
}
