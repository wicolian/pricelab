//! http api. every request belongs to a workspace: the one from the server's
//! own .env, or one a visitor made by pasting sandbox keys into the connect
//! sheet. visitor keys live only in this process's memory, never on disk.

use crate::{
    alert, crash, demopay, emails, invoice, local, reset,
    config::Config,
    context::{self, Context},
    db::{CostEvent, Db},
    margin::{self, Analysis},
    metronome::Metronome,
    pricing::{self, Proposals},
    replay::{self, Replay},
    finance, guard, mcp, oauth, outcome, seed,
    stripe::{Form, Stripe},
    vault::Vault,
    switch,
    sync::{self, Snapshot},
};
use axum::{
    body::Bytes,
    extract::{FromRequestParts, Query, State},
    http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode},
    extract::Path,
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    Json, Router,
};
use pricelab_core::connector::{BillingSource, CostSources, UsageBilling};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};

pub const DEFAULT_WS: &str = "default";
const COOKIE: &str = "pl_ws";
/// at most this many visitor workspaces at once, so a flood cannot fill memory
pub const MAX_VISITOR_WS: usize = 100;
/// a visitor workspace with no request for this long is dropped, keys and all
pub const VISITOR_IDLE_SECS: i64 = 6 * 3600;

#[derive(Default, Clone, Serialize)]
pub struct SeedState {
    pub status: String,
    pub lines: Vec<String>,
    pub started_at: i64,
}

pub struct Ws {
    pub id: String,
    pub cfg: Config,
    pub st: Stripe,
    pub db: Db,
    pub metronome: Option<Metronome>,
    /// where sync reads customers, plans, invoices and usage from: stripe unless set up otherwise
    pub billing: Arc<dyn BillingSource>,
    /// the usage billing system the data sources report reads (metronome when a key is set)
    pub usage: Option<Arc<dyn UsageBilling>>,
    /// the cost sources this workspace reads besides the built-in providers, its own only
    pub cost_sources: CostSources,
    pub replay: replay::Shared,
    pub switch: switch::Shared,
    pub crash: crash::Shared,
    pub syncing: tokio::sync::Mutex<()>,
    pub seeding: Mutex<SeedState>,
    pub account: Value,
    /// keys came from the connect sheet, not from .env
    pub visitor: bool,
    /// unix time of the last request, for dropping idle visitor workspaces
    pub last_seen: std::sync::atomic::AtomicI64,
    /// the public demo's start-up step ("margin", "pricing", "replay"), empty when ready
    pub warm: Mutex<String>,
    /// the last warm-up problem in a few words, so a broken demo says why
    pub warm_error: Mutex<String>,
    /// signed in with Stripe: the connected account and which app it granted
    pub link: Option<(String, oauth::AppKind)>,
}

#[derive(Clone)]
pub struct App {
    pub base: Config,
    pub workspaces: Arc<RwLock<HashMap<String, Arc<Ws>>>>,
    /// where pricelab bills its own usage: the server's stripe account if it has one
    pub billing: Option<(Stripe, Db)>,
    /// server-level records: stripe and slack connections (tokens sealed) and sessions
    pub accounts: Db,
    pub vault: Option<Arc<Vault>>,
    pub oauth: oauth::Setup,
    pub slack: finance::Setup,
    /// the public demo's checkout limits (per address, open at once)
    pub demo_limits: Arc<demopay::Limits>,
    /// workspace api keys (off without PRICELAB_KEY_PEPPER)
    pub keys: Arc<crate::keys::Keyring>,
    /// the legacy PRICELAB_INGEST_TOKEN, read once at start. it reaches the server's own workspace only
    pub ingest_token: Option<String>,
    /// audit log and feature flags
    pub gov: crate::platform::Gov,
}

impl App {
    fn get(&self, id: &str) -> Option<Arc<Ws>> {
        self.workspaces.read().unwrap().get(id).cloned()
    }
    /// a workspace named by its id (links and Stripe objects made before handles) or its handle.
    /// a workspace another server closed is not found (a failed check too: Stripe sends again)
    pub fn ws_by_ref(&self, r: &str) -> Option<Arc<Ws>> {
        let found = self.get(r).or_else(|| {
            r.starts_with("wsh_").then(|| self.workspaces.read().unwrap().values().find(|w| crate::platform::handle(&w.id) == r).cloned()).flatten()
        });
        found.and_then(|w| served(self, &w.id).ok().flatten())
    }

    fn billing_for(&self, ws: &Ws) -> (Stripe, Db) {
        match &self.billing {
            Some((st, db)) => (st.clone().owned_by(&ws.id), db.clone()),
            None => (ws.st.clone(), ws.db.clone()),
        }
    }
}

pub async fn make_ws(
    id: &str,
    cfg: Config,
    db: Db,
    visitor: bool,
) -> anyhow::Result<Ws> {
    let key = cfg.stripe_key.clone().ok_or_else(|| anyhow::anyhow!("No Stripe key"))?;
    // a live account only gets a client through a licence that covers it
    let st = match &cfg.live_account {
        Some(acct) => {
            let lic = cfg.licence.as_ref().ok_or_else(|| anyhow::anyhow!("{}", crate::licence::LicenceError::Missing))?;
            Stripe::live(key, acct, lic)?
        }
        None => Stripe::new(key, cfg.stripe_account.clone())?,
    }
    .owned_by(id);
    let st = if cfg.oauth_app.as_deref() == Some("reader") { st.read_only() } else { st };
    let account = st.why("Connect: check the key and read the account").get("/v1/account", &Form::new()).await?;
    if let Some(acct) = &cfg.live_account {
        if account["id"].as_str() != Some(acct.as_str()) {
            anyhow::bail!("Stripe returned another account than the one that signed in");
        }
    }
    let st = st.for_account(account["id"].as_str().unwrap_or(""));
    let link = match (&cfg.oauth_app, account["id"].as_str()) {
        (Some(app), Some(acct)) => oauth::AppKind::parse(app).map(|k| (acct.to_string(), k)),
        _ => None,
    };
    let metronome = cfg.metronome_key.clone().map(|k| Metronome::new(k).owned_by(id));
    // sync only reads, so the billing source gets a read-only client
    let billing: Arc<dyn BillingSource> = Arc::new(sync::stripe_billing(&st.clone().read_only(), &cfg));
    let usage = metronome.clone().map(|m| Arc::new(m) as Arc<dyn UsageBilling>);
    let cost_sources = crate::sources::workspace_sources(id, &cfg);
    Ok(Ws {
        id: id.to_string(),
        cfg,
        st,
        db,
        metronome,
        billing,
        usage,
        cost_sources,
        replay: Arc::new(Mutex::new(Replay::default())),
        switch: Arc::new(Mutex::new(switch::Run::default())),
        crash: Arc::new(Mutex::new(crash::Run::default())),
        syncing: Default::default(),
        seeding: Default::default(),
        account,
        visitor,
        last_seen: std::sync::atomic::AtomicI64::new(chrono::Utc::now().timestamp()),
        warm: Default::default(),
        warm_error: Default::default(),
        link,
    })
}

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = match self.0 {
            StatusCode::PRECONDITION_REQUIRED => "not_connected",
            StatusCode::UPGRADE_REQUIRED => "needs_write",
            StatusCode::PAYMENT_REQUIRED => "needs_card",
            _ => "error",
        };
        (self.0, Json(json!({"error": self.1, "code": code}))).into_response()
    }
}
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!("{e:#}");
        ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}"))
    }
}
fn bad(code: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(code, msg.into())
}
type R<T> = Result<Json<T>, ApiError>;

/// the workspace cookie, only when it holds a workspace id as the server makes them. any other
/// value is no workspace cookie at all, so it never reaches a lookup, a restore or a file path
fn cookie_ws(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k == COOKIE && is_ws_id(v)).then(|| v.to_string())
    })
}

/// a visitor or signed-in workspace id as the server makes them: a uuid in its canonical form
/// (lowercase, hyphenated, 36 characters). only such an id ever names a file on disk
fn is_ws_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id)
}

/// a workspace from this server's memory, unless it was closed (a disconnect or a purge), maybe
/// by another server. on postgres every server shares the closed record, so it is read before
/// each use: a workspace closed on one server is never served by another. a read that fails
/// answers 503 and removes nothing
fn served(app: &App, id: &str) -> Result<Option<Arc<Ws>>, ApiError> {
    let Some(ws) = app.get(id) else { return Ok(None) };
    if id == DEFAULT_WS || app.accounts.postgres().is_none() {
        // one server: the closing server removed it from this same memory
        return Ok(Some(ws));
    }
    match is_closed(app, id) {
        Ok(false) => Ok(Some(ws)),
        Ok(true) => {
            forget_closed(app, id);
            Ok(None)
        }
        Err(e) => {
            tracing::error!(workspace = %crate::platform::handle(id), "closed record read failed: {e:#}");
            Err(bad(StatusCode::SERVICE_UNAVAILABLE, "Could not check this workspace. Try again"))
        }
    }
}

/// drop a workspace that another server closed from this server's memory, and remove the rows
/// this server may have written for it since
fn forget_closed(app: &App, id: &str) {
    if app.workspaces.write().unwrap().remove(id).is_some() {
        tracing::info!(workspace = %crate::platform::handle(id), "workspace closed on another server: dropped here");
        remove_ws_store(app, id);
    }
}

/// every server, on postgres: drop the loaded workspaces another server closed, so no job of
/// this server writes for them again (the purge loop runs it)
pub fn drop_closed(app: &App) {
    if app.accounts.postgres().is_none() {
        return;
    }
    let ids: Vec<String> = app.workspaces.read().unwrap().keys().filter(|id| id.as_str() != DEFAULT_WS).cloned().collect();
    for id in ids {
        match is_closed(app, &id) {
            Ok(true) => forget_closed(app, &id),
            Ok(false) => {}
            Err(e) => tracing::warn!(workspace = %crate::platform::handle(&id), "closed record read failed: {e:#}"),
        }
    }
}

/// the workspace for this request
pub struct W(pub Arc<Ws>);

impl FromRequestParts<App> for W {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        no_api_key(app, &parts.headers)?;
        // an invited member acts in the workspace of its member record, never one the request names
        if let Some(id) = parts.extensions.get::<gate::Caller>().filter(|c| c.member).and_then(|c| c.workspace.clone()) {
            let ws = match served(app, &id)? {
                Some(ws) => Some(ws),
                None if id != DEFAULT_WS => restore_session(app, &id).await,
                None => None,
            };
            return ws.map(W).ok_or_else(|| bad(StatusCode::PRECONDITION_REQUIRED, "This workspace is not connected right now. Ask its owner to sign in again"));
        }
        if let Some(id) = cookie_ws(&parts.headers) {
            let ws = match served(app, &id)? {
                Some(ws) => Some(ws),
                None => restore_session(app, &id).await,
            };
            if let Some(ws) = &ws {
                ws.last_seen.store(chrono::Utc::now().timestamp(), std::sync::atomic::Ordering::Relaxed);
            }
            return ws.map(W).ok_or_else(|| {
                bad(StatusCode::PRECONDITION_REQUIRED, "Your session ended (the server restarted). Connect your sandbox again")
            });
        }
        app.get(DEFAULT_WS).map(W).ok_or_else(|| {
            bad(StatusCode::PRECONDITION_REQUIRED, "Connect a Stripe sandbox key to start")
        })
    }
}

/// how a request to a key-aware route proved who it is
pub enum Via {
    /// a workspace api key: the workspace came from the key
    Key,
    /// the legacy PRICELAB_INGEST_TOKEN: the server's own workspace, nothing else
    Legacy,
    /// no credential the server knows: the browser's workspace (cookie) or the server's own,
    /// with the same checks as before workspace keys existed
    Session,
}

/// the scope a route needs from an api key
pub trait NeedScope {
    const SCOPE: crate::keys::Scope;
}
/// send cost
pub struct Ingest;
/// read the harness rule, ask before a call
pub struct Policy;
/// read the pricing ontology
pub struct OntologyRead;
/// read margin and data source coverage
pub struct Reads;
impl NeedScope for Ingest {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::IngestWrite;
}
impl NeedScope for Policy {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::PolicyRead;
}
impl NeedScope for OntologyRead {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::OntologyRead;
}
impl NeedScope for Reads {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::Read;
}

/// the workspace for a route an app or the sdk calls, and how the caller got there.
/// with an api key the workspace comes from the key, never from the request
pub struct Access<S> {
    pub ws: Arc<Ws>,
    pub via: Via,
    _scope: std::marker::PhantomData<S>,
}

fn refusal(code: StatusCode, err: &str, msg: impl Into<String>) -> Response {
    (code, Json(json!({"error": msg.into(), "code": err}))).into_response()
}

/// the Authorization header as a request sent it: none, exactly one field the server can read,
/// or something it cannot read with certainty (two or more fields, or bytes that are not text)
enum AuthHeader<'a> {
    Absent,
    One(&'a str),
    Unreadable,
}

fn auth_header(headers: &HeaderMap) -> AuthHeader<'_> {
    let mut all = headers.get_all(header::AUTHORIZATION).iter();
    let Some(first) = all.next() else { return AuthHeader::Absent };
    if all.next().is_some() {
        return AuthHeader::Unreadable;
    }
    first.to_str().map_or(AuthHeader::Unreadable, AuthHeader::One)
}

/// the token of an `Authorization: Bearer` field. the scheme is matched in any letter case
/// (rfc 9110) and the space around the token is dropped; any other scheme is no bearer
fn bearer_token(v: &str) -> Option<&str> {
    let v = v.trim();
    let (scheme, token) = v.split_once(|c: char| c.is_ascii_whitespace()).unwrap_or((v, ""));
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// the legacy ingest token, compared as before workspace keys existed: `Bearer <token>` with the
/// token byte for byte (no trimming), so a token that worked then works now. only the scheme's
/// letter case is free
fn is_legacy_field(token: &str, v: &str) -> bool {
    let (v, t) = (v.as_bytes(), token.as_bytes());
    v.len() == t.len() + 7 && v[..6].eq_ignore_ascii_case(b"bearer") && v[6] == b' ' && same_secret(&v[7..], t)
}

/// what a request's credential is. the one classifier for scoped auth, key management and the
/// browser routes, so a credential is never read one way on one route and another way on the next
enum Cred<'a> {
    /// no Authorization header, or a scheme other than bearer
    None,
    /// an Authorization header the server cannot read with certainty: refused before any workspace is picked
    Malformed,
    /// the legacy PRICELAB_INGEST_TOKEN (checked first and verbatim, so a token that starts with pl_ stays legacy)
    Legacy,
    /// a bearer shaped like a workspace api key (pl_live_ / pl_test_, any case): always read as a key
    Key(&'a str),
    /// some other bearer: the routes decide, as before keys existed
    Other,
}

fn credential<'a>(app: &App, headers: &'a HeaderMap) -> Cred<'a> {
    let v = match auth_header(headers) {
        AuthHeader::Absent => return Cred::None,
        AuthHeader::Unreadable => return Cred::Malformed,
        AuthHeader::One(v) => v,
    };
    if app.ingest_token.as_deref().is_some_and(|t| is_legacy_field(t, v)) {
        return Cred::Legacy;
    }
    let Some(token) = bearer_token(v) else { return Cred::None };
    if crate::keys::looks_like_key(token) {
        return Cred::Key(token);
    }
    Cred::Other
}

fn malformed_auth() -> ApiError {
    bad(StatusCode::BAD_REQUEST, "The Authorization header could not be read. Send exactly one, as text: Authorization: Bearer <token>")
}

/// equal strings, compared in time that does not depend on where they differ
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// the browser routes (session cookie or the server's own workspace) take no api key: a key
/// opens only the routes its scopes name. the legacy token and other bearers pass, as before
fn no_api_key(app: &App, headers: &HeaderMap) -> Result<(), ApiError> {
    let cred = credential(app, headers);
    if let Cred::Malformed = cred {
        tracing::info!(target: "pricelab::keys", "unreadable Authorization header refused");
        return Err(malformed_auth());
    }
    if let Cred::Key(key) = cred {
        tracing::info!(target: "pricelab::keys", key = %crate::keys::shown_prefix(key), "api key refused on a browser route");
        return Err(bad(StatusCode::FORBIDDEN, "An api key cannot be used on this route. It works on the routes its scopes name (ingest, harness, ontology and reads); this one needs the pricelab app"));
    }
    Ok(())
}

/// a workspace the request itself names: the x-pricelab-workspace header, else the browser cookie
fn named_ws(headers: &HeaderMap) -> Option<String> {
    let h = headers.get("x-pricelab-workspace").and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty());
    h.map(str::to_string).or_else(|| cookie_ws(headers))
}

/// the Stripe account a workspace runs on now, as Stripe answered when it was opened
fn ws_account(ws: &Ws) -> &str {
    ws.account["id"].as_str().unwrap_or("")
}

fn keys_off() -> Response {
    refusal(StatusCode::SERVICE_UNAVAILABLE, "keys_off", "Api keys are off on this server. Set PRICELAB_KEY_PEPPER (32 or more random characters) and restart")
}

/// what a workspace runs on now: a live Stripe client is live, everything else is test
fn ws_env(ws: &Ws) -> crate::keys::Environment {
    if ws.st.is_live() { crate::keys::Environment::Live } else { crate::keys::Environment::Test }
}

impl<S: NeedScope + Send + Sync> FromRequestParts<App> for Access<S> {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        let wrap = |ws, via| Access { ws, via, _scope: std::marker::PhantomData };
        // the legacy token is checked first, so a self-hoster whose token happens to start
        // with pl_ keeps working
        let cred = credential(app, &parts.headers);
        if let Cred::Malformed = cred {
            tracing::info!(target: "pricelab::keys", "unreadable Authorization header refused");
            return Err(malformed_auth().into_response());
        }
        if let Cred::Legacy = cred {
            if named_ws(&parts.headers).is_some_and(|n| n != DEFAULT_WS) {
                return Err(refusal(StatusCode::NOT_FOUND, "not_found", "No such workspace"));
            }
            let ws = app.get(DEFAULT_WS).ok_or_else(|| {
                bad(StatusCode::PRECONDITION_REQUIRED, "Connect a Stripe sandbox key to start").into_response()
            })?;
            return Ok(wrap(ws, Via::Legacy));
        }
        if let Cred::Key(key) = cred {
            let (ws, _) = key_access(app, &parts.headers, key, S::SCOPE).await?;
            if let Some(slot) = parts.extensions.get::<gate::KeyWs>() {
                let _ = slot.0.set(ws.id.clone());
            }
            return Ok(wrap(ws, Via::Key));
        }
        let W(ws) = W::from_request_parts(parts, app).await.map_err(IntoResponse::into_response)?;
        Ok(wrap(ws, Via::Session))
    }
}

/// a request with a pricelab api key: refused unless the key is known, live, for this
/// workspace, in its environment and carries the scope. logs show the 12-character prefix only
async fn key_access(app: &App, headers: &HeaderMap, key: &str, scope: crate::keys::Scope) -> Result<(Arc<Ws>, crate::keys::KeyRecord), Response> {
    let (ws, rec) = check_key_access(app, headers, key, scope).await?;
    let prefix = crate::keys::shown_prefix(key);
    let class = if scope == crate::keys::Scope::IngestWrite { crate::platform::limits::Class::Ingest } else { crate::platform::limits::Class::Reads };
    if let Err(wait) = app.gov.limits.take(&rec.id, class, std::time::Instant::now()) {
        tracing::info!(target: "pricelab::keys", key = %prefix, wait, "api key rate limited");
        let mut res = refusal(StatusCode::TOO_MANY_REQUESTS, "rate_limited", format!("Too many requests for this key. Try again in {wait} s"));
        res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait));
        return Err(res);
    }
    let now = chrono::Utc::now().timestamp();
    ws.last_seen.store(now, std::sync::atomic::Ordering::Relaxed);
    app.keys.touch(&rec, now);
    tracing::debug!(target: "pricelab::keys", key = %prefix, workspace = %crate::platform::handle(&ws.id), scope = scope.as_str(), "api key accepted");
    Ok((ws, rec))
}

/// the key checks without the rate limit or a touch, also used to check a key again before a switch runs
async fn check_key_access(app: &App, headers: &HeaderMap, key: &str, scope: crate::keys::Scope) -> Result<(Arc<Ws>, crate::keys::KeyRecord), Response> {
    use crate::keys::{Refusal, bound, identify, permit, shown_prefix};
    let prefix = shown_prefix(key);
    if !app.keys.enabled() {
        tracing::info!(target: "pricelab::keys", key = %prefix, "api key refused: keys are off");
        return Err(keys_off());
    }
    let refuse = |r: Refusal| {
        tracing::info!(target: "pricelab::keys", key = %prefix, code = r.code(), "api key refused");
        refusal(StatusCode::from_u16(r.status()).unwrap_or(StatusCode::FORBIDDEN), r.code(), r.message())
    };
    let lookup = || -> Result<Option<crate::keys::KeyRecord>, Response> {
        if crate::keys::parse_key(key).is_none() {
            return Ok(None);
        }
        app.keys.find(key).map_err(|e| {
            tracing::error!(target: "pricelab::keys", key = %prefix, "api key lookup failed: {e:#}");
            refusal(StatusCode::INTERNAL_SERVER_ERROR, "error", "Could not check the api key")
        })
    };
    let named = named_ws(headers);
    let found = lookup()?;
    let id = identify(found.as_ref(), named.as_deref()).map_err(refuse)?.workspace.clone();
    let ws = match served(app, id.as_str()).map_err(IntoResponse::into_response)? {
        Some(ws) => Some(ws),
        None if id.as_str() != DEFAULT_WS => restore_session(app, id.as_str()).await,
        None => None,
    };
    let Some(ws) = ws else {
        tracing::info!(target: "pricelab::keys", key = %prefix, "api key refused: its workspace is gone");
        return Err(refusal(StatusCode::UNAUTHORIZED, "invalid_key", "This key's workspace is gone. Create a new key"));
    };
    // read the key again now the workspace is loaded: a revoke (or a close) that landed while
    // the workspace was being restored must win over the record read before it
    let again = lookup()?;
    let rec = identify(again.as_ref(), named.as_deref()).map_err(refuse)?;
    if rec.workspace != id {
        return Err(refuse(Refusal::UnknownKey));
    }
    bound(rec, ws_account(&ws), app.ingest_token.is_some()).map_err(refuse)?;
    permit(rec, scope, ws_env(&ws)).map_err(refuse)?;
    Ok((ws, rec.clone()))
}

pub fn router(app: App) -> Router {
    router_with_embed(app, v1::embed::Signing::from_env())
}

fn router_with_embed(app: App, signing: Option<Arc<v1::embed::Signing>>) -> Router {
    let mut workspaces = app.workspaces.write().unwrap();
    workspaces.retain(|_, ws| match v1::act::recover(&ws.db) {
        Ok(()) => true,
        Err(error) => {
            tracing::error!("could not recover switch proposals: {}", error.message);
            false
        }
    });
    drop(workspaces);
    table()
        .router
        // inside the gate: an Idempotency-Key is kept per workspace, after the caller is known
        .route_layer(axum::middleware::from_fn_with_state(app.clone(), v1::embed::versioned_layer))
        .route_layer(axum::middleware::from_fn_with_state(app.clone(), gate::gate))
        .layer(axum::middleware::from_fn(workspace_routes::count))
        .layer(axum::middleware::from_fn_with_state(
            (app.clone(), signing), v1::embed::boundary,
        ))
        // outside everything: every /v1 refusal leaves in the /v1 error shape
        .layer(axum::middleware::from_fn(v1::error::normalize))
        .with_state(app)
}

