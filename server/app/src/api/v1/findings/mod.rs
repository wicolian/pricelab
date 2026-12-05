//! Connect, prove, watch and act using the same workspace-scoped finding.
#![forbid(unsafe_code)]

mod adapt;
pub(super) mod store;

pub(super) use adapt::matches_plan;
pub(super) use store::{resolve, transition};

use super::{
    App, Code, Ctx, Out, ReadScope, SwitchScope, V1Error, Ws, act, audit, need_flag,
    page::{PageQuery, page},
};
use crate::platform::{
    flags::Flag,
    roles::{EDITORS, MONEY},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use pricelab_core::{
    finding::{Finding, FindingStatus, open_total},
    levers::{self, Checked, Report, Settings},
    snapshot::Snapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{cmp::Reverse, collections::BTreeMap};
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub(super) struct Check {
    pub name: String,
    pub reason: String,
}

#[derive(Serialize, ToSchema)]
pub(super) struct MoneyFound {
    /// Signed USD cents per month. Null until one check has enough data.
    pub monthly_cents: Option<i64>,
    pub open_findings: usize,
    pub as_of: Option<String>,
    pub period: Option<String>,
    pub not_checked: Vec<Check>,
    pub complete: bool,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Connections {
    pub billing: bool,
    pub cost: bool,
    pub contracts: bool,
    pub usage_sdk: bool,
}

#[derive(Serialize, ToSchema)]
pub(super) struct FindingsPage {
    pub data: Vec<Finding>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub money_found: MoneyFound,
    pub connections: Connections,
    pub can_approve: bool,
    pub can_dismiss: bool,
    pub can_sync: bool,
}

#[derive(Deserialize, ToSchema)]
pub(super) struct ApproveIn {
    /// The action version from GET /v1/findings/{id}.
    pub version: String,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Approved {
    pub finding: Finding,
    pub proposal: act::SwitchOut,
}

struct Findings {
    rows: Vec<Finding>,
    money: MoneyFound,
    connections: Connections,
}

impl Findings {
    fn get(&self, id: &str) -> Result<&Finding, V1Error> {
        self.rows
            .iter()
            .find(|row| row.id == id)
            .ok_or_else(|| V1Error::not_found("No such finding in this workspace"))
    }
}

fn sqlite_writes(ws: &Ws) -> Result<(), V1Error> {
    if ws.db.postgres().is_some() {
        return Err(V1Error::new(
            StatusCode::NOT_IMPLEMENTED,
            Code::Unavailable,
            "Finding reviews use the SQLite switch proposal store",
        ));
    }
    Ok(())
}

pub(super) async fn authorize_review(
    app: &App,
    ws: &Ws,
    who: &super::Principal,
) -> Result<(), V1Error> {
    need_flag(app, ws, Flag::FindingsHome).await?;
    let forbidden = || {
        V1Error::new(
            StatusCode::FORBIDDEN,
            Code::ForbiddenRole,
            "Only active finance, admin or owner members can review findings",
        )
    };
    if who.actor.kind == "key" {
        let scope = crate::keys::Scope::SwitchWrite;
        let maker = super::key_maker(app, ws, &who.actor.id).await?;
        super::require_maker(&maker, scope)?;
        let keys = app.keys.list(&crate::keys::WorkspaceId::new(&ws.id))?;
        let key = keys
            .iter()
            .find(|key| key.id == who.actor.id && key.revoked_at.is_none())
            .ok_or_else(forbidden)?;
        if !app.keys.enabled() || crate::keys::permit(key, scope, super::super::ws_env(ws)).is_err()
        {
            return Err(forbidden());
        }
    } else {
        let role = match who.actor.kind.as_str() {
            "member" => app
                .gov
                .members(&ws.id)
                .await?
                .into_iter()
                .find(|member| member.id == who.actor.id && member.revoked_at.is_none())
                .map(|member| member.role),
            "session" => Some(app.gov.session_role(&ws.id).await?),
            _ => None,
        };
        if !role.is_some_and(|r| MONEY.has(r)) {
            return Err(forbidden());
        }
    }
    if !super::super::served(app, &ws.id)?.is_some_and(|current| std::ptr::eq(current.as_ref(), ws))
    {
        return Err(V1Error::not_found(
            "This workspace connection changed. Connect again",
        ));
    }
    Ok(())
}

async fn collect(app: &App, ws: &Ws) -> Result<Findings, V1Error> {
    need_flag(app, ws, Flag::FindingsHome).await?;
    let snap = ws.db.get::<Snapshot>("snapshot")?;
    let mut reviewed = store::load(&ws.db)?;
    let mut checked = false;
    let mut period = None;
    let mut not_checked = Vec::new();
    let mut rows = Vec::new();
    if let Some(snap) = &snap {
        let target = super::super::target_margin(ws);
        let report = if app.gov.flag_on(Flag::MoneyLevers, &ws.id).await {
            let saved = crate::levers::report(ws, target, false)
                .await
                .map_err(V1Error::internal)?;
            if saved.synced_at != snap.synced_at {
                return Err(V1Error::not_ready(
                    "Billing data changed during checks. Refresh to see the latest findings",
                ));
            }
            saved.report
        } else {
            let exact = crate::levers::cost_exact(&ws.db, snap).map_err(V1Error::internal)?;
            let margin = levers::margin::detect(snap, &Settings::all_on(target, exact))
                .map_err(V1Error::internal)?;
            not_checked.push(Check {
                name: "Billing and usage checks".into(),
                reason: "The money levers setting is off for this workspace.".into(),
            });
            Report {
                as_of: snap.as_of,
                windows: snap.windows.clone(),
                target_bps: levers::pct_to_bps(target),
                findings: margin.findings,
                statuses: vec![margin.status],
                over_billed: Vec::new(),
            }
        };
        checked = report
            .statuses
            .iter()
            .any(|status| matches!(status.checked, Checked::Found | Checked::Clean));
        not_checked.extend(
            report
                .statuses
                .iter()
                .filter(|status| matches!(status.checked, Checked::NoData | Checked::Off))
                .map(|s| Check {
                    name: s.lever.name().into(),
                    reason: s.reason.clone(),
                }),
        );
        period = match (snap.windows.first(), snap.windows.last()) {
            (Some(first), Some(last)) if first.start != last.start => {
                Some(format!("{} to {}", first.label, last.label))
            }
            (Some(first), _) => Some(first.label.clone()),
            _ => None,
        };
        let marks: BTreeMap<String, levers::found::Mark> =
            ws.db.get(crate::levers::MARKS)?.unwrap_or_default();
        rows = adapt::from_report(ws, snap, &report, &marks)?;
        // Read review state after any awaited detector run so an in-flight refresh sees newer reviews.
        reviewed = store::load(&ws.db)?;
        for row in &mut rows {
            if let Some(saved) = reviewed.remove(&row.id) {
                *row = saved;
            }
        }
        adapt::add_actions(ws, snap, &mut rows)?;
    }
    rows.extend(reviewed.into_values());
    let total =
        open_total(&rows).ok_or_else(|| V1Error::internal("findings total out of range"))?;
    let meta = super::meta(ws, super::super::is_demo(app, ws));
    let connections = Connections {
        billing: snap.is_some(),
        cost: snap.as_ref().is_some_and(|s| {
            s.customers
                .iter()
                .any(|c| c.months.iter().any(|m| m.cost_micros > 0))
        }),
        contracts: crate::ontology::approved(&ws.db)?
            .is_some_and(|o| !o.pricing.contracts.is_empty()),
        usage_sdk: ws.db.audr_run_outcomes()?.0 > 0,
    };
    let money = MoneyFound {
        monthly_cents: checked.then_some(total),
        open_findings: rows
            .iter()
            .filter(|r| r.status == FindingStatus::Open)
            .count(),
        as_of: snap.as_ref().and_then(|s| super::rfc3339(s.synced_at)),
        period,
        not_checked,
        complete: meta.sync_complete,
    };
    Ok(Findings {
        rows,
        money,
        connections,
    })
}

pub(super) async fn list_core(
    app: &App,
    ws: &Ws,
    demo: bool,
    may_review: bool,
    may_sync: bool,
    query: &PageQuery,
) -> Result<FindingsPage, V1Error> {
    let Findings {
        rows,
        money,
        connections,
    } = collect(app, ws).await?;
    let listed = page(rows, |r| (Reverse(r.monthly_cents), r.id.clone()), query)?;
    let can_dismiss = !demo && may_review;
    let can_approve =
        can_dismiss && sqlite_writes(ws).is_ok() && app.gov.flag_on(Flag::Approvals, &ws.id).await;
    Ok(FindingsPage {
        data: listed.data,
        has_more: listed.has_more,
        next_cursor: listed.next_cursor,
        money_found: money,
        connections,
        can_approve,
        can_dismiss,
        can_sync: !demo && may_sync,
    })
}

pub(super) async fn money_core(app: &App, ws: &Ws) -> Result<MoneyFound, V1Error> {
    Ok(collect(app, ws).await?.money)
}

/// List the workspace's findings by signed monthly dollars, descending.
#[utoipa::path(get, path = "/v1/findings", tag = "see", params(PageQuery),
    responses((status = 200, body = FindingsPage), (status = 403, body = super::error::ErrorBody)),
    security(("api_key" = ["read"]), ("session" = [])))]
pub(super) async fn list(
    State(app): State<App>,
    c: Ctx<ReadScope>,
    Query(query): Query<PageQuery>,
) -> Out<FindingsPage> {
    use crate::keys::Scope;
    let permits = |scope| {
        c.who
            .scopes
            .as_ref()
            .is_some_and(|scopes| scopes.contains(&scope))
    };
    let (may_review, may_sync) = match c.who.role {
        Some(_) if c.ws.id == super::super::DEFAULT_WS && c.who.actor.kind == "session" => {
            (false, false)
        }
        Some(role) => (MONEY.has(role), EDITORS.has(role)),
        None if permits(Scope::SwitchWrite) || permits(Scope::Write) => {
            let maker = super::key_maker(&app, &c.ws, &c.who.actor.id).await?;
            (
                permits(Scope::SwitchWrite) && maker.permits(Scope::SwitchWrite),
                permits(Scope::Write) && maker.permits(Scope::Write),
            )
        }
        None => (false, false),
    };
    Ok(Json(
        list_core(&app, &c.ws, c.demo, may_review, may_sync, &query).await?,
    ))
}

/// Read one finding and the available evidence and invoice preview.
#[utoipa::path(get, path = "/v1/findings/{id}", tag = "see", params(("id" = String, Path)),
    responses((status = 200, body = Finding), (status = 403, body = super::error::ErrorBody),
        (status = 404, body = super::error::ErrorBody)), security(("api_key" = ["read"]), ("session" = [])))]
