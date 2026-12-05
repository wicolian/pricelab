//! the role gate: runs before every routed handler. it finds the route's rule,
//! works out who is calling and with which role, and refuses what the role may not do.
//!
//! callers:
//! - `Authorization: Bearer plm_...`: an invited member. the workspace comes from the
//!   member record, never from a cookie or header, so a member never reaches another workspace
//! - an api key on a route marked `Scoped`: no role, the key's scopes decide (in `Access`)
//! - anything else: the browser's workspace (cookie) or the server's own. the public demo's
//!   workspace is viewer for everyone; any other workspace's session is its owner, recorded
//!   in the members table on first use

use super::*;
use crate::platform::{
    audit::Actor,
    members,
    roles::{Role, Rule},
};
use axum::{
    extract::{MatchedPath, Request},
    handler::Handler,
    http::Method,
    middleware::Next,
};
use std::sync::LazyLock;

/// the router being built, and the rule of every route in it
pub struct Routes {
    pub router: Router<App>,
    pub rules: Vec<(Method, &'static str, Rule)>,
}

macro_rules! verb {
    ($name:ident, $method:expr, $make:path) => {
        pub fn $name<H, T>(mut self, path: &'static str, h: H, rule: Rule) -> Self
        where
            H: Handler<T, App>,
            T: 'static,
        {
            self.router = self.router.route(path, $make(h));
            self.rules.push(($method, path, rule));
            self
        }
    };
}

impl Routes {
    pub fn new() -> Self {
        Self { router: Router::new(), rules: vec![] }
    }
    verb!(get, Method::GET, axum::routing::get);
    verb!(post, Method::POST, axum::routing::post);
    verb!(put, Method::PUT, axum::routing::put);
    verb!(delete, Method::DELETE, axum::routing::delete);
}

static RULES: LazyLock<HashMap<(Method, &'static str), Rule>> =
    LazyLock::new(|| table().rules.into_iter().map(|(m, p, r)| ((m, p), r)).collect());

/// who the gate let through, for handlers that record or check the caller
#[derive(Clone, Debug)]
pub struct Caller {
    /// the workspace the caller acts in (a member's own; for a session, the one it named)
    pub workspace: Option<String>,
    pub role: Option<Role>,
    pub actor: Actor,
    /// an invited member: the workspace is fixed by the member record
    pub member: bool,
}

fn refuse_role(demo: bool) -> Response {
    if demo {
        return refusal(StatusCode::FORBIDDEN, "error", "This is demo data, so it is view only. Connect your own sandbox to do this.");
    }
    refusal(StatusCode::FORBIDDEN, "forbidden_role", "Your role in this workspace cannot do this. Ask an owner or admin")
}

/// what a request presents. every route classifies through this one function, so a
/// credential cannot be read one way by the gate and another way by a handler
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential<'a> {
    /// an invited member's token (plm_)
    Member(&'a str),
    /// a workspace api key: scopes, never a role
    ApiKey(&'a str),
    /// the server's `PRICELAB_INGEST_TOKEN`
    Legacy,
    /// two Authorization fields, or one that is not text: refused with 400 before any workspace
    Malformed,
    /// no bearer this server knows: the browser session (cookie) or the server's own workspace
    Session,
}

/// built on the tenancy layer's `credential()` (one case-insensitive bearer parser): the legacy
/// token first, then api keys, then member tokens; any other bearer is ignored as before
pub fn classify<'a>(app: &App, headers: &'a axum::http::HeaderMap) -> Credential<'a> {
    match credential(app, headers) {
        Cred::Legacy => Credential::Legacy,
        Cred::Key(k) => Credential::ApiKey(k),
        Cred::Malformed => Credential::Malformed,
        Cred::Other => match auth_header(headers) {
            AuthHeader::One(v) => match bearer_token(v) {
                Some(b) if members::looks_like_token(b) => Credential::Member(b),
                _ => Credential::Session,
            },
            AuthHeader::Absent | AuthHeader::Unreadable => Credential::Session,
        },
        Cred::None => Credential::Session,
    }
}

pub async fn gate(State(app): State<App>, matched: MatchedPath, mut req: Request, next: Next) -> Response {
    let method = if req.method() == Method::HEAD { Method::GET } else { req.method().clone() };
    let Some(rule) = RULES.get(&(method.clone(), matched.as_str())).copied() else {
        if RULES.keys().any(|(_, p)| *p == matched.as_str()) {
            return refusal(StatusCode::METHOD_NOT_ALLOWED, "error", format!("{method} is not allowed here"));
        }
        tracing::error!(target: "pricelab::roles", path = matched.as_str(), "route has no role rule, refused");
        return refusal(StatusCode::INTERNAL_SERVER_ERROR, "error", "This route has no role rule");
    };
    if let Rule::Public(_) = rule {
        // a public route still answers a member for the member's workspace: hide its id there too
        let member_ws = match classify(&app, req.headers()) {
            Credential::Member(token) => match app.gov.find_member(token).await {
                Ok(m) => m.map(|m| m.workspace),
                Err(e) => {
                    tracing::error!(target: "pricelab::roles", "member lookup failed: {e:#}");
                    return refusal(StatusCode::INTERNAL_SERVER_ERROR, "error", "Could not check the member token");
                }
            },
            _ => None,
        };
        let res = next.run(req).await;
        return match member_ws {
            Some(ws) => hide_workspace_id(res, &ws).await,
            None => res,
        };
    }
    let credential = classify(&app, req.headers());
    if matches!(rule, Rule::Scoped(_)) {
        // an api key on a route that takes keys: its scopes decide, in Access
        if let Credential::ApiKey(_) = credential {
            // the route's key check names the key's workspace here, so its id is hidden from the answer
            let slot = KeyWs::default();
            req.extensions_mut().insert(slot.clone());
            let res = next.run(req).await;
            return match slot.0.get() {
                Some(ws) => hide_workspace_id(res, ws).await,
                None => res,
            };
        }
        // the legacy ingest token on a route that takes keys: the handler checks it with the base
        // rules (Access, then the ingest token check), also on a read-only default workspace. these
        // routes write no audit row (cost ingest and harness checks)
        if let Credential::Legacy = credential {
            return next.run(req).await;
        }
    }
    let caller = match resolve_caller(&app, req.headers(), rule, matched.as_str()).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    req.extensions_mut().insert(caller.clone());
    let res = audited(&app, &caller, &matched, req, next).await;
    match (caller.member, caller.workspace.as_deref()) {
        (true, Some(ws)) => hide_workspace_id(res, ws).await,
        _ => res,
    }
}

/// the gate's caller check again, for a route that checks its caller once more before it acts
pub(super) async fn recheck(app: &App, parts: &Parts, path: &str) -> Result<Caller, Response> {
    let rule = RULES.get(&(parts.method.clone(), path)).copied()
        .ok_or_else(|| refusal(StatusCode::INTERNAL_SERVER_ERROR, "error", "This route has no role rule"))?;
    resolve_caller(app, &parts.headers, rule, path).await
}

/// who is calling and with which role, refused when the rule does not allow it
async fn resolve_caller(app: &App, headers: &HeaderMap, rule: Rule, path: &str) -> Result<Caller, Response> {
    match classify(app, headers) {
        // an Authorization header that cannot be read with certainty: 400 before any workspace is picked
        Credential::Malformed => {
            tracing::info!(target: "pricelab::roles", path, "unreadable Authorization header refused");
            return Err(malformed_auth().into_response());
        }
        // an invited member: workspace and role from the member record
        Credential::Member(token) => {
            let found = app.gov.find_member(token).await.map_err(|e| {
                tracing::error!(target: "pricelab::roles", "member lookup failed: {e:#}");
                refusal(StatusCode::INTERNAL_SERVER_ERROR, "error", "Could not check the member token")
            })?;
            let Some(m) = found else {
                tracing::info!(target: "pricelab::roles", token = %members::shown_prefix(token), "member token refused");
                return Err(refusal(StatusCode::UNAUTHORIZED, "invalid_member", "This member token is not known or was revoked"));
            };
            if !rule.allows(m.role, false) {
                tracing::info!(target: "pricelab::roles", member = %m.id, role = m.role.as_str(), path, "role refused");
                return Err(refuse_role(false));
            }
            let actor = Actor::new("member", &m.id, m.role.as_str());
            return Ok(Caller { workspace: Some(m.workspace), role: Some(m.role), actor, member: true });
        }
        // a key never stands in for a browser session: it has scopes, not a role
        Credential::ApiKey(key) => {
            tracing::info!(target: "pricelab::roles", key = %crate::keys::shown_prefix(key), path, "api key refused on a browser route");
            return Err(refusal(StatusCode::FORBIDDEN, "key_not_allowed", "An api key cannot be used on this route. It works on the routes its scopes name (ingest, harness, ontology and reads); this one needs the pricelab app"));
        }
        Credential::Legacy | Credential::Session => {}
    }
    // a browser session (or the server's own workspace)
    let id = cookie_ws(headers).unwrap_or_else(|| DEFAULT_WS.to_string());
    let demo = id == DEFAULT_WS && app.base.default_readonly;
    let granted = if demo {
        Role::Viewer
    } else if app.get(&id).is_some() {
        app.gov.session_role(&id).await.map_err(|e| {
            tracing::error!(target: "pricelab::roles", "session role lookup failed: {e:#}");
            refusal(StatusCode::INTERNAL_SERVER_ERROR, "error", "Could not check your role")
        })?
    } else {
        // no live workspace by that id: the handler restores a signed-in session or says to connect.
        // the browser that holds the workspace id is its only person, so it is the owner
        Role::Owner
    };
    if !rule.allows(granted, demo) {
        tracing::info!(target: "pricelab::roles", role = granted.as_str(), path, demo, "role refused");
        return Err(refuse_role(demo));
    }
    // never the workspace id: members read audit rows and created_by, and the id is the session's credential
    let actor = Actor::new("session", SESSION_ACTOR, granted.as_str());
    Ok(Caller { workspace: Some(id), role: Some(granted), actor, member: false })
}

/// the audit action for a successful write, None for reads and for cost ingest (too many rows, and not a decision)
pub fn write_action(method: &Method, path: &str) -> Option<String> {
    if *method == Method::GET || *method == Method::HEAD || matches!(path, "/api/cost-events" | "/api/audr" | "/api/harness/check") {
        return None;
    }
    // /v1 handlers write their own, richer row, for api keys too (the gate never sees a key's write).
    // the few /v1 routes that reuse an /api handler are audited here like their /api twin
    if path.starts_with("/v1/") && !matches!(path, "/v1/keys" | "/v1/keys/{id}" | "/v1/unit-costs" | "/v1/sources/run") {
        return None;
    }
    let named = match (method.as_str(), path) {
        ("POST", "/api/switch") => "switch.started",
        ("POST", "/api/replay") => "replay.started",
        ("POST", "/api/invoices/{customer}/credit") => "credit.issued",
        ("POST", "/api/ontology/draft") => "ontology.drafted",
        ("POST", "/api/ontology/approve") => "ontology.approved",
        ("POST", "/api/harness/rule") => "rule.changed",
        ("POST", "/api/keys") | ("POST", "/v1/keys") => "key.created",
        ("DELETE", "/api/keys/{id}") | ("DELETE", "/v1/keys/{id}") => "key.revoked",
        ("DELETE", "/api/finance") => "slack.disconnected",
        // these write their own, richer row
        ("PUT", "/api/flags/{flag}") | ("POST", "/api/members") | ("DELETE", "/api/members/{id}") | ("POST" | "DELETE", "/api/workspace/delete") => return None,
        _ => "",
    };
    Some(if named.is_empty() { format!("write {} {}", method.as_str(), path) } else { named.to_string() })
}

/// run the handler; when a governed write succeeds, add it to the workspace's audit log
async fn audited(app: &App, caller: &Caller, matched: &MatchedPath, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = matched.as_str().to_string();
    let concrete = req.uri().path().to_string();
    let res = next.run(req).await;
    let (Some(action), Some(ws)) = (write_action(&method, &path), caller.workspace.as_ref()) else { return res };
    // an idempotent replay ran nothing: the first answer already wrote its row
    if !res.status().is_success() || res.headers().contains_key(super::v1::idem::REPLAYED) {
        return res;
    }
    let ev = crate::platform::audit::Event {
        tenant: ws.clone(),
        actor: super::v1::display_actor(&caller.actor, ws),
        action,
        target_type: "route".into(),
        target_id: path.clone(),
        detail: json!({"method": method.as_str(), "path": concrete, "status": res.status().as_u16()}),
    };
    if let Err(e) = app.gov.record(ev).await {
        // the write happened: say so loudly, the chain check will show nothing is missing from it
        tracing::error!(target: "pricelab::audit", workspace = %crate::platform::handle(ws), path, "audit row not written: {e:#}");
    }
    res
}

/// the actor id of a browser session in audit rows and `created_by`. a workspace has one session
pub const SESSION_ACTOR: &str = "browser";

/// set by the key check of a scoped route: the workspace the api key opened
#[derive(Clone, Default)]
pub struct KeyWs(pub Arc<std::sync::OnceLock<String>>);

/// the largest answer checked for a member or a key (an export is the largest). bigger is refused, not sent unchecked
const MEMBER_BODY_LIMIT: usize = 256 * 1024 * 1024;

/// the workspace id is the browser session's credential (the `pl_ws` cookie), and that session is
/// the owner. so no answer to an invited member or an api key holds it: it is replaced by the
/// workspace's handle in the body (whatever the route put there: flags, audit rows, export rows,
/// delete status, error messages) and a cookie that holds it is dropped. the server's own
/// workspace is named `default` for everyone and is not hidden
async fn hide_workspace_id(res: Response, id: &str) -> Response {
    if id == DEFAULT_WS || id.is_empty() {
        return res;
    }
    let hidden = crate::platform::handle(id).into_bytes();
    let (mut parts, body) = res.into_parts();
    let kept: Vec<_> = parts.headers.get_all(header::SET_COOKIE).iter().filter(|v| !contains(v.as_bytes(), id.as_bytes())).cloned().collect();
    parts.headers.remove(header::SET_COOKIE);
    for c in kept {
        parts.headers.append(header::SET_COOKIE, c);
    }
    let streaming = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("text/event-stream"));
    if streaming {
        // each event is written whole, so each chunk is checked on its own
        use futures::StreamExt as _;
        let needle = id.as_bytes().to_vec();
        let stream = body.into_data_stream().map(move |chunk| chunk.map(|b| axum::body::Bytes::from(replace_all(&b, &needle, &hidden))));
        return Response::from_parts(parts, axum::body::Body::from_stream(stream));
    }
    match axum::body::to_bytes(body, MEMBER_BODY_LIMIT).await {
        Ok(b) => {
            if contains(&b, id.as_bytes()) {
                tracing::info!(target: "pricelab::roles", "workspace id hidden from an answer to a member or a key");
                parts.headers.remove(header::CONTENT_LENGTH);
                return Response::from_parts(parts, axum::body::Body::from(replace_all(&b, id.as_bytes(), &hidden)));
            }
            Response::from_parts(parts, axum::body::Body::from(b))
        }
        Err(e) => {
            tracing::error!(target: "pricelab::roles", "an answer to a member or a key could not be checked: {e:#}");
            refusal(StatusCode::INTERNAL_SERVER_ERROR, "error", "This answer is too large to send to a member or an api key")
        }
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

fn replace_all(hay: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if !needle.is_empty() && hay[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod hide_tests {
    use super::*;

    async fn body(res: Response) -> String {
        String::from_utf8(axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap()
    }

    /// the guard every answer to a member or an api key goes through: the id becomes the handle in
    /// a json or text body and in each event of a stream, a cookie that holds it is dropped, and
    /// the server's own workspace (`default`, a public name) is left alone
    #[tokio::test]
    async fn the_guard_puts_the_handle_where_the_id_was() {
        let id = "6f1c2d3e-0000-4000-8000-123456789abc";
        let h = crate::platform::handle(id);
        let mut res = Json(json!({"workspace": id, "error": format!("no store at /data/ws/{id}.db")})).into_response();
        res.headers_mut().append(header::SET_COOKIE, format!("pl_ws={id}; Path=/").parse().unwrap());
        res.headers_mut().append(header::SET_COOKIE, "other=1".parse().unwrap());
        let out = hide_workspace_id(res, id).await;
        let cookies: Vec<_> = out.headers().get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap().to_string()).collect();
        assert_eq!(cookies, vec!["other=1".to_string()]);
        let b = body(out).await;
        assert!(!b.contains(id) && b.contains(&h), "{b}");

        let stream = futures::stream::iter(vec![Ok::<_, std::io::Error>(axum::body::Bytes::from(format!("data: {id}\n\n")))]);
        let mut res = Response::new(axum::body::Body::from_stream(stream));
        res.headers_mut().insert(header::CONTENT_TYPE, "text/event-stream".parse().unwrap());
        let b = body(hide_workspace_id(res, id).await).await;
        assert_eq!(b, format!("data: {h}\n\n"));

        let b = body(hide_workspace_id(Json(json!({"workspace": DEFAULT_WS})).into_response(), DEFAULT_WS).await).await;
        assert!(b.contains(DEFAULT_WS));
    }
}
