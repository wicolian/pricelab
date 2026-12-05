//! a workspace's own data: export it (T13) and delete it (T14: request, grace period,
//! hard delete, data key destroyed). plus the health check and process metrics.

use super::*;
use crate::platform::{audit::Actor, metrics, pg::TenantId};
use axum::Extension;

/// GET /api/workspace/export: everything this workspace holds, as one json file.
/// sealed secrets are not exported (they would be useless without the data key)
pub async fn export(State(app): State<App>, W(ws): W, caller: Option<Extension<gate::Caller>>, headers: HeaderMap) -> R<Value> {
    let actor = super::roles::require(&app, &ws, &headers, caller.as_ref().map(|c| &c.0))?;
    let (kv, costs, audr) = ws.db.export_rows()?;
    let kv: Vec<Value> = kv.into_iter().filter(|(k, _)| !credential_row(k)).map(|(k, v)| json!({"key": k, "value": serde_json::from_str::<Value>(&v).unwrap_or(Value::String(v))})).collect();
    let keys: Vec<Value> = app
        .keys
        .list(&crate::keys::WorkspaceId::new(ws.id.clone()))?
        .into_iter()
        .map(|k| json!({"id": k.id, "name": k.name, "prefix": k.prefix, "environment": k.environment.as_str(), "created_at": k.created_at, "revoked_at": k.revoked_at}))
        .collect();
    let members = app.gov.members(&ws.id).await?;
    let flags = app.gov.flags(Some(&ws.id)).await?;
    let audit = app.gov.audit(&ws.id).await?;
    let intact = crate::platform::audit::verify(&audit).is_ok();
    let counts = json!({"kv": kv.len(), "cost_events": costs.len(), "audr_records": audr.len(), "api_keys": keys.len(), "members": members.len(), "audit_log": audit.len()});
    app.gov
        .record(crate::platform::audit::Event {
            tenant: ws.id.clone(),
            actor,
            action: "workspace.exported".into(),
            target_type: "workspace".into(),
            target_id: crate::platform::handle(&ws.id),
            detail: counts.clone(),
        })
        .await?;
    Ok(Json(json!({
        "format": "pricelab.workspace-export.v1",
        "workspace": ws.id,
        "exported_at": chrono::Utc::now().timestamp(),
        "counts": counts,
        "kv": kv,
        "cost_events": costs,
        "audr_records": audr,
        "api_keys": keys,
        "members": members,
        "flags": flags.flags,
        "audit_log": {"intact": intact, "entries": audit},
        "not_exported": [
            "sealed secrets (Stripe, Metronome and llm keys): connect them again after an import",
            "credentials kept with the workspace data (the Stripe webhook signing secret, public invoice link tokens, the MCP token hash): they are made again when used",
        ],
    })))
}

/// kv rows that are credentials: whoever holds one can act for the workspace (sign Stripe events
/// for its webhook, open its public invoice links, check its MCP token), so an export leaves them out
fn credential_row(key: &str) -> bool {
    key == "share_webhook_secret" || key == "mcp_token_hash" || key.starts_with("inv_link_for:")
}

fn not_the_servers_own(ws: &Ws) -> Result<(), ApiError> {
    if ws.id == DEFAULT_WS {
        return Err(bad(StatusCode::CONFLICT, "The server's own workspace is removed with its database, not from here"));
    }
    Ok(())
}

/// GET /api/workspace/delete: is a delete pending, and when does it run
pub async fn delete_status(State(app): State<App>, W(ws): W) -> R<Value> {
    Ok(Json(json!({"workspace": ws.id, "deletion": app.gov.deletion(&ws.id).await?, "grace_secs": app.gov.delete_grace_secs})))
}

/// POST /api/workspace/delete: the owner asks; the hard delete runs after the grace period
pub async fn delete_request(State(app): State<App>, W(ws): W, caller: Option<Extension<gate::Caller>>, headers: HeaderMap) -> R<Value> {
    let actor = super::roles::require(&app, &ws, &headers, caller.as_ref().map(|c| &c.0))?;
    not_the_servers_own(&ws)?;
    let d = app.gov.request_delete(&ws.id, app.gov.delete_grace_secs, actor).await?;
    tracing::info!(target: "pricelab::delete", workspace = %crate::platform::handle(&ws.id), purge_after = d.purge_after, "workspace delete requested");
    Ok(Json(json!({"workspace": ws.id, "deletion": d})))
}

