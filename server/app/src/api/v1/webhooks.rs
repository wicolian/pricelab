//! signed outgoing webhooks, per workspace, behind the `webhooks_out` flag.
//!
//! - an owner or admin (or a key with `webhooks:write`) adds an endpoint: a url and the
//!   events it wants. the answer shows the endpoint's signing secret once.
//! - every delivery is a POST with a json event and the header
//!   `pricelab-signature: t=<unix seconds>,v1=<hex HMAC-SHA256(secret, "<t>.<body>")>`.
//!   a receiver checks the HMAC and refuses a `t` more than 5 minutes old ([`verify`]).
//! - a delivery that does not get a 2xx is tried again after 30 s, 2 min, 10 min, 1 h and
//!   6 h, then marked failed. every try is in the delivery log.
//!
//! events: `customer.went_negative` (a customer's AI cost passed what they were billed, at
//! a sync), `switch.approval_requested`, `price_switch.done`, `price_switch.failed`,
//! `webhook.test`, `ledger.gap_found` and `lever.found`.
//! these are separate from the inbound Stripe webhook.

use super::super::{App, Ws};
use super::error::{Code, V1Error};
use super::page::{PageQuery, page};
use super::{Ctx, HooksScope, Out, audit, need_flag, need_writable};
use crate::platform::flags::Flag;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock};
use utoipa::ToSchema;

pub const SIGNATURE_HEADER: &str = "pricelab-signature";
/// a receiver refuses a signature older than this
#[cfg_attr(not(test), allow(dead_code))]
pub const TOLERANCE_SECS: i64 = 300;
/// seconds to wait after the 1st, 2nd, ... failed try
pub const BACKOFF: [i64; 5] = [30, 120, 600, 3600, 6 * 3600];
pub const MAX_ENDPOINTS: usize = 10;

/// every event type a webhook can ask for
pub const EVENTS: [&str; 7] = ["customer.went_negative", "switch.approval_requested", "price_switch.done", "price_switch.failed", "webhook.test", "ledger.gap_found", "lever.found"];

/// wakes the delivery loop when there is something to send now
static WAKE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

fn tables(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "create table if not exists v1_webhook_endpoints(
            id text primary key, url text not null, events text not null, description text not null,
            secret text not null, created integer not null);
         create table if not exists v1_webhook_deliveries(
            id text primary key, endpoint text not null, event_id text not null, event_type text not null,
            payload text not null, status text not null, attempts integer not null, next_at integer not null,
            last_status integer, last_error text, created integer not null, updated integer not null);
         create index if not exists v1_webhook_due on v1_webhook_deliveries(status, next_at);
         create unique index if not exists v1_webhook_lever_finding on v1_webhook_deliveries(endpoint, event_id)
             where event_type in ('lever.found', 'ledger.gap_found');",
    )
}

// ---------- signing ----------

pub fn sign(secret: &str, t: i64, body: &[u8]) -> String {
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("hmac takes any key length");
    mac.update(t.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!("t={t},v1={}", hex::encode(mac.finalize().into_bytes()))
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum VerifyError {
    /// the header is not t=...,v1=...
    Malformed,
    /// the timestamp is more than TOLERANCE_SECS away from now (a replayed delivery)
    TooOld,
    /// the HMAC does not match: wrong secret, or the body was changed
    Mismatch,
}

/// what a receiver runs: is this delivery from pricelab, unchanged, and fresh? the reference
/// check the docs and the sdk copy; the server itself only signs
#[cfg_attr(not(test), allow(dead_code))]
pub fn verify(secret: &str, header: &str, body: &[u8], now: i64) -> Result<(), VerifyError> {
    let mut t = None;
    let mut sigs = vec![];
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", v)) => t = v.parse::<i64>().ok(),
            Some(("v1", v)) => sigs.push(v.to_string()),
            _ => {}
        }
    }
    let (Some(t), false) = (t, sigs.is_empty()) else { return Err(VerifyError::Malformed) };
    if now.abs_diff(t) > TOLERANCE_SECS as u64 {
        return Err(VerifyError::TooOld);
    }
    for s in sigs {
        let Ok(raw) = hex::decode(&s) else { continue };
        let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).map_err(|_| VerifyError::Malformed)?;
        mac.update(t.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        if mac.verify_slice(&raw).is_ok() {
            return Ok(());
        }
    }
    Err(VerifyError::Mismatch)
}