/// every route with the rule that guards it (PRD 06 roles). `Routes` will not add a
/// route without a rule, and `gate` refuses any request whose route has none
pub fn table() -> gate::Routes {
    use crate::platform::roles::{ADMINS, EDITORS, EVERYONE, KEY_ADMINS, MONEY, OWNER, Rule::*};
    let api = gate::Routes::new()
        .get("/api/state", state, Public("what the app shows before a workspace exists"))
        .get("/healthz", workspace_routes::healthz, Public("health check for the load balancer"))
        .get("/metrics", workspace_routes::metrics_text, Public("process counters, no workspace data"))
        .get("/api/workspace/export", workspace_routes::export, Roles(MONEY))
        .get("/api/workspace/delete", workspace_routes::delete_status, Roles(ADMINS))
        .post("/api/workspace/delete", workspace_routes::delete_request, Roles(OWNER))
        .delete("/api/workspace/delete", workspace_routes::delete_cancel, Roles(OWNER))
        .get("/api/local-prices", local_prices, Roles(EVERYONE))
        .get("/api/owner/demo", owner_demo, Public("server owner token"))
        .post("/api/owner/demo/reset", owner_reset, Public("server owner token"))
        .get("/api/alert", alert_status, Roles(EVERYONE))
        .post("/api/alert", alert_save, Roles(EDITORS))
        .delete("/api/alert", alert_remove, Roles(EDITORS))
        .post("/api/alert/test", alert_test, Roles(EDITORS))
        .get("/api/mcp", mcp_status, Roles(EVERYONE))
        .post("/api/mcp/token", mcp_new_token, Roles(KEY_ADMINS))
        .post("/mcp", mcp_post, Public("mcp token or the public demo"))
        .get("/mcp", mcp_no_stream, Public("no stream"))
        .delete("/mcp", mcp_no_stream, Public("no stream"))
        .post("/mcp/{token}", mcp_post_path, Public("mcp token in the path"))
        .get("/mcp/{token}", mcp_no_stream, Public("no stream"))
        .delete("/mcp/{token}", mcp_no_stream, Public("no stream"))
        .post("/api/connect", connect, Public("makes a new workspace from pasted sandbox keys"))
        .post("/api/disconnect", disconnect, Public("forgets the browser's own workspace"))
        .get("/api/workspace", workspace, Roles(EVERYONE))
        .post("/api/unit-costs", set_unit_costs, Roles(EDITORS))
        .get("/api/target-margin", get_target_margin, Roles(EVERYONE))
        .post("/api/target-margin", set_target_margin, Roles(EDITORS))
        .get("/api/seed", seed_status, Roles(EVERYONE))
        .post("/api/seed", start_seed, Roles(EDITORS))
        .post("/api/sync", sync_now, Roles(EDITORS))
        .get("/api/analysis", analysis, Scoped(EVERYONE))
        .get("/api/levers", levers_get, Roles(EVERYONE))
        .get("/api/proposals", get_proposals, Roles(EVERYONE))
        .post("/api/proposals", make_proposals, Roles(EDITORS))
        .post("/api/proposals/stream", stream_proposals, Roles(EDITORS))
        .post("/api/emails/stream", stream_emails, RolesAndDemo(EDITORS))
        .get("/api/context", get_context, Roles(EVERYONE))
        .put("/api/context", save_context, Roles(EDITORS))
        .post("/api/context/read", read_context, Roles(EDITORS))
        .get("/demo/{slug}/pricing", demo_page, Public("a public demo page"))
        .get("/api/replay", get_replay, Roles(EVERYONE))
        .post("/api/replay", start_replay, Roles(MONEY))
        .get("/api/switch", get_switch, Roles(EVERYONE))
        .post("/api/switch", start_switch, Roles(MONEY))
        .get("/api/switch/plan", switch_plan, Roles(EVERYONE))
        .get("/api/crash", get_crash, Roles(EVERYONE))
        .post("/api/crash", start_crash, RolesAndDemo(EDITORS))
        .get("/api/invoices", invoice_list, Roles(EVERYONE))
        .get("/api/invoices/{customer}", invoice_get, Roles(EVERYONE))
        .post("/api/invoices/{customer}/link", invoice_link, RolesAndDemo(MONEY))
        .post("/api/invoices/{customer}/credit", invoice_credit, Roles(MONEY))
        .get("/api/i/{token}", public_invoice, Public("invoice link token in the path"))
        .post("/api/i/{token}/ask", public_ask, Public("invoice link token in the path"))
        .get("/api/guardrails", guardrails, Roles(EVERYONE))
        .post("/api/guardrails/try", guardrails_try, Roles(EVERYONE))
        .get("/api/bill", bill, Roles(EVERYONE))
        .post("/api/bill/setup", bill_setup, Roles(OWNER))
        .post("/api/bill/confirm", bill_confirm, RolesAndDemo(OWNER))
        .post("/api/bill/report", bill_report, Roles(OWNER))
        .post("/api/bill/close-month", bill_close_month, Roles(OWNER))
        .post("/api/bill/portal", bill_portal, Roles(OWNER))
        .post("/api/bill/demo", demo_pay_start, RolesAndDemo(OWNER))
        .get("/api/bill/demo/{visit}", demo_pay_status, Roles(EVERYONE))
        .get("/api/auth", auth_status, Public("sign-in state"))
        .get("/auth/stripe/start", stripe_start, Public("sign-in flow"))
        .get("/auth/stripe/callback", stripe_callback, Public("sign-in flow, state checked"))
        .get("/api/pricing", public_pricing, Public("pricelab's own public prices"))
        .get("/api/finance", finance_get, Roles(EVERYONE))
        .delete("/api/finance", finance_disconnect, Roles(ADMINS))
        .get("/api/finance/channels", finance_channels, Roles(EVERYONE))
        .post("/api/finance/channels", finance_pick, RolesAndDemo(EDITORS))
        .post("/api/finance/read", finance_read, Roles(EDITORS))
        .post("/api/finance/example", finance_example, Roles(EVERYONE))
        .put("/api/finance/notes", finance_save, Roles(EDITORS))
        .get("/auth/slack/start", slack_start, RolesAndDemo(ADMINS))
        .get("/auth/slack/callback", slack_callback, Public("sign-in flow, state checked"))
        .get("/api/metronome", metronome_ledger, Roles(EVERYONE))
        .get("/api/activity", activity, Roles(EVERYONE))
        .post("/api/cost-events", cost_events, Scoped(EDITORS))
        .post("/api/audr", audr_records, Scoped(EDITORS))
        .get("/api/harness/check", harness_check_get, Scoped(EVERYONE))
        .post("/api/harness/check", harness_check_post, Scoped(EVERYONE))
        .get("/api/harness/rule", harness_rule_get, Scoped(EVERYONE))
        .post("/api/harness/rule", harness_rule_set, Roles(EDITORS))
        .get("/api/ontology", ontology_get, Scoped(EVERYONE))
        .get("/api/keys", keys_list, RolesAndDemo(KEY_ADMINS))
        .post("/api/keys", keys_create, Roles(KEY_ADMINS))
        .delete("/api/keys/{id}", keys_revoke, Roles(KEY_ADMINS))
        .post("/api/ontology/draft", ontology_draft, Roles(EDITORS))
        .post("/api/ontology/approve", ontology_approve, Roles(ADMINS))
        .get("/api/sources", get_sources, Scoped(EVERYONE))
        .post("/api/sources/run", run_sources, Roles(EDITORS))
        .put("/api/sources/spend", set_spend_sources, Roles(EDITORS))
        .get("/api/playground/data", playground_data, Roles(EVERYONE))
        .post("/api/playground/check", playground_check, Public("a sandbox playground with no workspace data"))
        .post("/api/stripe/webhook", webhook, Public("stripe signature"))
        .post("/api/stripe/webhook/{ws}", workspace_webhook, Public("stripe signature per workspace"))
        .get("/api/flags", platform_routes::flags_get, Roles(EVERYONE))
        .put("/api/flags/{flag}", platform_routes::flags_put, Roles(ADMINS))
        .get("/api/members", platform_routes::members_list, Roles(ADMINS))
        .post("/api/members", platform_routes::members_add, Roles(ADMINS))
        .delete("/api/members/{id}", platform_routes::members_revoke, Roles(ADMINS))
        .get("/api/audit", platform_routes::audit_get, Roles(MONEY));
    v1::routes(api)
}

fn account_name(a: &Value) -> String {
    a["settings"]["dashboard"]["display_name"]
        .as_str()
        .or(a["business_profile"]["name"].as_str())
        .unwrap_or("stripe sandbox")
        .to_string()
}

/// the public demo: the server's own workspace on a read-only server
fn is_demo(app: &App, ws: &Ws) -> bool {
    ws.id == DEFAULT_WS && app.base.default_readonly
}

/// the account as the ui shows it. the demo shows only the business it is scoped to,
/// never the stripe account behind it
fn account_view(app: &App, ws: &Ws) -> Value {
    if is_demo(app, ws) {
        let name = ws.cfg.scope.as_ref().map(|(_, v)| format!("{v} demo")).unwrap_or_else(|| "Demo".into());
        return json!({"id": "demo", "name": name, "country": null, "currency": ws.account["default_currency"], "visitor": false});
    }
    json!({"id": ws.account["id"], "name": account_name(&ws.account), "country": ws.account["country"],
           "currency": ws.account["default_currency"], "visitor": ws.visitor})
}

async fn state(State(app): State<App>, headers: HeaderMap) -> R<Value> {
    no_api_key(&app, &headers)?;
    // a cookie the server no longer knows means the session ended: never show the server's own account instead
    let ws = match cookie_ws(&headers) {
        Some(id) => app.get(&id),
        None => app.get(DEFAULT_WS),
    };
    let Some(ws) = ws else {
        return Ok(Json(json!({
            "connected": false,
            "has_default": false,
            "llm_shared": app.base.shared_llm && app.base.llm_key.is_some(),
        })));
    };
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    let proposals: Option<Proposals> = ws.db.get("proposals")?;
    let replay = ws.replay.lock().unwrap().status.clone();
    let switch = ws.switch.lock().unwrap().status.clone();
    let saved_replay = if replay.is_empty() { ws.db.get::<Replay>("replay")?.map(|r| r.status) } else { Some(replay) };
    let saved_switch = if switch.is_empty() { ws.db.get::<switch::Run>("switch_run")?.map(|r| r.status) } else { Some(switch) };
    let crash = ws.crash.lock().unwrap().status.clone();
    let crash_status = if crash.is_empty() { ws.db.get::<crash::Run>("crash_run")?.map(|r| r.status).unwrap_or_default() } else { crash };
    Ok(Json(json!({
        "connected": true,
        "visitor": ws.visitor,
        "has_default": app.get(DEFAULT_WS).is_some(),
        "account": account_view(&app, &ws),
        "demo": is_demo(&app, &ws),
        "warming": ws.warm.lock().unwrap().clone(),
        "warm_error": ws.warm_error.lock().unwrap().clone(),
        "mode": ws.st.key_mode(),
        "scope": ws.cfg.scope.as_ref().map(|(k, v)| format!("{k}={v}")),
        "llm": ws.cfg.llm_key.as_ref().map(|_| json!({"model": ws.cfg.llm_model, "base_url": ws.cfg.llm_base_url})),
        "metronome": ws.metronome.is_some(),
        "self_billing": ws.cfg.self_billing,
        "synced_at": snap.as_ref().map(|s| s.synced_at),
        "customers": snap.as_ref().map(|s| s.customers.len()),
        "cost_events": ws.db.cost_count().unwrap_or(0),
        "has_proposals": proposals.is_some(),
        "target_margin_pct": target_margin(&ws),
        "markup": pricing::markup_label(target_margin(&ws)),
        "has_sources": ws.db.get::<Value>("sources_report")?.is_some(),
        "replay_status": saved_replay.unwrap_or_default(),
        "switch_status": saved_switch.unwrap_or_default(),
        "crash_status": crash_status,
        "seeding": ws.seeding.lock().unwrap().status,
    })))
}

#[derive(Deserialize)]
struct ConnectReq {
    stripe_key: String,
    metronome_key: Option<String>,
    llm_key: Option<String>,
    llm_model: Option<String>,
    demo_scope: Option<bool>,
}

fn nonempty(v: &Option<String>) -> Option<String> {
    v.as_ref().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

async fn connect(State(app): State<App>, headers: HeaderMap, Json(req): Json<ConnectReq>) -> Result<Response, ApiError> {
    no_api_key(&app, &headers)?;
    let key = req.stripe_key.trim().to_string();
    if key.starts_with("sk_live") || key.starts_with("rk_live") {
        return Err(bad(StatusCode::BAD_REQUEST, "That is a live key. pricelab only takes sandbox or test keys (sk_test_ or rk_test_)"));
    }
    if !(key.starts_with("sk_test_") || key.starts_with("rk_test_") || key.starts_with("rkcs_test_")) {
        return Err(bad(StatusCode::BAD_REQUEST, "Paste a Stripe sandbox secret key. It starts with sk_test_ or rk_test_"));
    }
    let _ = key;
    let cfg = connect_cfg(&app, &req);
    drop_idle(&app);
    // this browser's old workspace is replaced below, so it does not count
    let old = cookie_ws(&headers);
    let visitors = app.workspaces.read().unwrap().values().filter(|w| w.visitor && Some(&w.id) != old.as_ref()).count();
    if visitors >= MAX_VISITOR_WS {
        return Err(bad(StatusCode::SERVICE_UNAVAILABLE, "pricelab is full right now. Try again in a few minutes"));
    }
    // check the key with stripe before touching this browser's current workspace
    let id = uuid::Uuid::new_v4().to_string();
    let db = ws_db(&app, &id)?;
    let ws = match make_ws(&id, cfg, db, true).await {
        Ok(ws) => ws,
        Err(e) => {
            remove_ws_store(&app, &id);
            return Err(bad(StatusCode::BAD_REQUEST, format!("Stripe did not accept that key: {e:#}")));
        }
    };
    if let Some(old) = old
        && let Err(e) = drop_ws(&app, &old)
    {
        tracing::error!("connect could not close the browser's earlier workspace: {e:#}");
        remove_ws_store(&app, &id);
        return Err(bad(StatusCode::INTERNAL_SERVER_ERROR, "pricelab could not close your earlier workspace. Nothing was changed. Try again"));
    }
    // on postgres with a master key, another server can rebuild this workspace: the keys are
    // sealed under the workspace's own data key, never stored in the clear
    if app.gov.pg().is_some() && app.gov.envelope.is_some() {
        let sealed = SealedConnect { stripe_key: req.stripe_key.trim().to_string(), metronome_key: req.metronome_key.clone(), llm_key: req.llm_key.clone(), llm_model: req.llm_model.clone(), demo_scope: req.demo_scope };
        match serde_json::to_string(&sealed) {
            Ok(json) => {
                if let Err(e) = app.gov.put_secret(&id, CONNECT_SECRET, &json).await {
                    tracing::warn!("could not seal the workspace keys, it lives on this server only: {e:#}");
                }
            }
            Err(e) => tracing::warn!("could not seal the workspace keys: {e:#}"),
        }
    }
    let name = account_name(&ws.account);
    app.workspaces.write().unwrap().insert(id.clone(), Arc::new(ws));
    let mut res = Json(json!({"ok": true, "account": name})).into_response();
    let secure = if app.base.public_url.starts_with("https://") { "; Secure" } else { "" };
    let cookie = format!("{COOKIE}={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age=86400{secure}");
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    Ok(res)
}

/// a workspace's own store: its rows on postgres (one tenant), or its SQLite file
pub fn ws_db(app: &App, id: &str) -> anyhow::Result<Db> {
    if let Some(pg) = app.gov.pg() {
        return Db::pg(pg.clone(), id);
    }
    // the id becomes a file path: only a workspace id as the server makes them
    if !is_ws_id(id) {
        anyhow::bail!("not a workspace id");
    }
    let path = format!("{}/ws/{id}.db", data_dir(&app.base));
    if let Some(dir) = std::path::Path::new(&path).parent() {
        std::fs::create_dir_all(dir)?;
    }
    Db::open(&path)
}

/// remove a workspace's own store: its rows on postgres, or its SQLite file
fn remove_ws_store(app: &App, id: &str) {
    if app.gov.pg().is_some() {
        if let Err(e) = ws_db(app, id).and_then(|db| db.purge()) {
            tracing::warn!("could not remove the rows of a closed workspace: {e:#}");
        }
        return;
    }
    remove_ws_files(app, id);
}

/// what a pasted-key workspace is rebuilt from on another server (sealed under the workspace's data key)
#[derive(Serialize, Deserialize)]
struct SealedConnect {
    stripe_key: String,
    metronome_key: Option<String>,
    llm_key: Option<String>,
    llm_model: Option<String>,
    demo_scope: Option<bool>,
}
const CONNECT_SECRET: &str = "connect";

fn connect_cfg(app: &App, req: &ConnectReq) -> Config {
    let mut cfg = app.base.clone();
    cfg.stripe_key = Some(req.stripe_key.trim().to_string());
    cfg.stripe_account = None;
    cfg.metronome_key = nonempty(&req.metronome_key);
    let own_llm = nonempty(&req.llm_key);
    cfg.llm_key = own_llm.or_else(|| if app.base.shared_llm { app.base.llm_key.clone() } else { None });
    if let Some(m) = nonempty(&req.llm_model) {
        cfg.llm_model = m;
    }
    cfg.scope = if req.demo_scope.unwrap_or(false) { Some(("app".into(), seed::APP.into())) } else { None };
    cfg
}

pub(crate) fn data_dir(cfg: &Config) -> String {
    std::path::Path::new(&cfg.db_path).parent().map(|p| p.display().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| ".".into())
}

/// drop visitor workspaces nobody has used for VISITOR_IDLE_SECS
pub fn drop_idle(app: &App) {
    let cutoff = chrono::Utc::now().timestamp() - VISITOR_IDLE_SECS;
    let idle: Vec<String> = app
        .workspaces
        .read()
        .unwrap()
        .values()
        .filter(|w| w.visitor && w.last_seen.load(std::sync::atomic::Ordering::Relaxed) < cutoff)
        .map(|w| w.id.clone())
        .collect();
    for id in idle {
        evict_idle(app, &id);
    }
}

/// an idle workspace leaves memory. one signed in with Stripe comes back from its session (a
/// browser or an api key brings it back), so its database and keys stay; a pasted-key workspace
/// cannot come back, so it is closed for good. the sweep claims the entry under the lock first
/// (still there, still idle) and decides on what it took out: a sweep that finds the entry gone
/// (another sweep or a connect took it) or in use again does nothing
fn evict_idle(app: &App, id: &str) {
    if id == DEFAULT_WS {
        return;
    }
    let cutoff = chrono::Utc::now().timestamp() - VISITOR_IDLE_SECS;
    let claimed = {
        let mut map = app.workspaces.write().unwrap();
        let idle = map.get(id).is_some_and(|w| w.visitor && w.last_seen.load(std::sync::atomic::Ordering::Relaxed) < cutoff);
        if idle { map.remove(id) } else { None }
    };
    if claimed.is_some_and(|ws| ws.link.is_none())
        && let Err(e) = close_ws(app, id)
    {
        tracing::warn!("could not close an idle workspace: {e:#}");
    }
}

/// close a workspace for good (disconnect, or this browser connected another one), whether or
/// not it is in memory now (idle eviction and restarts leave signed-in workspaces on disk only):
/// its id is retired, so no sign-in reuses it and no session or key brings it back, and its api
/// keys, its sign-in session record and its database go
/// the id comes from a cookie, so it is acted on only when it is a workspace id as the server makes
/// them and the server knows it (in memory, or a signed-in session on disk): any other value
/// retires nothing and touches no file
/// an error (the session could not be read, or the id could not be retired) leaves everything as
/// it was: nothing is removed, so the workspace is still open, not half closed
fn drop_ws(app: &App, id: &str) -> anyhow::Result<()> {
    if id == DEFAULT_WS || !is_ws_id(id) {
        return Ok(());
    }
    let known = app.get(id).is_some() || app.accounts.get::<String>(&oauth::session_key(id))?.is_some() || sealed_here(app, id)?;
    if known {
        close_ws(app, id)?;
    }
    Ok(())
}

/// on postgres with a master key, a pasted-key workspace made on another server is known by its
/// sealed keys. a read that fails is an error, so nothing is closed half way
fn sealed_here(app: &App, id: &str) -> anyhow::Result<bool> {
    if app.gov.pg().is_none() || app.gov.envelope.is_none() {
        return Ok(false);
    }
    Ok(crate::db_pg::block(app.gov.get_secret(id, CONNECT_SECRET))?.is_some())
}

/// the closing itself, for a workspace the caller knows is real. the id is retired and its session
/// removed in one transaction; when that fails nothing else is touched and the error goes back
fn close_ws(app: &App, id: &str) -> anyhow::Result<()> {
    {
        // one step with a sign-in's commit: a sign-in either lands before (and is closed here) or
        // sees the id retired and takes a fresh one
        let _records = oauth::records_lock();
        // retired with the session gone: a restore that is in flight checks this before it goes
        // back in memory
        app.accounts.put_and_del(&closed_key(id), &chrono::Utc::now().timestamp(), &oauth::session_key(id))?;
        app.workspaces.write().unwrap().remove(id);
    }
    if let Err(e) = app.keys.forget_workspace(&crate::keys::WorkspaceId::new(id)) {
        tracing::warn!("could not remove the api keys of a closed workspace: {e:#}");
    }
    // on postgres a pasted-key workspace's keys are sealed so another server can restore it: they
    // go too (a signed-in workspace has none, and forgetting nothing is fine)
    if app.gov.pg().is_some() {
        let gov = app.gov.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            if let Err(e) = gov.forget_secret(&id, CONNECT_SECRET).await {
                tracing::warn!("could not remove the sealed keys of a closed workspace: {e:#}");
            }
        });
    }
    remove_ws_store(app, id);
    Ok(())
}

/// a workspace's database files. the one place a workspace id becomes a path to delete, so it
/// refuses any id that is not a workspace id as the server makes them
fn remove_ws_files(app: &App, id: &str) {
    if !is_ws_id(id) {
        tracing::warn!("refused to remove the files of a workspace id that is not one this server makes");
        return;
    }
    let base = format!("{}/ws/{id}.db", data_dir(&app.base));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{base}{suffix}"));
    }
}

fn closed_key(id: &str) -> String {
    format!("closed:{id}")
}

/// a workspace id that was closed for good. a record that cannot be read is an error, never an
/// answer: each caller chooses. a check that only decides whether to reuse or restore treats it as
/// closed (no reuse, no restore); a step that would then delete files or hand out a new id stops
fn is_closed(app: &App, id: &str) -> anyhow::Result<bool> {
    Ok(app.accounts.get::<i64>(&closed_key(id))?.is_some())
}

async fn disconnect(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Err(e) = no_api_key(&app, &headers) {
        return e.into_response();
    }
    if let Some(id) = cookie_ws(&headers)
        && let Err(e) = drop_ws(&app, &id)
    {
        tracing::error!("disconnect could not close the workspace: {e:#}");
        // the cookie stays: the workspace is still open, and a retry can close it
        return bad(StatusCode::INTERNAL_SERVER_ERROR, "pricelab could not disconnect this workspace. Nothing was removed. Try again").into_response();
    }
    let mut res = Json(json!({"ok": true})).into_response();
    res.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("pl_ws=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
    );
    res
}

/// what pricelab found in the connected account: the catalogue it imports
async fn workspace(State(app): State<App>, W(ws): W) -> R<Value> {
    let st = ws.st.why("Workspace: list the product catalogue and meters");
    let (qa, qb, qc) = (Form::new().set("active", "true"), Form::new().set("active", "true"), Form::new().set("status", "active"));
    let (products, prices, meters) = tokio::try_join!(
        st.list_all("/v1/products", &qa),
        st.list_all("/v1/prices", &qb),
        st.list_all("/v1/billing/meters", &qc),
    )?;
    let products: Vec<Value> = products.into_iter().filter(|p| ws.cfg.product_in_scope(p)).collect();
    let catalogue: Vec<Value> = products
        .iter()
        .map(|p| {
            let pid = p["id"].as_str().unwrap_or("");
            let ps: Vec<Value> = prices
                .iter()
                .filter(|x| x["product"].as_str() == Some(pid))
                .map(|x| {
                    json!({
                        "id": x["id"], "unit_amount": x["unit_amount"], "unit_amount_decimal": x["unit_amount_decimal"],
                        "currency": x["currency"], "interval": x["recurring"]["interval"],
                        "usage_type": x["recurring"]["usage_type"], "meter": x["recurring"]["meter"],
                        "billing_scheme": x["billing_scheme"], "nickname": x["nickname"],
                    })
                })
                .collect();
            json!({"id": p["id"], "name": p["name"], "description": p["description"], "prices": ps,
                   "by_pricelab": p["metadata"]["created_by"].as_str() == Some("pricelab")})
        })
        .collect();
    let meters: Vec<Value> = meters
        .into_iter()
        .filter(|m| ws.cfg.meter_in_scope(m["event_name"].as_str().unwrap_or("")))
        .map(|m| json!({"id": m["id"], "event_name": m["event_name"], "name": m["display_name"], "formula": m["default_aggregation"]["formula"]}))
        .collect();
    let unit_costs: BTreeMap<String, f64> = ws.db.get("unit_costs")?.unwrap_or_default();
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    Ok(Json(json!({
        "account": account_view(&app, &ws),
        "demo": is_demo(&app, &ws),
        "catalogue": catalogue,
        "meters": meters,
        "unit_costs": unit_costs,
        "target_margin_pct": target_margin(&ws),
        "cost_events": ws.db.cost_count().unwrap_or(0),
        "customers": snap.as_ref().map(|s| s.customers.len()),
        "synced_at": snap.as_ref().map(|s| s.synced_at),
        "metronome": ws.metronome.is_some(),
        "llm": ws.cfg.llm_key.as_ref().map(|_| json!({"model": ws.cfg.llm_model, "base_url": ws.cfg.llm_base_url})),
        "scope": ws.cfg.scope.as_ref().map(|(k, v)| format!("{k}={v}")),
        "ingest_token": app.ingest_token.is_some(),
        "api_keys": app.keys.enabled(),
    })))
}