/// DELETE /api/workspace/delete: the owner changes their mind during the grace period
pub async fn delete_cancel(State(app): State<App>, W(ws): W, caller: Option<Extension<gate::Caller>>, headers: HeaderMap) -> R<Value> {
    let actor = super::roles::require(&app, &ws, &headers, caller.as_ref().map(|c| &c.0))?;
    not_the_servers_own(&ws)?;
    if !app.gov.cancel_delete(&ws.id, actor).await? {
        return Err(bad(StatusCode::NOT_FOUND, "No delete is pending for this workspace"));
    }
    Ok(Json(json!({"workspace": ws.id, "deletion": app.gov.deletion(&ws.id).await?})))
}

/// hard delete one workspace: its data, keys, members, flags, sign-in link and data key.
/// a job: it takes a tenant id and acts as the system, never as a request's caller
pub async fn purge_workspace(app: &App, tenant: &TenantId) -> anyhow::Result<()> {
    let id = tenant.as_str();
    if id == DEFAULT_WS {
        anyhow::bail!("the server's own workspace is never purged by the job");
    }
    let acct = app.accounts.get::<String>(&crate::oauth::session_key(id))?;
    {
        // retired first, as on disconnect: with the session gone in the same transaction and under
        // the lock a sign-in commits under, so no session, key or sealed restore brings the id back
        let _records = crate::oauth::records_lock();
        app.accounts.put_and_del(&super::closed_key(id), &chrono::Utc::now().timestamp(), &crate::oauth::session_key(id))?;
        app.workspaces.write().unwrap().remove(id);
    }
    super::remove_ws_store(app, id);
    app.keys.forget_workspace(&crate::keys::WorkspaceId::new(id))?;
    // the account's sign-in record goes only while it still points at this workspace
    if let Some(acct) = acct
        && app.accounts.get::<crate::oauth::Account>(&crate::oauth::key(&acct))?.is_some_and(|a| a.ws == id)
    {
        app.accounts.del(&crate::oauth::key(&acct))?;
    }
    app.gov.purge(id, Actor::system("purge")).await?;
    metrics::C.purged.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tracing::info!(target: "pricelab::delete", workspace = %crate::platform::handle(id), "workspace purged");
    Ok(())
}

/// every workspace whose grace period is over
pub async fn purge_due(app: &App) -> anyhow::Result<usize> {
    let due = app.gov.due_deletions(chrono::Utc::now().timestamp()).await?;
    let mut n = 0;
    for t in due {
        match TenantId::new(&t) {
            Ok(tenant) => match purge_workspace(app, &tenant).await {
                Ok(()) => n += 1,
                Err(e) => tracing::error!(target: "pricelab::delete", workspace = %crate::platform::handle(&t), "purge failed: {e:#}"),
            },
            Err(e) => tracing::error!(target: "pricelab::delete", "a delete request has no valid tenant id: {e:#}"),
        }
    }
    Ok(n)
}

/// GET /healthz: the process is up and its store answers
pub async fn healthz(State(app): State<App>) -> Response {
    let (up, why) = store_up(&app).await;
    let body = json!({"ok": up, "store": app.gov.kind(), "error": why});
    let status = if up { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(body)).into_response()
}

async fn store_up(app: &App) -> (bool, Option<&'static str>) {
    match app.gov.pg() {
        Some(pg) => match pg.ping().await {
            Ok(()) => (true, None),
            Err(e) => {
                tracing::error!(target: "pricelab::health", "postgres did not answer: {e:#}");
                (false, Some("postgres did not answer"))
            }
        },
        None => (true, None),
    }
}

/// GET /metrics: Prometheus text. counts only
pub async fn metrics_text(State(app): State<App>) -> Response {
    let (up, _) = store_up(&app).await;
    let loaded = app.workspaces.read().unwrap().len();
    let mut res = metrics::render(app.gov.kind(), loaded, up).into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; version=0.0.4"));
    res
}

/// counts every response by status class, for /metrics
pub async fn count(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let res = next.run(req).await;
    metrics::response(res.status().as_u16());
    res
}