/// The reference receiver: authenticate the exact bytes, then share the deduplication
/// transaction with the durable local action. The caller uses a database per consumer.
#[allow(dead_code)]
pub fn receive(
    conn: &mut rusqlite::Connection,
    secret: &str,
    header: &str,
    body: &[u8],
    now: i64,
    apply: impl FnOnce(&rusqlite::Transaction<'_>, &Value) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    verify(secret, header, body, now).map_err(|e| anyhow::anyhow!("signature refused: {e:?}"))?;
    let event: Value = serde_json::from_slice(body)?;
    let id = event["id"].as_str().filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("missing signed event id"))?;
    conn.execute_batch("create table if not exists received_events(id text primary key)")?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let first = tx.execute("insert into received_events(id) values (?1) on conflict(id) do nothing", [id])? == 1;
    if first {
        apply(&tx, &event)?;
    }
    tx.commit()?;
    Ok(first)
}

// ---------- where a webhook may go ----------

/// https anywhere public; plain http only to this machine (a local test receiver).
/// private, link-local and other internal addresses are refused
/// `local`: this server runs on this machine, so a receiver on this machine is allowed (see `local_server`)
pub fn check_url(raw: &str, local: bool) -> Result<reqwest::Url, V1Error> {
    let bad = |m: &str| V1Error::new(StatusCode::BAD_REQUEST, Code::DestinationNotAllowed, m);
    let mut url = reqwest::Url::parse(raw.trim()).map_err(|_| bad("That is not a url"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("Put no user name or password in a webhook url"));
    }
    let host = host_of(&url).ok_or_else(|| bad("The url has no host"))?;
    if url.host_str().is_some_and(|h| h.ends_with('.')) {
        url.set_host(Some(&host)).map_err(|_| bad("That is not a valid host"))?;
    }
    let ip: Option<IpAddr> = host.parse().ok();
    let loopback = host == "localhost" || ip.is_some_and(|ip| ip.is_loopback());
    let internal = match ip {
        Some(ip) => internal_ip(ip),
        None => host.ends_with(".internal") || host.ends_with(".local") || host.ends_with(".localhost"),
    };
    if internal {
        return Err(bad("Webhooks cannot go to a private or internal address"));
    }
    if loopback && !local {
        return Err(bad("Webhooks cannot go to this server's own machine"));
    }
    match (url.scheme(), loopback) {
        ("https", _) | ("http", true) => Ok(url),
        _ => Err(bad("Use https (plain http only for a receiver on this machine)")),
    }
}

use std::net::{IpAddr, SocketAddr};

/// the url's host, lower case, without brackets or a trailing dot
fn host_of(url: &reqwest::Url) -> Option<String> {
    let h = url.host_str()?.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    (!h.is_empty()).then_some(h)
}

/// an address a webhook may never reach (loopback is judged apart: only by name)
fn internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_private() || ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || (ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1])) || ip.octets()[0] == 0
        }
        IpAddr::V6(ip) => {
            ip.is_unspecified() || ip.is_multicast() || (ip.segments()[0] & 0xfe00) == 0xfc00 || (ip.segments()[0] & 0xffc0) == 0xfe80 || ip.to_ipv4_mapped().is_some_and(|v4| internal_ip(IpAddr::V4(v4)) || v4.is_loopback())
        }
    }
}

/// check the url, then look the name up and check every address it gives: a public name that
/// points at a private or loopback address is refused. returns the address to connect to, so the
/// delivery goes to the address that was checked (no second lookup can move it)
pub async fn vet(raw: &str, local: bool) -> Result<(reqwest::Url, Option<(String, SocketAddr)>), V1Error> {
    let url = check_url(raw, local)?;
    let bad = |m: &str| V1Error::new(StatusCode::BAD_REQUEST, Code::DestinationNotAllowed, m);
    let host = host_of(&url).ok_or_else(|| bad("The url has no host"))?;
    // An IP literal connects directly. The loopback hostname is pinned as well.
    let port = url.port_or_known_default().unwrap_or(443);
    if host.parse::<IpAddr>().is_ok() {
        return Ok((url, None));
    }
    if host == "localhost" {
        return Ok((url, Some((host, SocketAddr::from(([127, 0, 0, 1], port))))));
    }
    let addrs: Vec<SocketAddr> = tokio::time::timeout(std::time::Duration::from_secs(5), tokio::net::lookup_host((host.as_str(), port)))
        .await
        .map_err(|_| bad("The webhook host did not resolve in 5 seconds"))?
        .map_err(|_| bad("The webhook host does not resolve"))?
        .collect();
    if addrs.is_empty() {
        return Err(bad("The webhook host does not resolve"));
    }
    if addrs.iter().any(|a| internal_ip(a.ip()) || a.ip().is_loopback()) {
        return Err(bad("The webhook host points at a private, internal or loopback address"));
    }
    Ok((url, Some((host, addrs[0]))))
}

// ---------- endpoints ----------

#[derive(Clone)]
struct EndpointRow {
    id: String,
    url: String,
    events: Vec<String>,
    description: String,
    secret: String,
    created: i64,
}

