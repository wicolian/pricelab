//! the public, versioned api: `/v1/...`.
//!
//! every pricelab capability is here first, then in MCP, the CLI and the SDK, and only
//! then in the web app. the /v1 routes reuse the server's own math and handlers; they
//! never compute a number of their own. the older `/api/...` routes stay as they are.
//!
//! the contract, for every route:
//! - auth: a workspace api key (`Authorization: Bearer pl_test_...`) with the route's
//!   scope, an invited member's token (`plm_...`) or the browser session, with the
//!   route's role rule (both checked before the handler runs);
//! - errors: `{"error": {"code", "message"}}`, codes from [`error::Code`];
//! - writes take an `Idempotency-Key` ([`idem`]); lists take `limit` and `cursor` ([`page`]);
//! - the OpenAPI 3.1 document is generated from this module ([`openapi`]), served at
//!   `/v1/openapi.json` and checked into the repo at `openapi/v1.json`.

pub mod act;
pub mod connect;
mod cloud_cost;
pub mod decide;
pub mod digest;
pub mod error;
pub(super) mod embed;
mod engine;
mod lever_routes;
mod quotes;
pub mod idem;
pub mod mcp_tools;
pub mod openapi;
pub mod page;
pub mod see;
pub mod webhooks;

#[cfg(test)]
mod tests;

