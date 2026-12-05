//! Decide: pricing drafts and Stripe-priced replays of the last 90 days.
//! drafts come from `pricing::generate`, replays from `replay::run`, the same code the app runs.

use super::super::{App, make_proposals_for, replay_now, start_replay_for};
use super::{Ctx, Meta, Out, ReadScope, SwitchScope, V1Error, WriteScope, audit, meta, need_writable};
use crate::replay::{ModelResult, Replay};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Serialize;
use pricelab_core::{engine::PricedBy, replay::PricingSource};
use serde_json::json;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct TierOut {
    /// the plan these customers move from
    pub replaces_plan: String,
    pub name: String,
    /// each price component in plain words
    pub prices: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct DraftOut {
    pub id: String,
    pub name: String,
    pub headline: String,
    pub reasoning: Vec<String>,
    pub risks: Vec<String>,
    pub tiers: Vec<TierOut>,
}

#[derive(Serialize, ToSchema)]
pub struct DraftsOut {
    pub meta: Meta,
    /// when the drafts were made (RFC 3339)
    pub generated_at: Option<String>,
    /// the recommended draft's id
    pub recommended: String,
    pub why: String,
    pub target_margin_pct: f64,
    pub drafts: Vec<DraftOut>,
}

fn drafts_out(ws: &super::Ws, demo: bool, p: &crate::pricing::Proposals) -> DraftsOut {
    DraftsOut {
        meta: meta(ws, demo),
        generated_at: super::rfc3339(p.generated_at),
        recommended: p.recommended.clone(),
        why: p.recommendation.clone(),
        target_margin_pct: p.target_margin_pct,
        drafts: p
            .models
            .iter()
            .map(|m| DraftOut {
                id: m.id.clone(),
                name: m.name.clone(),
                headline: m.headline.clone(),
                reasoning: m.reasoning.clone(),
                risks: m.risks.clone(),
                tiers: m.tiers.iter().map(|t| TierOut { replaces_plan: t.plan.clone(), name: t.name.clone(), prices: t.components.iter().map(crate::mcp::price_words).collect() }).collect(),
            })
            .collect(),
    }
}

/// the drafted pricing models, side by side, with the recommended one
#[utoipa::path(get, path = "/v1/drafts", tag = "decide",
    responses((status = 200, body = DraftsOut), (status = 409, description = "No drafts yet (not_ready)", body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub async fn drafts(c: Ctx<ReadScope>) -> Out<DraftsOut> {
    let p: crate::pricing::Proposals = c.ws.db.get("proposals")?.ok_or_else(|| V1Error::not_ready("No pricing drafts yet. POST /v1/drafts makes them"))?;
    Ok(Json(drafts_out(&c.ws, c.demo, &p)))
}

/// draft new pricing models from the workspace's margin (takes about 20 seconds; replaces the old drafts)
#[utoipa::path(post, path = "/v1/drafts", tag = "decide",
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 200, body = DraftsOut), (status = 409, description = "No margin or no AI cost yet", body = super::error::ErrorBody)),
    security(("api_key" = ["write"])))]
pub async fn make_drafts(State(app): State<App>, c: Ctx<WriteScope>) -> Out<DraftsOut> {
    need_writable(c.demo, "draft new pricing models")?;
    let p = make_proposals_for(&app, &c.ws).await?;
    audit(&app, &c.ws, &c.who, "drafts.made", "drafts", &p.hash, json!({"drafts": p.models.len()})).await;
    Ok(Json(drafts_out(&c.ws, c.demo, &p)))
}

#[derive(Serialize, ToSchema)]
pub struct ModelRow {
    /// "today" for what customers pay now, else the draft's id
    pub id: String,
    pub name: String,
    pub revenue_cents: i64,
    pub ai_cost_cents: i64,
    pub margin_pct: f64,
    pub customers_losing_money: usize,
    pub pay_more: usize,
    pub pay_less: usize,
    pub same: usize,
    pub median_change_pct: f64,
    /// Source of the total: stripe, pricelab, mixed, or unknown if an old replay lacks evidence.
    pub priced_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priced_by_words: Option<&'static str>,
}