#[derive(Serialize, ToSchema)]
pub struct EndpointOut {
    /// whe_...
    pub id: String,
    pub url: String,
    pub events: Vec<String>,
    pub description: String,
    pub created_at: Option<String>,
    /// the signing secret: shown once, in the answer that made the endpoint
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct EndpointList {
    pub data: Vec<EndpointOut>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    /// every event an endpoint can ask for
    pub events: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct EndpointIn {
    /// where to POST the events: https, or http to this machine
    pub url: String,
    /// event types, or ["*"] for every event
    pub events: Vec<String>,
    #[serde(default)]
    pub description: String,
}

fn seal(app: &App, secret: &str) -> Result<String, V1Error> {
    match &app.vault {
        Some(v) => Ok(format!("sealed:{}", v.seal(secret)?)),
        None => Ok(format!("plain:{secret}")),
    }
}

fn unseal(app: &App, stored: &str) -> Option<String> {
    if let Some(s) = stored.strip_prefix("sealed:") {
        return app.vault.as_ref()?.open(s).ok();
    }
    stored.strip_prefix("plain:").map(str::to_string)
}

fn endpoints(ws: &Ws) -> anyhow::Result<Vec<EndpointRow>> {
    let conn = ws.db.conn();
    tables(&conn)?;
    let mut st = conn.prepare("select id, url, events, description, secret, created from v1_webhook_endpoints")?;
    let rows = st
        .query_map([], |r| {
            Ok(EndpointRow {
                id: r.get(0)?,
                url: r.get(1)?,
                events: r.get::<_, String>(2)?.split(' ').filter(|s| !s.is_empty()).map(str::to_string).collect(),
                description: r.get(3)?,
                secret: r.get(4)?,
                created: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn endpoint_out(e: &EndpointRow, secret: Option<String>) -> EndpointOut {
    EndpointOut { id: e.id.clone(), url: e.url.clone(), events: e.events.clone(), description: e.description.clone(), created_at: super::rfc3339(e.created), secret }
}

/// add an endpoint. the answer holds its signing secret, once
#[utoipa::path(post, path = "/v1/webhooks", tag = "webhooks", request_body = EndpointIn,
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 201, body = EndpointOut), (status = 400, description = "bad url or event (destination_not_allowed, bad_request)", body = super::error::ErrorBody),
        (status = 403, description = "webhooks_out flag off (flag_off)", body = super::error::ErrorBody)),
    security(("api_key" = ["webhooks:write"])))]
pub async fn create(State(app): State<App>, c: Ctx<HooksScope>, Json(req): Json<EndpointIn>) -> Result<(StatusCode, Json<EndpointOut>), V1Error> {
    need_flag(&app, &c.ws, Flag::WebhooksOut).await?;
    need_writable(c.demo, "add a webhook")?;
    let (url, _) = vet(&req.url, super::local_server(&app)).await?;
    let mut events: Vec<String> = req.events.iter().map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect();
    events.sort();
    events.dedup();
    if events.is_empty() {
        return Err(V1Error::bad(format!("Name at least one event, or \"*\". Events: {}", EVENTS.join(", "))));
    }
    if let Some(bad) = events.iter().find(|e| *e != "*" && !EVENTS.contains(&e.as_str())) {
        return Err(V1Error::bad(format!("Unknown event {bad}. Events: {}", EVENTS.join(", "))));
    }
    if req.description.chars().count() > 200 {
        return Err(V1Error::bad("A description is 200 characters or fewer"));
    }
    if endpoints(&c.ws)?.len() >= MAX_ENDPOINTS {
        return Err(V1Error::conflict(format!("A workspace has at most {MAX_ENDPOINTS} webhook endpoints. Remove one first")));
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| V1Error::internal(format!("{e}")))?;
    let secret = format!("whsec_{}", hex::encode(raw));
    let row = EndpointRow {
        id: format!("whe_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]),
        url: url.to_string(),
        events,
        description: req.description.trim().to_string(),
        secret: seal(&app, &secret)?,
        created: chrono::Utc::now().timestamp(),
    };
    {
        let conn = c.ws.db.conn();
        tables(&conn).map_err(V1Error::internal)?;
        conn.execute(
            "insert into v1_webhook_endpoints(id, url, events, description, secret, created) values (?1, ?2, ?3, ?4, ?5, ?6)",
            params![row.id, row.url, row.events.join(" "), row.description, row.secret, row.created],
        )
        .map_err(V1Error::internal)?;
    }
    audit(&app, &c.ws, &c.who, "webhook.created", "webhook", &row.id, json!({"host": url.host_str(), "events": row.events})).await;
    Ok((StatusCode::CREATED, Json(endpoint_out(&row, Some(secret)))))
}

/// the workspace's webhook endpoints (secrets are never listed)
#[utoipa::path(get, path = "/v1/webhooks", tag = "webhooks", params(PageQuery),
    responses((status = 200, body = EndpointList)), security(("api_key" = ["webhooks:write"])))]
pub async fn list(State(app): State<App>, c: Ctx<HooksScope>, Query(q): Query<PageQuery>) -> Out<EndpointList> {
    need_flag(&app, &c.ws, Flag::WebhooksOut).await?;
    let p = page(endpoints(&c.ws)?, |e| (e.created, e.id.clone()), &q)?;
    Ok(Json(EndpointList { data: p.data.iter().map(|e| endpoint_out(e, None)).collect(), has_more: p.has_more, next_cursor: p.next_cursor, events: EVENTS.iter().map(|e| e.to_string()).collect() }))
}

/// remove an endpoint; deliveries not sent yet are dropped
#[utoipa::path(delete, path = "/v1/webhooks/{id}", tag = "webhooks", params(("id" = String, Path, description = "whe_...")),
    responses((status = 200, description = "Removed"), (status = 404, body = super::error::ErrorBody)), security(("api_key" = ["webhooks:write"])))]