async fn set_unit_costs(State(app): State<App>, W(ws): W, Json(costs): Json<BTreeMap<String, f64>>) -> R<Value> {
    writable(&app, &ws, "change unit costs")?;
    let clean: BTreeMap<String, f64> = costs.into_iter().filter(|(_, v)| v.is_finite() && *v > 0.0 && *v < 100_000.0).collect();
    ws.db.put("unit_costs", &clean)?;
    Ok(Json(json!({"ok": true, "unit_costs": clean})))
}

/// the gross margin on ai usage this workspace drafts prices for
/// the approved pricing ontology's margin target wins over the workspace setting
pub(crate) fn target_margin(ws: &Ws) -> f64 {
    crate::ontology::margin_target(&ws.db)
        .or_else(|| ws.db.get::<f64>("target_margin_pct").ok().flatten())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(pricing::MIN_TARGET_MARGIN_PCT, pricing::MAX_TARGET_MARGIN_PCT))
        .unwrap_or(pricing::DEFAULT_TARGET_MARGIN_PCT)
}

fn margin_view(app: &App, ws: &Ws) -> Result<Value, ApiError> {
    let pct = target_margin(ws);
    let drafted = ws.db.get::<Proposals>("proposals")?.map(|p| p.target_margin_pct);
    Ok(json!({
        "target_margin_pct": pct,
        "markup": pricing::markup_label(pct),
        "min": pricing::MIN_TARGET_MARGIN_PCT,
        "max": pricing::MAX_TARGET_MARGIN_PCT,
        "default": pricing::DEFAULT_TARGET_MARGIN_PCT,
        // the models on screen were drafted at another margin: ask the ai again to use this one
        "drafted_at_pct": drafted,
        "stale": drafted.is_some_and(|d| d != pct),
        "from_ontology": crate::ontology::margin_target(&ws.db).is_some(),
        "demo": is_demo(app, ws),
    }))
}

async fn get_target_margin(State(app): State<App>, W(ws): W) -> R<Value> {
    Ok(Json(margin_view(&app, &ws)?))
}

#[derive(Deserialize)]
struct MarginIn {
    target_margin_pct: f64,
}

async fn set_target_margin(State(app): State<App>, W(ws): W, Json(body): Json<MarginIn>) -> R<Value> {
    writable(&app, &ws, "change the target margin")?;
    if let Some(o) = crate::ontology::approved(&ws.db)? {
        return Err(bad(
            StatusCode::CONFLICT,
            format!("Version {} of the pricing ontology sets the margin target. Draft and approve a new version to change it.", o.version),
        ));
    }
    let v = body.target_margin_pct;
    if !v.is_finite() || !(pricing::MIN_TARGET_MARGIN_PCT..=pricing::MAX_TARGET_MARGIN_PCT).contains(&v) {
        return Err(bad(
            StatusCode::BAD_REQUEST,
            format!("Pick a target margin from {} to {} percent", pricing::MIN_TARGET_MARGIN_PCT, pricing::MAX_TARGET_MARGIN_PCT),
        ));
    }
    ws.db.put("target_margin_pct", &v.round())?;
    Ok(Json(margin_view(&app, &ws)?))
}

async fn seed_status(W(ws): W) -> Json<SeedState> {
    Json(ws.seeding.lock().unwrap().clone())
}

async fn start_seed(State(app): State<App>, W(ws): W) -> R<SeedState> {
    writable(&app, &ws, "build the demo business")?;
    {
        let mut s = ws.seeding.lock().unwrap();
        if s.status == "running" {
            return Err(bad(StatusCode::CONFLICT, "The demo business is already being built"));
        }
        *s = SeedState { status: "running".into(), lines: vec![], started_at: chrono::Utc::now().timestamp() };
    }
    let ws2 = ws.clone();
    tokio::spawn(async move {
        let w = ws2.clone();
        let say: seed::Progress = Arc::new(move |line: String| {
            w.seeding.lock().unwrap().lines.push(line);
        });
        let res = seed::run(ws2.st.clone(), ws2.db.clone(), ws2.metronome.clone(), say).await;
        let ok = res.is_ok();
        if let Err(e) = res {
            ws2.seeding.lock().unwrap().lines.push(format!("seed failed: {e:#}"));
        }
        // a seeded sandbox may also hold other data: look only at the demo business from now on
        if ok && ws2.cfg.scope.is_none() {
            let mut cfg = ws2.cfg.clone();
            cfg.scope = Some(("app".into(), seed::APP.into()));
            if let Ok(fresh) = make_ws(&ws2.id, cfg, ws2.db.clone(), ws2.visitor).await {
                let fresh = Arc::new(fresh);
                *fresh.seeding.lock().unwrap() = ws2.seeding.lock().unwrap().clone();
                // a visitor who disconnected while it ran stays disconnected
                let mut map = app.workspaces.write().unwrap();
                if map.contains_key(&ws2.id) {
                    map.insert(ws2.id.clone(), fresh);
                }
            }
        }
        let target = app.get(&ws2.id).unwrap_or(ws2.clone());
        if ok {
            let _ = do_sync(&app, &target).await;
        }
        target.seeding.lock().unwrap().status = if ok { "done".into() } else { "error".into() };
    });
    Ok(Json(ws.seeding.lock().unwrap().clone()))
}

/// on a public demo the server's own workspace is view only: nothing writes to its stripe account
fn writable(app: &App, ws: &Ws, what: &str) -> Result<(), ApiError> {
    write_allowed(is_demo(app, ws), what)
}

fn write_allowed(demo: bool, what: &str) -> Result<(), ApiError> {
    if demo {
        return Err(bad(StatusCode::FORBIDDEN, format!("This is demo data, so it is view only. Connect your own sandbox to {what}.")));
    }
    Ok(())
}

pub async fn do_sync(app: &App, ws: &Ws) -> anyhow::Result<Analysis> {
    let _guard = ws.syncing.lock().await;
    let snap = sync::run(ws.billing.as_ref(), &ws.db).await?;
    let a = margin::analyse(&snap, &ws.db)?;
    let before: Option<Analysis> = ws.db.get("analysis").ok().flatten();
    ws.db.put("analysis", &a)?;
    v1::webhooks::analysis_changed(app, ws, before.as_ref(), &a).await;
    let mut history: Vec<margin::Alarm> = ws.db.get("alarms")?.unwrap_or_default();
    history.insert(0, a.alarm.clone());
    history.truncate(12);
    ws.db.put("alarms", &history)?;
    Ok(a)
}

async fn sync_now(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "check margin again")?;
    let a = do_sync(&app, &ws).await?;
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    Ok(Json(json!({
        "analysis": a,
        "stripe_calls": snap.as_ref().map(|s| s.stripe_calls),
        "took_ms": snap.as_ref().map(|s| s.took_ms),
    })))
}

async fn analysis(access: Access<Reads>) -> R<Value> {
    let ws = access.ws;
    let a: Option<Analysis> = ws.db.get("analysis")?;
    let Some(a) = a else { return Err(bad(StatusCode::NOT_FOUND, "Not checked yet")) };
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    let alarms: Vec<margin::Alarm> = ws.db.get("alarms")?.unwrap_or_default();
    let estimated = snap.as_ref().map(|s| s.customers.iter().any(|c| c.months.iter().any(|m| m.cost_estimated))).unwrap_or(false);
    Ok(Json(json!({
        "analysis": a,
        "alarms": alarms,
        "meters": snap.as_ref().map(|s| &s.meters),
        "stripe_calls": snap.as_ref().map(|s| s.stripe_calls),
        "took_ms": snap.as_ref().map(|s| s.took_ms),
        "synced_at": snap.as_ref().map(|s| s.synced_at),
        "cost_estimated": estimated,
    })))
}

#[derive(Deserialize)]
struct LeversQuery {
    refresh: Option<String>,
}

/// money found and the five money levers (behind the money_levers server switch). the public
/// /v1/levers routes and the mcp tools are the api layer's; this is the read they call
async fn levers_get(State(app): State<App>, W(ws): W, Query(q): Query<LeversQuery>) -> R<Value> {
    if !app.base.money_levers {
        return Err(bad(StatusCode::NOT_FOUND, "Money levers are not turned on for this server"));
    }
    let refresh = matches!(q.refresh.as_deref(), Some("1" | "true"));
    match crate::levers::view(&ws, target_margin(&ws), refresh).await {
        Ok(v) => Ok(Json(v)),
        Err(crate::levers::LeversError::NotChecked) => Err(bad(StatusCode::CONFLICT, "Check margin first")),
        Err(e) => Err(ApiError::from(anyhow::anyhow!("{e}"))),
    }
}

async fn get_proposals(W(ws): W) -> R<Value> {
    let p: Option<Proposals> = ws.db.get("proposals")?;
    match p {
        Some(p) => Ok(Json(json!(p))),
        None => Err(bad(StatusCode::NOT_FOUND, "No proposals yet")),
    }
}

async fn make_proposals(State(app): State<App>, W(ws): W) -> R<Proposals> {
    Ok(Json(make_proposals_for(&app, &ws).await?))
}

/// draft pricing models with the llm, for the app and for /v1
async fn make_proposals_for(app: &App, ws: &Ws) -> Result<Proposals, ApiError> {
    writable(app, ws, "draft new pricing models")?;
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let a: Analysis = ws.db.get("analysis")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    if a.by_feature.iter().all(|f| f.cost_cents == 0) {
        return Err(bad(StatusCode::CONFLICT, "pricelab needs AI cost to price against. Set a cost per unit on the workspace page, or send cost events"));
    }
    let ctx = with_finance(ws, ws.db.get("pricing_context")?)?;
    let p = pricing::generate(&ws.id, &ws.cfg, &snap, &a, ctx.as_ref(), target_margin(ws), &mut |_| {}).await?;
    ws.db.put("proposals", &p)?;
    Ok(p)
}

async fn get_replay(W(ws): W) -> R<Replay> {
    Ok(Json(replay_now(&ws)?))
}

/// the running or last saved replay, as the app shows it
fn replay_now(ws: &Ws) -> Result<Replay, ApiError> {
    let mut r = ws.replay.lock().unwrap().clone();
    if r.status.is_empty() {
        if let Some(saved) = ws.db.get::<Replay>("replay")? {
            *ws.replay.lock().unwrap() = saved.clone();
            r = saved;
        }
    }
    // a replay saved before rows carried the country: fill it from the last sync
    if r.rows.iter().any(|x| x.country.is_empty()) {
        if let Some(snap) = ws.db.get::<Snapshot>("snapshot")? {
            for row in r.rows.iter_mut().filter(|x| x.country.is_empty()) {
                if let Some(c) = snap.customers.iter().find(|c| c.id == row.customer) {
                    row.country = c.country.to_uppercase();
                }
            }
        }
    }
    Ok(r)
}

fn customer_of(ws: &Ws, id: &str) -> Result<(Snapshot, sync::Customer), ApiError> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let c = snap.customers.iter().find(|c| c.id == id).cloned().ok_or_else(|| bad(StatusCode::NOT_FOUND, "No such customer"))?;
    Ok((snap, c))
}

fn company_of(app: &App, ws: &Ws, snap: &Snapshot) -> String {
    if is_demo(app, ws) { ws.cfg.scope.as_ref().map(|(_, v)| v.clone()).unwrap_or_else(|| "Your company".into()) } else { snap.account_name.clone() }
}

async fn invoice_list(W(ws): W) -> R<Value> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let qs = invoice::questions(&ws.db, None);
    let rows: Vec<Value> = snap
        .customers
        .iter()
        .filter(|c| c.subscription_id.is_some() && matches!(c.sub_status.as_str(), "active" | "trialing" | "past_due"))
        .map(|c| {
            let open = qs.iter().filter(|q| q.customer == c.id && q.status == "open").count();
            json!({"id": c.id, "name": c.name, "plan": c.plan_name, "mrr_cents": c.mrr_cents, "currency": c.currency, "period_end": c.period_end, "open_questions": open})
        })
        .collect();
    Ok(Json(json!({"customers": rows, "open_questions": qs.iter().filter(|q| q.status == "open").count()})))
}