pub(super) async fn get(
    State(app): State<App>,
    c: Ctx<ReadScope>,
    Path(id): Path<String>,
) -> Out<Finding> {
    Ok(Json(collect(&app, &c.ws).await?.get(&id)?.clone()))
}

/// Remove a finding from the open monthly total. Requires a role that can propose switches.
#[utoipa::path(post, path = "/v1/findings/{id}/dismiss", tag = "act", params(("id" = String, Path)),
    responses((status = 200, body = Finding), (status = 403, body = super::error::ErrorBody),
        (status = 404, body = super::error::ErrorBody), (status = 409, body = super::error::ErrorBody)),
    security(("api_key" = ["switch:write"]), ("session" = [])))]
pub(super) async fn dismiss(
    State(app): State<App>,
    c: Ctx<SwitchScope>,
    Path(id): Path<String>,
) -> Out<Finding> {
    let findings = collect(&app, &c.ws).await?;
    authorize_review(&app, &c.ws, &c.who).await?;
    let row = store::dismiss(&c.ws.db, findings.get(&id)?)?;
    audit(
        &app,
        &c.ws,
        &c.who,
        "finding.dismissed",
        "finding",
        &id,
        json!({}),
    )
    .await;
    Ok(Json(row))
}

/// Approve the preview by creating a governed switch proposal, with no Stripe mutations.
#[utoipa::path(post, path = "/v1/findings/{id}/approve", tag = "act", params(("id" = String, Path)),
    request_body = ApproveIn,
    responses((status = 201, body = Approved), (status = 403, body = super::error::ErrorBody),
        (status = 404, body = super::error::ErrorBody), (status = 409, body = super::error::ErrorBody),
        (status = 501, body = super::error::ErrorBody)), security(("api_key" = ["switch:write"]), ("session" = [])))]
