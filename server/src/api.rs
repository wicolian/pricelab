//! http api. every request belongs to a workspace: the one from the server's
//! own .env, or one a visitor made by pasting sandbox keys into the connect
//! sheet. visitor keys live only in this process's memory, never on disk.

use crate::{
    config::Config,
    context::{self, Context},
    db::{CostEvent, Db},
    margin::{self, Analysis},
    metronome::Metronome,
    pricing::{self, Proposals},
    replay::{self, Replay},
    seed, selfbill,
    stripe::{Form, Stripe},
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
    routing::{get, post},
    Json, Router,
};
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
    pub replay: replay::Shared,
    pub switch: switch::Shared,
    pub syncing: tokio::sync::Mutex<()>,
    pub seeding: Mutex<SeedState>,
    pub account: Value,
    /// keys came from the connect sheet, not from .env
    pub visitor: bool,
    /// unix time of the last request, for dropping idle visitor workspaces
    pub last_seen: std::sync::atomic::AtomicI64,
    /// the public demo's start-up step ("margin", "pricing", "replay"), empty when ready
    pub warm: Mutex<String>,
}

#[derive(Clone)]
pub struct App {
    pub base: Config,
    pub workspaces: Arc<RwLock<HashMap<String, Arc<Ws>>>>,
    /// where pricelab bills its own usage: the server's stripe account if it has one
    pub billing: Option<(Stripe, Db)>,
}

impl App {
    fn get(&self, id: &str) -> Option<Arc<Ws>> {
        self.workspaces.read().unwrap().get(id).cloned()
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
    let st = Stripe::new(key, cfg.stripe_account.clone())?.owned_by(id);
    let account = st.why("Connect: check the key and read the account").get("/v1/account", &Form::new()).await?;
    let st = st.for_account(account["id"].as_str().unwrap_or(""));
    let metronome = cfg.metronome_key.clone().map(|k| Metronome::new(k).owned_by(id));
    Ok(Ws {
        id: id.to_string(),
        cfg,
        st,
        db,
        metronome,
        replay: Arc::new(Mutex::new(Replay::default())),
        switch: Arc::new(Mutex::new(switch::Run::default())),
        syncing: Default::default(),
        seeding: Default::default(),
        account,
        visitor,
        last_seen: std::sync::atomic::AtomicI64::new(chrono::Utc::now().timestamp()),
        warm: Default::default(),
    })
}

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = if self.0 == StatusCode::PRECONDITION_REQUIRED { "not_connected" } else { "error" };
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

fn cookie_ws(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k == COOKIE && v.len() == 36).then(|| v.to_string())
    })
}

/// the workspace for this request
pub struct W(pub Arc<Ws>);

