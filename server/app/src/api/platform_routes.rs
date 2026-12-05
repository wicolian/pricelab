//! http for the governed platform: feature flags (read for everyone, change by
//! owner or admin, global by the server owner token) and the audit log.

use super::*;
use axum::Extension;
use crate::platform::{
    audit::Actor,
    flags::{Flag, FlagSet, Scope},
};

/// the request's workspace when it has one. no workspace is not an error here
pub struct MaybeW(pub Option<Arc<Ws>>);

impl FromRequestParts<App> for MaybeW {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        Ok(MaybeW(W::from_request_parts(parts, app).await.ok().map(|W(ws)| ws)))
    }
}

/// the shape in `contracts/flags.ts` (`FlagsResponse`)
pub fn flags_view(set: &FlagSet) -> Value {
    json!({
        "workspace": set.workspace,
        "flags": set.flags,
        "detail": set.detail,
        "known": Flag::ALL.iter().map(|f| json!({"flag": f, "description": f.describe()})).collect::<Vec<_>>(),
    })
}

/// GET /api/flags: read only, for the web app and the embed
pub async fn flags_get(State(app): State<App>, MaybeW(ws): MaybeW) -> R<Value> {
    let set = app.gov.flags(ws.as_ref().map(|w| w.id.as_str())).await?;
    Ok(Json(flags_view(&set)))
}

#[derive(Deserialize)]
pub struct FlagChange {
    on: bool,
    #[serde(default)]
    scope: Option<String>,
}

/// PUT /api/flags/{flag}
pub async fn flags_put(
    State(app): State<App>,
    MaybeW(ws): MaybeW,
    caller: Option<Extension<gate::Caller>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(body): Json<FlagChange>,
) -> R<Value> {
    let flag = Flag::parse(&name).ok_or_else(|| bad(StatusCode::NOT_FOUND, "No such flag"))?;
    let (scope, who) = match body.scope.as_deref().unwrap_or("workspace") {
        "global" => {
            owner(&headers)?;
            (Scope::Global, Actor::operator())
        }
        "workspace" => {
            let ws = ws.ok_or_else(|| bad(StatusCode::PRECONDITION_REQUIRED, "Connect a Stripe sandbox key to start"))?;
            let who = super::roles::require(&app, &ws, &headers, caller.as_ref().map(|c| &c.0))?;
            (Scope::Workspace(ws.id.clone()), who)
        }
        _ => return Err(bad(StatusCode::BAD_REQUEST, "scope is \"workspace\" or \"global\"")),
    };
    if body.on && flag.needs_sqlite() && app.gov.pg().is_some() {
        tracing::info!(target: "pricelab::flags", flag = flag.as_str(), "flag refused: its store is SQLite only and this server runs on postgres");
        return Err(bad(StatusCode::NOT_IMPLEMENTED, format!("{} keeps its data in SQLite tables, and this server runs on Postgres. It stays off here for now", flag.as_str())));
    }
    let set = app.gov.set_flag(flag, scope, body.on, who).await?;
    Ok(Json(flags_view(&set)))
}

fn member_view(m: &crate::platform::members::Member) -> Value {
    json!({
        "id": m.id, "kind": m.kind, "role": m.role, "name": m.name, "prefix": m.prefix,
        "created_at": m.created_at, "created_by": m.created_by, "revoked_at": m.revoked_at,
    })
}

/// GET /api/members: owner and admin
pub async fn members_list(State(app): State<App>, W(ws): W, caller: Option<Extension<gate::Caller>>, headers: HeaderMap) -> R<Value> {
    // same rule as the api key list: on the server's own workspace with an ingest token, only its holder
    super::roles::require(&app, &ws, &headers, caller.as_ref().map(|c| &c.0))?;
    let list = app.gov.members(&ws.id).await?;
    Ok(Json(json!({"members": list.iter().map(member_view).collect::<Vec<_>>()})))
}

#[derive(Deserialize)]
pub struct NewMember {
    role: String,
    #[serde(default)]
    name: Option<String>,
}

/// POST /api/members: invite someone with a role. the member token is shown once
pub async fn members_add(
    State(app): State<App>,
    W(ws): W,
    caller: Option<Extension<gate::Caller>>,
    headers: HeaderMap,
    Json(req): Json<NewMember>,
) -> R<Value> {
    use crate::platform::roles::Role;
    let caller = caller.map(|c| c.0);
    let who = super::roles::require(&app, &ws, &headers, caller.as_ref())?;
    let role = Role::parse(req.role.trim()).ok_or_else(|| bad(StatusCode::BAD_REQUEST, "role is owner, admin, finance, developer or viewer"))?;
    let mine = caller.as_ref().and_then(|c| c.role).unwrap_or(Role::Owner);
    if !mine.may_grant(role) {
        return Err(bad(StatusCode::FORBIDDEN, format!("A {} cannot invite a {}", mine.as_str(), role.as_str())));
    }
    let name = req.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("member");
    if name.chars().count() > 60 {
        return Err(bad(StatusCode::BAD_REQUEST, "Name a member in 60 characters or fewer"));
    }
    let (token, m) = app.gov.add_member(&ws.id, role, name, who).await?;
    tracing::info!(target: "pricelab::roles", member = %m.id, workspace = %crate::platform::handle(&ws.id), role = role.as_str(), "member invited");
    let mut view = member_view(&m);
    view["token"] = json!(token);
    view["shown_once"] = json!(true);
    Ok(Json(view))
}

/// DELETE /api/members/{id}
pub async fn members_revoke(
    State(app): State<App>,
    W(ws): W,
    caller: Option<Extension<gate::Caller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> R<Value> {
    let who = super::roles::require(&app, &ws, &headers, caller.as_ref().map(|c| &c.0))?;
    if !app.gov.revoke_member(&ws.id, &id, who).await? {
        return Err(bad(StatusCode::NOT_FOUND, "No such member"));
    }
    Ok(Json(json!({"ok": true})))
}

/// GET /api/audit: this workspace's audit log, newest first, and whether its hash chain holds
pub async fn audit_get(State(app): State<App>, W(ws): W, caller: Option<Extension<gate::Caller>>, headers: HeaderMap) -> R<Value> {
    super::roles::require(&app, &ws, &headers, caller.as_ref().map(|c| &c.0))?;
    let rows = app.gov.audit(&ws.id).await?;
    let check = crate::platform::audit::verify(&rows);
    let count = rows.len();
    let newest: Vec<_> = rows.into_iter().rev().take(500).map(|mut row| {
        row.tenant = crate::platform::handle(&ws.id);
        row.actor = super::v1::display_actor(&row.actor, &ws.id);
        if row.target_id == ws.id {
            row.target_id = row.tenant.clone();
        }
        if row.action == "webhook.created" {
            if let Some(url) = row.detail.as_object_mut().and_then(|d| d.remove("url")) {
                row.detail["host"] = json!(url.as_str().and_then(|u| reqwest::Url::parse(u).ok()).and_then(|u| u.host_str().map(str::to_string)));
            }
        }
        super::v1::display_value(&mut row.detail, &ws.id);
        row
    }).collect();
    Ok(Json(json!({"intact": check.is_ok(), "break": check.err(), "count": count, "entries": newest})))
}
