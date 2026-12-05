//! `Idempotency-Key` on every /v1 write.
//!
//! - same key, same method, path and body: the first answer again, with
//!   `Idempotent-Replayed: true`, and the handler does not run a second time.
//!   A replay of quote issuance returns `410 quote_expired` after the original expires;
//! - same key, anything different: `409 idempotency_key_reused`;
//! - same key while the first request still runs: `409 idempotency_in_progress`.
//!
//! keys are per workspace (two workspaces may use the same key), kept 24 hours.
//! answers that say the caller was not allowed (401, 403, 429) or that pricelab
//! failed (5xx) are not kept, so the same key can be tried again after a fix.
//! routes that move money ([`REQUIRED`]) refuse a write with no key.

use super::super::App;
use super::error::{Code, V1Error};
use axum::{
    body::{Body, to_bytes},
    extract::{FromRequestParts, MatchedPath, Path, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

pub const HEADER: &str = "idempotency-key";
pub const REPLAYED: &str = "idempotent-replayed";
/// how long a key is remembered
pub const KEEP_SECS: i64 = 24 * 3600;
const MAX_BODY: usize = 1024 * 1024;

/// writes that move money: an Idempotency-Key is required
pub const REQUIRED: [&str; 2] = ["/v1/switches/{id}/confirm", "/v1/paid-requests"];

fn table(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "create table if not exists v1_idempotency(
            scope text not null, key text not null, fingerprint text not null,
            status integer not null, content_type text, body blob, created integer not null,
            primary key(scope, key))",
    )
}

/// a stored row: fingerprint, http status (0 while running), content type, body
type Stored = (String, i64, Option<String>, Option<Vec<u8>>);

enum Slot {
    /// first time: run the handler
    Fresh,
    Replay(u16, Option<String>, Vec<u8>),
    Reused,
    Running,
}

