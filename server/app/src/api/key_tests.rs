//! workspace api keys over real http: a key only ever reaches its own workspace.
//! each test serves the real router on a local port and talks to it with reqwest.
//! everything a test needs from the server it gets over http, except the setup in `fixture`.

use super::*;
use reqwest::StatusCode as Http;

const PEPPER: &str = "a-test-pepper-that-is-long-enough-123";
const LEGACY: &str = "legacy-ingest-token-fixture";
const CUSTOMER: &str = "cus_fixture";

struct Fx {
    base: String,
    http: reqwest::Client,
    /// the server's own workspace
    a: Arc<Ws>,
    /// a visitor workspace, reached with its cookie
    b: Arc<Ws>,
    app: App,
    dir: std::path::PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

#[derive(Clone, Copy, Default)]
struct Opts {
    legacy: bool,
    demo: bool,
    live: bool,
    keys_off: bool,
}

impl Fx {
    async fn start(opts: Opts) -> Fx {
        let (app, dir) = fixture::app(opts);
        let a = app.get(DEFAULT_WS).unwrap();
        let b = app.workspaces.read().unwrap().values().find(|w| w.visitor).cloned().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = app.clone();
        tokio::spawn(async move { axum::serve(listener, router(served)).await.unwrap() });
        Fx { base, http: reqwest::Client::new(), a, b, app, dir }
    }

    fn cookie(&self) -> String {
        format!("pl_ws={}", self.b.id)
    }

    fn req(&self, method: reqwest::Method, path: &str, bearer: Option<&str>) -> reqwest::RequestBuilder {
        let r = self.http.request(method, format!("{}{path}", self.base));
        match bearer {
            Some(b) => r.bearer_auth(b),
            None => r,
        }
    }

    async fn audr(&self, bearer: Option<&str>, cookie: Option<String>, header_ws: Option<&str>) -> (Http, Value) {
        let mut r = self.req(reqwest::Method::POST, "/api/audr", bearer).body(record());
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        if let Some(h) = header_ws {
            r = r.header("x-pricelab-workspace", h);
        }
        send(r).await
    }