pub async fn remove(State(app): State<App>, c: Ctx<HooksScope>, Path(id): Path<String>) -> Out<Value> {
    need_flag(&app, &c.ws, Flag::WebhooksOut).await?;
    need_writable(c.demo, "remove a webhook")?;
    let n = {
        let conn = c.ws.db.conn();
        tables(&conn).map_err(V1Error::internal)?;
        let n = conn.execute("delete from v1_webhook_endpoints where id = ?1", params![id]).map_err(V1Error::internal)?;
        conn.execute("update v1_webhook_deliveries set status = 'dropped' where endpoint = ?1 and status = 'pending'", params![id]).map_err(V1Error::internal)?;
        n
    };
    if n == 0 {
        return Err(V1Error::not_found("No such webhook endpoint in this workspace"));
    }
    audit(&app, &c.ws, &c.who, "webhook.removed", "webhook", &id, json!({})).await;
    Ok(Json(json!({"id": id, "removed": true})))
}

// ---------- deliveries ----------

#[derive(Serialize, ToSchema, Clone)]
pub struct DeliveryOut {
    /// whd_...
    pub id: String,
    pub endpoint: String,
    pub event_id: String,
    pub event_type: String,
    /// pending, delivered, failed or dropped
    pub status: String,
    pub attempts: i64,
    /// when the next try is, while pending
    pub next_at: Option<String>,
    /// the receiver's http status on the last try
    pub last_status: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: Option<String>,
    pub payload: Value,
}