use super::{App, NeedScope, Ws, gate, is_demo};
use crate::keys::Scope;
use crate::platform::roles::{ADMINS, EDITORS, EVERYONE, MONEY, Roles};
use crate::platform::{audit::Actor, flags::Flag, roles::Role};
use axum::{
    extract::FromRequestParts,
    http::{Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use error::{Code, V1Error};
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

pub type Out<T> = Result<axum::Json<T>, V1Error>;

/// the scope each kind of /v1 route needs from an api key
pub struct ReadScope;
pub struct WriteScope;
pub struct SwitchScope;
pub struct ApproveScope;
pub struct HooksScope;
pub struct OntologyScope;
pub struct QuoteScope;
impl NeedScope for QuoteScope {
    const SCOPE: Scope = Scope::QuoteWrite;
}
impl NeedScope for ReadScope {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::Read;
}
impl NeedScope for WriteScope {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::Write;
}
impl NeedScope for SwitchScope {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::SwitchWrite;
}
impl NeedScope for ApproveScope {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::SwitchApprove;
}
impl NeedScope for HooksScope {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::WebhooksWrite;
}
impl NeedScope for OntologyScope {
    const SCOPE: crate::keys::Scope = crate::keys::Scope::OntologyRead;
}

/// who is calling, in a form every surface (http, MCP) shares
#[derive(Clone, Debug)]
pub struct Principal {
    pub actor: Actor,
    /// a member's or session's role; None for an api key (keys have scopes, never a role)
    pub role: Option<Role>,
    /// the api key's scopes; None for members and sessions (their role was checked by the gate)
    pub scopes: Option<Vec<crate::keys::Scope>>,
    /// the person behind the call, for four-eyes checks: a member or session is itself, a key is
    /// whoever made it. None: a key made before pricelab kept that, so it never counts as a second person
    pub person: Option<String>,
}

impl Principal {
    pub fn key(app: &App, rec: &crate::keys::KeyRecord) -> Self {
        Principal { actor: Actor::new("key", &rec.id, "key"), role: None, scopes: Some(rec.scopes.clone()), person: key_person(app, &rec.id).ok().flatten() }
    }

    pub fn caller(c: &gate::Caller) -> Self {
        let actor = display_actor(&c.actor, c.workspace.as_deref().unwrap_or_default());
        let person = Some(format!("{}:{}", actor.kind, actor.id));
        Principal { actor, role: c.role, scopes: None, person }
    }

    /// may this caller confirm a switch: an owner or admin, or a key made by one with switch:approve
    pub fn approver(&self) -> bool {
        match (&self.role, &self.scopes) {
            (Some(r), _) => matches!(r, Role::Owner | Role::Admin),
            (None, Some(s)) => s.contains(&crate::keys::Scope::SwitchApprove),
            (None, None) => false,
        }
    }

    /// one string per person or key, for four-eyes checks and receipts
    pub fn id(&self) -> String {
        format!("{}:{}", self.actor.kind, self.actor.id)
    }
}

/// the workspace and caller of a /v1 request. with an api key the workspace comes from
/// the key and the key must carry `S`'s scope; otherwise the gate already checked the role
pub struct Ctx<S> {
    pub ws: Arc<Ws>,
    pub who: Principal,
    pub demo: bool,
    _s: std::marker::PhantomData<S>,
}

impl<S: NeedScope + Send + Sync> FromRequestParts<App> for Ctx<S> {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, _app: &App) -> Result<Self, Self::Rejection> {
        let authorized = parts.extensions.get::<Authorized>().ok_or_else(|| {
            V1Error::new(StatusCode::UNAUTHORIZED, Code::InvalidKey, "A workspace credential is required").into_response()
        })?;
        if authorized.who.scopes.is_some() && authorized.scope != S::SCOPE {
            return Err(V1Error::internal("route scope mismatch").into_response());
        }
        Ok(Ctx { ws: authorized.ws.clone(), who: authorized.who.clone(), demo: authorized.demo, _s: std::marker::PhantomData })
    }
}

#[derive(Clone)]
pub(super) struct Authorized {
    pub ws: Arc<Ws>,
    pub who: Principal,
    pub demo: bool,
    scope: Scope,
}

pub(super) async fn authorize(app: &App, parts: &mut Parts, path: &str, recheck: bool) -> Result<Authorized, Response> {
    let keys_route = matches!(path, "/v1/keys" | "/v1/keys/{id}");
    let contract_read = contract_calculation(path);
    let auth = &parts.headers.get_all(header::AUTHORIZATION);
    if auth.iter().count() > 1 || auth.iter().any(|value| value.to_str().is_err()) {
        return Err(V1Error::bad("Send one readable Authorization header").into_response());
    }
    let credential = gate::classify(app, &parts.headers);
    let explicit = match credential {
        gate::Credential::Member(_) | gate::Credential::ApiKey(_) => true,
        gate::Credential::Session => {
            !parts.headers.contains_key(header::AUTHORIZATION)
                && (super::cookie_ws(&parts.headers).is_some()
                    || (keys_route && app.ingest_token.is_none())
                    || (app.base.default_readonly && (matches!(parts.method, Method::GET | Method::HEAD) || contract_read)))
        }
        gate::Credential::Legacy => keys_route,
        gate::Credential::Malformed => return Err(V1Error::bad("Send one readable Authorization header").into_response()),
    };
    if !explicit {
        return Err(V1Error::new(StatusCode::UNAUTHORIZED, Code::InvalidKey, "Send a scoped api key, member token, or workspace session").into_response());
    }

    let legacy = credential == gate::Credential::Legacy;
    let cloud_write = matches!((path, &parts.method), (cloud_cost::UPLOAD | cloud_cost::RULES, &Method::PUT));
    let scope = match (path, &parts.method) {
        _ if cloud_write => Scope::Write,
        ("/v1/ontology" | "/v1/contracts" | "/v1/whatif" | "/v1/replay", _) => Scope::OntologyRead,
        ("/v1/quotes" | "/v1/paid-requests", _) => Scope::QuoteWrite,
        ("/v1/switches", &Method::POST) | ("/v1/replays", &Method::POST) => Scope::SwitchWrite,
        ("/v1/switches/{id}/confirm", _) => Scope::SwitchApprove,
        ("/v1/drafts" | "/v1/sync" | "/v1/ontology/drafts" | "/v1/digest" | "/v1/digest/test", &Method::POST | &Method::PUT) => Scope::Write,
        (p, _) if p.starts_with("/v1/webhooks") => Scope::WebhooksWrite,
        _ => Scope::Read,
    };
    let (ws, who) = if let gate::Credential::ApiKey(token) = credential {
        let (ws, rec) = if recheck {
            super::check_key_access(app, &parts.headers, token, scope).await?
        } else {
            super::key_access(app, &parts.headers, token, scope).await?
        };
        let maker = key_maker(app, &ws, &rec.id).await.map_err(IntoResponse::into_response)?;
        require_maker(&maker, scope).map_err(IntoResponse::into_response)?;
        if path == "/v1/levers" && !matches!(maker, KeyMaker::Active(role) if MONEY.has(role)) {
            return Err(V1Error::new(StatusCode::FORBIDDEN, Code::ForbiddenRole, "Money levers require a key made by an active finance, admin or owner member").into_response());
        }
        if cloud_write && !matches!(maker, KeyMaker::Active(role) if MONEY.has(role)) {
            return Err(V1Error::new(StatusCode::FORBIDDEN, Code::ForbiddenRole, "Cloud cost writes need a key made by an active finance, admin or owner member").into_response());
        }
        (ws, Principal::key(app, &rec))
    } else {
        if recheck {
            parts.extensions.insert(gate::recheck(app, parts, path).await?);
        }
        let caller = parts.extensions.get::<gate::Caller>().cloned();
        let super::W(ws) = super::W::from_request_parts(parts, app).await.map_err(IntoResponse::into_response)?;
        if legacy && ws.id != super::DEFAULT_WS {
            return Err(V1Error::not_found("No such workspace").into_response());
        }
        if keys_route {
            super::key_admin(app, &ws, &parts.headers)?;
        }
        let mut who = Principal::caller(&caller.ok_or_else(|| V1Error::new(StatusCode::UNAUTHORIZED, Code::InvalidKey, "A workspace credential is required").into_response())?);
        if legacy {
            who.actor = Actor::new("legacy", "ingest", "owner");
        }
        (ws, who)
    };
    let demo = is_demo(app, &ws);
    if matches!(path, cloud_cost::UPLOAD | cloud_cost::SOURCES | cloud_cost::RULES | cloud_cost::ALLOCATIONS) {
        need_flag(app, &ws, Flag::CloudCost).await.map_err(IntoResponse::into_response)?;
    }
    if !matches!(parts.method, Method::GET | Method::HEAD) && !contract_read {
        let flag = match path {
            "/v1/switches" | "/v1/switches/{id}/confirm" => Some(Flag::Approvals),
            "/v1/ontology/drafts/{id}/approve" => Some(Flag::OntologyApprove),
            "/v1/digest" | "/v1/digest/test" => Some(Flag::DigestDecision),
            "/v1/quotes" | "/v1/paid-requests" => {
                quotes::need_sqlite(app).map_err(IntoResponse::into_response)?;
                quotes::need_test(&ws).map_err(IntoResponse::into_response)?;
                Some(Flag::AgentQuote)
            }
            p if p.starts_with("/v1/webhooks") => Some(Flag::WebhooksOut),
            _ => None,
        };
        if let Some(flag) = flag {
            need_flag(app, &ws, flag).await.map_err(IntoResponse::into_response)?;
        }
        if path == "/v1/replays" && parts.method == Method::POST {
            decide::need_engine_replay(app, &ws).await.map_err(IntoResponse::into_response)?;
        }
        need_writable(demo, "make this change").map_err(IntoResponse::into_response)?;
    }
    Ok(Authorized { ws, who, demo, scope })
}

/// These POST handlers evaluate input and never change workspace state.
fn contract_calculation(path: &str) -> bool {
    matches!(path, "/v1/contracts" | "/v1/whatif" | "/v1/replay")
}

/// the role floor for a delegated scope, also used when issuing the key
pub(super) fn scope_roles(scope: Scope) -> Roles {
    match scope {
        Scope::Write => EDITORS,
        Scope::SwitchWrite | Scope::QuoteWrite => MONEY,
        Scope::SwitchApprove | Scope::WebhooksWrite => ADMINS,
        _ => EVERYONE,
    }
}

pub(super) enum KeyMaker {
    Active(Role),
    Unknown,
    Inactive,
}

pub(super) async fn key_maker(app: &App, ws: &Ws, key_id: &str) -> Result<KeyMaker, V1Error> {
    let Some(person) = key_person(app, key_id).map_err(V1Error::internal)? else { return Ok(KeyMaker::Unknown) };
    let session = format!("session:{}", crate::platform::handle(&ws.id));
    let member_id = if person == session {
        crate::platform::members::session_member_id(&ws.id)
    } else {
        person.strip_prefix("member:").unwrap_or(&person).to_string()
    };
    let members = app.gov.members(&ws.id).await?;
    Ok(members.into_iter().find(|m| m.id == member_id && m.revoked_at.is_none())
        .map_or(KeyMaker::Inactive, |m| KeyMaker::Active(m.role)))
}

impl KeyMaker {
    pub(super) fn permits(&self, scope: Scope) -> bool {
        match self {
            Self::Active(role) => scope_roles(scope).has(*role),
            Self::Unknown => matches!(scope, Scope::Read | Scope::OntologyRead | Scope::PolicyRead | Scope::IngestWrite),
            Self::Inactive => false,
        }
    }
}

pub(super) fn require_maker(maker: &KeyMaker, scope: Scope) -> Result<(), V1Error> {
    if maker.permits(scope) {
        return Ok(());
    }
    // Old approval keys without a recorded maker cannot count as an approver.
    let code = if matches!(maker, KeyMaker::Unknown) && scope == Scope::SwitchApprove {
        Code::SecondApproverNeeded
    } else {
        Code::ForbiddenRole
    };
    Err(V1Error::new(StatusCode::FORBIDDEN, code, "The key needs an active maker with permission for this action"))
}


pub(super) fn display_value(value: &mut serde_json::Value, workspace: &str) {
    match value {
        serde_json::Value::String(s) if s == workspace || workspace != super::DEFAULT_WS && s.contains(workspace) => {
            *s = s.replace(workspace, &crate::platform::handle(workspace));
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| display_value(v, workspace)),
        serde_json::Value::Object(items) => items.values_mut().for_each(|v| display_value(v, workspace)),
        _ => {}
    }
}

pub(super) fn display_actor(actor: &Actor, workspace: &str) -> Actor {
    if actor.kind == "session" {
        Actor::new("session", &crate::platform::handle(workspace), &actor.role)
    } else {
        actor.clone()
    }
}

/// refuse when the workspace's flag for this feature is off
pub async fn need_flag(app: &App, ws: &Ws, flag: Flag) -> Result<(), V1Error> {
    if app.gov.flag_on(flag, &ws.id).await {
        return Ok(());
    }
    Err(V1Error::new(
        StatusCode::FORBIDDEN,
        Code::FlagOff,
        format!("This needs the {} feature, which is off in this workspace. An owner or admin turns it on with PUT /api/flags/{}", flag.as_str(), flag.as_str()),
    ))
}

/// the look-only public demo takes no writes
pub fn need_writable(c_demo: bool, what: &str) -> Result<(), V1Error> {
    if c_demo {
        return Err(V1Error::new(StatusCode::FORBIDDEN, Code::Forbidden, format!("This is demo data, so it is view only. Connect your own sandbox to {what}.")));
    }
    Ok(())
}

/// what every answer says about the numbers in it: when, on which basis, how complete
#[derive(Serialize, ToSchema, Clone, Debug)]
pub struct Meta {
    /// when the numbers were read from Stripe (RFC 3339), null before the first sync
    pub as_of: Option<String>,
    /// the window the numbers cover
    pub window: String,
    /// "billed": invoice totals as Stripe issued them (paid net of credits comes later)
    pub basis: String,
    /// true when a full Stripe read finished and none is running now
    pub sync_complete: bool,
    /// how much of the AI cost is tied to a customer, last 30 days; null before sources are read
    pub coverage: Option<CoverageShort>,
    /// the public demo's made-up data
    pub demo_data: bool,
}

#[derive(Serialize, ToSchema, Clone, Debug)]
pub struct CoverageShort {
    pub matched_exactly_pct: f64,
    pub matched_by_name_pct: f64,
    pub split_by_usage_pct: f64,
    pub not_matched_pct: f64,
}

pub fn rfc3339(ts: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(ts, 0).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

pub fn coverage_short(ws: &Ws) -> Option<CoverageShort> {
    let r: crate::sources::Report = ws.db.get("sources_report").ok().flatten()?;
    let c = &r.coverage;
    let pct = |v: i64| if c.total_micros > 0 { (v as f64 / c.total_micros as f64 * 1000.0).round() / 10.0 } else { 0.0 };
    Some(CoverageShort {
        matched_exactly_pct: pct(c.exact_micros),
        matched_by_name_pct: pct(c.name_micros),
        split_by_usage_pct: pct(c.allocated_micros),
        not_matched_pct: pct(c.unallocated_micros),
    })
}

pub fn meta(ws: &Ws, demo: bool) -> Meta {
    let snap: Option<crate::sync::Snapshot> = ws.db.get("snapshot").ok().flatten();
    let syncing = ws.syncing.try_lock().is_err();
    Meta {
        as_of: snap.as_ref().and_then(|s| rfc3339(s.as_of)),
        window: "last 90 days".into(),
        basis: "billed".into(),
        sync_complete: snap.is_some() && !syncing,
        coverage: coverage_short(ws),
        demo_data: demo,
    }
}

/// every /v1 route with its role rule. the gate checks the rule, the handler's `Ctx`
/// checks an api key's scope
pub fn routes(r: gate::Routes) -> gate::Routes {
    use crate::platform::roles::{ADMINS, EDITORS, EVERYONE, KEY_ADMINS, MONEY, Rule::*};
    embed::routes(r).get("/v1/openapi.json", openapi::serve, Public("the public api description"))
        .put(cloud_cost::UPLOAD, cloud_cost::upload, Scoped(MONEY))
        .get(cloud_cost::SOURCES, cloud_cost::sources, Scoped(EVERYONE))
        .get(cloud_cost::RULES, cloud_cost::get_rules, Scoped(EVERYONE))
        .put(cloud_cost::RULES, cloud_cost::put_rules, Scoped(MONEY))
        .get(cloud_cost::ALLOCATIONS, cloud_cost::get_allocations, Scoped(EVERYONE))
        // see
        .get("/v1/margin", see::margin, Scoped(EVERYONE))
        .get("/v1/levers", lever_routes::get, Scoped(MONEY))
        .get("/v1/customers", see::customers, Scoped(EVERYONE))
        .get("/v1/customers/{id}", see::customer, Scoped(EVERYONE))
        .get("/v1/coverage", see::coverage, Scoped(EVERYONE))
        .get("/v1/onboarding", see::onboarding, Scoped(EVERYONE))
        // decide
        .get("/v1/drafts", decide::drafts, Scoped(EVERYONE))
        .post("/v1/drafts", decide::make_drafts, Scoped(EDITORS))
        .post("/v1/replays", decide::start_replay, Scoped(MONEY))
        .get("/v1/replays/{id}", decide::replay, Scoped(EVERYONE))
        .get("/v1/contracts", engine::contracts, Scoped(EVERYONE))
        .post("/v1/contracts", engine::calculate, Scoped(EVERYONE))
        .post("/v1/whatif", engine::what_if, Scoped(EVERYONE))
        .post("/v1/replay", engine::contract_replay, Scoped(EVERYONE))
        .post("/v1/quotes", quotes::quote, Scoped(MONEY))
        .post("/v1/paid-requests", quotes::paid, Scoped(MONEY))
        // act
        .get("/v1/switches", act::list, Scoped(EVERYONE))
        .post("/v1/switches", act::propose, Scoped(MONEY))
        .get("/v1/switches/{id}", act::get, Scoped(EVERYONE))
        .post("/v1/switches/{id}/confirm", act::confirm, Scoped(ADMINS))
        // connect
        .post("/v1/sync", connect::sync, Scoped(EDITORS))
        .get("/v1/ontology", connect::ontology, Scoped(EVERYONE))
        .post("/v1/ontology/drafts", connect::ontology_draft, Scoped(EDITORS))
        .post("/v1/ontology/drafts/{id}/approve", connect::ontology_approve, Roles(ADMINS))
        .get("/v1/keys", connect::keys_list, RolesAndDemo(KEY_ADMINS))
        .post("/v1/keys", connect::keys_create, Roles(KEY_ADMINS))
        .delete("/v1/keys/{id}", connect::keys_revoke, Roles(KEY_ADMINS))
        .post("/v1/unit-costs", connect::unit_costs, Roles(EDITORS))
        .post("/v1/sources/run", connect::sources_run, Roles(EDITORS))
        // webhooks
        .get("/v1/webhooks", webhooks::list, Scoped(ADMINS))
        .post("/v1/webhooks", webhooks::create, Scoped(ADMINS))
        .delete("/v1/webhooks/{id}", webhooks::remove, Scoped(ADMINS))
        .post("/v1/webhooks/{id}/test", webhooks::test_send, Scoped(ADMINS))
        .get("/v1/webhooks/{id}/deliveries", webhooks::deliveries, Scoped(ADMINS))
        // digest
        .get("/v1/digest", digest::settings, Scoped(EVERYONE))
        .put("/v1/digest", digest::save, Scoped(EDITORS))
        .get("/v1/digest/preview", digest::preview, Scoped(EVERYONE))
        .post("/v1/digest/test", digest::test_send, Scoped(EDITORS))
}

/// one audit row for a /v1 write, by whoever made it (member, session or api key)
pub async fn audit(app: &App, ws: &Ws, who: &Principal, action: &str, target_type: &str, target_id: &str, detail: serde_json::Value) {
    let ev = crate::platform::audit::Event {
        tenant: ws.id.clone(),
        actor: who.actor.clone(),
        action: action.into(),
        target_type: target_type.into(),
        target_id: if target_id == ws.id { crate::platform::handle(&ws.id) } else { target_id.into() },
        detail: { let mut detail = detail; display_value(&mut detail, &ws.id); detail },
    };
    if let Err(e) = app.gov.record(ev).await {
        tracing::error!(target: "pricelab::audit", workspace = %ws.id, action, "audit row not written: {e:#}");
    }
}

fn key_people(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch("create table if not exists v1_key_people(key_id text primary key, person text not null, created integer not null)")
}

/// remember who made a key, so the key counts as that person in four-eyes checks
pub fn remember_key_person(app: &App, key_id: &str, person: &str) -> rusqlite::Result<()> {
    let conn = app.accounts.conn();
    let done = key_people(&conn).and_then(|()| {
        conn.execute(
            "insert or replace into v1_key_people(key_id, person, created) values (?1, ?2, ?3)",
            rusqlite::params![key_id, person, chrono::Utc::now().timestamp()],
        )
    });
    done.map(|_| ())
}

/// who made this key, if pricelab kept it
fn key_person(app: &App, key_id: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    let conn = app.accounts.conn();
    key_people(&conn)?;
    let person: Option<String> = conn.query_row("select person from v1_key_people where key_id = ?1", [key_id], |r| r.get(0)).optional()?;
    Ok(person.map(|person| match person.strip_prefix("session:") {
        Some(id) if !id.starts_with("wsh_") => format!("session:{}", crate::platform::handle(id)),
        _ => person,
    }))
}

/// true when this server runs on the machine it serves (PUBLIC_URL is localhost or a loopback
/// address). only then may webhooks and the digest go to a receiver on this machine: on a hosted
/// server that would let a caller probe the server's own local ports
pub(crate) fn local_server(app: &App) -> bool {
    local_url(&app.base.public_url)
}

fn local_url(public_url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(public_url) else { return false };
    let h = u.host_str().unwrap_or_default().trim_matches(['[', ']']);
    h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod local_tests {
    #[test]
    fn only_a_server_on_this_machine_counts_as_local() {
        for url in ["http://localhost:8080", "http://127.0.0.1", "http://[::1]:8080"] {
            assert!(super::local_url(url), "{url}");
        }
        for url in ["https://pricelab.example", "https://10.0.0.5", "not a url", ""] {
            assert!(!super::local_url(url), "{url}");
        }
    }
}