#[derive(Serialize, ToSchema)]
pub struct ReplayOut {
    /// rpl_ and the start time; "latest" also finds it
    pub id: String,
    /// running, done or error
    pub status: String,
    pub done: usize,
    pub total: usize,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub stripe_previews: usize,
    /// false when the drafts changed after this replay: replay again before a switch
    pub drafts_current: bool,
    pub today: Option<ModelRow>,
    pub drafts: Vec<ModelRow>,
    pub error: Option<String>,
    /// projections from Stripe invoice previews, not money
    pub note: String,
}

pub(super) fn replay_id(r: &Replay) -> String {
    format!("rpl_{}", r.started_at)
}

fn model_row(m: &ModelResult, source: PricingSource) -> ModelRow {
    ModelRow {
        id: if m.id.is_empty() { "today".into() } else { m.id.clone() },
        name: m.name.clone(),
        revenue_cents: m.revenue_cents,
        ai_cost_cents: m.cost_cents,
        margin_pct: m.margin_pct,
        customers_losing_money: m.loss_customers,
        pay_more: m.pay_more,
        pay_less: m.pay_less,
        same: m.same,
        median_change_pct: m.median_change_pct,
        priced_by: source.as_str().into(),
        priced_by_words: source.words(),
    }
}

pub(super) fn replay_out(ws: &super::Ws, r: &Replay) -> ReplayOut {
    let p: Option<crate::pricing::Proposals> = ws.db.get("proposals").ok().flatten();
    let done = r.status == "done";
    let drafts: Vec<_> = if done {
        r.results.iter().map(|m| model_row(m, r.pricing_source(m))).collect()
    } else {
        vec![]
    };
    let stripe_only = drafts.iter().all(|m| m.priced_by == PricingSource::Stripe.as_str());
    ReplayOut {
        id: replay_id(r),
        status: r.status.clone(),
        done: r.done,
        total: r.total,
        started_at: super::rfc3339(r.started_at),
        finished_at: (r.finished_at > 0).then(|| super::rfc3339(r.finished_at)).flatten(),
        stripe_previews: r.stripe_previews,
        drafts_current: p.is_some_and(|p| p.hash == r.proposals_hash),
        today: done.then(|| model_row(&r.baseline, PricingSource::Stripe)),
        drafts,
        error: r.error.clone(),
        note: if !stripe_only {
            "90-day projection using the pricing source shown on each model.".into()
        } else {
            "Each customer and month priced by a Stripe invoice preview of the last 90 days. A projection, not money.".into()
        },
    }
}

/// Replay the last 90 days under each draft and show its pricing source. Poll GET /v1/replays/{id} for results.
#[utoipa::path(post, path = "/v1/replays", tag = "decide",
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 202, body = ReplayOut), (status = 409, description = "No drafts, or a replay is already running", body = super::error::ErrorBody)),
    security(("api_key" = ["switch:write"])))]
pub async fn start_replay(State(app): State<App>, c: Ctx<SwitchScope>) -> Result<(StatusCode, Json<ReplayOut>), V1Error> {
    need_writable(c.demo, "run a new replay")?;
    let r = start_replay_for(&app, &c.ws)?;
    audit(&app, &c.ws, &c.who, "replay.started", "replay", &replay_id(&r), json!({})).await;
    Ok((StatusCode::ACCEPTED, Json(replay_out(&c.ws, &r))))
}

/// a replay's progress and results. `latest` is the newest one
#[utoipa::path(get, path = "/v1/replays/{id}", tag = "decide", params(("id" = String, Path, description = "rpl_... or latest")),
    responses((status = 200, body = ReplayOut), (status = 404, body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub async fn replay(c: Ctx<ReadScope>, Path(id): Path<String>) -> Out<ReplayOut> {
    let r = replay_now(&c.ws)?;
    if r.status.is_empty() || (id != "latest" && id != replay_id(&r)) {
        return Err(V1Error::not_found("No such replay in this workspace. POST /v1/replays starts one"));
    }
    Ok(Json(replay_out(&c.ws, &r)))
}

pub(super) async fn need_engine_replay(app: &App, ws: &super::Ws) -> Result<(), V1Error> {
    let proposals: Option<crate::pricing::Proposals> = ws.db.get("proposals")?;
    if proposals.is_some_and(|p| p.models.iter().any(|m| m.priced_by() == PricedBy::Engine)) {
        super::need_flag(app, ws, crate::platform::flags::Flag::WhatIf).await?;
    }
    Ok(())
}