#[derive(Serialize, ToSchema)]
pub struct DeliveryList {
    pub data: Vec<DeliveryOut>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

fn delivery_rows(ws: &Ws, filter: &str, arg: &dyn rusqlite::ToSql) -> anyhow::Result<Vec<(i64, DeliveryOut)>> {
    let conn = ws.db.conn();
    tables(&conn)?;
    let sql = format!(
        "select id, endpoint, event_id, event_type, status, attempts, next_at, last_status, last_error, created, payload from v1_webhook_deliveries where {filter}"
    );
    let mut st = conn.prepare(&sql)?;
    let rows = st
        .query_map([arg], |r| {
            let status: String = r.get(4)?;
            let next_at: i64 = r.get(6)?;
            let created: i64 = r.get(9)?;
            Ok((created, DeliveryOut {
                id: r.get(0)?,
                endpoint: r.get(1)?,
                event_id: r.get(2)?,
                event_type: r.get(3)?,
                attempts: r.get(5)?,
                next_at: (status == "pending").then(|| super::rfc3339(next_at)).flatten(),
                status,
                last_status: r.get(7)?,
                last_error: r.get(8)?,
                created_at: super::rfc3339(created),
                payload: serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or(Value::Null),
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().map(|(created, mut row)| {
        super::display_value(&mut row.payload, &ws.id);
        (created, row)
    }).collect())
}

/// the delivery log of one endpoint, newest first
#[utoipa::path(get, path = "/v1/webhooks/{id}/deliveries", tag = "webhooks", params(("id" = String, Path, description = "whe_..."), PageQuery),
    responses((status = 200, body = DeliveryList), (status = 404, body = super::error::ErrorBody)), security(("api_key" = ["webhooks:write"])))]
pub async fn deliveries(State(app): State<App>, c: Ctx<HooksScope>, Path(id): Path<String>, Query(q): Query<PageQuery>) -> Out<DeliveryList> {
    need_flag(&app, &c.ws, Flag::WebhooksOut).await?;
    if !endpoints(&c.ws)?.iter().any(|e| e.id == id) {
        return Err(V1Error::not_found("No such webhook endpoint in this workspace"));
    }
    let rows = delivery_rows(&c.ws, "endpoint = ?1", &id)?;
    let p = page(rows, |(created, d)| (-created, d.id.clone()), &q)?;
    Ok(Json(DeliveryList { data: p.data.into_iter().map(|(_, d)| d).collect(), has_more: p.has_more, next_cursor: p.next_cursor }))
}

/// send a webhook.test event to one endpoint now, and say what the receiver answered
#[utoipa::path(post, path = "/v1/webhooks/{id}/test", tag = "webhooks", params(("id" = String, Path, description = "whe_...")),
    responses((status = 200, body = DeliveryOut), (status = 404, body = super::error::ErrorBody)), security(("api_key" = ["webhooks:write"])))]
pub async fn test_send(State(app): State<App>, c: Ctx<HooksScope>, Path(id): Path<String>) -> Out<DeliveryOut> {
    need_flag(&app, &c.ws, Flag::WebhooksOut).await?;
    let e = endpoints(&c.ws)?.into_iter().find(|e| e.id == id).ok_or_else(|| V1Error::not_found("No such webhook endpoint in this workspace"))?;
    let ev = event(&c.ws, "webhook.test", json!({"message": "A test from pricelab. If you can read this, your endpoint works."}));
    let did = enqueue(&c.ws, &e, &ev)?;
    deliver_one(&app, &c.ws, &did).await;
    let (_, d) = delivery_rows(&c.ws, "id = ?1", &did)?.into_iter().next().ok_or_else(|| V1Error::internal("delivery vanished"))?;
    audit(&app, &c.ws, &c.who, "webhook.tested", "webhook", &id, json!({"status": d.status, "receiver": d.last_status})).await;
    Ok(Json(d))
}

fn event(ws: &Ws, kind: &str, data: Value) -> Value {
    json!({
        "id": format!("evt_{}", uuid::Uuid::new_v4().simple()),
        "type": kind,
        "created": chrono::Utc::now().timestamp(),
        "workspace": crate::platform::handle(&ws.id),
        "livemode": ws.st.is_live(),
        "data": data,
    })
}

fn enqueue(ws: &Ws, e: &EndpointRow, ev: &Value) -> anyhow::Result<String> {
    let conn = ws.db.conn();
    tables(&conn)?;
    insert_delivery(&conn, e, ev, false)?.ok_or_else(|| anyhow::anyhow!("webhook delivery was not inserted"))
}

fn insert_delivery(conn: &rusqlite::Connection, e: &EndpointRow, ev: &Value, once: bool) -> rusqlite::Result<Option<String>> {
    let id = format!("whd_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]);
    let now = chrono::Utc::now().timestamp();
    let conflict = if once { " on conflict(endpoint, event_id) where event_type in ('lever.found', 'ledger.gap_found') do nothing" } else { "" };
    let count = conn.execute(
        &format!("insert into v1_webhook_deliveries(id, endpoint, event_id, event_type, payload, status, attempts, next_at, created, updated) values (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, ?6, ?6){conflict}"),
        params![id, e.id, ev["id"].as_str().unwrap_or(""), ev["type"].as_str().unwrap_or(""), ev.to_string(), now],
    )?;
    Ok((count > 0).then_some(id))
}

/// queue an event for every endpoint that asked for it. does nothing while the flag is off
pub async fn emit(app: &App, ws: &Ws, kind: &str, data: Value) {
    if !app.gov.flag_on(Flag::WebhooksOut, &ws.id).await {
        return;
    }
    let list = match endpoints(ws) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(target: "pricelab::webhooks", workspace = %ws.id, "endpoints not read: {e:#}");
            return;
        }
    };
    let ev = event(ws, kind, data);
    let mut queued = 0;
    for e in list.iter().filter(|e| e.events.iter().any(|x| x == "*" || x == kind)) {
        match enqueue(ws, e, &ev) {
            Ok(_) => queued += 1,
            Err(err) => tracing::error!(target: "pricelab::webhooks", workspace = %ws.id, "delivery not queued: {err:#}"),
        }
    }
    if queued > 0 {
        tracing::info!(target: "pricelab::webhooks", workspace = %ws.id, kind, queued, "event queued");
        WAKE.notify_one();
    }
}