    async fn get(&self, path: &str, bearer: Option<&str>, cookie: Option<String>) -> (Http, Value) {
        let mut r = self.req(reqwest::Method::GET, path, bearer);
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        send(r).await
    }
}

async fn send(r: reqwest::RequestBuilder) -> (Http, Value) {
    let res = r.send().await.unwrap();
    let status = res.status();
    (status, res.json().await.unwrap_or(Value::Null))
}

/// cost rows a workspace holds (cost events plus AUDR records)
fn stored(ws: &Ws) -> i64 {
    ws.db.cost_count().unwrap()
}

/// one AUDR record with a fresh id, an hour old, for CUSTOMER
fn record() -> String {
    let when = chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp() - 3600, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({
        "spec_version": "1.0.0",
        "record_id": uuid::Uuid::new_v4().to_string(),
        "emitter": {"component": "harness", "name": "@pricelab/sdk", "version": "0.1.0"},
        "timing": {"event_time": when},
        "resource": {"provider": "openai", "type": "model", "name": "gpt-fixture", "operation": "generation", "modality": "text"},
        "run": {"run_id": uuid::Uuid::new_v4().to_string(), "span_id": "call-1"},
        "attribution": {"environment": "production", "account_id": CUSTOMER, "labels": {"feature": "chat"}},
        "usage": {"llm": {"input_tokens": 100, "output_tokens": 20}},
        "cost": {"total_cost": 0.01, "currency": "USD"}
    })
    .to_string()
}

#[tokio::test]
async fn a_key_writes_only_to_its_own_workspace() {
    let fx = Fx::start(Opts::default()).await;
    let key_a = fixture::mint(&fx, None, None).await;

    // naming another workspace, by cookie or by header, is refused as if it did not exist
    let (status, body) = fx.audr(Some(&key_a), Some(fx.cookie()), None).await;
    assert_eq!(status, Http::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
    let (status, _) = fx.audr(Some(&key_a), None, Some(&fx.b.id)).await;
    assert_eq!(status, Http::NOT_FOUND);
    let events = json!([{"id": "e1", "customer": CUSTOMER, "feature": "chat", "model": "m", "cost_micros": 5,
                         "ts": chrono::Utc::now().timestamp() - 60}]);
    let (status, _) = send(fx.req(reqwest::Method::POST, "/api/cost-events", Some(&key_a)).header("cookie", fx.cookie()).json(&events)).await;
    assert_eq!(status, Http::NOT_FOUND);
    assert_eq!((stored(&fx.a), stored(&fx.b)), (0, 0), "nothing landed anywhere");

    // a key for the visitor workspace writes there with no cookie at all: the workspace comes from the key
    let key_b = fixture::mint(&fx, Some(fx.cookie()), None).await;
    let (status, body) = fx.audr(Some(&key_b), None, None).await;
    assert_eq!(status, Http::OK, "{body}");
    assert_eq!((stored(&fx.a), stored(&fx.b)), (0, 1));
}

#[tokio::test]
async fn a_key_reads_only_its_own_workspace() {
    let fx = Fx::start(Opts::default()).await;
    let cap = crate::harness::Rule { action: crate::harness::Action::Cap, ..Default::default() };
    crate::harness::save_rule(&fx.b.db, &cap).unwrap();
    let key_a = fixture::mint(&fx, None, None).await;

    for path in ["/api/harness/rule", "/api/ontology", "/api/harness/check?customer=cus_fixture&model=m"] {
        let (status, body) = fx.get(path, Some(&key_a), Some(fx.cookie())).await;
        assert_eq!(status, Http::NOT_FOUND, "{path}: {body}");
    }
    // with no workspace named, the key reads its own rule, not the visitor's cap
    let (status, rule) = fx.get("/api/harness/rule", Some(&key_a), None).await;
    assert_eq!(status, Http::OK);
    assert_eq!(rule["action"], "allow");
}

#[tokio::test]
async fn a_revoked_key_is_refused() {
    let fx = Fx::start(Opts::default()).await;
    let key = fixture::mint(&fx, None, None).await;
    assert_eq!(fx.audr(Some(&key), None, None).await.0, Http::OK);
    fixture::revoke(&fx, &key).await;
    let (status, body) = fx.audr(Some(&key), None, None).await;
    assert_eq!(status, Http::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "key_revoked");
    assert_eq!(stored(&fx.a), 1, "only the call before the revoke landed");
}

#[tokio::test]
async fn a_key_without_the_scope_is_refused() {
    let fx = Fx::start(Opts::default()).await;
    let key = fixture::mint(&fx, None, Some(&["ontology:read"])).await;
    let (status, body) = fx.audr(Some(&key), None, None).await;
    assert_eq!(status, Http::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "missing_scope");
    assert_eq!(stored(&fx.a), 0);
    assert_eq!(fx.get("/api/harness/check?customer=cus_fixture&model=m", Some(&key), None).await.0, Http::FORBIDDEN);
    assert_eq!(fx.get("/api/analysis", Some(&key), None).await.0, Http::FORBIDDEN);
    assert_eq!(fx.get("/api/ontology", Some(&key), None).await.0, Http::OK);
}

#[tokio::test]
async fn a_test_key_cannot_reach_a_live_workspace() {
    let fx = Fx::start(Opts { live: true, ..Default::default() }).await;
    // a pl_test_ key whose workspace now runs live (it moved to a live account after the key was made)
    let key = fixture::mint_for(&fx, DEFAULT_WS, "test").await;
    let (status, body) = fx.audr(Some(&key), None, None).await;
    assert_eq!(status, Http::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "environment_mismatch");
    assert_eq!(stored(&fx.a), 0);
    // and a live workspace does not hand out test keys
    let (status, body) = send(fx.req(reqwest::Method::POST, "/api/keys", None).json(&json!({"environment": "test"}))).await;
    assert_eq!(status, Http::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "environment_mismatch");
    // its own pl_live_ key works
    let live = fixture::mint(&fx, None, None).await;
    assert!(live.starts_with("pl_live_"));
    assert_eq!(fx.audr(Some(&live), None, None).await.0, Http::OK);
}

#[tokio::test]
async fn the_legacy_token_still_reaches_the_servers_own_workspace() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    assert_eq!(fx.audr(Some(LEGACY), None, None).await.0, Http::OK);
    assert_eq!(fx.get("/api/harness/check?customer=cus_fixture&model=m", Some(LEGACY), None).await.0, Http::OK);
    assert_eq!(stored(&fx.a), 1);
    // a wrong token is refused as before, with no workspace named or with the visitor's
    let (status, body) = fx.audr(Some("not-the-token"), None, None).await;
    assert_eq!((status, body["error"].as_str()), (Http::UNAUTHORIZED, Some("Bad ingest token")));
    assert_eq!(fx.audr(None, Some(fx.cookie()), None).await.0, Http::UNAUTHORIZED);
    assert_eq!((stored(&fx.a), stored(&fx.b)), (1, 0));
}

#[tokio::test]
async fn the_legacy_token_cannot_reach_a_visitor_workspace() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    let (status, body) = fx.audr(Some(LEGACY), Some(fx.cookie()), None).await;
    assert_eq!(status, Http::NOT_FOUND, "{body}");
    assert_eq!(fx.get("/api/harness/check?customer=cus_fixture&model=m", Some(LEGACY), Some(fx.cookie())).await.0, Http::NOT_FOUND);
    assert_eq!((stored(&fx.a), stored(&fx.b)), (0, 0));
}