impl FromRequestParts<App> for W {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        if let Some(id) = cookie_ws(&parts.headers) {
            let ws = app.get(&id);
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

pub fn router(app: App) -> Router {
    Router::new()
        .route("/api/state", get(state))
        .route("/api/connect", post(connect))
        .route("/api/disconnect", post(disconnect))
        .route("/api/workspace", get(workspace))
        .route("/api/unit-costs", post(set_unit_costs))
        .route("/api/seed", get(seed_status).post(start_seed))
        .route("/api/sync", post(sync_now))
        .route("/api/analysis", get(analysis))
        .route("/api/proposals", get(get_proposals).post(make_proposals))
        .route("/api/proposals/stream", post(stream_proposals))
        .route("/api/context", get(get_context).put(save_context))
        .route("/api/context/read", post(read_context))
        .route("/demo/{slug}/pricing", get(demo_page))
        .route("/api/replay", get(get_replay).post(start_replay))
        .route("/api/switch", get(get_switch).post(start_switch))
        .route("/api/switch/plan", get(switch_plan))
        .route("/api/billing", get(billing))
        .route("/api/billing/topup", post(topup))
        .route("/api/billing/confirm", post(confirm))
        .route("/api/billing/auto", post(set_auto))
        .route("/api/billing/auto/run", post(run_auto))
        .route("/api/metronome", get(metronome_ledger))
        .route("/api/activity", get(activity))
        .route("/api/cost-events", post(cost_events))
        .route("/api/sources", get(get_sources))
        .route("/api/sources/run", post(run_sources))
        .route("/api/playground/data", get(playground_data))
        .route("/api/playground/check", post(playground_check))
        .route("/api/stripe/webhook", post(webhook))
        .with_state(app)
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
    Ok(Json(json!({
        "connected": true,
        "visitor": ws.visitor,
        "has_default": app.get(DEFAULT_WS).is_some(),
        "account": account_view(&app, &ws),
        "demo": is_demo(&app, &ws),
        "warming": ws.warm.lock().unwrap().clone(),
        "mode": ws.st.key_mode(),
        "scope": ws.cfg.scope.as_ref().map(|(k, v)| format!("{k}={v}")),
        "llm": ws.cfg.llm_key.as_ref().map(|_| json!({"model": ws.cfg.llm_model, "base_url": ws.cfg.llm_base_url})),
        "metronome": ws.metronome.is_some(),
        "self_billing": ws.cfg.self_billing,
        "synced_at": snap.as_ref().map(|s| s.synced_at),
        "customers": snap.as_ref().map(|s| s.customers.len()),
        "cost_events": ws.db.cost_count().unwrap_or(0),
        "has_proposals": proposals.is_some(),
        "has_sources": ws.db.get::<Value>("sources_report")?.is_some(),
        "replay_status": saved_replay.unwrap_or_default(),
        "switch_status": saved_switch.unwrap_or_default(),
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
    let key = req.stripe_key.trim().to_string();
    if key.starts_with("sk_live") || key.starts_with("rk_live") {
        return Err(bad(StatusCode::BAD_REQUEST, "That is a live key. pricelab only takes sandbox or test keys (sk_test_ or rk_test_)"));
    }
    if !(key.starts_with("sk_test_") || key.starts_with("rk_test_") || key.starts_with("rkcs_test_")) {
        return Err(bad(StatusCode::BAD_REQUEST, "Paste a Stripe sandbox secret key. It starts with sk_test_ or rk_test_"));
    }
    let mut cfg = app.base.clone();
    cfg.stripe_key = Some(key);
    cfg.stripe_account = None;
    cfg.metronome_key = nonempty(&req.metronome_key);
    let own_llm = nonempty(&req.llm_key);
    cfg.llm_key = own_llm.clone().or_else(|| if app.base.shared_llm { app.base.llm_key.clone() } else { None });
    if let Some(m) = nonempty(&req.llm_model) {
        cfg.llm_model = m;
    }
    cfg.scope = if req.demo_scope.unwrap_or(false) { Some(("app".into(), seed::APP.into())) } else { None };
    drop_idle(&app);
    // this browser's old workspace is replaced below, so it does not count
    let old = cookie_ws(&headers);
    let visitors = app.workspaces.read().unwrap().values().filter(|w| w.visitor && Some(&w.id) != old.as_ref()).count();
    if visitors >= MAX_VISITOR_WS {
        return Err(bad(StatusCode::SERVICE_UNAVAILABLE, "pricelab is full right now. Try again in a few minutes"));
    }
    // check the key with stripe before touching this browser's current workspace
    let id = uuid::Uuid::new_v4().to_string();
    let path = format!("{}/ws/{id}.db", data_dir(&app.base));
    let db = Db::open(&path)?;
    let ws = match make_ws(&id, cfg, db, true).await {
        Ok(ws) => ws,
        Err(e) => {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{path}{suffix}"));
            }
            return Err(bad(StatusCode::BAD_REQUEST, format!("Stripe did not accept that key: {e:#}")));
        }
    };
    if let Some(old) = old {
        drop_ws(&app, &old);
    }
    let name = account_name(&ws.account);
    app.workspaces.write().unwrap().insert(id.clone(), Arc::new(ws));
    let mut res = Json(json!({"ok": true, "account": name})).into_response();
    let secure = if app.base.public_url.starts_with("https://") { "; Secure" } else { "" };
    let cookie = format!("{COOKIE}={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age=86400{secure}");
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    Ok(res)
}

fn data_dir(cfg: &Config) -> String {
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
        drop_ws(app, &id);
    }
}

fn drop_ws(app: &App, id: &str) {
    if id == DEFAULT_WS {
        return;
    }
    if app.workspaces.write().unwrap().remove(id).is_some() {
        let base = format!("{}/ws/{id}.db", data_dir(&app.base));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{base}{suffix}"));
        }
    }
}

async fn disconnect(State(app): State<App>, headers: HeaderMap) -> Response {
    if let Some(id) = cookie_ws(&headers) {
        drop_ws(&app, &id);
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
        "cost_events": ws.db.cost_count().unwrap_or(0),
        "customers": snap.as_ref().map(|s| s.customers.len()),
        "synced_at": snap.as_ref().map(|s| s.synced_at),
        "metronome": ws.metronome.is_some(),
        "llm": ws.cfg.llm_key.as_ref().map(|_| json!({"model": ws.cfg.llm_model, "base_url": ws.cfg.llm_base_url})),
        "scope": ws.cfg.scope.as_ref().map(|(k, v)| format!("{k}={v}")),
        "ingest_token": std::env::var("PRICELAB_INGEST_TOKEN").is_ok(),
    })))
}