async fn build_preview(app: &App, ws: &Ws, id: &str) -> Result<invoice::Preview, ApiError> {
    let (snap, c) = customer_of(ws, id)?;
    let mut p = invoice::preview(&ws.st, &c).await.map_err(|e| bad(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    let demo = is_demo(app, ws);
    let key = ws.cfg.llm_key.clone().filter(|_| !demo || emails::demo_budget());
    invoice::explain(&mut p, &ws.id, &ws.cfg, key.as_deref(), &ws.db, &company_of(app, ws, &snap)).await;
    p.questions = invoice::questions(&ws.db, Some(id));
    p.link = ws.db.get::<String>(&format!("inv_link_for:{id}"))?;
    Ok(p)
}

async fn invoice_get(State(app): State<App>, W(ws): W, Path(customer): Path<String>) -> R<invoice::Preview> {
    Ok(Json(build_preview(&app, &ws, &customer).await?))
}

/// a private link for one customer's invoice page. the token is random and maps to this workspace and customer
async fn invoice_link(State(app): State<App>, W(ws): W, Path(customer): Path<String>) -> R<Value> {
    customer_of(&ws, &customer)?;
    let key = format!("inv_link_for:{customer}");
    let token = match ws.db.get::<String>(&key)? {
        Some(t) => t,
        None => {
            let t = uuid::Uuid::new_v4().simple().to_string();
            app.accounts.put(&format!("invlink:{t}"), &(ws.id.clone(), customer.clone()))?;
            ws.db.put(&key, &t)?;
            t
        }
    };
    Ok(Json(json!({"token": token, "url": format!("{}/i/{token}", ws.cfg.public_url.trim_end_matches('/'))})))
}

#[derive(Deserialize)]
struct CreditReq {
    amount_cents: i64,
    #[serde(default)]
    reason: String,
    question: Option<String>,
}

async fn invoice_credit(State(app): State<App>, W(ws): W, Path(customer): Path<String>, Json(req): Json<CreditReq>) -> R<invoice::Preview> {
    writable(&app, &ws, "issue a credit")?;
    let (_, c) = customer_of(&ws, &customer)?;
    let cur = if c.currency.is_empty() { "usd".to_string() } else { c.currency.clone() };
    invoice::credit(&ws.st, &ws.db, &c, req.amount_cents, &cur, &req.reason, req.question.as_deref())
        .await
        .map_err(|e| bad(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(build_preview(&app, &ws, &customer).await?))
}

fn link_target(app: &App, token: &str) -> Result<(Arc<Ws>, String), ApiError> {
    let (ws_id, customer): (String, String) =
        app.accounts.get(&format!("invlink:{token}"))?.ok_or_else(|| bad(StatusCode::NOT_FOUND, "This invoice link is not valid any more"))?;
    let ws = app.get(&ws_id).ok_or_else(|| bad(StatusCode::NOT_FOUND, "This invoice link is not valid any more"))?;
    Ok((ws, customer))
}

/// the customer's page: their next invoice and their questions, nothing else of the account
async fn public_invoice(State(app): State<App>, Path(token): Path<String>) -> R<Value> {
    let (ws, customer) = link_target(&app, &token)?;
    let p = build_preview(&app, &ws, &customer).await?;
    let (snap, _) = customer_of(&ws, &customer)?;
    Ok(Json(json!({
        "company": company_of(&app, &ws, &snap),
        "name": p.name, "plan": p.plan, "currency": p.currency, "bills_at": p.bills_at,
        "period_start": p.period_start, "period_end": p.period_end,
        "lines": p.lines, "subtotal": p.subtotal, "discount": p.discount, "tax": p.tax, "total": p.total,
        "explain_source": p.explain_source,
        "questions": p.questions.iter().map(|q| json!({"line": q.line, "text": q.text, "at": q.at, "status": q.status, "reply": q.reply})).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct AskReq {
    line_key: String,
    text: String,
}

async fn public_ask(State(app): State<App>, Path(token): Path<String>, Json(req): Json<AskReq>) -> R<Value> {
    let (ws, customer) = link_target(&app, &token)?;
    let p = build_preview(&app, &ws, &customer).await?;
    let line = p.lines.iter().find(|l| l.key == req.line_key).map(|l| l.description.clone()).unwrap_or_else(|| "The whole invoice".into());
    let q = invoice::ask(&ws.db, &customer, &req.line_key, &line, &req.text).map_err(|e| bad(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(json!({"ok": true, "question": {"line": q.line, "text": q.text, "at": q.at, "status": q.status}})))
}

async fn get_crash(W(ws): W) -> R<crash::Run> {
    let mut r = ws.crash.lock().unwrap().clone();
    if r.status.is_empty() {
        if let Some(saved) = ws.db.get::<crash::Run>("crash_run")? {
            *ws.crash.lock().unwrap() = saved.clone();
            r = saved;
        }
    }
    Ok(Json(r))
}

/// a crash test only writes simulated customers on test clocks, so the demo may run it too.
/// a live or read-only connection runs it in pricelab's own sandbox
async fn start_crash(State(app): State<App>, W(ws): W) -> R<crash::Run> {
    let sandbox = if ws.st.is_live() || ws.link.as_ref().is_some_and(|l| l.1 == oauth::AppKind::Reader) {
        match &app.billing {
            Some((st, _)) => Some(st.clone().owned_by(&ws.id)),
            None => return Err(bad(StatusCode::SERVICE_UNAVAILABLE, "A crash test on a read-only connection needs pricelab's sandbox, and this server has none")),
        }
    } else {
        None
    };
    {
        let mut r = ws.crash.lock().unwrap();
        if r.status == "running" {
            return Err(bad(StatusCode::CONFLICT, "A crash test is already running"));
        }
        *r = crash::Run { status: "running".into(), step: "Starting".into(), started_at: chrono::Utc::now().timestamp(), ..Default::default() };
    }
    let ws2 = ws.clone();
    let app2 = app.clone();
    tokio::spawn(async move {
        let st = sandbox.unwrap_or_else(|| ws2.st.clone());
        match crash::run(st, ws2.crash.clone()).await {
            Ok(mut r) => {
                // one meter event per run, on this workspace's pricelab plan when it has one
                let (bst, bdb) = app2.billing_for(&ws2);
                let run_id = format!("crash-{}-{}", ws2.id, r.started_at);
                r.metered = Some(match outcome::state(&bdb, &ws2.id).ok().flatten() {
                    Some(s) => match crash::meter_run(&bst, &s.customer, &run_id).await {
                        Ok(id) => format!("Sent to Stripe as meter event {id}: $1 on your next pricelab invoice"),
                        Err(e) => format!("Not metered: {}", pricing::short_err(&e)),
                    },
                    None => "Not metered: start a pricelab plan on the Bill page and each run is $1".into(),
                });
                *ws2.crash.lock().unwrap() = r.clone();
                let _ = ws2.db.put("crash_run", &r);
            }
            Err(e) => {
                let mut r = ws2.crash.lock().unwrap();
                r.status = "error".into();
                r.step = String::new();
                r.error = Some(format!("{e:#}"));
            }
        }
    });
    Ok(Json(ws.crash.lock().unwrap().clone()))
}

async fn start_replay(State(app): State<App>, W(ws): W) -> R<Replay> {
    Ok(Json(start_replay_for(&app, &ws)?))
}

/// start a replay in the background, for the app and for /v1
fn start_replay_for(app: &App, ws: &Arc<Ws>) -> Result<Replay, ApiError> {
    writable(app, ws, "run a new replay")?;
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let p: Proposals = ws.db.get("proposals")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Suggest pricing models first"))?;
    let previous = {
        let mut r = ws.replay.lock().unwrap();
        if r.status == "running" {
            return Err(bad(StatusCode::CONFLICT, "A replay is already running"));
        }
        std::mem::replace(
            &mut *r,
            Replay { status: "running".into(), started_at: chrono::Utc::now().timestamp(), proposals_hash: p.hash.clone(), ..Default::default() },
        )
    };
    let _ = previous;
    // a live account is never written to for a replay: its previews run in pricelab's own sandbox
    let sandbox = if ws.st.is_live() || ws.link.as_ref().is_some_and(|l| l.1 == oauth::AppKind::Reader) {
        match &app.billing {
            Some((st, _)) => Some(st.clone().owned_by(&ws.id)),
            None => return Err(bad(StatusCode::SERVICE_UNAVAILABLE, "Replays on a read-only connection need pricelab's sandbox, and this server has none")),
        }
    } else {
        None
    };
    let ws2 = ws.clone();
    tokio::spawn(async move {
        let st = sandbox.clone().unwrap_or_else(|| ws2.st.clone());
        match replay::run(st, sandbox.is_some(), snap, p, ws2.replay.clone()).await {
            Ok(r) => {
                let _ = ws2.db.put("replay", &r);
            }
            Err(e) => {
                let mut r = ws2.replay.lock().unwrap();
                r.status = "error".into();
                r.error = Some(format!("{e:#}"));
            }
        }
    });
    let started = ws.replay.lock().unwrap().clone();
    Ok(started)
}

async fn get_switch(W(ws): W) -> R<switch::Run> {
    let mut r = ws.switch.lock().unwrap().clone();
    if r.status.is_empty() {
        if let Some(saved) = ws.db.get::<switch::Run>("switch_run")? {
            *ws.switch.lock().unwrap() = saved.clone();
            r = saved;
        }
    }
    Ok(Json(r))
}

/// the price guardrails for one customer on one model, from the replay's stripe previews
fn price_block(replay: &Replay, model: &str, c: &crate::sync::Customer) -> Option<(i64, i64, i64, Option<guard::Block>)> {
    let row = replay.rows.iter().find(|r| r.customer == c.id)?;
    let next = *row.models.get(model)?.last()?;
    let old = row.actual_cents.last().copied().unwrap_or(0);
    let first = switch::ramp_for(Some(replay), model, c).map(|r| r.2).unwrap_or(next);
    Some((old, first, next, guard::price_rules(old, first, next)))
}

/// the account guardrails (disputes, unpaid invoices) for these customers. the plan page reads a copy
/// at most ten minutes old; a real switch always asks stripe again
async fn account_blocks(ws: &Ws, who: &[&crate::sync::Customer], fresh: bool) -> Result<std::collections::HashMap<String, Option<guard::Block>>, ApiError> {
    type Cache = (i64, std::collections::HashMap<String, Option<guard::Block>>);
    let now = chrono::Utc::now().timestamp();
    let mut cache: Cache = ws.db.get("guard_account")?.unwrap_or_default();
    let missing: Vec<(String, Option<String>)> = who
        .iter()
        .filter(|c| fresh || now - cache.0 > 600 || !cache.1.contains_key(&c.id))
        .map(|c| (c.id.clone(), c.subscription_id.clone()))
        .collect();
    if !missing.is_empty() {
        if now - cache.0 > 600 {
            cache = (now, Default::default());
        }
        for (id, b) in guard::account_rules_many(&ws.st, missing).await {
            cache.1.insert(id, b);
        }
        ws.db.put("guard_account", &cache)?;
    }
    Ok(cache.1)
}

#[derive(Deserialize)]
struct GuardTry {
    model: String,
    customer: String,
}

/// the locked rules and the log of every switch they blocked
async fn guardrails(W(ws): W) -> R<Value> {
    Ok(Json(json!({"rules": guard::rules(), "log": guard::read_log(&ws.db)?, "notice_days": guard::NOTICE_DAYS})))
}

/// try to move one customer by hand: the server runs every guardrail, and a block is refused and logged.
/// it writes nothing to stripe, so it works in the read-only demo too
async fn guardrails_try(W(ws): W, Json(req): Json<GuardTry>) -> R<Value> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let replay: Replay = ws.db.get("replay")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Replay first"))?;
    let c = snap.customers.iter().find(|c| c.id == req.customer).ok_or_else(|| bad(StatusCode::NOT_FOUND, "No such customer"))?;
    let (_, _, _, price) = price_block(&replay, &req.model, c).ok_or_else(|| bad(StatusCode::BAD_REQUEST, "No replay for this customer and model"))?;
    let b = match price {
        Some(b) => Some(b),
        None => account_blocks(&ws, &[c], true).await?.remove(&c.id).flatten(),
    };
    match b {
        Some(b) => {
            guard::log(&ws.db, vec![guard::Entry { at: chrono::Utc::now().timestamp(), customer: c.id.clone(), name: c.name.clone(), rule: b.rule.clone(), detail: b.detail.clone(), model: req.model, source: "try".into(), fact: b.fact.clone() }])?;
            Err(bad(StatusCode::CONFLICT, format!("Blocked by a locked rule: {}", b.detail)))
        }
        None => {
            let today = chrono::Utc::now().timestamp().clamp(c.period_end - 31 * 86_400, c.period_end);
            Ok(Json(json!({"ok": true, "switch_at": guard::switch_at(c.period_end, today)})))
        }
    }
}

#[derive(Deserialize)]
struct PlanQuery {
    model: String,
}

/// what each customer pays today, would pay, and the capped first bill: all from the replay's stripe previews
async fn switch_plan(W(ws): W, Query(q): Query<PlanQuery>) -> R<Value> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let replay: Replay = ws.db.get("replay")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Replay first"))?;
    let p: Option<Proposals> = ws.db.get("proposals")?;
    let stale = p.map(|p| p.hash != replay.proposals_hash).unwrap_or(true);
    let notes: Vec<finance::Note> = ws.db.get("finance_notes")?.unwrap_or_default();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let held = finance::holds(&notes, &today);
    let subs: Vec<&crate::sync::Customer> = snap.customers.iter().filter(|c| c.subscription_id.is_some()).collect();
    let accounts = account_blocks(&ws, &subs, false).await?;
    let now = chrono::Utc::now().timestamp();
    let rows: Vec<Value> = snap
        .customers
        .iter()
        .filter(|c| c.subscription_id.is_some())
        .filter_map(|c| {
            let row = replay.rows.iter().find(|r| r.customer == c.id)?;
            let next = *row.models.get(&q.model)?.last()?;
            let total_next: i64 = row.models.get(&q.model)?.iter().sum();
            let cost: i64 = row.cost_cents.iter().sum();
            let ramp = switch::ramp_for(Some(&replay), &q.model, c);
            let blocked = price_block(&replay, &q.model, c).and_then(|p| p.3).or_else(|| accounts.get(&c.id).cloned().flatten());
            Some(json!({
                "guard": blocked,
                "switch_at": guard::switch_at(c.period_end, now.clamp(c.period_end - 31 * 86_400, c.period_end)),
                "id": c.id, "name": c.name, "plan_name": c.plan_name,
                "old": row.actual_cents.last().copied().unwrap_or(0), "next": next,
                "capped": ramp.map(|r| r.2),
                "margin_after": if total_next > 0 { margin::pct(total_next - cost, total_next) } else { 0.0 },
                "movable": c.items <= 1, "scheduled": c.schedule_id.is_some(),
                "hold": held.iter().find(|(id, _)| *id == c.id).map(|(_, n)| json!({"summary": n.summary, "until": n.until, "channel": n.channel, "link": n.link, "fictional": n.fictional, "kind": n.kind})),
            }))
        })
        .collect();
    Ok(Json(json!({"rows": rows, "stale": stale, "ramp": switch::RAMP, "cost_floor": switch::COST_FLOOR, "rules": guard::rules()})))
}

#[derive(Deserialize)]
pub(crate) struct SwitchReq {
    pub(crate) model: String,
    pub(crate) customers: Vec<String>,
}

enum SwitchFailure {
    App(ApiError),
    Approval(v1::error::V1Error),
}

impl From<ApiError> for SwitchFailure {
    fn from(error: ApiError) -> Self {
        Self::App(error)
    }
}

impl From<anyhow::Error> for SwitchFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::App(error.into())
    }
}

impl From<v1::error::V1Error> for SwitchFailure {
    fn from(error: v1::error::V1Error) -> Self {
        Self::Approval(error)
    }
}

async fn start_switch(State(app): State<App>, W(ws): W, Json(req): Json<SwitchReq>) -> R<switch::Run> {
    let run = begin_switch(app, ws, req, None).await.map_err(|error| match error {
        SwitchFailure::App(error) => error,
        SwitchFailure::Approval(error) => bad(error.status, error.message),
    })?;
    Ok(Json(run))
}

/// check and start a switch in the background, for the app and for a confirmed /v1 proposal
async fn begin_switch(app: App, ws: Arc<Ws>, req: SwitchReq, approved: Option<(String, v1::act::Execution, &v1::Principal)>) -> Result<switch::Run, SwitchFailure> {
    writable(&app, &ws, "run the switch")?;
    if ws.link.as_ref().is_some_and(|l| l.1 == oauth::AppKind::Reader) {
        return Err(bad(StatusCode::UPGRADE_REQUIRED, "Moving customers needs permission to write to your Stripe account. Review what pricelab will change, then grant it").into());
    }
    if ws.st.is_live() {
        let (_, db) = app.billing_for(&ws);
        if outcome::state(&db, &ws.id)?.and_then(|s| s.subscription).is_none() {
            return Err(bad(StatusCode::PAYMENT_REQUIRED, "Add a card on Your bill before a live switch. Nothing is charged until moved customers pay more").into());
        }
    }
    let approved = match approved {
        Some((id, plan, who)) => Some((id, plan.recheck(&ws, &req.model, &req.customers).await?, who)),
        None => None,
    };
    let (snap, p) = match approved.as_ref() {
        Some((_, plan, _)) => (plan.snapshot.clone(), plan.proposals.clone()),
        None => (
            ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?,
            ws.db.get("proposals")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Suggest pricing models first"))?,
        ),
    };
    let model = p.models.iter().find(|m| m.id == req.model)
        .ok_or_else(|| bad(StatusCode::BAD_REQUEST, "Unknown pricing model"))?;
    if model.priced_by() == pricelab_core::engine::PricedBy::Engine {
        return Err(SwitchFailure::App(bad(StatusCode::CONFLICT, "This draft contains engine-priced shapes without switchable Stripe prices. No customers were moved")));
    }
    let valid: Vec<String> =
        req.customers.iter().filter(|id| snap.customers.iter().any(|c| &c.id == *id)).cloned().collect();
    // a running price lock or custom deal from the finance notes keeps a customer where they are
    let notes: Vec<finance::Note> = ws.db.get("finance_notes")?.unwrap_or_default();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let held: Vec<(String, String)> = finance::holds(&notes, &today)
        .into_iter()
        .filter(|(id, _)| valid.iter().any(|v| v == id))
        .map(|(id, n)| {
            let until = n.until.as_deref().map(|u| format!(" until {u}")).unwrap_or_default();
            (id.to_string(), format!("Skipped {}: {}{}, per #{}", n.customer, n.kind.replace('_', " "), until, n.channel))
        })
        .collect();
    let valid: Vec<String> = valid.into_iter().filter(|v| !held.iter().any(|(id, _)| id == v)).collect();
    // locked guardrails: checked here, on the server, against stripe as it is now. a blocked customer is skipped and logged
    let replay_now: Option<Replay> = match approved.as_ref() {
        Some((_, plan, _)) => Some(plan.replay.clone()),
        None => ws.db.get("replay")?,
    };
    let picked: Vec<&crate::sync::Customer> = snap.customers.iter().filter(|c| valid.contains(&c.id)).collect();
    let accounts = match &approved {
        Some((_, plan, _)) => plan.account_guards.iter().map(|(id, block)| (id.clone(), Some(block.clone()))).collect(),
        None => account_blocks(&ws, &picked, true).await?,
    };
    let mut guarded: Vec<(String, String)> = vec![];
    let mut entries = vec![];
    for c in &picked {
        let b = replay_now.as_ref().and_then(|r| price_block(r, &req.model, c)).and_then(|p| p.3).or_else(|| accounts.get(&c.id).cloned().flatten());
        if let Some(b) = b {
            guarded.push((c.id.clone(), format!("Blocked {}: {}", c.name, b.detail)));
            entries.push(guard::Entry { at: chrono::Utc::now().timestamp(), customer: c.id.clone(), name: c.name.clone(), rule: b.rule, detail: b.detail, model: req.model.clone(), source: "switch".into(), fact: b.fact });
        }
    }
    guard::log(&ws.db, entries)?;
    let mut held: Vec<(String, String)> = held.into_iter().chain(guarded.iter().cloned()).collect();
    if let Some((_, plan, _)) = &approved {
        for customer in picked.iter().filter(|c| !plan.schedule.contains_key(&c.id) && !guarded.iter().any(|(id, _)| id == &c.id)) {
            held.push((customer.id.clone(), format!("Skipped {}: no eligible subscription", customer.name)));
        }
    }
    let valid: Vec<String> = valid.into_iter().filter(|v| !held.iter().any(|(id, _)| id == v)).collect();
    if valid.is_empty() && !guarded.is_empty() {
        return Err(bad(StatusCode::CONFLICT, format!("Every customer you picked is blocked by a locked rule. {}", guarded[0].1)).into());
    }
    if valid.is_empty() && !held.is_empty() {
        return Err(bad(StatusCode::CONFLICT, format!("Every customer you picked is on hold. {}", held[0].1)).into());
    }
    if valid.is_empty() {
        return Err(bad(StatusCode::BAD_REQUEST, "Pick at least one customer").into());
    }
    let (run_id, replay, bound_schedule, credits_meter) = match approved {
        Some((id, plan, who)) => {
            let meter = switch::CreditsMeter::read(&ws.st, &ws.cfg, model).await?;
            v1::act::authorize_dispatch(&app, &ws, who).await?;
            plan.check_local(&ws, &req.model, &req.customers)?;
            (id, Some(plan.replay), Some(plan.schedule), Some(meter))
        }
        None => (uuid::Uuid::new_v4().to_string(), ws.db.get("replay")?, None, None),
    };
    if replay.as_ref().map(|r| r.proposals_hash != p.hash).unwrap_or(true) {
        return Err(bad(StatusCode::CONFLICT, "The pricing models changed after the last replay. Replay again before you switch").into());
    }
    let model_name = model.name.clone();
    let previous = {
        let mut r = ws.switch.lock().unwrap();
        if r.status == "running" {
            return Err(bad(StatusCode::CONFLICT, "A switch is already running").into());
        }
        std::mem::replace(
            &mut *r,
            switch::Run {
                id: run_id,
                status: "running".into(),
                model_id: req.model.clone(),
                model_name,
                customers: valid.clone(),
                started_at: chrono::Utc::now().timestamp(),
                ..Default::default()
            },
        )
    };
    let _ = previous;
    {
        let mut r = ws.switch.lock().unwrap();
        for (id, why) in &held {
            r.steps.push(switch::Step { at: chrono::Utc::now().timestamp(), label: "held".into(), detail: why.clone(), object: Some(id.clone()), url: None, ok: true });
        }
    }
    let ws2 = ws.clone();
    let snap2 = snap.clone();
    tokio::spawn(async move {
        let res = switch::run(
            ws2.st.clone(),
            ws2.cfg.clone(),
            ws2.metronome.clone(),
            snap,
            p,
            replay,
            req.model,
            valid.clone(),
            ws2.switch.clone(),
            bound_schedule,
            credits_meter,
        )
        .await;
        let ok = res.is_ok();
        let run = {
            let mut r = ws2.switch.lock().unwrap();
            r.finished_at = chrono::Utc::now().timestamp();
            match res {
                Ok(()) => r.status = "done".into(),
                Err(e) => {
                    r.status = "error".into();
                    r.error = Some(format!("{e:#}"));
                }
            }
            if let Err(error) = ws2.db.put("switch_run", &*r) {
                tracing::error!(run = %r.id, "could not persist switch receipt: {error:#}");
            }
            if let Err(error) = v1::act::finish(&ws2, &r) {
                tracing::error!(run = %r.id, "could not persist proposal result: {}", error.message);
            }
            r.clone()
        };
        if ok {
            if let Err(e) = outcome::record_moved(&ws2.db, &run, &snap2) {
                tracing::warn!("could not record moved customers: {e:#}");
            }
        }
        v1::webhooks::switch_finished(&app, &ws2, &run).await;
        let _ = do_sync(&app, &ws2).await;
    });
    let started = ws.switch.lock().unwrap().clone();
    Ok(started)
}

// ---------- your bill: pricelab's outcome fee ----------

/// recovered revenue month by month, the fee, and pricelab's own invoices
async fn bill(State(app): State<App>, W(ws): W) -> R<Value> {
    let demo = is_demo(&app, &ws);
    let (st, db) = app.billing_for(&ws);
    let months = outcome::measure(&ws.st, &ws.db, &db, &ws.id).await?;
    let moved: Vec<outcome::Moved> = ws.db.get("moved")?.unwrap_or_default();
    // the public demo never creates billing objects; visitors and the owner get a real billing customer
    let state = if demo || !ws.cfg.self_billing {
        outcome::state(&db, &ws.id)?
    } else {
        Some(outcome::ensure(&st, &db, &ws.id, &account_name(&ws.account)).await?)
    };
    let invoices = if state.is_some() { outcome::invoices(&st, &db, &ws.id).await? } else { json!({"invoices": [], "next": null}) };
    // this account's own revenue, and the fee it would pay on it
    let own = state.as_ref().map(|s| s.customer.clone());
    let revenue = match outcome::revenue_month(&ws.st, &ws.db, own.as_deref()).await {
        Ok((cents, n, label)) => {
            let (fee, floor, cap) = outcome::share_fee(cents);
            json!({"cents": cents, "invoices": n, "label": label, "fee_cents": fee, "on_floor": floor, "at_cap": cap})
        }
        Err(e) => json!({"error": format!("{e:#}")}),
    };
    let local: Vec<Value> = outcome::LOCAL.iter().map(|(c, r, l)| json!({"currency": c, "per_usd": r, "label": l})).collect();
    Ok(Json(json!({
        "demo": demo,
        "live": ws.st.is_live(),
        "sandbox": st.key_mode() == "test",
        "billed_by": if app.billing.is_some() && ws.visitor { "pricelab" } else { "this sandbox" },
        "share": share_terms(),
        "revenue": revenue,
        "fee_pct": outcome::FEE_PCT,
        "cap_cents": outcome::CAP_CENTS,
        "months_covered": outcome::MONTHS,
        "moved": moved,
        "months": months,
        "state": state.map(|s| json!({
            "has_card": s.subscription.is_some(), "card": s.card, "currency": s.currency, "status": s.status,
            "test_clock": s.test_clock.is_some(), "reported": s.reported, "paid": s.paid,
            "customer_url": st.dashboard_url(&format!("customers/{}", s.customer)),
            "subscription_url": s.subscription.as_ref().map(|x| st.dashboard_url(&format!("subscriptions/{x}"))),
            "meter_url": st.dashboard_url(&format!("billing/meters/{}", s.meter)),
        })),
        "invoices": invoices["invoices"],
        "next": invoices["next"],
        "local": local,
        "tax": outcome::tax_ready(&st).await,
    })))
}

async fn bill_setup(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "add a card")?;
    let (st, db) = app.billing_for(&ws);
    outcome::ensure(&st, &db, &ws.id, &account_name(&ws.account)).await?;
    if app.billing.is_none() {
        // billed in the visitor's own sandbox: point its payment events at this server
        if let Err(e) = outcome::workspace_webhook(&st, &db, &app.base.public_url, &ws.id).await {
            tracing::warn!("no webhook in {}'s sandbox: {e:#}", crate::platform::handle(&ws.id));
        }
    }
    let url = outcome::checkout(&st, &ws.cfg, &db, &ws.id).await?;
    Ok(Json(json!({"url": url})))
}

#[derive(Deserialize)]
struct ConfirmReq {
    session_id: String,
}
async fn bill_confirm(State(app): State<App>, W(ws): W, Json(req): Json<ConfirmReq>) -> R<Value> {
    if !req.session_id.starts_with("cs_") {
        return Err(bad(StatusCode::BAD_REQUEST, "Not a checkout session id"));
    }
    let (st, db) = app.billing_for(&ws);
    let s = outcome::confirm(&st, &db, &ws.id, &req.session_id).await?;
    Ok(Json(json!({"currency": s.currency, "card": s.card})))
}

/// send measured months to the outcome meter (also runs on its own each day)
async fn bill_report(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "report your revenue")?;
    let (st, db) = app.billing_for(&ws);
    let sent = outcome::report(&st, &ws.st, &ws.db, &db, &ws.id).await?;
    Ok(Json(json!({"sent": sent.map(|(cents, n)| json!({"revenue_cents": cents, "invoices": n}))})))
}

async fn bill_close_month(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "close the month")?;
    let (st, db) = app.billing_for(&ws);
    // the month's revenue goes to the meter first, so the closing invoice carries the share
    outcome::report(&st, &ws.st, &ws.db, &db, &ws.id).await?;
    outcome::close_month(&st, &db, &ws.id).await?;
    Ok(Json(json!({"ok": true})))
}

async fn bill_portal(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "open the billing portal")?;
    let (st, db) = app.billing_for(&ws);
    Ok(Json(json!({"url": outcome::portal(&st, &ws.cfg, &db, &ws.id).await?})))
}

// ---------- the public demo's checkout: the one step a visitor may write ----------

fn client_ip(headers: &HeaderMap) -> String {
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).map(|v| v.split(',').next().unwrap_or("").trim().to_string());
    h("cf-connecting-ip").or_else(|| h("x-forwarded-for")).or_else(|| h("x-real-ip")).filter(|v| !v.is_empty()).unwrap_or_else(|| "unknown".into())
}

/// start the pricelab plan on the demo: a stripe checkout in test mode for this visit only
async fn demo_pay_start(State(app): State<App>, W(ws): W, headers: HeaderMap) -> R<Value> {
    if !is_demo(&app, &ws) {
        return Err(bad(StatusCode::BAD_REQUEST, "This is only for the public demo. Start the plan from Your bill"));
    }
    let (visit, url) = demopay::start(&ws.st, &ws.db, &app.demo_limits, &app.base.public_url, &client_ip(&headers))
        .await
        .map_err(|e| bad(StatusCode::TOO_MANY_REQUESTS, format!("{e:#}")))?;
    Ok(Json(json!({"visit": visit, "url": url})))
}

#[derive(Deserialize)]
struct DemoPayQ {
    session: Option<String>,
}
async fn demo_pay_status(State(app): State<App>, W(ws): W, Path(visit): Path<String>, Query(q): Query<DemoPayQ>) -> R<Value> {
    if !is_demo(&app, &ws) {
        return Err(bad(StatusCode::NOT_FOUND, "No such visit"));
    }
    let session = q.session.as_deref().filter(|s| s.starts_with("cs_"));
    let v = demopay::status(&ws.st, &ws.db, &visit, session, 8).await?.ok_or_else(|| bad(StatusCode::NOT_FOUND, "No such visit"))?;
    Ok(Json(json!({
        "status": v.status, "paid_at": v.paid_at, "invoice": v.invoice, "amount": v.amount, "currency": v.currency,
        "via": v.via, "events": v.events,
        "invoice_url": v.invoice.as_ref().map(|x| ws.st.dashboard_url(&format!("invoices/{x}"))),
        "has_webhook": app.base.webhook_secret.is_some(),
    })))
}

fn share_terms() -> Value {
    json!({"pct": outcome::SHARE_PCT, "floor_cents": outcome::FLOOR_CENTS, "cap_cents": outcome::SHARE_CAP_CENTS,
           "floor_revenue_cents": outcome::FLOOR_REVENUE_CENTS, "cap_revenue_cents": outcome::CAP_REVENUE_CENTS})
}

/// the public pricing page: plans, the enterprise payment links, and the licence terms in short
async fn public_pricing(State(app): State<App>) -> R<Value> {
    // the public demo bills nobody, so its enterprise links come from the demo sandbox and open a test checkout
    let demo = app.get(DEFAULT_WS).filter(|ws| is_demo(&app, ws) && !ws.st.is_live());
    let source = app.billing.clone().or_else(|| demo.as_ref().map(|ws| (ws.st.clone(), ws.db.clone())));
    let enterprise = match &source {
        Some((st, db)) => crate::enterprise::links(st, db).await.unwrap_or_else(|e| {
            tracing::warn!("enterprise links not ready: {e:#}");
            json!(null)
        }),
        None => json!(null),
    };
    // a live example from the demo business: its last 30 days of stripe revenue and the fee on it
    let example = match &demo {
        Some(ws) => match ws.db.get::<Value>("share_example")? {
            Some(v) => Some(v),
            None => match outcome::revenue_month(&ws.st, &ws.db, None).await {
                Ok((cents, n, label)) => {
                    let (fee, floor, cap) = outcome::share_fee(cents);
                    let business = ws.cfg.scope.as_ref().map(|(_, v)| v.clone()).unwrap_or_else(|| "the demo".into());
                    let v = json!({"business": business, "label": label, "revenue_cents": cents, "invoices": n, "fee_cents": fee, "on_floor": floor, "at_cap": cap});
                    if ws.db.get::<Snapshot>("snapshot")?.is_some() {
                        ws.db.put("share_example", &v)?;
                    }
                    Some(v)
                }
                Err(_) => None,
            },
        },
        None => None,
    };
    Ok(Json(json!({
        "share": share_terms(),
        "example": example,
        "fee_pct": outcome::FEE_PCT,
        "cap_cents": outcome::CAP_CENTS,
        "months": outcome::MONTHS,
        "enterprise": enterprise,
        "test_mode": source.as_ref().is_some_and(|(st, _)| !st.is_live()),
        "stripe_sign_in": app.oauth.ready(app.vault.is_some()),
    })))
}

// ---------- finance context from slack ----------

/// the pricing context plus this workspace's finance notes, for explanations
fn with_finance(ws: &Ws, ctx: Option<Context>) -> anyhow::Result<Option<Context>> {
    let notes: Vec<finance::Note> = ws.db.get("finance_notes")?.unwrap_or_default();
    if notes.is_empty() {
        return Ok(ctx);
    }
    let mut c = ctx.unwrap_or_default();
    c.finance = notes;
    Ok(Some(c))
}

/// slack finance context is part of enterprise on live accounts; sandboxes can try it
async fn finance_allowed(app: &App, ws: &Ws) -> Result<(), ApiError> {
    if !ws.st.is_live() {
        return Ok(());
    }
    if crate::licence::configured().and_then(|t| crate::licence::verify(&t, chrono::Utc::now().timestamp()).ok()).is_some_and(|l| l.plan == "enterprise") {
        return Ok(());
    }
    let email = ws.account["email"].as_str().unwrap_or("");
    if let Some((st, _)) = &app.billing {
        if crate::enterprise::active(st, email).await {
            return Ok(());
        }
    }
    Err(bad(StatusCode::PAYMENT_REQUIRED, "Slack finance context is part of Enterprise on a live account. Your sandbox can try it for free"))
}

async fn finance_get(State(app): State<App>, W(ws): W) -> R<Value> {
    let link: Option<finance::Link> = app.accounts.get(&finance::key(&ws.id))?;
    let notes: Vec<finance::Note> = ws.db.get("finance_notes")?.unwrap_or_default();
    Ok(Json(json!({
        "demo": is_demo(&app, &ws),
        "live": ws.st.is_live(),
        "slack_ready": app.slack.ready() && app.vault.is_some(),
        "connected": link.map(|l| json!({"team": l.team, "channels": l.channels, "read_at": l.read_at})),
        "notes": notes,
        "has_ai": ws.cfg.llm_key.is_some(),
        "scopes": finance::SCOPES,
    })))
}