#[tokio::test]
async fn who_may_create_keys() {
    // the server's own workspace, when an ingest token is set: only its holder, so a key never opens more than the token did
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    let new = |bearer: Option<&str>, cookie: Option<String>| {
        let mut r = fx.req(reqwest::Method::POST, "/api/keys", bearer).json(&json!({}));
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        send(r)
    };
    assert_eq!(new(None, None).await.0, Http::UNAUTHORIZED);
    let (status, made) = new(Some(LEGACY), None).await;
    assert_eq!(status, Http::OK, "{made}");
    let key = made["key"].as_str().unwrap().to_string();
    assert_eq!(made["prefix"].as_str(), Some(&key[..12]));
    assert_eq!(made["scopes"], json!(["ingest:write", "policy:read", "ontology:read"]));
    // a key cannot make keys, and the list never shows a key again
    assert_eq!(new(Some(&key), None).await.0, Http::FORBIDDEN);
    let (_, list) = fx.get("/api/keys", Some(LEGACY), None).await;
    assert!(!list.to_string().contains(&key[..13]), "{list}");
    // a visitor manages its own workspace's keys with its session
    assert_eq!(new(None, Some(fx.cookie())).await.0, Http::OK);

    let demo = Fx::start(Opts { demo: true, ..Default::default() }).await;
    let (status, body) = send(demo.req(reqwest::Method::POST, "/api/keys", None).json(&json!({}))).await;
    assert_eq!(status, Http::FORBIDDEN, "the look-only demo makes no keys: {body}");

    let off = Fx::start(Opts { keys_off: true, ..Default::default() }).await;
    let (status, body) = send(off.req(reqwest::Method::POST, "/api/keys", None).json(&json!({}))).await;
    assert_eq!((status, body["code"].as_str()), (Http::SERVICE_UNAVAILABLE, Some("keys_off")));
}

/// T9: a key never reaches the log past its 12-character prefix, on any path
#[tokio::test]
async fn keys_never_reach_the_log() {
    let buf = log_capture();
    let fx = Fx::start(Opts::default()).await;
    let key = fixture::mint(&fx, None, None).await;
    let narrow = fixture::mint(&fx, None, Some(&["read"])).await;
    let unknown = format!("pl_test_{}", "Z".repeat(43));
    assert_eq!(fx.audr(Some(&key), None, None).await.0, Http::OK);
    assert_eq!(fx.audr(Some(&narrow), None, None).await.0, Http::FORBIDDEN);
    assert_eq!(fx.audr(Some(&key), Some(fx.cookie()), None).await.0, Http::NOT_FOUND);
    assert_eq!(fx.audr(Some(&unknown), None, None).await.0, Http::UNAUTHORIZED);
    assert_eq!(fx.audr(Some("pl_live_tooshort"), None, None).await.0, Http::UNAUTHORIZED);
    fixture::revoke(&fx, &key).await;
    assert_eq!(fx.audr(Some(&key), None, None).await.0, Http::UNAUTHORIZED);

    let log = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    // the capture works and the key paths log: each key's prefix is there
    for k in [&key, &narrow, &unknown] {
        assert!(log.contains(&k[..12]), "no log line names {}: {log}", &k[..12]);
        assert!(!log.contains(&k[..13]), "a key reached the log past its prefix: {log}");
    }
}

/// one process-wide log sink at every level. a per-thread subscriber misses events while
/// other tests run, so the capture is global; each test looks only for its own keys
fn log_capture() -> Arc<Mutex<Vec<u8>>> {
    static BUF: std::sync::OnceLock<Arc<Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    BUF.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Capture(sink.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("no other test sets a global subscriber");
        buf
    })
    .clone()
}