async fn set_unit_costs(State(app): State<App>, W(ws): W, Json(costs): Json<BTreeMap<String, f64>>) -> R<Value> {
    writable(&app, &ws, "change unit costs")?;
    let clean: BTreeMap<String, f64> = costs.into_iter().filter(|(_, v)| v.is_finite() && *v > 0.0 && *v < 100_000.0).collect();
    ws.db.put("unit_costs", &clean)?;
    Ok(Json(json!({"ok": true, "unit_costs": clean})))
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
    if is_demo(app, ws) {
        return Err(bad(StatusCode::FORBIDDEN, format!("This is demo data, so it is view only. Connect your own sandbox to {what}.")));
    }
    Ok(())
}

/// credits pricelab charges itself for checking n customers
async fn need_credits(app: &App, ws: &Ws, n: i64) -> Result<(), ApiError> {
    if !ws.cfg.self_billing {
        return Ok(());
    }
    let (st, db) = app.billing_for(ws);
    let b = match selfbill::status(&st, &db, &ws.id).await {
        Ok(b) => b,
        Err(_) => {
            let ready = async {
                selfbill::ensure(&st, &ws.cfg, &db, &ws.id, &account_name(&ws.account)).await?;
                selfbill::status(&st, &db, &ws.id).await
            };
            match ready.await {
                Ok(b) => b,
                Err(e) => {
                    // billing is pricelab's problem, not a reason to block the check
                    tracing::warn!("pricelab billing not ready for {}: {e:#}", ws.id);
                    return Ok(());
                }
            }
        }
    };
    if b.available >= n || (b.auto.enabled && b.has_card) {
        return Ok(());
    }
    Err(bad(
        StatusCode::PAYMENT_REQUIRED,
        format!("This needs {n} credits and {} are left. Top up on the Credits page", b.available.max(0)),
    ))
}

async fn charge(app: &App, ws: &Ws, n: i64, reason: &str) {
    if ws.cfg.self_billing {
        let (st, db) = app.billing_for(ws);
        if let Err(e) = selfbill::charge(&st, &db, &ws.id, n, reason).await {
            tracing::warn!("could not report pricelab usage: {e:#}");
        }
    }
}

pub async fn do_sync(app: &App, ws: &Ws) -> anyhow::Result<Analysis> {
    let _guard = ws.syncing.lock().await;
    let snap = sync::run(&ws.st, &ws.cfg, &ws.db).await?;
    let a = margin::analyse(&snap, &ws.db)?;
    ws.db.put("analysis", &a)?;
    let mut history: Vec<margin::Alarm> = ws.db.get("alarms")?.unwrap_or_default();
    history.insert(0, a.alarm.clone());
    history.truncate(12);
    ws.db.put("alarms", &history)?;
    charge(app, ws, snap.customers.len() as i64, "margin check").await;
    Ok(a)
}

async fn sync_now(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "check margin again")?;
    let n = ws.db.get::<Snapshot>("snapshot")?.map(|s| s.customers.len() as i64).unwrap_or(0);
    need_credits(&app, &ws, n).await?;
    let a = do_sync(&app, &ws).await?;
    let snap: Option<Snapshot> = ws.db.get("snapshot")?;
    Ok(Json(json!({
        "analysis": a,
        "stripe_calls": snap.as_ref().map(|s| s.stripe_calls),
        "took_ms": snap.as_ref().map(|s| s.took_ms),
    })))
}