async fn slack_start(State(app): State<App>, W(ws): W) -> Response {
    let (Some(id), true) = (app.slack.client_id.clone(), app.vault.is_some()) else { return redirect("/finance?slack=not_set_up") };
    if is_demo(&app, &ws) {
        return redirect("/finance?slack=demo");
    }
    let state = uuid::Uuid::new_v4().simple().to_string();
    let callback = format!("{}/auth/slack/callback", app.base.public_url.trim_end_matches('/'));
    let mut res = redirect(&finance::authorize_url(&id, &state, &callback));
    let cookie = format!("pl_slack={state}; Path=/auth/slack; HttpOnly; SameSite=Lax; Max-Age=900{}", secure(&app));
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    res
}

async fn slack_callback(State(app): State<App>, headers: HeaderMap, W(ws): W, Query(q): Query<CallbackQuery>) -> Response {
    let back = |m: &str| redirect(&format!("/finance?slack_error={}", urlencode(m)));
    if let Some(e) = q.error {
        return back(&format!("Slack sign-in was cancelled ({e})"));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else { return back("Slack sent no sign-in code") };
    let cookie = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()).unwrap_or("").split(';').find_map(|p| p.trim().strip_prefix("pl_slack=").map(String::from));
    if cookie.as_deref() != Some(state.as_str()) {
        return back("This sign-in link expired or was opened in another browser. Start again");
    }
    let Some(vault) = app.vault.clone() else { return back("Slack is not set up on this server") };
    let callback = format!("{}/auth/slack/callback", app.base.public_url.trim_end_matches('/'));
    match finance::exchange(&app.slack, &code, &callback).await {
        Ok((token, team, url)) => {
            let sealed = match vault.seal(&token) {
                Ok(s) => s,
                Err(e) => return back(&format!("{e:#}")),
            };
            let link = finance::Link { team, team_url: url, token: sealed, channels: vec![], read_at: None };
            if let Err(e) = app.accounts.put(&finance::key(&ws.id), &link) {
                return back(&format!("{e:#}"));
            }
            redirect("/finance?connected=1")
        }
        Err(e) => back(&format!("{e:#}")),
    }
}

fn slack_token(app: &App, ws: &Ws) -> Result<(finance::Link, String), ApiError> {
    let link: finance::Link = app.accounts.get(&finance::key(&ws.id))?.ok_or_else(|| bad(StatusCode::CONFLICT, "Connect Slack first"))?;
    let vault = app.vault.clone().ok_or_else(|| bad(StatusCode::SERVICE_UNAVAILABLE, "Slack is not set up on this server"))?;
    let token = vault.open(&link.token)?;
    Ok((link, token))
}

async fn finance_channels(State(app): State<App>, W(ws): W) -> R<Value> {
    finance_allowed(&app, &ws).await?;
    let (_, token) = slack_token(&app, &ws)?;
    Ok(Json(json!({"channels": finance::channels(&token).await?})))
}

#[derive(Deserialize)]
struct PickReq {
    channels: Vec<(String, String)>,
}
async fn finance_pick(State(app): State<App>, W(ws): W, Json(req): Json<PickReq>) -> R<Value> {
    finance_allowed(&app, &ws).await?;
    let (mut link, _) = slack_token(&app, &ws)?;
    link.channels = req.channels.into_iter().take(20).collect();
    app.accounts.put(&finance::key(&ws.id), &link)?;
    Ok(Json(json!({"ok": true})))
}

/// read the picked channels and extract notes. edited notes stay; the rest are replaced
async fn finance_read(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "read Slack")?;
    finance_allowed(&app, &ws).await?;
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first, so pricelab knows your customers"))?;
    let (mut link, token) = slack_token(&app, &ws)?;
    if link.channels.is_empty() {
        return Err(bad(StatusCode::BAD_REQUEST, "Pick at least one channel"));
    }
    let messages = finance::read(&link, &token, 90).await?;
    let fresh = finance::extract(&ws.id, &ws.cfg, &snap, &messages, false).await?;
    drop(messages);
    let mut notes: Vec<finance::Note> = ws.db.get::<Vec<finance::Note>>("finance_notes")?.unwrap_or_default().into_iter().filter(|n| n.edited && !n.fictional).collect();
    notes.extend(fresh);
    for (i, n) in notes.iter_mut().enumerate() {
        n.id = format!("n{}", i + 1);
    }
    ws.db.put("finance_notes", &notes)?;
    link.read_at = Some(chrono::Utc::now().timestamp());
    app.accounts.put(&finance::key(&ws.id), &link)?;
    Ok(Json(json!({"notes": notes})))
}

/// the labelled fictional example: the same extraction, on messages pricelab wrote about the demo's customers
async fn finance_example(State(app): State<App>, W(ws): W) -> R<Value> {
    if let Some(n) = ws.db.get::<Vec<finance::Note>>("finance_notes")?.filter(|n| is_demo(&app, &ws) && !n.is_empty()) {
        return Ok(Json(json!({"notes": n})));
    }
    let notes = demo_finance(&ws).await?;
    Ok(Json(json!({"notes": notes})))
}

async fn demo_finance(ws: &Ws) -> anyhow::Result<Vec<finance::Note>> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| anyhow::anyhow!("Check margin first"))?;
    let notes = finance::extract(&ws.id, &ws.cfg, &snap, &finance::example_messages(&snap), true).await?;
    ws.db.put("finance_notes", &notes)?;
    Ok(notes)
}

async fn finance_save(State(app): State<App>, W(ws): W, Json(notes): Json<Vec<finance::Note>>) -> R<Value> {
    writable(&app, &ws, "edit finance notes")?;
    let known: Vec<finance::Note> = ws.db.get("finance_notes")?.unwrap_or_default();
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    let mut out = vec![];
    for (i, mut n) in notes.into_iter().take(200).enumerate() {
        let before = known.iter().find(|k| k.id == n.id);
        // links and the fictional label come from what pricelab read, never from the browser
        n.link = before.and_then(|b| b.link.clone());
        n.fictional = before.is_some_and(|b| b.fictional);
        n.channel = before.map(|b| b.channel.clone()).unwrap_or_else(|| "added by hand".into());
        n.edited = before.is_none_or(|b| b != &n) || before.is_some_and(|b| b.edited);
        if let Some(id) = &n.customer_id {
            match snap.as_ref().and_then(|s| s.customers.iter().find(|c| &c.id == id)) {
                Some(c) => n.customer = c.name.clone(),
                None => n.customer_id = None,
            }
        }
        n.summary = n.summary.chars().take(300).collect();
        n.until = n.until.filter(|u| chrono::NaiveDate::parse_from_str(u, "%Y-%m-%d").is_ok());
        n.id = format!("n{}", i + 1);
        out.push(n);
    }
    ws.db.put("finance_notes", &out)?;
    Ok(Json(json!({"notes": out})))
}

async fn finance_disconnect(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "disconnect Slack")?;
    app.accounts.del(&finance::key(&ws.id))?;
    ws.db.del("finance_notes")?;
    Ok(Json(json!({"ok": true})))
}

// ---------- continue with stripe ----------

async fn auth_status(State(app): State<App>, headers: HeaderMap) -> R<Value> {
    no_api_key(&app, &headers)?;
    let ws = cookie_ws(&headers).and_then(|id| app.get(&id));
    let link = ws.as_ref().and_then(|w| w.link.clone());
    let acct: Option<oauth::Account> = link.as_ref().and_then(|(a, _)| app.accounts.get(&oauth::key(a)).ok().flatten());
    Ok(Json(json!({
        "stripe_sign_in": app.oauth.ready(app.vault.is_some()),
        "switch_app": app.oauth.switch_url.is_some(),
        "signed_in": acct.as_ref().map(|a| json!({"account": a.account, "email": a.email, "name": a.name, "livemode": a.livemode, "app": a.app})),
        "consent": oauth::switch_consent().iter().map(|(t, d)| json!({"title": t, "detail": d})).collect::<Vec<_>>(),
        "licence": crate::licence::configured().map(|t| match crate::licence::verify(&t, chrono::Utc::now().timestamp()) {
            Ok(l) => json!({"ok": true, "licensee": l.licensee, "expires_at": l.expires_at}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        }),
    })))
}

#[derive(Deserialize)]
struct StartQuery {
    app: Option<String>,
}

const STATE_COOKIE: &str = "pl_oauth";

fn redirect(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, HeaderValue::from_str(to).unwrap_or(HeaderValue::from_static("/")))]).into_response()
}

fn secure(app: &App) -> &'static str {
    if app.base.public_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    }
}

async fn stripe_start(State(app): State<App>, Query(q): Query<StartQuery>) -> Response {
    let kind = q.app.as_deref().and_then(oauth::AppKind::parse).unwrap_or(oauth::AppKind::Reader);
    let (Some(base), true) = (app.oauth.url(kind), app.vault.is_some()) else {
        return redirect("/connect?stripe=not_set_up");
    };
    let state = format!("{}.{}", uuid::Uuid::new_v4().simple(), kind.name());
    let callback = format!("{}/auth/stripe/callback", app.base.public_url.trim_end_matches('/'));
    let Ok(url) = oauth::authorize_url(base, &state, &callback) else {
        return redirect("/connect?stripe=not_set_up");
    };
    let mut res = redirect(&url);
    let cookie = format!("{STATE_COOKIE}={state}; Path=/auth/stripe; HttpOnly; SameSite=Lax; Max-Age=900{}", secure(&app));
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    res
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn state_cookie(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k == STATE_COOKIE).then(|| v.to_string())
    })
}

fn fail(reason: &str) -> Response {
    redirect(&format!("/connect?stripe_error={}", urlencode(reason)))
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn stripe_callback(State(app): State<App>, headers: HeaderMap, Query(q): Query<CallbackQuery>) -> Response {
    if let Some(e) = q.error {
        return fail(&format!("Stripe sign-in was cancelled ({e})"));
    }
    if let Err(e) = no_api_key(&app, &headers) {
        return e.into_response();
    }
    let (Some(code), Some(state)) = (q.code, q.state) else { return fail("Stripe sent no sign-in code") };
    if state_cookie(&headers).as_deref() != Some(state.as_str()) {
        return fail("This sign-in link expired or was opened in another browser. Start again");
    }
    let kind = state.rsplit('.').next().and_then(oauth::AppKind::parse).unwrap_or(oauth::AppKind::Reader);
    let (Some(vault), Some(owner)) = (app.vault.clone(), app.oauth.owner_key.clone()) else {
        return fail("Stripe sign-in is not set up on this server");
    };
    let tok = match oauth::exchange(&owner, &[("grant_type", "authorization_code"), ("code", &code)]).await {
        Ok(t) => t,
        Err(e) => return fail(&format!("{e:#}")),
    };
    // live data goes through the licence check before any token is stored or used
    let licence = match oauth::admit(&tok, crate::licence::configured().as_deref(), chrono::Utc::now().timestamp()) {
        Ok(l) => l,
        Err(e) => return fail(&e.to_string()),
    };
    match connect_oauth(&app, &vault, tok, kind, licence, cookie_ws(&headers)).await {
        Ok((id, upgraded)) => {
            let mut res = redirect(if upgraded { "/switch?granted=1" } else { "/?signed_in=1" });
            let cookie = format!("{COOKIE}={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}", 30 * 86_400, secure(&app));
            res.headers_mut().append(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
            let clear = format!("{STATE_COOKIE}=; Path=/auth/stripe; HttpOnly; SameSite=Lax; Max-Age=0{}", secure(&app));
            res.headers_mut().append(header::SET_COOKIE, HeaderValue::from_str(&clear).unwrap());
            res
        }
        Err(e) => fail(&format!("{e:#}")),
    }
}

fn oauth_cfg(app: &App, access: String, kind: oauth::AppKind, live: Option<(String, crate::licence::Licence)>) -> Config {
    let mut cfg = app.base.clone();
    cfg.stripe_key = Some(access);
    cfg.stripe_account = None;
    cfg.scope = None;
    cfg.metronome_key = None;
    cfg.llm_key = if app.base.shared_llm { app.base.llm_key.clone() } else { None };
    cfg.oauth_app = Some(kind.name().into());
    if let Some((acct, lic)) = live {
        cfg.live_account = Some(acct);
        cfg.licence = Some(lic);
    }
    cfg
}

/// the workspace a Stripe sign-in reuses, if any: the account's last one, else this browser's
/// current one if it is the same account. a workspace is one Stripe account in one mode, so a
/// sign-in in the other mode reuses neither and gets its own workspace and database
/// a closed (disconnected) workspace is never reused: the account's last one must still be open,
/// in memory or with its session on disk
fn signed_in_ws(app: &App, previous: Option<&oauth::Account>, account: &str, livemode: bool, current: Option<String>) -> Option<String> {
    let open = |id: &String| {
        !is_closed(app, id).unwrap_or(true) && (app.get(id).is_some() || app.accounts.get::<String>(&oauth::session_key(id)).ok().flatten().as_deref() == Some(account))
    };
    previous
        .filter(|a| a.livemode == livemode)
        .map(|a| a.ws.clone())
        .filter(open)
        .or(current.filter(|c| !is_closed(app, c).unwrap_or(true) && app.get(c).is_some_and(|w| w.st.is_live() == livemode && w.link.as_ref().is_some_and(|l| l.0 == account))))
}

/// the Stripe account whose session may rebuild this workspace: its session record, and only
/// while that account's sign-in still points at this workspace (a sign-in in the other mode
/// moves it to that mode's workspace)
fn restorable_account(app: &App, id: &str) -> Option<String> {
    if is_closed(app, id).unwrap_or(true) {
        return None;
    }
    let acct: String = app.accounts.get(&oauth::session_key(id)).ok()??;
    let current: oauth::Account = app.accounts.get(&oauth::key(&acct)).ok()??;
    if current.ws != id {
        tracing::info!("session restore skipped: the account now signs in to another workspace");
        return None;
    }
    Some(acct)
}

/// a signed-in account becomes a workspace. signing in again, or granting the switch app,
/// keeps the same workspace so its checks and replays stay
async fn connect_oauth(
    app: &App,
    vault: &Vault,
    tok: oauth::TokenResponse,
    kind: oauth::AppKind,
    licence: Option<crate::licence::Licence>,
    current: Option<String>,
) -> anyhow::Result<(String, bool)> {
    let previous: Option<oauth::Account> = app.accounts.get(&oauth::key(&tok.stripe_user_id))?;
    let mut id = signed_in_ws(app, previous.as_ref(), &tok.stripe_user_id, tok.livemode, current)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let live = licence.map(|l| (tok.stripe_user_id.clone(), l));
    let upgraded = kind == oauth::AppKind::Switch && previous.is_some_and(|p| p.app == oauth::AppKind::Reader);
    // a second pass only when the chosen workspace was closed while Stripe answered; a fresh id
    // is never closed, so the second pass commits
    for _ in 0..2 {
        let cfg = oauth_cfg(app, tok.access_token.clone(), kind, live.clone());
        let db = match app.get(&id) {
            Some(w) => w.db.clone(),
            None => ws_db(app, &id)?,
        };
        if app.get(&id).is_none() {
            // a connected workspace collects only from its own adapters, never the server's env keys
            let mut policy = db.spend_policy()?;
            policy.collectors = crate::sources::workspace_sources(&id, &cfg).ids();
            crate::sources::update_spend_policy(&db, &policy)?;
        }
        let ws = make_ws(&id, cfg, db, true).await?;
        match commit_sign_in(app, vault, &tok, kind, ws)? {
            None => return Ok((id, upgraded)),
            Some(closed) => {
                drop(closed);
                tracing::info!("the workspace a sign-in chose was closed while Stripe answered; it gets a new one");
                // the sign-in opened (and so made) the database again after disconnect removed it
                remove_ws_store(app, &id);
                id = uuid::Uuid::new_v4().to_string();
            }
        }
    }
    anyhow::bail!("The sign-in could not get an open workspace. Try again")
}

/// the last step of a sign-in, after Stripe answered: in one step with a workspace's retirement,
/// a workspace closed while the sign-in waited is not used (it comes back to the caller, nothing
/// is stored); otherwise the sign-in is stored and the workspace goes in memory
fn commit_sign_in(app: &App, vault: &Vault, tok: &oauth::TokenResponse, kind: oauth::AppKind, ws: Ws) -> anyhow::Result<Option<Ws>> {
    let _records = oauth::records_lock();
    // a failed read fails the sign-in: the workspace may be open, so nothing is removed or replaced
    if is_closed(app, &ws.id)? {
        return Ok(Some(ws));
    }
    let email = ws.account["email"].as_str().unwrap_or("").to_string();
    let name = account_name(&ws.account);
    oauth::save(&app.accounts, vault, tok, kind, &email, &name, &ws.id)?;
    app.workspaces.write().unwrap().insert(ws.id.clone(), Arc::new(ws));
    Ok(None)
}

/// after a restart a signed-in browser gets its workspace back from the sealed refresh token
async fn restore_session(app: &App, id: &str) -> Option<Arc<Ws>> {
    if app.gov.deletion(id).await.ok().flatten().is_some_and(|d| d.purged_at.is_some()) {
        return None;
    }
    if let Some(ws) = restore_sealed(app, id).await {
        return Some(ws);
    }
    let vault = app.vault.clone()?;
    let acct = restorable_account(app, id)?;
    let (a, access) = oauth::refresh(&app.accounts, &vault, &app.oauth, &acct, id, None).await.map_err(|e| tracing::warn!("session restore failed: {e:#}")).ok()?;
    let live = if a.livemode { Some((a.account.clone(), crate::licence::allow_live(&a.account).ok()?)) } else { None };
    let cfg = oauth_cfg(app, access, a.app, live);
    let db = ws_db(app, id).ok()?;
    let mut policy = db.spend_policy().ok()?;
    policy.collectors = crate::sources::workspace_sources(id, &cfg).ids();
    crate::sources::update_spend_policy(&db, &policy).map_err(|err| tracing::warn!(workspace = id, "could not update saved spend policy: {err:#}")).ok()?;
    let ws = Arc::new(make_ws(id, cfg, db, true).await.ok()?);
    install_restored(app, id, &acct, ws)
}

/// a restored workspace goes back in memory only if it is still the account's open workspace in
/// the same mode: a disconnect (or a sign-in elsewhere) that landed during the restore wins. the
/// check runs under the lock disconnect takes to remove it
fn install_restored(app: &App, id: &str, acct: &str, ws: Arc<Ws>) -> Option<Arc<Ws>> {
    let mut map = app.workspaces.write().unwrap();
    let mode = app.accounts.get::<oauth::Account>(&oauth::key(acct)).ok().flatten().map(|a| a.livemode);
    if restorable_account(app, id).as_deref() != Some(acct) || mode != Some(ws.st.is_live()) {
        drop(map);
        tracing::info!("session restore dropped: the workspace was closed or moved while it was restored");
        if app.accounts.get::<i64>(&closed_key(id)).ok().flatten().is_some() {
            // the restore opened (and so made) the database file again after disconnect removed it
            remove_ws_store(app, id);
        }
        return None;
    }
    map.insert(id.to_string(), ws.clone());
    Some(ws)
}

/// a pasted-key workspace made on another server (postgres with a master key only)
async fn restore_sealed(app: &App, id: &str) -> Option<Arc<Ws>> {
    app.gov.pg()?;
    app.gov.envelope.as_ref()?;
    // a closed id never comes back, from any server (a failed read counts as closed)
    if is_closed(app, id).unwrap_or(true) {
        return None;
    }
    let json = app.gov.get_secret(id, CONNECT_SECRET).await.map_err(|e| tracing::warn!("sealed workspace keys did not open: {e:#}")).ok()??;
    let req: SealedConnect = serde_json::from_str(&json).ok()?;
    let req = ConnectReq { stripe_key: req.stripe_key, metronome_key: req.metronome_key, llm_key: req.llm_key, llm_model: req.llm_model, demo_scope: req.demo_scope };
    let cfg = connect_cfg(app, &req);
    let ws = Arc::new(make_ws(id, cfg, ws_db(app, id).ok()?, true).await.map_err(|e| tracing::warn!("sealed workspace did not restore: {e:#}")).ok()?);
    let mut map = app.workspaces.write().unwrap();
    // a disconnect that landed while it was rebuilt wins
    if is_closed(app, id).unwrap_or(true) {
        drop(map);
        tracing::info!("sealed restore dropped: the workspace was closed while it was restored");
        // the rebuild may have written rows after disconnect removed them
        remove_ws_store(app, id);
        return None;
    }
    map.insert(id.to_string(), ws.clone());
    Some(ws)
}

/// refresh access tokens before they expire (stripe gives one hour)
pub async fn refresh_tokens(app: &App) {
    let Some(vault) = app.vault.clone() else { return };
    let linked: Vec<Arc<Ws>> = app.workspaces.read().unwrap().values().filter(|w| w.link.is_some()).cloned().collect();
    for ws in linked {
        let acct = ws.link.as_ref().unwrap().0.clone();
        // only the workspace the account signs in to now, in that mode: after a sign-in in the
        // other mode the older workspace keeps its own (expiring) token, never the new mode's
        let due = app
            .accounts
            .get::<oauth::Account>(&oauth::key(&acct))
            .ok()
            .flatten()
            .is_some_and(|a| a.ws == ws.id && a.livemode == ws.st.is_live() && a.expires_at - chrono::Utc::now().timestamp() < 900);
        if !due {
            continue;
        }
        match oauth::refresh(&app.accounts, &vault, &app.oauth, &acct, &ws.id, Some(ws.st.is_live())).await {
            Ok((_, access)) => ws.st.set_key(access),
            Err(e) => tracing::warn!("token refresh failed for {acct}: {e:#}"),
        }
    }
}

#[derive(Deserialize)]
struct ActivityQuery {
    after: Option<u64>,
}

/// the under the hood feed: every stripe, metronome and llm call with its reason
async fn activity(State(app): State<App>, W(ws): W, Query(q): Query<ActivityQuery>) -> Json<Value> {
    let (mut items, totals, last) = crate::activity::since(&ws.id, q.after.unwrap_or(0), 400);
    if is_demo(&app, &ws) {
        for e in items.iter_mut() {
            if e.object.as_deref().is_some_and(|o| o.starts_with("acct_")) {
                e.object = None;
            }
        }
    }
    Json(json!({
        "items": items,
        "last": last,
        "totals": {"stripe": totals[0], "metronome": totals[1], "ai": totals[2], "providers": totals[3]},
    }))
}

/// ai cost by model, read back from the metronome cost ledger (last 30 days)
async fn metronome_ledger(W(ws): W) -> R<Value> {
    let Some(m) = &ws.metronome else { return Ok(Json(json!({"enabled": false}))) };
    let m = &m.why("Margin: AI cost by model, read back from the Metronome cost ledger");
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    let to = snap.map(|s| s.as_of).unwrap_or_else(|| chrono::Utc::now().timestamp());
    let (metric, customer) = match ws.db.get::<(String, String)>("metronome_ledger")? {
        Some(ids) => ids,
        None => {
            let metric = m
                .ensure_metric(crate::metronome::COST_METRIC, crate::metronome::COST_EVENT, "cost_micros", &["model", "feature"])
                .await?;
            let customer = m.ensure_ledger_customer().await?;
            ws.db.put("metronome_ledger", &(metric.clone(), customer.clone()))?;
            (metric, customer)
        }
    };
    let rows = m.cost_by_model(&customer, &metric, to - 30 * 86_400, to).await?;
    let by_model: Vec<Value> = rows
        .into_iter()
        .map(|(model, micros)| json!({"model": model, "cost_cents": (micros / 10_000.0).round() as i64}))
        .collect();
    Ok(Json(json!({"enabled": true, "customer": customer, "metric": metric, "by_model": by_model, "from": to - 30 * 86_400, "to": to})))
}

/// who may send cost: the ingest token when one is set, else any workspace but the look-only demo
fn ingest_allowed(app: &App, ws: &Ws, headers: &HeaderMap, what: &str) -> Result<(), ApiError> {
    let Some(token) = &app.ingest_token else {
        return writable(app, ws, what);
    };
    check_ingest_token(token, headers)
}

fn audr_ingest_allowed(demo: bool, token: Option<&str>, headers: &HeaderMap) -> Result<(), ApiError> {
    write_allowed(demo, "send AUDR records")?;
    token.map_or(Ok(()), |token| check_ingest_token(token, headers))
}

fn check_ingest_token(token: &str, headers: &HeaderMap) -> Result<(), ApiError> {
    if !matches!(auth_header(headers), AuthHeader::One(v) if is_legacy_field(token, v)) {
        return Err(bad(StatusCode::UNAUTHORIZED, "Bad ingest token"));
    }
    Ok(())
}

fn valid_cost_event(e: &CostEvent, now: i64) -> bool {
    (0..=100_000_000).contains(&e.cost_micros)
        && e.ts > now - 400 * 86_400
        && e.ts < now + 86_400
        && [&e.id, &e.customer, &e.feature, &e.model].iter().all(|s| !s.is_empty() && s.len() <= 200)
        && e.input_tokens >= 0
        && e.output_tokens >= 0
        // src: ids belong to cost pricelab collects from the providers itself
        && !e.id.starts_with("src:")
}

async fn cost_events(State(app): State<App>, access: Access<Ingest>, headers: HeaderMap, Json(events): Json<Vec<CostEvent>>) -> R<Value> {
    let ws = access.ws;
    match access.via {
        Via::Key => write_allowed(is_demo(&app, &ws), "send cost events")?,
        Via::Legacy | Via::Session => ingest_allowed(&app, &ws, &headers, "send cost events")?,
    }
    if events.len() > 5000 {
        return Err(bad(StatusCode::PAYLOAD_TOO_LARGE, "Send at most 5000 events per call"));
    }
    let now = chrono::Utc::now().timestamp();
    if let Some(bad_one) = events.iter().find(|e| !valid_cost_event(e, now)) {
        return Err(bad(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("event {} is out of range: cost_micros 0 to 100000000, ts within the last 400 days, short ids that do not start with src:", bad_one.id.chars().take(40).collect::<String>()),
        ));
    }
    let n = ws.db.insert_costs(&events)?;
    Ok(Json(json!({"stored": n})))
}

/// AUDR records (https://openaudr.dev): one record, a JSON array, or NDJSON.
/// pricelab is the sink: dedupe on record_id, merge on (customer, run_id, span_id)
async fn audr_records(State(app): State<App>, access: Access<Ingest>, headers: HeaderMap, body: String) -> R<Value> {
    let ws = access.ws;
    match access.via {
        Via::Key => write_allowed(is_demo(&app, &ws), "send AUDR records")?,
        Via::Legacy | Via::Session => audr_ingest_allowed(is_demo(&app, &ws), app.ingest_token.as_deref(), &headers)?,
    }
    let values = crate::audr::split_body(&body).map_err(|m| bad(StatusCode::BAD_REQUEST, m))?;
    if values.len() > 5000 {
        return Err(bad(StatusCode::PAYLOAD_TOO_LARGE, "Send at most 5000 records per call"));
    }
    let now = chrono::Utc::now().timestamp();
    let (mut keep, mut ignored) = (vec![], vec![]);
    for (i, v) in values.iter().enumerate() {
        match crate::audr::parse(v, now) {
            Ok(crate::audr::Parsed::Keep(r)) => keep.push(r),
            Ok(crate::audr::Parsed::Ignore { record_id, reason }) => ignored.push(json!({"record_id": record_id, "reason": reason})),
            Err(m) => {
                let id = v.get("record_id").and_then(Value::as_str).map(|s| s.chars().take(64).collect::<String>());
                let which = id.map(|id| format!("record {} ({id})", i + 1)).unwrap_or_else(|| format!("record {}", i + 1));
                return Err(bad(StatusCode::BAD_REQUEST, format!("{which}: {m}")));
            }
        }
    }
    let out = ws.db.ingest_audr(&keep)?.map_err(|m| bad(StatusCode::BAD_REQUEST, m))?;
    // the runs this batch touched, counted with the pricing ontology's outcome rule
    let runs: Vec<_> = keep.iter().map(|r| (r.customer.as_str(), r.run_id.as_str()))
        .collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let rows = if runs.is_empty() { vec![] } else { ws.db.audr_task_rows(None, &runs, 0, 0)? };
    let (resolved, total) = crate::ontology::count_tasks(&crate::ontology::outcome_rule(&ws.db), &rows);
    Ok(Json(json!({
        "stored": out.stored, "duplicates": out.duplicates, "unpriced": out.unpriced, "ignored": ignored,
        "tasks": {"resolved": resolved, "total": total},
    })))
}

#[derive(Deserialize)]
struct CheckQuery {
    customer: String,
    model: String,
}

/// the pricing harness asks before a model call: allow, downgrade or cap.
/// read only, so it answers on the demo too; the demo's rule stays off
async fn harness_check(app: &App, access: Access<Policy>, headers: &HeaderMap, q: CheckQuery) -> R<Value> {
    let ws = &access.ws;
    if !matches!(access.via, Via::Key) && app.ingest_token.is_some() {
        ingest_allowed(app, ws, headers, "check calls")?;
    }
    for (name, v) in [("customer", &q.customer), ("model", &q.model)] {
        if v.trim().is_empty() || v.len() > 200 {
            return Err(bad(StatusCode::BAD_REQUEST, format!("{name} must be 1 to 200 characters")));
        }
    }
    let d = crate::harness::check(&ws.db, &q.customer, &q.model)?;
    if d.losing {
        tracing::info!(customer = %q.customer, model = %q.model, decision = ?d.decision, "harness check: losing customer");
    }
    Ok(Json(json!(d)))
}

async fn harness_check_get(State(app): State<App>, access: Access<Policy>, headers: HeaderMap, Query(q): Query<CheckQuery>) -> R<Value> {
    harness_check(&app, access, &headers, q).await
}

async fn harness_check_post(State(app): State<App>, access: Access<Policy>, headers: HeaderMap, Json(q): Json<CheckQuery>) -> R<Value> {
    harness_check(&app, access, &headers, q).await
}

async fn harness_rule_get(access: Access<Policy>) -> R<Value> {
    Ok(Json(json!(crate::harness::rule(&access.ws.db)?)))
}

async fn harness_rule_set(State(app): State<App>, W(ws): W, Json(rule): Json<crate::harness::Rule>) -> R<Value> {
    writable(&app, &ws, "change the harness rule")?;
    rule.check().map_err(|m| bad(StatusCode::BAD_REQUEST, m))?;
    crate::harness::save_rule(&ws.db, &rule)?;
    Ok(Json(json!(rule)))
}

/// the approved pricing ontology, else the saved draft, else a draft built now
/// and not saved (so the look-only demo can show one too)
async fn ontology_get(access: Access<OntologyRead>) -> R<Value> {
    let ws = access.ws;
    if let Some(o) = crate::ontology::approved(&ws.db)? {
        let pending = crate::ontology::draft(&ws.db)?.is_some();
        let mut doc = serde_json::to_value(o).map_err(anyhow::Error::from)?;
        v1::display_value(&mut doc, &ws.id);
        return Ok(Json(json!({"ontology": doc, "draft_pending": pending})));
    }
    if let Some(d) = crate::ontology::draft(&ws.db)? {
        return Ok(Json(json!({"ontology": d, "saved": true})));
    }
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    let d = crate::ontology::build_draft(snap.as_ref(), &ws.db, target_margin(&ws), chrono::Utc::now().timestamp())?;
    Ok(Json(json!({"ontology": d, "saved": false})))
}

/// the ontology the MCP tool reports: (document, approved, saved), same order as GET /api/ontology
fn current_ontology(ws: &Ws) -> anyhow::Result<(Value, bool, bool)> {
    if let Some(o) = crate::ontology::approved(&ws.db)? {
        let mut doc = serde_json::to_value(o).map_err(anyhow::Error::from)?;
        v1::display_value(&mut doc, &ws.id);
        return Ok((doc, true, true));
    }
    if let Some(d) = crate::ontology::draft(&ws.db)? {
        return Ok((serde_json::to_value(d)?, false, true));
    }
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    let d = crate::ontology::build_draft(snap.as_ref(), &ws.db, target_margin(ws), chrono::Utc::now().timestamp())?;
    Ok((serde_json::to_value(d)?, false, false))
}

async fn ontology_draft(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "draft a pricing ontology")?;
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    let d = crate::ontology::build_draft(snap.as_ref(), &ws.db, target_margin(&ws), chrono::Utc::now().timestamp())?;
    crate::ontology::save_draft(&ws.db, &d)?;
    Ok(Json(json!({"ontology": d, "saved": true})))
}

#[derive(Deserialize)]
struct ApproveIn {
    approved_by: String,
    /// an edited copy; without it the saved draft is approved
    #[serde(default)]
    ontology: Option<crate::ontology::Ontology>,
}

async fn ontology_approve(State(app): State<App>, W(ws): W, Json(body): Json<ApproveIn>) -> R<Value> {
    writable(&app, &ws, "approve a pricing ontology")?;
    let o = crate::ontology::approve(&ws.db, body.ontology, &body.approved_by, chrono::Utc::now().timestamp())?
        .map_err(|error| match error {
            crate::ontology::ApproveError::NoDraft => bad(StatusCode::CONFLICT, "No draft to approve. POST /api/ontology/draft first"),
            crate::ontology::ApproveError::Invalid(message) => bad(StatusCode::BAD_REQUEST, message),
        })?;
    Ok(Json(json!({"ontology": o})))
}

// ---- workspace api keys ----

/// who may manage a workspace's keys: whoever holds its session (the browser cookie), and for the
/// server's own workspace the holder of the ingest token when one is set, so a key never opens
/// more than that token did. an api key cannot manage keys
/// with no ingest token the server's own workspace is open to every write, keys included (the
/// self-host rule); a key made in that state is marked and stops working once a token is set
fn key_admin(app: &App, ws: &Ws, headers: &HeaderMap) -> Result<(), Response> {
    let cred = credential(app, headers);
    if let Cred::Key(_) = cred {
        return Err(refusal(StatusCode::FORBIDDEN, "forbidden", "An api key cannot manage api keys"));
    }
    if ws.id == DEFAULT_WS && app.ingest_token.is_some() && !matches!(cred, Cred::Legacy) {
        return Err(refusal(StatusCode::UNAUTHORIZED, "error", "Managing this workspace's keys needs the ingest token (PRICELAB_INGEST_TOKEN) as a bearer"));
    }
    Ok(())
}

fn key_view(k: &crate::keys::KeyRecord) -> Value {
    json!({
        "id": k.id, "name": k.name, "prefix": k.prefix, "environment": k.environment,
        "scopes": k.scopes, "created_at": k.created_at, "last_used_at": k.last_used_at, "revoked_at": k.revoked_at,
    })
}

async fn keys_list(State(app): State<App>, W(ws): W, headers: HeaderMap) -> Result<Json<Value>, Response> {
    key_admin(&app, &ws, &headers)?;
    let list = app.keys.list(&crate::keys::WorkspaceId::new(&ws.id)).map_err(|e| ApiError::from(e).into_response())?;
    Ok(Json(json!({"enabled": app.keys.enabled(), "environment": ws_env(&ws), "keys": list.iter().map(key_view).collect::<Vec<_>>()})))
}

#[derive(Deserialize)]
struct NewKey {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    scopes: Option<Vec<String>>,
    #[serde(default)]
    environment: Option<String>,
}

/// every scope word, for error messages: "a, b and c"
fn scope_words() -> String {
    let words: Vec<&str> = crate::keys::Scope::ALL.iter().map(|s| s.as_str()).collect();
    match words.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => words.join(""),
    }
}