/// Each endpoint sees a finding once per event type, even after a retry or concurrent read.
pub(super) async fn emit_lever_findings(app: &App, ws: &Ws, view: &Value) {
    if !app.gov.flag_on(Flag::WebhooksOut, &ws.id).await {
        return;
    }
    let Some(findings) = view["findings"].as_array() else { return };
    let result = queue_lever_findings(ws, findings);
    match result {
        Ok(queued) if queued > 0 => {
            tracing::info!(target: "pricelab::webhooks", workspace = %ws.id, queued, "lever events queued");
            WAKE.notify_one();
        }
        Ok(_) => {}
        Err(e) => tracing::error!(target: "pricelab::webhooks", workspace = %ws.id, "lever events not queued: {e:#}"),
    }
}

fn queue_lever_findings(ws: &Ws, findings: &[Value]) -> anyhow::Result<usize> {
    use sha2::Digest;
    let list = endpoints(ws)?;
    let mut conn = ws.db.conn();
    tables(&conn)?;
    let tx = conn.transaction()?;
    let mut queued = 0;
    for f in findings.iter().filter(|f| f["state"] == "open") {
        let Some(id) = f["id"].as_str() else { continue };
        for kind in ["lever.found", "ledger.gap_found"] {
            if kind == "ledger.gap_found" && f["lever"] != "unbilled" {
                continue;
            }
            let mut ev = event(ws, kind, json!({
                "finding_id": id, "lever": f["lever"], "customer": f["customer"],
                "basis": f["basis"], "found_cents": f["found_cents"], "counted_cents": f["counted_cents"],
            }));
            ev["id"] = json!(format!("evt_{}", hex::encode(sha2::Sha256::digest(format!("{}\0{kind}\0{id}", ws.id)))));
            for endpoint in list.iter().filter(|e| e.events.iter().any(|x| x == "*" || x == kind)) {
                queued += usize::from(insert_delivery(&tx, endpoint, &ev, true)?.is_some());
            }
        }
    }
    tx.commit()?;
    Ok(queued)
}

struct RejectDns;

impl reqwest::dns::Resolve for RejectDns {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err(std::io::Error::other("unvetted hostname").into()) })
    }
}

pub(super) fn pinned_client(pin: Option<(&str, SocketAddr)>) -> Result<reqwest::Client, reqwest::Error> {
    let builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(RejectDns)
        .user_agent("pricelab-webhooks/1");
    match pin {
        Some((host, addr)) => builder.resolve(host, addr).build(),
        None => builder.build(),
    }
}

async fn delivery_flags(app: &App, ws: &Ws) -> Option<crate::platform::flags::FlagSet> {
    match app.gov.flags(Some(&ws.id)).await {
        Ok(flags) if flags.on(Flag::WebhooksOut) => Some(flags),
        Ok(_) => None,
        Err(e) => {
            tracing::error!(target: "pricelab::webhooks", "delivery flags not read: {e:#}");
            None
        }
    }
}

async fn delivery_enabled(app: &App, ws: &Ws, kind: &str) -> bool {
    delivery_flags(app, ws).await.is_some_and(|flags| {
        !matches!(kind, "lever.found" | "ledger.gap_found") || flags.on(Flag::MoneyLevers)
    })
}