async fn analysis(W(ws): W) -> R<Value> {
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

async fn get_proposals(W(ws): W) -> R<Value> {
    let p: Option<Proposals> = ws.db.get("proposals")?;
    match p {
        Some(p) => Ok(Json(json!(p))),
        None => Err(bad(StatusCode::NOT_FOUND, "No proposals yet")),
    }
}

async fn make_proposals(State(app): State<App>, W(ws): W) -> R<Proposals> {
    writable(&app, &ws, "draft new pricing models")?;
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let a: Analysis = ws.db.get("analysis")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    if a.by_feature.iter().all(|f| f.cost_cents == 0) {
        return Err(bad(StatusCode::CONFLICT, "pricelab needs AI cost to price against. Set a cost per unit on the workspace page, or send cost events"));
    }
    let ctx: Option<Context> = ws.db.get("pricing_context")?;
    let p = pricing::generate(&ws.id, &ws.cfg, &snap, &a, ctx.as_ref(), &mut |_| {}).await?;
    ws.db.put("proposals", &p)?;
    Ok(Json(p))
}

async fn get_replay(W(ws): W) -> R<Replay> {
    let mut r = ws.replay.lock().unwrap().clone();
    if r.status.is_empty() {
        if let Some(saved) = ws.db.get::<Replay>("replay")? {
            *ws.replay.lock().unwrap() = saved.clone();
            r = saved;
        }
    }
    Ok(Json(r))
}

async fn start_replay(State(app): State<App>, W(ws): W) -> R<Replay> {
    writable(&app, &ws, "run a new replay")?;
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
    let checks = (snap.customers.len() * p.models.len()) as i64;
    if let Err(e) = need_credits(&app, &ws, checks).await {
        *ws.replay.lock().unwrap() = previous;
        return Err(e);
    }
    let ws2 = ws.clone();
    tokio::spawn(async move {
        match replay::run(ws2.st.clone(), snap, p, ws2.replay.clone()).await {
            Ok(r) => {
                let _ = ws2.db.put("replay", &r);
                charge(&app, &ws2, checks, "replay").await;
            }
            Err(e) => {
                let mut r = ws2.replay.lock().unwrap();
                r.status = "error".into();
                r.error = Some(format!("{e:#}"));
            }
        }
    });
    Ok(Json(ws.replay.lock().unwrap().clone()))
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
            Some(json!({
                "id": c.id, "name": c.name, "plan_name": c.plan_name,
                "old": row.actual_cents.last().copied().unwrap_or(0), "next": next,
                "capped": ramp.map(|r| r.2),
                "margin_after": if total_next > 0 { margin::pct(total_next - cost, total_next) } else { 0.0 },
                "movable": c.items <= 1, "scheduled": c.schedule_id.is_some(),
            }))
        })
        .collect();
    Ok(Json(json!({"rows": rows, "stale": stale, "ramp": switch::RAMP, "cost_floor": switch::COST_FLOOR})))
}

#[derive(Deserialize)]
struct SwitchReq {
    model: String,
    customers: Vec<String>,
}

async fn start_switch(State(app): State<App>, W(ws): W, Json(req): Json<SwitchReq>) -> R<switch::Run> {
    writable(&app, &ws, "run the switch")?;
    let snap: Snapshot = ws.db.get("snapshot")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Check margin first"))?;
    let p: Proposals = ws.db.get("proposals")?.ok_or_else(|| bad(StatusCode::CONFLICT, "Suggest pricing models first"))?;
    if !p.models.iter().any(|m| m.id == req.model) {
        return Err(bad(StatusCode::BAD_REQUEST, "Unknown pricing model"));
    }
    let valid: Vec<String> =
        req.customers.into_iter().filter(|id| snap.customers.iter().any(|c| &c.id == id)).collect();
    if valid.is_empty() {
        return Err(bad(StatusCode::BAD_REQUEST, "Pick at least one customer"));
    }
    let replay: Option<Replay> = ws.db.get("replay")?;
    if replay.as_ref().map(|r| r.proposals_hash != p.hash).unwrap_or(true) {
        return Err(bad(StatusCode::CONFLICT, "The pricing models changed after the last replay. Replay again before you switch"));
    }
    let model_name = p.models.iter().find(|m| m.id == req.model).map(|m| m.name.clone()).unwrap_or_default();
    let previous = {
        let mut r = ws.switch.lock().unwrap();
        if r.status == "running" {
            return Err(bad(StatusCode::CONFLICT, "A switch is already running"));
        }
        std::mem::replace(
            &mut *r,
            switch::Run {
                id: uuid::Uuid::new_v4().to_string(),
                status: "running".into(),
                model_id: req.model.clone(),
                model_name,
                customers: valid.clone(),
                started_at: chrono::Utc::now().timestamp(),
                ..Default::default()
            },
        )
    };
    if let Err(e) = need_credits(&app, &ws, valid.len() as i64).await {
        *ws.switch.lock().unwrap() = previous;
        return Err(e);
    }
    let ws2 = ws.clone();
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
        )
        .await;
        let ok = res.is_ok();
        {
            let mut r = ws2.switch.lock().unwrap();
            r.finished_at = chrono::Utc::now().timestamp();
            match res {
                Ok(()) => r.status = "done".into(),
                Err(e) => {
                    r.status = "error".into();
                    r.error = Some(format!("{e:#}"));
                }
            }
        }
        let run = ws2.switch.lock().unwrap().clone();
        let _ = ws2.db.put("switch_run", &run);
        if ok {
            charge(&app, &ws2, valid.len() as i64, "switch").await;
        }
        let _ = do_sync(&app, &ws2).await;
    });
    Ok(Json(ws.switch.lock().unwrap().clone()))
}