async fn keys_create(State(app): State<App>, W(ws): W, caller: Option<axum::Extension<gate::Caller>>, headers: HeaderMap, Json(req): Json<NewKey>) -> Result<Json<Value>, Response> {
    use crate::keys::{Environment, Scope};
    key_admin(&app, &ws, &headers)?;
    write_allowed(is_demo(&app, &ws), "create api keys").map_err(IntoResponse::into_response)?;
    if !app.keys.enabled() {
        return Err(keys_off());
    }
    let scopes: Vec<Scope> = match &req.scopes {
        None => Scope::HARNESS_DEFAULT.to_vec(),
        Some(words) => {
            let parsed: Option<Vec<Scope>> = words.iter().map(|w| Scope::parse(w.trim())).collect();
            match parsed {
                Some(v) if !v.is_empty() => v,
                _ => return Err(refusal(StatusCode::BAD_REQUEST, "error", format!("Scopes are {}. Pick at least one", scope_words()))),
            }
        }
    };
    // an embed key only mints browser tokens for read-only views: it never also moves money
    if scopes.contains(&Scope::Embed) && scopes.iter().any(|s| Scope::MONEY.contains(s)) {
        return Err(refusal(StatusCode::BAD_REQUEST, "error", "An embed key cannot also hold switch:write, switch:approve or quote:write. Make a separate key"));
    }
    // a key never does more than its maker's role does in the app: each scope past the harness
    // and read ones needs the role set of the routes it opens
    let role = caller.as_ref().and_then(|c| c.role);
    for s in &scopes {
        let (needs_role, who) = match s {
            Scope::IngestWrite | Scope::PolicyRead | Scope::OntologyRead | Scope::Read | Scope::Embed => (false, ""),
            Scope::Write => (true, "an owner, admin, finance or developer member"),
            Scope::SwitchWrite | Scope::QuoteWrite => (true, "an owner, admin or finance member"),
            Scope::SwitchApprove | Scope::WebhooksWrite => (true, "an owner or admin"),
        };
        if needs_role && !role.is_some_and(|r| v1::scope_roles(*s).has(r)) {
            return Err(refusal(StatusCode::FORBIDDEN, "forbidden_role", format!("Only {who} can make a key with {}", s.as_str())));
        }
        // who made such a key is kept in a SQLite table: on postgres it would live in one server's memory
        if needs_role && app.gov.pg().is_some() {
            return Err(refusal(StatusCode::NOT_IMPLEMENTED, "unavailable", format!("A key with {} needs its maker kept, which is SQLite only today, and this server runs on Postgres", s.as_str())));
        }
    }
    let env = ws_env(&ws);
    if let Some(asked) = req.environment.as_deref() {
        match Environment::parse(asked) {
            Some(e) if e == env => {}
            Some(_) => return Err(refusal(StatusCode::FORBIDDEN, "environment_mismatch", format!("This workspace is {}, so its keys are pl_{}_ keys", env.as_str(), env.as_str()))),
            None => return Err(refusal(StatusCode::BAD_REQUEST, "error", "environment is live or test")),
        }
    }
    let name = req.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("api key");
    if name.chars().count() > 60 {
        return Err(refusal(StatusCode::BAD_REQUEST, "error", "Name a key in 60 characters or fewer"));
    }
    let open = ws.id == DEFAULT_WS && app.ingest_token.is_none();
    let (key, rec) = app
        .keys
        .create(&crate::keys::WorkspaceId::new(&ws.id), env, ws_account(&ws), open, &scopes, name, chrono::Utc::now().timestamp())
        .map_err(|e| refusal(StatusCode::CONFLICT, "error", format!("{e:#}")))?;
    if let Some(c) = caller.as_ref() {
        // a key acts for the person who made it in four-eyes checks
        if let Err(e) = v1::remember_key_person(&app, &rec.id, &v1::Principal::caller(c).id()) {
            let _ = app.keys.revoke(&rec.workspace, &rec.id, chrono::Utc::now().timestamp());
            return Err(v1::error::V1Error::internal(e).into_response());
        }
    }
    tracing::info!(target: "pricelab::keys", key = %rec.prefix, workspace = %crate::platform::handle(&ws.id), "api key created");
    let mut view = key_view(&rec);
    view["key"] = json!(key);
    view["shown_once"] = json!(true);
    Ok(Json(view))
}

async fn keys_revoke(State(app): State<App>, W(ws): W, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    key_admin(&app, &ws, &headers)?;
    write_allowed(is_demo(&app, &ws), "revoke api keys").map_err(IntoResponse::into_response)?;
    let done = app
        .keys
        .revoke(&crate::keys::WorkspaceId::new(&ws.id), &id, chrono::Utc::now().timestamp())
        .map_err(|e| ApiError::from(e).into_response())?;
    if !done {
        return Err(refusal(StatusCode::NOT_FOUND, "not_found", "No such key"));
    }
    tracing::info!(target: "pricelab::keys", key_id = %id, workspace = %crate::platform::handle(&ws.id), "api key revoked");
    Ok(Json(json!({"ok": true, "id": id})))
}

#[derive(Deserialize, Default)]
struct SourcesRun {
    /// provider id to key. a visitor's keys are used for this one run and never stored
    #[serde(default)]
    keys: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    litellm_base_url: Option<String>,
    #[serde(default)]
    days: Option<u32>,
}