struct Capture(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Capture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// how a test server is built and how keys are made. the only part that knows the
/// server's insides; everything else above goes over http
mod fixture {
    use super::*;

    pub fn config(dir: &std::path::Path, opts: Opts) -> Config {
        Config {
            stripe_key: Some("sk_test_fixture".into()),
            stripe_account: None,
            scope: None,
            llm_key: None,
            llm_base_url: "http://127.0.0.1:9/v1".into(),
            llm_model: "fixture".into(),
            metronome_key: None,
            db_path: dir.join("pricelab.db").display().to_string(),
            port: 0,
            public_url: "http://127.0.0.1".into(),
            web_dir: ".".into(),
            webhook_secret: None,
            self_billing: false,
            shared_llm: false,
            default_readonly: opts.demo,
            oauth_app: None,
            live_account: None,
            licence: None,
        }
    }

    fn ws(id: &str, cfg: Config, db: Db, visitor: bool, live: bool) -> Ws {
        let st = if live {
            let lic = crate::licence::Licence {
                id: "lic_fixture".into(),
                licensee: "fixture".into(),
                accounts: vec!["acct_fixture".into()],
                plan: "fixture".into(),
                max_customers: None,
                issued_at: 0,
                expires_at: i64::MAX,
            };
            Stripe::live("sk_live_fixture".into(), "acct_fixture", &lic).unwrap()
        } else {
            Stripe::new("sk_test_fixture".into(), None).unwrap()
        };
        Ws {
            id: id.into(),
            cfg,
            st: st.owned_by(id),
            db,
            metronome: None,
            replay: Arc::new(Mutex::new(Replay::default())),
            switch: Arc::new(Mutex::new(switch::Run::default())),
            crash: Arc::new(Mutex::new(crash::Run::default())),
            syncing: Default::default(),
            seeding: Default::default(),
            account: json!({"id": "acct_fixture"}),
            visitor,
            last_seen: std::sync::atomic::AtomicI64::new(chrono::Utc::now().timestamp()),
            warm: Default::default(),
            warm_error: Default::default(),
            link: None,
        }
    }

    pub fn app(opts: Opts) -> (App, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("pricelab-key-tests-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("ws")).unwrap();
        let cfg = config(&dir, opts);
        let visitor = uuid::Uuid::new_v4().to_string();
        let open = |p: std::path::PathBuf| Db::open(&p.display().to_string()).unwrap();
        let mut map = HashMap::new();
        map.insert(DEFAULT_WS.to_string(), Arc::new(ws(DEFAULT_WS, cfg.clone(), open(dir.join("pricelab.db")), false, opts.live)));
        map.insert(visitor.clone(), Arc::new(ws(&visitor, cfg.clone(), open(dir.join(format!("ws/{visitor}.db"))), true, false)));
        let accounts = open(dir.join("accounts.db"));
        let keys = crate::keys::Keyring::open(accounts.clone(), (!opts.keys_off).then(|| PEPPER.to_string())).unwrap();
        let app = App {
            base: cfg,
            workspaces: Arc::new(RwLock::new(map)),
            billing: None,
            accounts,
            vault: None,
            oauth: oauth::Setup::from_env(),
            slack: finance::Setup::from_env(),
            demo_limits: Arc::new(demopay::Limits::default()),
            keys: Arc::new(keys),
            ingest_token: opts.legacy.then(|| LEGACY.to_string()),
        };
        (app, dir)
    }

    /// a key made over http by whoever holds the workspace: the cookie for the visitor,
    /// the server's own workspace otherwise (with the legacy token when one is set)
    pub async fn mint(fx: &Fx, cookie: Option<String>, scopes: Option<&[&str]>) -> String {
        let bearer = fx.app.ingest_token.clone();
        let mut r = fx.req(reqwest::Method::POST, "/api/keys", bearer.as_deref()).json(&json!({"name": "test", "scopes": scopes}));
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        let (status, body) = send(r).await;
        assert_eq!(status, Http::OK, "{body}");
        body["key"].as_str().unwrap().to_string()
    }

    /// a key of a given environment for a workspace, made in the store directly: the http route
    /// only makes keys of the workspace's own environment
    pub async fn mint_for(fx: &Fx, ws: &str, env: &str) -> String {
        let env = crate::keys::Environment::parse(env).unwrap();
        let ws = crate::keys::WorkspaceId::new(ws);
        fx.app.keys.create(&ws, env, &crate::keys::Scope::HARNESS_DEFAULT, "test", 1).unwrap().0
    }

    pub async fn revoke(fx: &Fx, key: &str) {
        let rec = fx.app.keys.find(key).unwrap().unwrap();
        let (status, body) = send(fx.req(reqwest::Method::DELETE, &format!("/api/keys/{}", rec.id), None)).await;
        assert_eq!(status, Http::OK, "{body}");
    }
}