async fn billing(State(app): State<App>, W(ws): W) -> R<Value> {
    if !ws.cfg.self_billing {
        return Ok(Json(json!({"enabled": false})));
    }
    let (st, db) = app.billing_for(&ws);
    selfbill::ensure(&st, &ws.cfg, &db, &ws.id, &account_name(&ws.account)).await?;
    let mut v = json!(selfbill::status(&st, &db, &ws.id).await?);
    v["billed_by"] = json!(if app.billing.is_some() && ws.visitor { "pricelab" } else { "this sandbox" });
    Ok(Json(v))
}

#[derive(Deserialize)]
struct TopupReq {
    packs: i64,
}
async fn topup(State(app): State<App>, W(ws): W, Json(req): Json<TopupReq>) -> R<Value> {
    writable(&app, &ws, "buy credits")?;
    let (st, db) = app.billing_for(&ws);
    let url = selfbill::checkout(&st, &ws.cfg, &db, &ws.id, req.packs).await?;
    Ok(Json(json!({"url": url})))
}

#[derive(Deserialize)]
struct ConfirmReq {
    session_id: String,
}
async fn confirm(State(app): State<App>, W(ws): W, Json(req): Json<ConfirmReq>) -> R<Value> {
    if !req.session_id.starts_with("cs_") {
        return Err(bad(StatusCode::BAD_REQUEST, "Not a checkout session id"));
    }
    let (st, db) = app.billing_for(&ws);
    let credits = selfbill::confirm(&st, &db, &ws.id, &req.session_id).await?;
    Ok(Json(json!({"credits": credits})))
}

async fn set_auto(State(app): State<App>, W(ws): W, Json(req): Json<selfbill::Auto>) -> R<Value> {
    writable(&app, &ws, "change auto top-up")?;
    let (_, db) = app.billing_for(&ws);
    selfbill::set_auto(&db, &ws.id, req)?;
    Ok(Json(json!({"ok": true})))
}