pub(super) async fn approve(
    State(app): State<App>,
    c: Ctx<SwitchScope>,
    Path(id): Path<String>,
    Json(input): Json<ApproveIn>,
) -> Result<(StatusCode, Json<Approved>), V1Error> {
    need_flag(&app, &c.ws, Flag::FindingsHome).await?;
    need_flag(&app, &c.ws, Flag::Approvals).await?;
    sqlite_writes(&c.ws)?;
    let mut finding = collect(&app, &c.ws).await?.get(&id)?.clone();
    if finding.status != FindingStatus::Open {
        return Err(V1Error::conflict(
            "This finding was already reviewed. Refresh to see its status",
        ));
    }
    let action = finding.action.as_ref().ok_or_else(|| {
        V1Error::not_ready(
            "This finding has no switch proposal to approve. Replay a pricing draft first",
        )
    })?;
    if action.version != input.version {
        return Err(V1Error::new(
            StatusCode::CONFLICT,
            Code::StaleProposal,
            "This invoice preview changed. Refresh the finding and review it again",
        ));
    }
    let req = act::ProposeIn {
        model: action.model_id.clone(),
        customers: vec![finding.customer_id.clone()],
    };
    let proposal = act::propose_for_finding(&app, &c.ws, &c.who, c.demo, req, &finding).await?;
    finding.status = FindingStatus::Approved;
    finding.switch_proposal_id = Some(proposal.id.clone());
    audit(
        &app,
        &c.ws,
        &c.who,
        "finding.approved",
        "finding",
        &id,
        json!({"proposal": proposal.id}),
    )
    .await;
    Ok((StatusCode::CREATED, Json(Approved { finding, proposal })))
}

/// Sum of open findings, in signed USD cents per month.
#[utoipa::path(get, path = "/v1/money-found", tag = "see",
    responses((status = 200, body = MoneyFound), (status = 403, body = super::error::ErrorBody)),
    security(("api_key" = ["read"]), ("session" = [])))]
pub(super) async fn money(State(app): State<App>, c: Ctx<ReadScope>) -> Out<MoneyFound> {
    Ok(Json(money_core(&app, &c.ws).await?))
}
