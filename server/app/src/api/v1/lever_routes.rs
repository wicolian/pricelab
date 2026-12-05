//! Read the workspace's existing lever service and enqueue newly observed findings.
#![forbid(unsafe_code)]

use super::{App, Ctx, Out, ReadScope, V1Error, Ws};
use crate::{levers::LeversError, platform::flags::Flag};
use axum::{Json, extract::State};
use serde_json::Value;
use utoipa::ToSchema;

#[allow(dead_code)] // the service's wire shape, documented without copying detector types
#[derive(ToSchema)]
pub struct LeversOut {
    flag: String,
    money_found: MoneyFound,
    /// Each check's status, reason and found/recovered totals.
    levers: Vec<Value>,
    /// Customer findings with basis, explanation, next action and counted/recovered amounts.
    findings: Vec<Value>,
    over_billed: Vec<Value>,
    target_margin_pct: f64,
    run_at: i64,
    synced_at: i64,
    stripe_calls: u32,
}

#[allow(dead_code)]
#[derive(ToSchema)]
pub struct MoneyFound {
    headline: String,
    monthly_cents: Option<i64>,
    trailing_cents: Option<i64>,
    months: usize,
    recovered_cents: i64,
    confirmed_monthly_cents: i64,
    estimate_monthly_cents: i64,
}

pub(super) async fn read(app: &App, ws: &Ws) -> Result<Value, V1Error> {
    super::need_flag(app, ws, Flag::MoneyLevers).await?;
    let view = crate::levers::view(ws, crate::api::target_margin(ws), false)
        .await
        .map_err(|e| match e {
            LeversError::NotChecked => {
                V1Error::not_ready("Check margin before asking for money levers")
            }
            other => V1Error::internal(other),
        })?;
    Ok(view)
}

/// Read money found and recovered. Requires `money_levers` and a finance, admin or owner role.
#[utoipa::path(get, path = "/v1/levers", tag = "see",
    responses((status = 200, body = LeversOut), (status = 403, body = super::error::ErrorBody),
        (status = 409, body = super::error::ErrorBody)), security(("api_key" = ["read"])))]
pub async fn get(State(app): State<App>, c: Ctx<ReadScope>) -> Out<Value> {
    let view = read(&app, &c.ws).await?;
    if !c.demo {
        super::webhooks::emit_lever_findings(&app, &c.ws, &view).await;
    }
    Ok(Json(view))
}