async fn run_auto(State(app): State<App>, W(ws): W) -> R<Value> {
    writable(&app, &ws, "run an auto top-up")?;
    let (st, db) = app.billing_for(&ws);
    let credits = selfbill::auto_topup(&st, &db, &ws.id).await?;
    Ok(Json(json!({"credits": credits})))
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

async fn cost_events(State(app): State<App>, W(ws): W, headers: HeaderMap, Json(events): Json<Vec<CostEvent>>) -> R<Value> {
    let token = std::env::var("PRICELAB_INGEST_TOKEN").ok();
    // without a token, the shared demo workspace stays look-only like every other write
    if token.is_none() {
        writable(&app, &ws, "send cost events")?;
    }
    if let Some(token) = token {
        let got = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
        let want = format!("Bearer {token}");
        let same = got.len() == want.len() && got.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0;
        if !same {
            return Err(bad(StatusCode::UNAUTHORIZED, "Bad ingest token"));
        }
    }
    if events.len() > 5000 {
        return Err(bad(StatusCode::PAYLOAD_TOO_LARGE, "Send at most 5000 events per call"));
    }
    let now = chrono::Utc::now().timestamp();
    let ok = |e: &CostEvent| {
        (0..=100_000_000).contains(&e.cost_micros)
            && e.ts > now - 400 * 86_400
            && e.ts < now + 86_400
            && [&e.id, &e.customer, &e.feature, &e.model].iter().all(|s| !s.is_empty() && s.len() <= 200)
            && e.input_tokens >= 0
            && e.output_tokens >= 0
            // src: ids belong to cost pricelab collects from the providers itself
            && !e.id.starts_with("src:")
    };
    if let Some(bad_one) = events.iter().find(|e| !ok(e)) {
        return Err(bad(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("event {} is out of range: cost_micros 0 to 100000000, ts within the last 400 days, short ids that do not start with src:", bad_one.id.chars().take(40).collect::<String>()),
        ));
    }
    let n = ws.db.insert_costs(&events)?;
    Ok(Json(json!({"stored": n})))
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
async fn get_sources(W(ws): W) -> R<Value> {
    let report: Option<crate::sources::Report> = ws.db.get("sources_report")?;
    Ok(Json(json!({"report": report, "providers": crate::sources::Provider::ALL.iter().map(|p| json!({
        "id": p.id(), "name": p.name(), "key_env": p.key_envs().first(), "hint": p.key_hint(), "unsupported": p.unsupported(),
    })).collect::<Vec<_>>()})))
}

/// read the providers now and store their cost. a visitor workspace only uses the
/// keys sent with this request; the server's own provider keys are never lent to it
async fn run_sources(State(app): State<App>, W(ws): W, body: Option<Json<SourcesRun>>) -> R<crate::sources::Report> {
    writable(&app, &ws, "read your AI providers")?;
    let body = body.map(|b| b.0).unwrap_or_default();
    let days = body.days.unwrap_or(90).clamp(1, 365);
    let file = crate::sources::load_config(&crate::sources::config_path()).ok().flatten();
    let mut creds = vec![];
    for p in crate::sources::Provider::ALL {
        // a base url from the request goes only with a key from the same request: a server key never leaves for a url someone typed
        if let Some(k) = body.keys.get(p.id()).map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
            let base_url = if p == crate::sources::Provider::Litellm { body.litellm_base_url.clone() } else { None };
            creds.push(crate::sources::providers::Cred { provider: p, key: k, from: "this screen".into(), base_url });
            continue;
        }
        if ws.visitor {
            continue;
        }
        let names: Vec<&str> = match file.as_ref().and_then(|f| f.sources.iter().find(|s| s.provider == p)) {
            Some(s) => vec![s.key_env.as_str()],
            None => p.key_envs().to_vec(),
        };
        if let Some((from, key)) = crate::sources::env_key(&names) {
            let base_url = file.as_ref().and_then(|f| f.sources.iter().find(|s| s.provider == p)).and_then(|s| s.base_url.clone());
            creds.push(crate::sources::providers::Cred { provider: p, key, from, base_url });
        }
    }
    // a hosted server never calls an address a visitor typed: LiteLLM runs next to the app, so use pricelab init there
    if ws.visitor && (body.litellm_base_url.is_some() || body.keys.contains_key("litellm")) {
        return Err(bad(StatusCode::UNPROCESSABLE_ENTITY, "LiteLLM runs next to your app. Read it with pricelab init on that machine."));
    }
    let _guard = ws.syncing.lock().await;
    let mut snap: Snapshot = match ws.db.get("snapshot")? {
        Some(s) => s,
        None => sync::run(&ws.st.clone().read_only(), &ws.cfg, &ws.db).await?,
    };
    let to = chrono::Utc::now().timestamp();
    let from = crate::sources::day_of(to - days as i64 * 86_400);
    let (views, lines) = crate::sources::collect_all(&ws.id, &creds, from, to).await;
    let mapping = file.as_ref().map(|f| f.mapping.clone()).unwrap_or_default();
    let att = crate::sources::apply(&ws.db, &mut snap, &lines, &views, &mapping, from, to, true)?;
    let mv = crate::sources::metronome_view(ws.metronome.as_ref(), &snap).await;
    let every = file.as_ref().map(|f| f.sync.every_hours).unwrap_or(0);
    let mut r = crate::sources::make_report(false, crate::sources::stripe_view(&snap), mv, views, &att, vec![], from, to, if ws.visitor { 0 } else { every }, None);
    r.note = if ws.visitor { "Keys from this screen were used for this run only and were not stored.".into() } else { String::new() };
    ws.db.put("sources_report", &r)?;
    Ok(Json(r))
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
                tokio::time::sleep(std::time::Duration::from_secs(30 * attempt)).await;
            }
        }
    }
    *ws.warm.lock().unwrap() = "error".into();
}