fn claim(app: &App, scope: &str, key: &str, fp: &str, now: i64) -> rusqlite::Result<Slot> {
    let conn = app.accounts.conn();
    table(&conn)?;
    conn.execute("delete from v1_idempotency where created < ?1", params![now - KEEP_SECS])?;
    // a request that never finished (the server stopped mid-way) frees its key after 5 minutes
    conn.execute("delete from v1_idempotency where status = 0 and created < ?1", params![now - 300])?;
    let inserted = conn.execute(
        "insert or ignore into v1_idempotency(scope, key, fingerprint, status, created) values (?1, ?2, ?3, 0, ?4)",
        params![scope, key, fp, now],
    )?;
    if inserted == 1 {
        return Ok(Slot::Fresh);
    }
    let row: Option<Stored> = conn
        .query_row(
            "select fingerprint, status, content_type, body from v1_idempotency where scope = ?1 and key = ?2",
            params![scope, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(match row {
        None => Slot::Fresh,
        Some((f, _, _, _)) if f != fp => Slot::Reused,
        Some((_, 0, _, _)) => Slot::Running,
        Some((_, status, ct, body)) => Slot::Replay(status as u16, ct, body.unwrap_or_default()),
    })
}

fn keep(status: StatusCode) -> bool {
    status.is_success() || (status.is_client_error() && !matches!(status.as_u16(), 401 | 403 | 409 | 429))
}

pub async fn layer(State(app): State<App>, matched: Option<MatchedPath>, req: Request, next: Next) -> Response {
    let path = matched.as_ref().map(|m| m.as_str().to_string()).unwrap_or_default();
    if !path.starts_with("/v1/") || path == "/v1/openapi.json" {
        return next.run(req).await;
    }
    let write = matches!(*req.method(), Method::POST | Method::PUT | Method::DELETE | Method::PATCH)
        && !super::contract_calculation(&path);
    let key = if write {
        match req.headers().get(HEADER).map(|v| v.to_str().map(str::trim)) {
            None if REQUIRED.contains(&path.as_str()) => {
                return V1Error::new(StatusCode::BAD_REQUEST, Code::IdempotencyKeyRequired, "This request moves money: send an Idempotency-Key header (any unique string, for example a uuid)").into_response();
            }
            None => None,
            Some(Ok(k)) if !k.is_empty() && k.len() <= 255 => Some(k.to_string()),
            Some(_) => return V1Error::bad("Idempotency-Key is 1 to 255 printable characters").into_response(),
        }
    } else {
        None
    };
    let (mut parts, body) = req.into_parts();
    let authorized = match super::authorize(&app, &mut parts, &path, false).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(key) = key else {
        parts.extensions.insert(authorized);
        return next.run(Request::from_parts(parts, body)).await;
    };
    // kept keys live in a SQLite table: on postgres they would be one server's memory, so a retry
    // on another server would run the write twice. refused rather than half kept
    if app.gov.pg().is_some() {
        return V1Error::new(StatusCode::NOT_IMPLEMENTED, Code::Unavailable, "Idempotency-Key is kept in SQLite only today, and this server runs on Postgres. Send the write without it").into_response();
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY).await else {
        return V1Error::new(StatusCode::PAYLOAD_TOO_LARGE, Code::PayloadTooLarge, "The request body is over 1 MiB").into_response();
    };
    let current = match super::authorize(&app, &mut parts, &path, true).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    if !std::sync::Arc::ptr_eq(&authorized.ws, &current.ws) || authorized.who.id() != current.who.id() {
        return V1Error::not_found("The workspace connection changed. Try again").into_response();
    }
    let authorized = current;
    // Preserve the established namespace, including the self-host key-admin exception.
    let identity = if authorized.who.actor.kind == "session" {
        format!("session:{}", authorized.ws.id)
    } else {
        authorized.who.id()
    };
    let scope = format!("{}|{identity}", authorized.ws.id);
    let workspace = authorized.ws.id.clone();
    let mut h = Sha256::new();
    h.update(parts.method.as_str().as_bytes());
    h.update([0]);
    h.update(parts.uri.path().as_bytes());
    h.update([0]);
    h.update(&bytes);
    let fp = hex::encode(h.finalize());
    let now = chrono::Utc::now().timestamp();
    let slot = match claim(&app, &scope, &key, &fp, now) {
        Ok(s) => s,
        Err(e) => return V1Error::internal(e).into_response(),
    };
    // Recovery ends an in-flight confirmation even if its idempotency slot still says
    // running or holds the response from before the restart.
    if path == "/v1/switches/{id}/confirm" && matches!(slot, Slot::Running | Slot::Replay(..)) {
        if let Ok(Path(id)) = Path::<String>::from_request_parts(&mut parts, &app).await {
            match super::act::interrupted(&authorized.ws, &id) {
                Ok(true) => return V1Error::conflict("This switch was interrupted. Check Stripe, then make a new proposal").into_response(),
                Ok(false) => {}
                Err(error) => return error.into_response(),
            }
        }
    }
    match slot {
        Slot::Reused => {
            return V1Error::new(StatusCode::CONFLICT, Code::IdempotencyKeyReused, "This Idempotency-Key was already used for a different request. Use a new key for a new request").into_response();
        }
        Slot::Running => {
            return V1Error::new(StatusCode::CONFLICT, Code::IdempotencyInProgress, "A request with this Idempotency-Key is still running. Try again in a moment").into_response();
        }
        Slot::Replay(status, ct, body) => {
            tracing::info!(target: "pricelab::v1", path, "idempotent replay");
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            if path == "/v1/quotes" && status == StatusCode::CREATED {
                if let Err(error) = super::quotes::check_cached_expiry(&authorized.ws, &body) {
                    return error.into_response();
                }
            }
            let body = replay_body(&path, &workspace, &body);
            let mut res = Response::new(Body::from(body));
            *res.status_mut() = status;
            if let Some(ct) = ct.and_then(|c| HeaderValue::from_str(&c).ok()) {
                res.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            res.headers_mut().insert(REPLAYED, HeaderValue::from_static("true"));
            return res;
        }
        Slot::Fresh => {}
    }
    parts.extensions.insert(authorized);
    let res = next.run(Request::from_parts(parts, Body::from(bytes))).await;
    let status = res.status();
    let forget = || {
        let conn = app.accounts.conn();
        let _ = conn.execute("delete from v1_idempotency where scope = ?1 and key = ?2", params![scope, key]);
    };
    if !keep(status) {
        forget();
        return res;
    }
    let (rparts, rbody) = res.into_parts();
    let Ok(out) = to_bytes(rbody, 8 * MAX_BODY).await else {
        forget();
        return V1Error::internal("an answer over 8 MiB").into_response();
    };
    let ct = rparts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(str::to_string);
    {
        let conn = app.accounts.conn();
        if let Err(e) = conn.execute(
            "update v1_idempotency set status = ?3, content_type = ?4, body = ?5 where scope = ?1 and key = ?2",
            params![scope, key, status.as_u16() as i64, ct, replay_body(&path, &workspace, &out)],
        ) {
            tracing::error!(target: "pricelab::v1", "idempotency answer not kept: {e:#}");
        }
    }
    Response::from_parts(rparts, Body::from(out))
}

/// One-time values are returned only by the request that ran the handler.
fn replay_body(path: &str, workspace: &str, out: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(out) else { return out.to_vec() };
    let original = value.clone();
    if let Some(fields) = value.as_object_mut() {
        match path {
            "/v1/keys" => { fields.remove("key"); }
            "/v1/webhooks" => { fields.remove("secret"); }
            "/v1/switches" => { fields.remove("confirmation_id"); }
            _ => {}
        }
    }
    super::display_value(&mut value, workspace);
    if original == value { out.to_vec() } else { serde_json::to_vec(&value).unwrap_or_default() }
}