/// one try of one delivery; reschedules or closes it
async fn deliver_one(app: &App, ws: &Ws, id: &str) {
    let row: Option<(String, String, String, i64)> = {
        let conn = ws.db.conn();
        conn.query_row("select endpoint, event_type, payload, attempts from v1_webhook_deliveries where id = ?1 and status = 'pending'", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()
            .ok()
            .flatten()
    };
    let Some((endpoint, kind, payload, attempts)) = row else { return };
    if !delivery_enabled(app, ws, &kind).await {
        return;
    }
    let ep = endpoints(ws).ok().and_then(|l| l.into_iter().find(|e| e.id == endpoint));
    let now = chrono::Utc::now().timestamp();
    let close = |status: &str, code: Option<i64>, err: Option<String>, next_at: i64| {
        let conn = ws.db.conn();
        let _ = conn.execute(
            "update v1_webhook_deliveries set status = ?2, attempts = attempts + 1, last_status = ?3, last_error = ?4, next_at = ?5, updated = ?6 where id = ?1",
            params![id, status, code, err, next_at, chrono::Utc::now().timestamp()],
        );
    };
    let Some(ep) = ep else {
        close("dropped", None, Some("the endpoint was removed".into()), now);
        return;
    };
    let Some(secret) = unseal(app, &ep.secret) else {
        close("failed", None, Some("the signing secret cannot be read on this server".into()), now);
        return;
    };
    // checked when saved; checked again now (a name can be pointed somewhere else later),
    // and the request goes to the address just checked
    let vetted = vet(&ep.url, super::local_server(app)).await;
    // A flag can change during address verification. Pause without spending an attempt.
    if !delivery_enabled(app, ws, &kind).await {
        return;
    }
    let (url, pin) = match vetted {
        Ok(vetted) => vetted,
        Err(e) => {
            close("failed", None, Some(e.message), now);
            return;
        }
    };
    let client = match pinned_client(pin.as_ref().map(|(host, addr)| (host.as_str(), *addr))) {
        Ok(client) => client,
        Err(_) => {
            close("failed", None, Some("could not make the http client".into()), now);
            return;
        }
    };
    let Ok(mut event) = serde_json::from_str::<Value>(&payload) else {
        close("failed", None, Some("could not read the queued event".into()), now);
        return;
    };
    super::display_value(&mut event, &ws.id);
    let payload = event.to_string();
    let sig = sign(&secret, chrono::Utc::now().timestamp(), payload.as_bytes());
    let res = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(SIGNATURE_HEADER, sig)
        .header("pricelab-event-type", kind.clone())
        .body(payload)
        .send()
        .await;
    let tries = attempts + 1;
    let retry_at = BACKOFF.get(attempts as usize).map(|d| now + d);
    match res {
        Ok(r) if r.status().is_success() => close("delivered", Some(r.status().as_u16() as i64), None, now),
        Ok(r) => {
            let code = r.status().as_u16() as i64;
            match retry_at {
                Some(at) => close("pending", Some(code), Some(format!("the receiver answered {code}")), at),
                None => close("failed", Some(code), Some(format!("the receiver answered {code}, {tries} tries")), now),
            }
        }
        Err(e) => {
            let why = if e.is_timeout() { "no answer in 10 seconds".to_string() } else { "could not connect".to_string() };
            match retry_at {
                Some(at) => close("pending", None, Some(why), at),
                None => close("failed", None, Some(format!("{why}, {tries} tries")), now),
            }
        }
    }
    tracing::info!(target: "pricelab::webhooks", workspace = %ws.id, delivery = id, kind, tries, "delivery tried");
}

/// send what is due in every workspace
pub async fn deliver_due(app: &App) {
    let all: Vec<Arc<Ws>> = app.workspaces.read().map(|m| m.values().cloned().collect()).unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    for ws in all {
        let Some(flags) = delivery_flags(app, &ws).await else { continue };
        let due: Vec<String> = {
            let conn = ws.db.conn();
            if tables(&conn).is_err() {
                continue;
            }
            let Ok(mut st) = conn.prepare(
                "select id from v1_webhook_deliveries where status = 'pending' and next_at <= ?1
                 and (?2 or event_type not in ('lever.found', 'ledger.gap_found'))
                 order by next_at limit 50"
            ) else { continue };
            st.query_map(params![now, flags.on(Flag::MoneyLevers)], |r| r.get::<_, String>(0))
                .map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
        };
        for id in due {
            deliver_one(app, &ws, &id).await;
        }
    }
}

/// the delivery loop: wakes on a new event, else every 5 seconds
pub fn spawn(app: App) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = WAKE.notified() => {}
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
            }
            deliver_due(&app).await;
        }
    });
}

// ---------- the events ----------

/// after a sync: customers who lose money now and did not at the last check.
/// the first check of a workspace sends nothing (there is no "before")
pub async fn analysis_changed(app: &App, ws: &Ws, before: Option<&crate::margin::Analysis>, after: &crate::margin::Analysis) {
    let Some(before) = before else { return };
    let was: std::collections::HashSet<&str> = before.customers.iter().filter(|c| c.loss).map(|c| c.id.as_str()).collect();
    for c in after.customers.iter().filter(|c| c.loss && !was.contains(c.id.as_str())).take(50) {
        emit(
            app,
            ws,
            "customer.went_negative",
            json!({
                "customer": c.id, "name": c.name, "plan": c.plan_name,
                "billed_cents": c.billed_cents, "ai_cost_cents": c.cost_cents, "margin_cents": c.margin_cents, "margin_pct": c.margin_pct,
                "loss_per_month_cents": super::see::loss_per_month(c.margin_cents),
                "window": "last 90 days", "basis": "billed",
            }),
        )
        .await;
    }
}