async fn warm_once(ws: &Arc<Ws>) -> anyhow::Result<()> {
    let step = |s: &str| *ws.warm.lock().unwrap() = s.to_string();
    step("margin");
    let mut snap = sync::run(&ws.st, &ws.cfg, &ws.db).await?;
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
    let mv = crate::sources::metronome_view(ws.metronome.as_ref(), &snap).await;
    let r = crate::sources::demo::report(&snap, &ws.db, mv)?;
    ws.db.put("sources_report", &r)?;
    step("context");
    let ctx = match ws.db.get::<Context>("pricing_context")? {
        Some(c) => c,
        None => {
            let c = context::demo(&ws.id, &ws.cfg, &ws.cfg.public_url).await?;
            ws.db.put("pricing_context", &c)?;
            c
        }
    };
    step("pricing");
    let p = match ws.db.get::<Proposals>("proposals")?.filter(|p| p.with_context) {
        Some(p) => p,
        None => {
            let p = pricing::generate(&ws.id, &ws.cfg, &snap, &a, Some(&ctx), &mut |_| {}).await?;
            ws.db.put("proposals", &p)?;
            p
        }
    };
    step("replay");
    if ws.db.get::<Replay>("replay")?.is_none_or(|r| r.proposals_hash != p.hash) {
        *ws.replay.lock().unwrap() =
            Replay { status: "running".into(), started_at: chrono::Utc::now().timestamp(), proposals_hash: p.hash.clone(), ..Default::default() };
        match replay::run(ws.st.clone(), snap, p, ws.replay.clone()).await {
            Ok(r) => ws.db.put("replay", &r)?,
            Err(e) => {
                let mut r = ws.replay.lock().unwrap();
                r.status = "error".into();
                r.error = Some(format!("{e:#}"));
                return Err(e);
            }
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
    if !selfbill::verify_webhook(secret, sig, &body) {
        return Err(bad(StatusCode::BAD_REQUEST, "Bad signature"));
    }
    let ev: Value = serde_json::from_slice(&body).map_err(|_| bad(StatusCode::BAD_REQUEST, "Bad JSON"))?;
    let obj = &ev["data"]["object"];
    match ev["type"].as_str() {
        Some("checkout.session.completed") if obj["metadata"]["pricelab_role"].as_str() == Some("topup") => {
            if let (Some(id), Some(ws_id)) = (obj["id"].as_str(), obj["metadata"]["pricelab_workspace"].as_str()) {
                // pricelab bills in the server's account, or (on a public demo) in the workspace's own sandbox.
                // confirm reads the session back from stripe, so a session from another account changes nothing
                let target = match &app.billing {
                    Some((st, db)) => Some((st.clone(), db.clone())),
                    None => app.get(ws_id).map(|ws| app.billing_for(&ws)),
                };
                if let Some((st, db)) = target {
                    if let Err(e) = selfbill::confirm(&st, &db, ws_id, id).await {
                        tracing::warn!("webhook top-up for {ws_id} not confirmed: {e:#}");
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
    let file = crate::sources::load_config(&crate::sources::config_path()).ok().flatten();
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
    let ctx: Option<Context> = ws.db.get("pricing_context")?;
    Ok(spawn_stream(move |tx| async move {
        let label = if ws.cfg.llm_key.is_some() { "Reading your numbers and pricing page" } else { "Drafting from your numbers" };
        let _ = tx.send(ev("stage", json!({"label": label}))).await;
        let t = tx.clone();
        let res = pricing::generate(&ws.id, &ws.cfg, &snap, &a, ctx.as_ref(), &mut move |p| {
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

/// the demo's fictional pricing pages
async fn demo_page(Path(slug): Path<String>) -> Response {
    match context::demo_html(&slug) {
        Some(html) => ([(header::CACHE_CONTROL, "public, max-age=300")], Html(html)).into_response(),
        None => (StatusCode::NOT_FOUND, "No such demo page").into_response(),
    }
}