/// the data sources screen: the last report from pricelab init, the server's
/// own run, or the demo's example
async fn get_sources(access: Access<Reads>) -> R<Value> {
    let ws = access.ws;
    let report: Option<crate::sources::Report> = ws.db.get("sources_report")?;
    let policy = ws.db.spend_policy()?;
    let cost_sources = ws.db.cost_sources(&policy)?;
    let report = report.map(|report| report.with_cost_sources(cost_sources.clone()));
    Ok(Json(json!({
        "report": report,
        "cost_sources": cost_sources,
        "audr_spend_sources": policy.audr,
        "providers": crate::sources::Provider::ALL.iter().map(|p| json!({
            "id": p.id(), "name": p.name(), "key_env": p.key_envs().first(), "hint": p.key_hint(), "unsupported": p.unsupported(),
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct SpendSettings {
    audr: std::collections::BTreeSet<String>,
    #[serde(default)]
    remove_imports: std::collections::BTreeSet<String>,
}

async fn set_spend_sources(State(app): State<App>, W(ws): W, Json(input): Json<SpendSettings>) -> R<Value> {
    writable(&app, &ws, "change the cost source")?;
    if input.audr.len() > 100 || input.audr.iter().any(|id| !crate::audr::valid_billing_source(id)) {
        return Err(bad(StatusCode::BAD_REQUEST, "Send up to 100 lowercase billing source IDs in audr."));
    }
    if input.remove_imports.len() > 100 || input.remove_imports.iter().any(|id| !crate::audr::valid_billing_source(id)) {
        return Err(bad(StatusCode::BAD_REQUEST, "Send up to 100 lowercase billing source IDs in remove_imports."));
    }
    let _guard = ws.syncing.lock().await;
    let mut policy = ws.db.spend_policy()?;
    policy.audr = input.audr;
    policy.remove_imports(&input.remove_imports);
    let cost_sources = ws.db.cost_sources(&policy)?;
    crate::sources::update_spend_policy(&ws.db, &policy)?;
    tracing::info!(workspace = %ws.id, audr_sources = policy.audr.len(), "updated margin cost sources");
    Ok(Json(json!({"cost_sources": cost_sources, "audr_spend_sources": policy.audr})))
}

/// pricelab.config.json belongs to the server's own workspace: its provider keys, customer mapping
/// rules, allocation and pricing addresses. a visitor workspace gets none of it (the defaults)
#[cfg(test)]
fn own_file(ws: &Ws, file: Option<crate::sources::FileConfig>) -> Option<crate::sources::FileConfig> {
    owner_file_with(ws, || file)
}

/// the server owner's pricelab.config.json for its own workspace. for a visitor workspace the
/// file is not opened or parsed at all
fn owner_file(ws: &Ws) -> Option<crate::sources::FileConfig> {
    owner_file_with(ws, || crate::sources::load_config(&crate::sources::config_path()).ok().flatten())
}

fn owner_file_with(ws: &Ws, load: impl FnOnce() -> Option<crate::sources::FileConfig>) -> Option<crate::sources::FileConfig> {
    if ws.visitor { None } else { load() }
}

/// read the providers now and store their cost. a visitor workspace only uses the
/// keys sent with this request; the server's own provider keys are never lent to it
async fn run_sources(State(app): State<App>, W(ws): W, body: Option<Json<SourcesRun>>) -> R<crate::sources::Report> {
    writable(&app, &ws, "read your AI providers")?;
    let body = body.map(|b| b.0).unwrap_or_default();
    let days = body.days.unwrap_or(90).clamp(1, 365);
    let file = owner_file(&ws);
    let mut creds = vec![];
    for p in crate::sources::Provider::ALL {
        // a base url from the request goes only with a key from the same request: a server key never leaves for a url someone typed
        if let Some(k) = body.keys.get(p.id()).map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
            let base_url = if p == crate::sources::Provider::Litellm { body.litellm_base_url.clone() } else { None };
            creds.push(crate::sources::providers::Cred { provider: p, key: k, from: "this screen".into(), one_time: true, base_url });
            continue;
        }
        if ws.visitor {
            continue;
        }
        if let Some(cred) = crate::sources::provider_cred_from_env(p, file.as_ref()) {
            creds.push(cred);
        }
    }
    // a hosted server never calls an address a visitor typed: LiteLLM runs next to the app, so use pricelab init there
    if ws.visitor && (body.litellm_base_url.is_some() || body.keys.contains_key("litellm")) {
        return Err(bad(StatusCode::UNPROCESSABLE_ENTITY, "LiteLLM runs next to your app. Read it with pricelab init on that machine."));
    }
    let _guard = ws.syncing.lock().await;
    let mut policy = ws.db.spend_policy()?;
    let configured = if ws.visitor { ws.cost_sources.ids() } else { crate::sources::configured_collectors(file.as_ref(), &ws.cost_sources) };
    if configured != policy.collectors {
        policy.collectors = configured;
        crate::sources::update_spend_policy(&ws.db, &policy)?;
    }
    let mut snap: Snapshot = match ws.db.get("snapshot")? {
        Some(s) => s,
        None => sync::run(ws.billing.as_ref(), &ws.db).await?,
    };
    let to = chrono::Utc::now().timestamp();
    let from = crate::sources::day_of(to - days as i64 * 86_400);
    let (views, lines) = crate::sources::collect_all(&ws.id, &creds, &ws.cost_sources, from, to).await;
    let mapping = file.as_ref().map(|f| f.mapping.clone()).unwrap_or_default();
    let att = crate::sources::apply(&ws.db, &mut snap, &lines, &views, &mapping, from, to, true)?;
    let mv = crate::sources::metronome_view(ws.usage.as_deref(), &snap).await;
    let every = file.as_ref().map(|f| f.sync.every_hours).unwrap_or(0);
    let mut r = crate::sources::make_report(false, crate::sources::stripe_view(&snap), mv, views, &att, vec![], from, to, if ws.visitor { 0 } else { every }, None);
    r.note = if ws.visitor { "Keys from this screen were used for this run only and were not stored.".into() } else { String::new() };
    ws.db.put("sources_report", &r)?;
    Ok(Json(r.with_cost_sources(ws.db.cost_sources(&ws.db.spend_policy()?)?)))
}

/// the public demo: build the margin check, the pricing models and one replay once
/// at start, so visitors see real results at once and never start stripe or llm
/// work themselves. the container has no disk, so this runs on every start.
pub async fn warm_up(ws: Arc<Ws>) {
    for attempt in 1..=3 {
        match warm_once(&ws).await {
            Ok(()) => {
                *ws.warm.lock().unwrap() = String::new();
                tracing::info!("demo ready");
                return;
            }
            Err(e) => {
                tracing::error!("demo warm-up failed (try {attempt} of 3): {e:#}");
                *ws.warm_error.lock().unwrap() = crate::pricing::short_err(&e);
                tokio::time::sleep(std::time::Duration::from_secs(30 * attempt)).await;
            }
        }
    }
    *ws.warm.lock().unwrap() = "error".into();
}

async fn warm_once(ws: &Arc<Ws>) -> anyhow::Result<()> {
    let step = |s: &str| *ws.warm.lock().unwrap() = s.to_string();
    step("margin");
    let mut snap = sync::run(ws.billing.as_ref(), &ws.db).await?;
    let demo_scope = ws.cfg.scope.as_ref().is_some_and(|(_, v)| v == seed::APP);
    if demo_scope && ws.db.cost_count()? == 0 {
        let costs = seed::costs_from_usage(&snap);
        ws.db.insert_costs(&costs)?;
        sync::attach_costs(&mut snap.customers, &snap.windows, &ws.db)?;
        ws.db.put("snapshot", &snap)?;
    }
    let a = margin::analyse(&snap, &ws.db)?;
    ws.db.put("analysis", &a)?;
    ws.db.put("alarms", &vec![a.alarm.clone()])?;
    step("sources");
    let mv = crate::sources::metronome_view(ws.usage.as_deref(), &snap).await;
    let r = crate::sources::demo::report(&snap, &ws.db, mv)?;
    ws.db.put("sources_report", &r)?;
    step("context");
    let ctx = match ws.db.get::<Context>("pricing_context")? {
        Some(c) => c,
        // the context only sharpens the proposals: when it cannot be read, the demo goes on without it
        None => match context::demo(&ws.id, &ws.cfg, &ws.cfg.public_url).await {
            Ok(c) => {
                ws.db.put("pricing_context", &c)?;
                c
            }
            Err(e) => {
                tracing::warn!("demo context skipped: {e:#}");
                *ws.warm_error.lock().unwrap() = crate::pricing::short_err(&e);
                Context::default()
            }
        },
    };
    step("pricing");
    let p = match ws.db.get::<Proposals>("proposals")?.filter(|p| p.with_context) {
        Some(p) => p,
        None => {
            // the labelled fictional finance notes, so the demo's explanations show how deals are respected
            if ws.cfg.llm_key.is_some() && ws.db.get::<Vec<finance::Note>>("finance_notes")?.is_none() {
                if let Err(e) = demo_finance(&ws).await {
                    tracing::warn!("demo finance notes skipped: {e:#}");
                }
            }
            let ctx = with_finance(&ws, Some(ctx))?.unwrap_or_default();
            let p = pricing::generate(&ws.id, &ws.cfg, &snap, &a, Some(&ctx), target_margin(&ws), &mut |_| {}).await?;
            ws.db.put("proposals", &p)?;
            p
        }
    };
    step("replay");
    if ws.db.get::<Replay>("replay")?.is_none_or(|r| r.proposals_hash != p.hash) {
        *ws.replay.lock().unwrap() =
            Replay { status: "running".into(), started_at: chrono::Utc::now().timestamp(), proposals_hash: p.hash.clone(), ..Default::default() };
        match replay::run(ws.st.clone(), false, snap.clone(), p.clone(), ws.replay.clone()).await {
            Ok(r) => ws.db.put("replay", &r)?,
            Err(e) => {
                let mut r = ws.replay.lock().unwrap();
                r.status = "error".into();
                r.error = Some(format!("{e:#}"));
                return Err(e);
            }
        }
    }
    if demo_scope {
        // two losing customers the price rules would let through get a dispute and an unpaid invoice,
        // so the demo shows the account guardrails blocking a switch too
        step("guardrails");
        if let Some(replay) = ws.db.get::<Replay>("replay")? {
            let losing: std::collections::HashSet<&str> = a.customers.iter().filter(|c| c.loss).map(|c| c.id.as_str()).collect();
            let mut cands: Vec<(String, String, Option<String>)> = snap
                .customers
                .iter()
                .filter(|c| c.subscription_id.is_some() && c.items <= 1)
                .filter(|c| price_block(&replay, &p.recommended, c).is_some_and(|b| b.3.is_none()))
                .map(|c| (c.id.clone(), c.name.clone(), c.subscription_id.clone()))
                .collect();
            // losing customers first: those are the ones a switch would pick
            cands.sort_by_key(|c| (!losing.contains(c.0.as_str()), c.1.clone()));
            cands.truncate(6);
            match guard::fixtures(&ws.st, &cands).await {
                Ok(done) if !done.is_empty() => tracing::info!("guardrail fixtures: {}", done.join(", ")),
                Ok(_) => {}
                Err(e) => tracing::warn!("guardrail fixtures skipped: {e:#}"),
            }
            let _ = ws.db.del("guard_account");
        }
    }
    Ok(())
}

/// the workspace's last margin check as playground tables
async fn playground_data(W(ws): W) -> R<crate::playground::Tables> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::NOT_FOUND, "Check margin first"))?;
    Ok(Json(crate::playground::from_snapshot(&snap)))
}

/// margin and pricing drafts on tables the visitor sent. no stripe, no llm, nothing stored
async fn playground_check(State(app): State<App>, Json(t): Json<crate::playground::Tables>) -> R<crate::playground::Checked> {
    crate::playground::check(&app.base, &t).await.map(Json).map_err(|e| bad(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")))
}

/// stripe webhooks for pricelab's own billing (checkout paid, usage alert)
async fn webhook(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Result<StatusCode, ApiError> {
    let Some(secret) = &app.base.webhook_secret else {
        return Err(bad(StatusCode::NOT_FOUND, "Webhooks are off. Set STRIPE_WEBHOOK_SECRET"));
    };
    let sig = headers.get("stripe-signature").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !crate::webhook::verify_webhook(secret, sig, &body) {
        return Err(bad(StatusCode::BAD_REQUEST, "Bad signature"));
    }
    on_event(app, &body, None).await
}

/// events from a visitor's own sandbox, signed with the secret of the endpoint made in that sandbox.
/// they only ever touch that one workspace
async fn workspace_webhook(State(app): State<App>, Path(ws_ref): Path<String>, headers: HeaderMap, body: Bytes) -> Result<StatusCode, ApiError> {
    // new endpoints carry the workspace handle, endpoints made before handles the id
    let ws = app.ws_by_ref(&ws_ref).ok_or_else(|| bad(StatusCode::NOT_FOUND, "No such workspace"))?;
    let ws_id = ws.id.clone();
    let (_, db) = app.billing_for(&ws);
    let secret = db.get::<String>("share_webhook_secret").ok().flatten().ok_or_else(|| bad(StatusCode::NOT_FOUND, "No webhook for this workspace"))?;
    let sig = headers.get("stripe-signature").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !crate::webhook::verify_webhook(&secret, sig, &body) {
        return Err(bad(StatusCode::BAD_REQUEST, "Bad signature"));
    }
    on_event(app, &body, Some(ws_id)).await
}

async fn on_event(app: App, body: &[u8], only: Option<String>) -> Result<StatusCode, ApiError> {
    let ev: Value = serde_json::from_slice(body).map_err(|_| bad(StatusCode::BAD_REQUEST, "Bad JSON"))?;
    let obj = &ev["data"]["object"];
    // pricelab bills in the server's account, or (on a public demo) in the workspace's own sandbox.
    // every handler reads the object back from stripe or matches it to stored ids, so an event
    // from another account changes nothing
    // Stripe objects carry the workspace handle; objects made before handles carry the id
    let resolve = |v: &str| -> Option<String> {
        if let Some(ws) = app.ws_by_ref(v) {
            return Some(ws.id.clone());
        }
        let mapped = app.billing.as_ref().and_then(|(_, db)| db.get::<String>(&outcome::handle_key(v)).ok().flatten());
        mapped.or_else(|| (!v.starts_with("wsh_")).then(|| v.to_string()))
    };
    let target = |ws_id: &str| match &app.billing {
        _ if only.as_deref().is_some_and(|o| o != ws_id) => None,
        Some((st, db)) => Some((st.clone(), db.clone())),
        None => app.get(ws_id).map(|ws| app.billing_for(&ws)),
    };
    // the public demo's own checkout: one visit's record, read back from stripe before it flips
    let demo_ws = || app.get(DEFAULT_WS).filter(|ws| is_demo(&app, ws) && only.is_none());
    let demo_visit = obj["metadata"]["pricelab_visit"].as_str().is_some()
        || obj["parent"]["subscription_details"]["metadata"]["pricelab_visit"].as_str().is_some()
        || obj["subscription_details"]["metadata"]["pricelab_visit"].as_str().is_some();
    if demo_visit {
        if let Some(ws) = demo_ws() {
            let r = match ev["type"].as_str() {
                Some("checkout.session.completed") => demopay::on_session(&ws.st, &ws.db, obj).await,
                Some("invoice.paid") => demopay::on_invoice(&ws.st, &ws.db, obj).await,
                _ => Ok(false),
            };
            match r {
                Ok(true) => tracing::info!("demo visit paid: {}", ev["type"].as_str().unwrap_or("")),
                Ok(false) => {}
                Err(e) => tracing::warn!("demo payment event not recorded: {e:#}"),
            }
        }
        return Ok(StatusCode::OK);
    }
    match ev["type"].as_str() {
        Some("checkout.session.completed") if matches!(obj["metadata"]["pricelab_role"].as_str(), Some("outcome_setup" | "share_checkout")) => {
            if let (Some(id), Some(ws_id)) = (obj["id"].as_str(), obj["metadata"]["pricelab_workspace"].as_str().and_then(resolve)) {
                if let Some((st, db)) = target(&ws_id) {
                    if let Err(e) = outcome::confirm(&st, &db, &ws_id, id).await {
                        tracing::warn!("webhook card setup for {} not confirmed: {e:#}", crate::platform::handle(&ws_id));
                    }
                }
            }
        }
        Some(t) if t.starts_with("customer.subscription.") && obj["metadata"]["pricelab_role"].as_str() == Some("outcome") => {
            if let Some(ws_id) = obj["metadata"]["pricelab_workspace"].as_str().and_then(resolve) {
                if let Some((_, db)) = target(&ws_id) {
                    let _ = outcome::on_subscription(&db, &ws_id, obj);
                }
            }
        }
        Some("invoice.paid") => {
            tracing::info!("invoice paid: {} {} {}", obj["id"].as_str().unwrap_or(""), obj["total"], obj["currency"].as_str().unwrap_or(""));
            // pricelab's own invoice: the subscription carries the workspace, so the bill page shows it paid
            let ws_id = obj["parent"]["subscription_details"]["metadata"]["pricelab_workspace"]
                .as_str()
                .or(obj["subscription_details"]["metadata"]["pricelab_workspace"].as_str())
                .and_then(resolve);
            if let (Some(ws_id), Some(id)) = (ws_id, obj["id"].as_str()) {
                if let Some((st, db)) = target(&ws_id) {
                    match outcome::on_invoice_paid(&st, &db, &ws_id, id).await {
                        Ok(true) => tracing::info!("pricelab invoice {id} paid for {}", crate::platform::handle(&ws_id)),
                        Ok(false) => {}
                        Err(e) => tracing::warn!("paid invoice {id} not recorded: {e:#}"),
                    }
                }
            }
        }
        _ => {}
    }
    Ok(StatusCode::OK)
}

// ---------- pricing context and streamed ai answers ----------

fn ev(name: &str, data: Value) -> Event {
    Event::default().event(name).data(data.to_string())
}

/// a server-sent event stream fed from a channel. when the visitor cancels or leaves,
/// the channel closes and the work behind it stops
fn sse(rx: tokio::sync::mpsc::Receiver<Event>) -> Response {
    let stream = futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (Ok::<_, std::convert::Infallible>(e), rx)) });
    let mut res = Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    res.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
    res
}

/// run `work` behind an event stream; it stops as soon as nobody is listening
fn spawn_stream<F, Fut>(work: F) -> Response
where
    F: FnOnce(tokio::sync::mpsc::Sender<Event>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(64);
    let watch = tx.clone();
    let fut = work(tx);
    tokio::spawn(async move {
        tokio::select! {
            _ = watch.closed() => tracing::info!("stream cancelled by the client"),
            _ = fut => {}
        }
    });
    sse(rx)
}

async fn get_context(W(ws): W) -> R<Value> {
    let c: Option<Context> = ws.db.get("pricing_context")?;
    let file = owner_file(&ws);
    Ok(Json(json!({
        "context": c,
        // addresses from pricelab init, to fill the form
        "suggested": file.and_then(|f| f.pricing),
    })))
}

async fn save_context(State(app): State<App>, W(ws): W, Json(mut c): Json<Context>) -> R<Context> {
    writable(&app, &ws, "correct the pricing context")?;
    let old: Context = ws.db.get("pricing_context")?.unwrap_or_default();
    for p in c.page.iter_mut().chain(c.competitors.iter_mut()) {
        p.plans.retain(|x| !x.name.trim().is_empty());
        if p.plans.len() > 12 {
            p.plans.truncate(12);
        }
        // a correction changes what was read, never where it was read from: the address,
        // the reader and the fictional label come from the stored reading
        let Some(b) = old.all().find(|o| o.id == p.id) else {
            return Err(bad(StatusCode::BAD_REQUEST, "That page was not read here. Read it first, then correct it"));
        };
        p.url = b.url.clone();
        p.source = b.source.clone();
        p.read_at = b.read_at;
        p.fictional = b.fictional;
        let before = Some(b);
        if before.is_none_or(|b| serde_json::to_value(&b.plans).ok() != serde_json::to_value(&p.plans).ok() || b.positioning != p.positioning || b.target_customer != p.target_customer) {
            p.edited = true;
            // a person typed it, so it stands as checked
            for x in &mut p.plans {
                x.verified = true;
            }
        }
    }
    c.competitors.truncate(3);
    ws.db.put("pricing_context", &c)?;
    Ok(Json(c))
}

#[derive(Deserialize)]
struct ReadReq {
    #[serde(default)]
    page_url: String,
    #[serde(default)]
    competitors: Vec<String>,
}

/// fetch the pricing page and up to 3 competitor pages, and stream the plans as they are read
async fn read_context(State(app): State<App>, W(ws): W, Json(req): Json<ReadReq>) -> Result<Response, ApiError> {
    writable(&app, &ws, "read a pricing page")?;
    let comps: Vec<String> = req.competitors.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if req.page_url.trim().is_empty() && comps.is_empty() {
        return Err(bad(StatusCode::BAD_REQUEST, "Enter your pricing page address"));
    }
    if comps.len() > 3 {
        return Err(bad(StatusCode::BAD_REQUEST, "Up to 3 competitors"));
    }
    // refuse a bad address before the stream starts, so the form can say which one
    for u in std::iter::once(&req.page_url).filter(|u| !u.trim().is_empty()).chain(comps.iter()) {
        crate::fetch::parse_url(u).map_err(|e| bad(StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    Ok(spawn_stream(move |tx| async move {
        let mut ctx: Context = ws.db.get("pricing_context").ok().flatten().unwrap_or_default();
        let mut jobs: Vec<(String, String)> = vec![];
        if !req.page_url.trim().is_empty() {
            jobs.push(("page".into(), req.page_url.trim().to_string()));
        }
        for (i, u) in comps.iter().enumerate() {
            jobs.push((format!("c{}", i + 1), u.clone()));
        }
        let mut read: Vec<context::PageInfo> = vec![];
        let mut failed: Vec<Value> = vec![];
        for (id, url) in jobs {
            let host = crate::fetch::parse_url(&url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or(url.clone());
            let _ = tx.send(ev("stage", json!({"id": id, "label": format!("Reading {host}")}))).await;
            let started = std::time::Instant::now();
            let page = crate::fetch::fetch(&url).await;
            crate::activity::record(&ws.id, "web", "GET", &format!("https://{host}"), "read a pricing page", if page.is_ok() { 200 } else { 0 }, started.elapsed().as_millis() as u64, None);
            let res = match page {
                Ok(page) => {
                    let _ = tx.send(ev("stage", json!({"id": id, "label": format!("Finding the plans on {host}")}))).await;
                    let t = tx.clone();
                    let idc = id.clone();
                    context::extract(&ws.id, &ws.cfg, &id, &page, &mut move |p| {
                        let _ = t.try_send(ev("partial", json!({"id": idc, "info": p})));
                    })
                    .await
                }
                Err(e) => Err(e),
            };
            match res {
                Ok(info) => {
                    let _ = tx.send(ev("page", json!({"id": id, "info": info}))).await;
                    read.push(info);
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    let _ = tx.send(ev("page_error", json!({"id": id, "url": url, "message": msg}))).await;
                    failed.push(json!({"id": id, "url": url, "message": msg}));
                }
            }
        }
        // the form sends the whole list: the context becomes exactly that list. a page that
        // failed keeps its last good reading when it is the same site
        let same_site = |old: &context::PageInfo, url: &str| {
            let h = |u: &str| crate::fetch::parse_url(u).ok().and_then(|u| u.host_str().map(String::from));
            h(&old.url).is_some() && h(&old.url) == h(url)
        };
        let pick = |id: &str, url: &str, old: Option<context::PageInfo>, read: &[context::PageInfo]| {
            read.iter().find(|r| r.id == id).cloned().or(old.filter(|o| same_site(o, url)))
        };
        let old_page = ctx.page.take();
        ctx.page = if req.page_url.trim().is_empty() { None } else { pick("page", &req.page_url, old_page, &read) };
        let old_comps = std::mem::take(&mut ctx.competitors);
        for (i, u) in comps.iter().enumerate() {
            let id = format!("c{}", i + 1);
            let old = old_comps.iter().find(|o| o.id == id).cloned();
            if let Some(info) = pick(&id, u, old, &read) {
                ctx.competitors.push(info);
            }
        }
        if let Err(e) = ws.db.put("pricing_context", &ctx) {
            let _ = tx.send(ev("error", json!({"message": format!("{e:#}")}))).await;
            return;
        }
        let _ = tx.send(ev("done", json!({"context": ctx, "failed": failed}))).await;
    }))
}

/// draft the three models and stream the explanations as the model writes them
async fn stream_proposals(State(app): State<App>, W(ws): W) -> Result<Response, ApiError> {
    writable(&app, &ws, "draft new pricing models")?;
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let a: Analysis = ws.db.get("analysis")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    if a.by_feature.iter().all(|f| f.cost_cents == 0) {
        return Err(bad(StatusCode::CONFLICT, "pricelab needs AI cost to price against. Set a cost per unit on the workspace page, or send cost events"));
    }
    let ctx = with_finance(&ws, ws.db.get("pricing_context")?)?;
    Ok(spawn_stream(move |tx| async move {
        let label = if ws.cfg.llm_key.is_some() { "Reading your numbers and pricing page" } else { "Drafting from your numbers" };
        let _ = tx.send(ev("stage", json!({"label": label}))).await;
        let t = tx.clone();
        let margin = target_margin(&ws);
        let res = pricing::generate(&ws.id, &ws.cfg, &snap, &a, ctx.as_ref(), margin, &mut move |p| {
            let _ = t.try_send(ev("partial", p.clone()));
        })
        .await;
        match res {
            Ok(p) => match ws.db.put("proposals", &p) {
                Ok(()) => {
                    let _ = tx.send(ev("done", json!(p))).await;
                }
                Err(e) => {
                    let _ = tx.send(ev("error", json!({"message": format!("{e:#}")}))).await;
                }
            },
            Err(e) => {
                let _ = tx.send(ev("error", json!({"message": format!("{e:#}")}))).await;
            }
        }
    }))
}

#[derive(Deserialize)]
struct EmailsReq {
    model: String,
    customers: Vec<String>,
}

/// one price change email per customer, streamed as the model writes them. nothing is sent:
/// the page offers the drafts as .eml files and a csv. without an AI key, or once the shared
/// demo has used its hourly share, the plain template is used instead
async fn stream_emails(State(app): State<App>, W(ws): W, Json(req): Json<EmailsReq>) -> Result<Response, ApiError> {
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let replay: Replay = ws.db.get("replay")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Replay first, so each email has the new bill"))?;
    let p: Proposals = ws.db.get("proposals")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Suggest pricing models first"))?;
    let model = p.models.iter().find(|m| m.id == req.model).cloned().ok_or_else(|| bad(StatusCode::BAD_REQUEST, "Unknown pricing model"))?;
    if req.customers.is_empty() {
        return Err(bad(StatusCode::BAD_REQUEST, "Pick at least one customer"));
    }
    if req.customers.len() > emails::MAX {
        return Err(bad(StatusCode::BAD_REQUEST, format!("Pick at most {} customers at a time", emails::MAX)));
    }
    let facts = emails::facts(&snap, &replay, &model, &req.customers);
    if facts.is_empty() {
        return Err(bad(StatusCode::CONFLICT, "None of these customers is in the replay. Replay again, then draft"));
    }
    let demo = is_demo(&app, &ws);
    let company = if demo { ws.cfg.scope.as_ref().map(|(_, v)| v.clone()).unwrap_or_else(|| "Your company".into()) } else { snap.account_name.clone() };
    let key = ws.cfg.llm_key.clone().filter(|_| !demo || emails::demo_budget());
    Ok(spawn_stream(move |tx| async move {
        let Some(key) = key else {
            let drafts: Vec<emails::Draft> = facts.iter().map(|f| emails::template(f, &company)).collect();
            let why = if demo { "The demo has used its AI drafts for this hour, so these use the plain template." } else { "No AI key on this workspace, so these use the plain template. Add a key on the workspace page for written drafts." };
            let _ = tx.send(ev("done", json!({"emails": drafts, "note": why}))).await;
            return;
        };
        let _ = tx.send(ev("stage", json!({"label": format!("Writing {} emails from each customer's bills", facts.len())}))).await;
        let t = tx.clone();
        let names: Vec<(String, String, String)> = facts.iter().map(|f| (f.customer_id.clone(), f.name.clone(), f.email.clone())).collect();
        let res = emails::write(&ws.id, &ws.cfg, &key, &company, &model, &facts, move |v| {
            let rows: Vec<Value> = v["emails"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, e)| {
                    // the model writes in the order it was given, so a draft whose id is not written yet is the i-th customer
                    let id = e["customer_id"].as_str().filter(|s| names.iter().any(|n| n.0 == *s)).map(String::from).or_else(|| names.get(i).map(|n| n.0.clone())).unwrap_or_default();
                    let who = names.iter().find(|n| n.0 == id);
                    json!({"customer_id": id, "name": who.map(|n| n.1.clone()).unwrap_or_default(), "email": who.map(|n| n.2.clone()).unwrap_or_default(), "subject": e["subject"], "body": e["body"], "source": "ai"})
                })
                .collect();
            let _ = t.try_send(ev("partial", json!({"emails": rows})));
        })
        .await;
        match res {
            Ok(drafts) => {
                let swapped = drafts.iter().filter(|d| d.source == "template").count();
                let note = (swapped > 0).then(|| format!("{swapped} quoted a number that is not in that customer's bills, so they use the plain template."));
                let _ = tx.send(ev("done", json!({"emails": drafts, "note": note}))).await;
            }
            Err(e) => {
                let _ = tx.send(ev("error", json!({"message": format!("{e:#}"), "emails": facts.iter().map(|f| emails::template(f, &company)).collect::<Vec<_>>()}))).await;
            }
        }
    }))
}

// ---------- local prices ----------

/// stripe's live rates to usd for every currency on the list, kept for an hour
async fn fx_rates(ws: &Ws) -> Result<(i64, Value), ApiError> {
    let now = chrono::Utc::now().timestamp();
    if let Some((at, rates)) = ws.db.get::<(i64, Value)>("fx_rates")? {
        if now - at < 3600 {
            return Ok((at, rates));
        }
    }
    let from: Vec<&str> = local::PLACES.iter().map(|p| p.currency).collect();
    let q = ws.st.why("Live exchange rates for local prices").fx_rates("usd", &from).await.map_err(|e| bad(StatusCode::BAD_GATEWAY, &format!("Stripe did not give exchange rates: {e:#}")))?;
    let rates = q["rates"].clone();
    ws.db.put("fx_rates", &(now, rates.clone()))?;
    Ok((now, rates))
}

#[derive(Deserialize)]
struct LocalQuery {
    item: Option<String>,
}

async fn local_prices(State(_app): State<App>, W(ws): W, Query(q): Query<LocalQuery>) -> R<Value> {
    let p: Proposals = ws.db.get("proposals")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Draft pricing models first. Local prices start from the recommended one."))?;
    let (model, items) = local::items(&p);
    if items.is_empty() {
        return Err(bad(StatusCode::CONFLICT, "The recommended model has no monthly or seat price to localize"));
    }
    let item = q.item.as_deref().and_then(|id| items.iter().find(|i| i.id == id)).unwrap_or(&items[0]).clone();
    let (at, rates) = fx_rates(&ws).await?;
    Ok(Json(json!({
        "model": model,
        "items": items,
        "item": item,
        "rows": local::rows(item.usd_cents, &rates),
        "rates_at": at,
        "rate_source": "Stripe FX Quotes API, mid-market rate",
        "dataset": {"name": local::DATASET, "url": local::DATASET_URL, "updated": local::DATASET_UPDATED},
        "floor": local::FLOOR,
        "fee": [local::FEE_LOW, local::FEE_HIGH],
    })))
}

// ---------- weekly alert to slack ----------

fn alert_message(app: &App, ws: &Ws) -> Result<Option<alert::Message>, ApiError> {
    let Some(a) = ws.db.get::<Analysis>("analysis")? else { return Ok(None) };
    let business = if is_demo(app, ws) {
        ws.cfg.scope.as_ref().map(|(_, v)| v.clone()).unwrap_or_else(|| "the demo".into())
    } else {
        ws.db.get::<Snapshot>("snapshot")?.map(|s| s.account_name).filter(|n| !n.is_empty()).unwrap_or_else(|| "your workspace".into())
    };
    Ok(Some(alert::message(&a, &business, &format!("{}/margin", app.base.public_url.trim_end_matches('/')))))
}

async fn alert_status(State(app): State<App>, W(ws): W) -> R<Value> {
    let s: alert::Settings = ws.db.get("alert")?.unwrap_or_default();
    let saved = s.webhook_sealed.is_some();
    Ok(Json(json!({
        "demo": is_demo(&app, &ws),
        "can_save": app.vault.is_some(),
        "saved": saved,
        "on": saved && s.on,
        "hint": saved.then_some(s.hint),
        "last_sent_at": s.last_sent_at,
        "last_result": s.last_result,
        "last_ok": s.last_ok,
        "next_at": (saved && s.on).then(|| s.last_sent_at.unwrap_or(s.saved_at) + alert::EVERY),
        "preview": alert_message(&app, &ws)?,
    })))
}

#[derive(Deserialize)]
struct AlertSave {
    webhook: Option<String>,
    on: Option<bool>,
}

async fn alert_save(State(app): State<App>, W(ws): W, Json(req): Json<AlertSave>) -> R<Value> {
    if is_demo(&app, &ws) {
        return Err(bad(StatusCode::FORBIDDEN, "The demo shows the preview only. Use your own sandbox to send alerts."));
    }
    let mut s: alert::Settings = ws.db.get("alert")?.unwrap_or_default();
    if let Some(url) = req.webhook.as_deref().filter(|u| !u.trim().is_empty()) {
        let url = alert::check_webhook(url).map_err(|e| bad(StatusCode::BAD_REQUEST, &e.to_string()))?;
        let vault = app.vault.clone().ok_or_else(|| bad(StatusCode::SERVICE_UNAVAILABLE, "This server has no key to keep a webhook safe, so it cannot save one"))?;
        s.webhook_sealed = Some(vault.seal(&url).map_err(|e| bad(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?);
        s.hint = alert::hint(&url);
        s.saved_at = chrono::Utc::now().timestamp();
        s.last_result = None;
        s.on = true;
    }
    if s.webhook_sealed.is_none() {
        return Err(bad(StatusCode::BAD_REQUEST, "Paste a Slack webhook first"));
    }
    if let Some(on) = req.on {
        s.on = on;
    }
    ws.db.put("alert", &s)?;
    alert_status(State(app), W(ws)).await
}

async fn alert_remove(State(app): State<App>, W(ws): W) -> R<Value> {
    if is_demo(&app, &ws) {
        return Err(bad(StatusCode::FORBIDDEN, "The demo has no alert to remove"));
    }
    ws.db.del("alert")?;
    alert_status(State(app), W(ws)).await
}

/// send the alert now, to the saved webhook, and remember how it went
pub async fn send_alert(app: &App, ws: &Ws) -> Result<(), ApiError> {
    let mut s: alert::Settings = ws.db.get("alert")?.unwrap_or_default();
    let sealed = s.webhook_sealed.clone().ok_or_else(|| bad(StatusCode::BAD_REQUEST, "Paste a Slack webhook first"))?;
    let vault = app.vault.clone().ok_or_else(|| bad(StatusCode::SERVICE_UNAVAILABLE, "This server cannot open the saved webhook"))?;
    let url = vault.open(&sealed).map_err(|_| bad(StatusCode::CONFLICT, "The saved webhook cannot be opened on this server. Paste it again."))?;
    let m = alert_message(app, ws)?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first, so the alert has numbers"))?;
    let res = alert::send(&url, &alert::slack_body(&m)).await;
    s.last_sent_at = Some(chrono::Utc::now().timestamp());
    s.last_ok = res.is_ok();
    s.last_result = Some(match &res {
        Ok(()) => "Sent".into(),
        Err(e) => format!("{e:#}"),
    });
    ws.db.put("alert", &s)?;
    crate::activity::record(&ws.id, "slack", "POST", "incoming webhook", "Weekly margin alert to Slack", if res.is_ok() { 200 } else { 502 }, 0, None);
    res.map_err(|e| bad(StatusCode::BAD_GATEWAY, &format!("{e:#}")))
}

async fn alert_test(State(app): State<App>, W(ws): W) -> R<Value> {
    if is_demo(&app, &ws) {
        return Err(bad(StatusCode::FORBIDDEN, "The demo shows the preview only. Use your own sandbox to send alerts."));
    }
    send_alert(&app, &ws).await?;
    alert_status(State(app), W(ws)).await
}

/// the weekly job calls this after its margin check
pub async fn weekly_alert(app: &App, ws: &Ws) {
    let Ok(Some(s)) = ws.db.get::<alert::Settings>("alert") else { return };
    let due = s.on && s.webhook_sealed.is_some() && chrono::Utc::now().timestamp() - s.last_sent_at.unwrap_or(s.saved_at) >= alert::EVERY;
    if due && !is_demo(app, ws) {
        if let Err(e) = send_alert(app, ws).await {
            tracing::warn!("weekly alert for {} did not send: {}", crate::platform::handle(&ws.id), e.1);
        }
    }
}

// ---------- mcp: pricelab from claude, chatgpt or any mcp client ----------

/// the workspace a token opens: "demo" for the public demo, else the workspace whose token hash matches
fn mcp_ws(app: &App, token: &str) -> Option<Arc<Ws>> {
    let token = token.trim();
    if token == mcp::DEMO {
        return app.get(DEFAULT_WS).filter(|ws| is_demo(app, ws));
    }
    if !token.starts_with("plm_") {
        return None;
    }
    let h = mcp::hash(token);
    let all: Vec<Arc<Ws>> = app.workspaces.read().unwrap().values().cloned().collect();
    all.into_iter().find(|ws| ws.db.get::<String>("mcp_token_hash").ok().flatten().as_deref() == Some(h.as_str()))
}

fn mcp_url(app: &App, token: &str) -> String {
    format!("{}/mcp/{token}", app.base.public_url.trim_end_matches('/'))
}

/// the owner's token, from `Authorization: Bearer`. with no token on the server the owner
/// routes do not exist (404); a wrong token gets 401
fn owner(headers: &HeaderMap) -> Result<(), ApiError> {
    if !reset::enabled() {
        return Err(bad(StatusCode::NOT_FOUND, "Not found"));
    }
    let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    if !reset::check(given) {
        return Err(bad(StatusCode::UNAUTHORIZED, "That owner token is not right. Check PRICELAB_OWNER_TOKEN on the server."));
    }
    Ok(())
}

fn owner_view(app: &App) -> anyhow::Result<Value> {
    let Some(ws) = app.get(DEFAULT_WS).filter(|ws| is_demo(app, ws)) else {
        return Ok(json!({"demo": false}));
    };
    let last: Option<reset::Last> = ws.db.get("demo_reset")?;
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    Ok(json!({
        "demo": true,
        "business": ws.cfg.scope.as_ref().map(|(_, v)| v.clone()),
        "warming": ws.warm.lock().unwrap().clone(),
        "warm_error": ws.warm_error.lock().unwrap().clone(),
        "synced_at": snap.map(|s| s.synced_at),
        "last": last,
    }))
}

async fn owner_demo(State(app): State<App>, headers: HeaderMap) -> R<Value> {
    owner(&headers)?;
    Ok(Json(owner_view(&app)?))
}

/// put the demo back to its seeded state and build the startup cache again
async fn owner_reset(State(app): State<App>, headers: HeaderMap) -> R<Value> {
    owner(&headers)?;
    let ws = app
        .get(DEFAULT_WS)
        .filter(|ws| is_demo(&app, ws))
        .ok_or_else(|| bad(StatusCode::NOT_FOUND, "This server has no public demo to reset"))?;
    {
        let mut warm = ws.warm.lock().unwrap();
        if !warm.is_empty() && *warm != "error" {
            return Err(bad(StatusCode::CONFLICT, "The demo is still building. Wait until it is ready, then reset."));
        }
        *warm = "sandbox".into();
    }
    let last = reset::Last { started_at: chrono::Utc::now().timestamp(), status: "running".into(), ..Default::default() };
    ws.db.put("demo_reset", &last)?;
    tokio::spawn(run_reset(ws, last));
    Ok(Json(owner_view(&app)?))
}

async fn run_reset(ws: Arc<Ws>, mut last: reset::Last) {
    let undo = async {
        let _guard = ws.syncing.lock().await;
        let undone = reset::undo_sandbox(&ws.st, &ws.cfg.meter_prefix()).await?;
        for k in reset::CACHE {
            ws.db.del(k)?;
        }
        ws.db.clear_costs()?;
        *ws.replay.lock().unwrap() = Replay::default();
        *ws.switch.lock().unwrap() = switch::Run::default();
        anyhow::Ok(undone)
    }
    .await;
    match undo {
        Ok(undone) => {
            last.undone = undone;
            let _ = ws.db.put("demo_reset", &last);
            warm_up(ws.clone()).await;
            if *ws.warm.lock().unwrap() == "error" {
                last.status = "error".into();
                last.error = Some("The sandbox was reset, but the demo did not build again. The server log has the cause.".into());
            } else {
                last.status = "done".into();
            }
        }
        Err(e) => {
            tracing::error!("reset demo failed: {e:#}");
            // the cache was not touched, so the demo keeps working as it was
            *ws.warm.lock().unwrap() = String::new();
            last.status = "error".into();
            last.error = Some(format!("Stopped before the cache was cleared: {e:#}"));
        }
    }
    last.finished_at = Some(chrono::Utc::now().timestamp());
    let _ = ws.db.put("demo_reset", &last);
    tracing::info!("reset demo: {}", last.status);
}

async fn mcp_status(State(app): State<App>, W(ws): W) -> R<Value> {
    let demo = is_demo(&app, &ws);
    Ok(Json(json!({
        "demo": demo,
        "endpoint": format!("{}/mcp", app.base.public_url.trim_end_matches('/')),
        "demo_url": demo.then(|| mcp_url(&app, mcp::DEMO)),
        "has_token": ws.db.get::<String>("mcp_token_hash")?.is_some(),
        "created_at": ws.db.get::<i64>("mcp_token_at")?,
        "used_at": ws.db.get::<i64>("mcp_used_at")?,
        "used_tool": ws.db.get::<String>("mcp_used_tool")?,
        "tools": mcp::TOOLS.iter().map(|t| json!({"name": t.name, "title": t.title, "description": t.description})).collect::<Vec<_>>(),
    })))
}

/// a new token for this workspace. only its hash is kept, so it is shown once; a new one replaces the old
async fn mcp_new_token(State(app): State<App>, W(ws): W) -> R<Value> {
    if is_demo(&app, &ws) {
        return Err(bad(StatusCode::FORBIDDEN, "The demo needs no token. Use the demo address."));
    }
    let token = mcp::new_token();
    ws.db.put("mcp_token_hash", &mcp::hash(&token))?;
    ws.db.put("mcp_token_at", &chrono::Utc::now().timestamp())?;
    ws.db.del("mcp_used_at")?;
    ws.db.del("mcp_used_tool")?;
    Ok(Json(json!({"token": token, "url": mcp_url(&app, &token), "endpoint": format!("{}/mcp", app.base.public_url.trim_end_matches('/'))})))
}

async fn mcp_no_stream() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")], "pricelab's MCP server answers POST requests only").into_response()
}

async fn mcp_post(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").to_string();
    mcp_answer_as(&app, &token, &body, true).await
}

async fn mcp_post_path(State(app): State<App>, Path(token): Path<String>, body: Bytes) -> Response {
    mcp_answer(&app, &token, &body).await
}

fn rpc_err(id: &Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

async fn mcp_answer(app: &App, token: &str, body: &[u8]) -> Response {
    mcp_answer_as(app, token, body, false).await
}

/// `from_header`: the token came in `Authorization`, so an api key is taken (never one in a url path)
async fn mcp_answer_as(app: &App, token: &str, body: &[u8], from_header: bool) -> Response {
    // an api key: its workspace, and it must at least read. write tools follow its scopes
    if from_header && crate::keys::looks_like_key(token) && app.ingest_token.as_deref() != Some(token) {
        match key_access(app, &HeaderMap::new(), token, crate::keys::Scope::Read).await {
            Ok((ws, rec)) => {
                let maker = match v1::key_maker(app, &ws, &rec.id).await {
                    Ok(m) => m,
                    Err(e) => return e.into_response(),
                };
                if !maker.permits(crate::keys::Scope::Read) {
                    return refusal(StatusCode::FORBIDDEN, "forbidden_role", "This key's maker is no longer active");
                }
                return mcp_rpc(app, ws, Some(&rec), body).await;
            }
            Err(r) => return r,
        }
    }
    let Some(ws) = mcp_ws(app, token) else {
        let msg = if token.is_empty() { "Add your pricelab token: Authorization: Bearer plm_..., or use the address with the token in it" } else { "That pricelab token does not open a workspace. Make a new one in pricelab under Connect to Claude or ChatGPT" };
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")], Json(json!({"error": msg}))).into_response();
    };
    mcp_rpc(app, ws, None, body).await
}

async fn mcp_rpc(app: &App, ws: Arc<Ws>, key: Option<&crate::keys::KeyRecord>, body: &[u8]) -> Response {
    ws.last_seen.store(chrono::Utc::now().timestamp(), std::sync::atomic::Ordering::Relaxed);
    let Ok(req) = serde_json::from_slice::<Value>(body) else {
        return (StatusCode::BAD_REQUEST, Json(rpc_err(&Value::Null, -32700, "Parse error"))).into_response();
    };
    let id = req["id"].clone();
    let method = req["method"].as_str().unwrap_or("");
    // a notification has no id and gets no answer
    if req.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let demo = is_demo(app, &ws);
    let result = match method {
        "initialize" => {
            let asked = req["params"]["protocolVersion"].as_str().unwrap_or("");
            let version = if mcp::VERSIONS.contains(&asked) { asked } else { mcp::VERSIONS[0] };
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "pricelab", "title": "pricelab", "version": env!("CARGO_PKG_VERSION")},
                "instructions": format!("{}{}", mcp::instructions(demo), v1::mcp_tools::key_note(key)),
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut list = mcp::tools_list();
            let extra = v1::mcp_tools::list(app, &ws, key).await;
            if let Some(tools) = list["tools"].as_array_mut() {
                tools.extend(extra);
            }
            list
        }
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            if name == mcp::ONTOLOGY_TOOL && key.is_some_and(|k| !k.scopes.contains(&crate::keys::Scope::OntologyRead)) {
                return Json(rpc_err(&id, -32602, "This tool requires the ontology:read scope")).into_response();
            }
            let data = mcp::Data {
                demo,
                business: if demo { ws.cfg.scope.as_ref().map(|(_, v)| v.clone()).unwrap_or_else(|| "demo".into()) } else { ws.db.get::<Snapshot>("snapshot").ok().flatten().map(|s| s.account_name).unwrap_or_default() },
                analysis: ws.db.get("analysis").ok().flatten(),
                replay: ws.db.get("replay").ok().flatten(),
                proposals: ws.db.get("proposals").ok().flatten(),
                sources: ws.db.get("sources_report").ok().flatten(),
            };
            crate::activity::record(&ws.id, "mcp", "POST", &format!("/mcp {name}"), "An MCP client asked pricelab a question", 200, 0, None);
            if !demo {
                let _ = ws.db.put("mcp_used_at", &chrono::Utc::now().timestamp());
                let _ = ws.db.put("mcp_used_tool", &name.to_string());
            }
            let answer = if name == mcp::ONTOLOGY_TOOL {
                match current_ontology(&ws) {
                    Ok((o, approved, saved)) => Some(mcp::ontology_answer(&data.business, demo, approved, saved, o)),
                    Err(_) => return Json(rpc_err(&id, -32603, "Could not read the pricing ontology")).into_response(),
                }
            } else if let Some(v) = mcp::call(&data, name, &req["params"]["arguments"]) {
                Some(v)
            } else {
                match v1::mcp_tools::call(app, &ws, key, demo, name, &req["params"]["arguments"]).await {
                    Some(Ok(v)) => Some(v),
                    // the tool ran and refused: an answer the model reads, marked as an error
                    Some(Err(words)) => {
                        let v = json!({"refused": words});
                        return Json(json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": words}], "structuredContent": v, "isError": true}})).into_response();
                    }
                    None => None,
                }
            };
            match answer {
                Some(v) => json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}], "structuredContent": v, "isError": false}),
                None => return Json(rpc_err(&id, -32602, &format!("Unknown tool: {name}"))).into_response(),
            }
        }
        "resources/list" => json!({"resources": []}),
        "prompts/list" => json!({"prompts": []}),
        _ => return Json(rpc_err(&id, -32601, &format!("Method not found: {method}"))).into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

/// the demo's fictional pricing pages
async fn demo_page(Path(slug): Path<String>) -> Response {
    match context::demo_html(&slug) {
        Some(html) => ([(header::CACHE_CONTROL, "public, max-age=300")], Html(html)).into_response(),
        None => (StatusCode::NOT_FOUND, "No such demo page").into_response(),
    }
}

mod gate;
mod platform_routes;
pub mod workspace_routes;
mod roles;
pub mod v1;

#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod flag_tests;
#[cfg(test)]
mod role_tests;
#[cfg(test)]
mod workspace_tests;

#[cfg(test)]
mod ingest_tests {
    use super::*;

    #[test]
    fn audr_demo_write_policy_wins_over_authentication() {
        let headers = HeaderMap::new();
        for configured in [None, Some("configured")] {
            let refusal = audr_ingest_allowed(true, configured, &headers).unwrap_err();
            assert_eq!(refusal.0, StatusCode::FORBIDDEN);
        }
    }

    #[test]
    fn legacy_cost_events_accept_caller_ids_with_audr_prefix() {
        let event = CostEvent {
            id: "audr:application-call".into(),
            customer: "cus_fixture".into(),
            feature: "chat".into(),
            model: "model-fixture".into(),
            input_tokens: 1,
            output_tokens: 1,
            cost_micros: 1,
            ts: 100,
        };
        assert!(valid_cost_event(&event, 101));
    }
}

#[cfg(test)]
mod spend_tests {
    use super::*;
    use crate::{
        playground::{to_snapshot, CustomerRow, Tables},
        sources::{self, CostLine, Dim, DimKind, Provider, SourceView, DAY},
    };

    #[tokio::test]
    async fn audr_round_five_visitor_import_supplies_margin_until_put_selects_audr() {
        let db = Db::open(":memory:").unwrap();
        let now = 20_000 * DAY;
        let customer = "cus_fixture";
        let mut snap = to_snapshot(&Tables {
            customers: vec![CustomerRow { id: customer.into(), name: "Test account".into(), plan: "Test plan".into(), seats: 1 }],
            ..Default::default()
        }, now).unwrap();
        let bill = CostLine {
            provider: Provider::Anthropic,
            day: now - DAY,
            cost_micros: 15_000,
            model: "model-a".into(),
            tokens: 0,
            requests: 1,
            dims: vec![Dim { kind: DimKind::User, id: customer.into(), name: String::new() }],
        };
        let view = SourceView {
            id: "anthropic".into(),
            state: "connected".into(),
            one_time: true,
            ..Default::default()
        };
        sources::apply(&db, &mut snap, &[bill], &[view], &Default::default(), now - DAY, now, true).unwrap();

        let saved_cost = || {
            let saved: Snapshot = db.get("snapshot").unwrap().unwrap();
            saved.customers[0].months.last().unwrap().cost_micros
        };
        assert_eq!(saved_cost(), 15_000);

        let cfg = Config::from_env().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let st = Stripe::new(String::new(), None).unwrap();
        let ws = Ws {
            id: id.clone(),
            cfg: cfg.clone(),
            billing: Arc::new(sync::stripe_billing(&st.clone().read_only(), &cfg)),
            usage: None,
            cost_sources: crate::sources::workspace_sources(&id, &cfg),
            st,
            db: db.clone(),
            metronome: None,
            replay: Default::default(),
            switch: Default::default(),
            crash: Default::default(),
            syncing: Default::default(),
            seeding: Default::default(),
            account: Value::Null,
            visitor: true,
            last_seen: Default::default(),
            warm: Default::default(),
            warm_error: Default::default(),
            link: None,
        };
        let accounts = Db::open(":memory:").unwrap();
        let app = App {
            base: cfg,
            workspaces: Arc::new(RwLock::new(HashMap::from([(id.clone(), Arc::new(ws))]))),
            billing: None,
            keys: Arc::new(crate::keys::Keyring::open(accounts.clone(), None).unwrap()),
            gov: crate::platform::Gov::sqlite(accounts.clone()).unwrap(),
            accounts,
            vault: None,
            oauth: oauth::Setup::from_env(),
            slack: finance::Setup::from_env(),
            demo_limits: Default::default(),
            ingest_token: None,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/sources/spend", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router(app)).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let put_spend = |body: Value| {
            let req = client.put(&url).header(header::COOKIE, format!("{COOKIE}={id}")).json(&body);
            async move { req.send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap() }
        };

        let settings = put_spend(json!({"audr": ["anthropic"]})).await;
        assert_eq!(settings["cost_sources"]["anthropic"], "audr");
        assert_eq!(saved_cost(), 0);

        let settings = put_spend(json!({"audr": []})).await;
        assert_eq!(settings["cost_sources"]["anthropic"], "collector");
        assert_eq!(saved_cost(), 15_000);

        let settings = put_spend(json!({"audr": [], "remove_imports": ["anthropic"]})).await;
        assert_eq!(settings["cost_sources"]["anthropic"], "audr");
        assert_eq!(saved_cost(), 0);
        assert_eq!(db.costs_raw(now - DAY).unwrap()[0].cost_micros, 15_000);
        server.abort();
    }

    #[test]
    fn audr_round_six_one_time_import_replaces_audr_spend_only_on_its_own_days() {
        let db = Db::open(":memory:").unwrap();
        let now = 20_000 * DAY;
        let customer = "cus_fixture";
        let mut snap = to_snapshot(&Tables {
            customers: vec![CustomerRow { id: customer.into(), name: "Test account".into(), plan: "Test plan".into(), seats: 1 }],
            ..Default::default()
        }, now).unwrap();
        let audr = |span: &str, ts: i64, cost_micros: i64| crate::audr::AudrRec {
            record_id: format!("record-{span}"),
            corrects: None,
            component: "provider".into(),
            merge_key: format!("run-fixture:{span}"),
            run_id: "run-fixture".into(),
            outcome: None,
            customer: customer.into(),
            feature: "chat".into(),
            model: "model-a".into(),
            billing_source: "anthropic".into(),
            input_tokens: 0,
            output_tokens: 0,
            token_counts_reported: false,
            cost_micros: Some(cost_micros),
            ts,
        };
        // live AUDR before, inside and after the 30 days the import covers
        db.ingest_audr(&[
            audr("before", now - 40 * DAY + 3_600, 4_000),
            audr("inside", now - 10 * DAY + 3_600, 6_000),
            audr("after", now + 3_600, 2_000),
        ]).unwrap().unwrap();
        let bill = CostLine {
            provider: Provider::Anthropic,
            day: now - 10 * DAY,
            cost_micros: 15_000,
            model: "model-a".into(),
            tokens: 0,
            requests: 1,
            dims: vec![Dim { kind: DimKind::User, id: customer.into(), name: String::new() }],
        };
        let view = SourceView { id: "anthropic".into(), state: "connected".into(), one_time: true, ..Default::default() };
        sources::apply(&db, &mut snap, &[bill], &[view], &Default::default(), now - 30 * DAY, now, true).unwrap();

        let spend = |from: i64, to: i64| db.costs_between(from, to).unwrap().iter().map(|r| r.cost_micros).sum::<i64>();
        assert_eq!(spend(now - 30 * DAY, now), 15_000, "inside the import the bill replaces AUDR, counted once");
        assert_eq!(spend(now - 60 * DAY, now - 30 * DAY), 4_000, "AUDR before the import still counts");
        assert_eq!(spend(now, now + DAY), 2_000, "AUDR after the import still counts");
        assert_eq!(db.cost_sources(&db.spend_policy().unwrap()).unwrap()["anthropic"], crate::db::SpendFeed::Collector);
    }
}