/// after a switch run ends, from the app or a confirmed /v1 proposal
pub async fn switch_finished(app: &App, ws: &Ws, run: &crate::switch::Run) {
    let kind = if run.status == "done" { "price_switch.done" } else { "price_switch.failed" };
    let proposal = super::act::proposal_of_run(ws, &run.id);
    emit(
        app,
        ws,
        kind,
        json!({
            "run": run.id, "switch": proposal, "model": run.model_id, "model_name": run.model_name,
            "customers": run.customers.len(), "status": run.status, "error": run.error,
            "schedules": run.schedules.len(),
        }),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_checks_out_only_with_the_secret_the_body_and_a_fresh_time() {
        let body = br#"{"type":"webhook.test"}"#;
        let h = sign("whsec_a", 1_000, body);
        assert_eq!(verify("whsec_a", &h, body, 1_000 + TOLERANCE_SECS), Ok(()));
        assert_eq!(verify("whsec_b", &h, body, 1_000), Err(VerifyError::Mismatch), "another endpoint's secret");
        assert_eq!(verify("whsec_a", &h, br#"{"type":"webhook.tesT"}"#, 1_000), Err(VerifyError::Mismatch), "a changed body");
        assert_eq!(verify("whsec_a", &h, body, 1_000 + TOLERANCE_SECS + 1), Err(VerifyError::TooOld), "a replay after the window");
        assert_eq!(verify("whsec_a", "v1=abc", body, 1_000), Err(VerifyError::Malformed));
        // a tampered timestamp breaks the HMAC too
        let moved = h.replacen("t=1000", "t=1001", 1);
        assert_eq!(verify("whsec_a", &moved, body, 1_000), Err(VerifyError::Mismatch));
    }

    #[tokio::test]
    async fn a_public_name_that_points_at_this_machine_is_refused() {
        // "localhost." style names and names that resolve to loopback are not this machine's test receiver
        let e = vet("https://localtest.me/hook", true).await.err();
        // offline boxes cannot resolve it: then it is refused as not resolving, never allowed
        assert_eq!(e.map(|e| e.code), Some(Code::DestinationNotAllowed));
    }

    #[test]
    fn a_hosted_server_never_sends_a_webhook_to_its_own_machine() {
        for url in ["http://127.0.0.1:9000/hook", "http://localhost:9000/hook", "https://127.0.0.1/hook", "https://[::1]/hook"] {
            let e = check_url(url, false).err().unwrap_or_else(|| panic!("{url} was allowed"));
            assert_eq!(e.code, Code::DestinationNotAllowed, "{url}");
        }
        assert!(check_url("https://hooks.example.com/pricelab", false).is_ok());
    }

    #[test]
    fn webhooks_go_to_public_https_or_to_this_machine_only() {
        assert!(check_url("https://hooks.example.com/pricelab", true).is_ok());
        assert!(check_url("http://127.0.0.1:9000/hook", true).is_ok());
        assert!(check_url("http://localhost:9000/hook", true).is_ok());
        for bad in ["http://hooks.example.com/x", "https://169.254.169.254/latest", "https://10.0.0.5/x", "https://192.168.1.2/x", "https://user:pw@hooks.example.com/x", "ftp://hooks.example.com", "https://[fd00::1]/x", "https://metadata.internal/x", "https://[::ffff:10.0.0.1]/x", "https://0.0.0.0/x", "https://metadata.internal./x"] {
            let e = check_url(bad, true).err().unwrap_or_else(|| panic!("{bad} was allowed"));
            assert_eq!(e.code, Code::DestinationNotAllowed, "{bad}");
        }
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn review_a7_the_checked_hostname_is_the_request_hostname() {
        let canonical = check_url("https://hooks.example.com./receive", false).unwrap();
        assert_eq!(canonical.host_str(), Some("hooks.example.com"));
        assert_eq!(canonical.path(), "/receive");
    }

    #[test]
    fn review_a12_receiver_retries_commit_the_action_once_and_roll_back_failures() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("create table actions(event text)").unwrap();
        let body = br#"{"id":"evt_sample","type":"webhook.test"}"#;
        let secret = "fixture-signing-secret";
        let failed = receive(&mut db, secret, &sign(secret, 1000, body), body, 1000, |tx, _| {
            tx.execute("insert into actions(event) values ('failed')", [])?;
            anyhow::bail!("business action failed")
        });
        assert!(failed.is_err());
        let invalid = receive(&mut db, secret, &sign("wrong-fixture-secret", 1000, body), body, 1000, |_, _| {
            panic!("an unauthenticated delivery cannot reach the action")
        });
        assert!(invalid.is_err());
        for (now, should_apply) in [(1001, true), (1002, false)] {
            let applied = receive(&mut db, secret, &sign(secret, now, body), body, now, |tx, event| {
                tx.execute("insert into actions(event) values (?1)", [event["id"].as_str().unwrap()])?;
                Ok(())
            }).unwrap();
            assert_eq!(applied, should_apply);
        }
        let events = db.query_row("select group_concat(event) from actions", [], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(events, "evt_sample");
    }

    #[test]
    fn review_a13_timestamp_distance_accepts_boundaries_without_overflow() {
        let secret = "fixture-signing-secret";
        let body = b"{}";
        assert_eq!(verify(secret, &sign(secret, i64::MAX - 300, body), body, i64::MAX), Ok(()));
        assert_eq!(verify(secret, &sign(secret, i64::MIN, body), body, i64::MAX), Err(VerifyError::TooOld));
    }
}
