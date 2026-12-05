//! workspace api keys over real http: a key only ever reaches its own workspace.
//! each test serves the real router on a local port and talks to it with reqwest.
//! everything a test needs from the server it gets over http, except the setup in `fixture`.

use super::*;
use reqwest::StatusCode as Http;

const PEPPER: &str = "a-test-pepper-that-is-long-enough-123";
const LEGACY: &str = "legacy-ingest-token-fixture";
const CUSTOMER: &str = "cus_fixture";

pub(super) struct Fx {
    pub(super) base: String,
    pub(super) http: reqwest::Client,
    /// the server's own workspace
    pub(super) a: Arc<Ws>,
    /// a visitor workspace, reached with its cookie
    pub(super) b: Arc<Ws>,
    pub(super) app: App,
    dir: std::path::PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Opts {
    pub(super) legacy: bool,
    pub(super) demo: bool,
    pub(super) live: bool,
    pub(super) keys_off: bool,
    /// the visitor workspace was signed in with Stripe (it has a link), not made from a pasted key
    pub(super) linked: bool,
}

impl Fx {
    pub(super) async fn start(opts: Opts) -> Fx {
        let (mut app, dir) = fixture::app(opts);
        fixture::keys_on_postgres(&mut app, opts).await;
        Self::serve(app, dir).await
    }

    pub(super) async fn serve(app: App, dir: std::path::PathBuf) -> Fx {
        let a = app.get(DEFAULT_WS).unwrap();
        let b = app.workspaces.read().unwrap().values().find(|w| w.visitor).cloned().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = app.clone();
        tokio::spawn(async move { axum::serve(listener, router(served)).await.unwrap() });
        Fx { base, http: reqwest::Client::new(), a, b, app, dir }
    }

    pub(super) fn cookie(&self) -> String {
        format!("pl_ws={}", self.b.id)
    }

    pub(super) fn req(&self, method: reqwest::Method, path: &str, bearer: Option<&str>) -> reqwest::RequestBuilder {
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

    pub(super) async fn get(&self, path: &str, bearer: Option<&str>, cookie: Option<String>) -> (Http, Value) {
        let mut r = self.req(reqwest::Method::GET, path, bearer);
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        send(r).await
    }
}

pub(super) async fn send(r: reqwest::RequestBuilder) -> (Http, Value) {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_legacy_token_cannot_reach_a_visitor_workspace() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    let (status, body) = fx.audr(Some(LEGACY), Some(fx.cookie()), None).await;
    assert_eq!(status, Http::NOT_FOUND, "{body}");
    assert_eq!(fx.get("/api/harness/check?customer=cus_fixture&model=m", Some(LEGACY), Some(fx.cookie())).await.0, Http::NOT_FOUND);
    assert_eq!((stored(&fx.a), stored(&fx.b)), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

// the review fixes. each test names the finding it closes

/// T1: with no ingest token the server's own workspace stays open for key management (the
/// self-host rule), but a key made in that state stops once an operator sets the token
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_made_before_the_ingest_token_stops_once_it_is_set() {
    let fx = Fx::start(Opts::default()).await;
    let open_key = fixture::mint(&fx, None, None).await;
    assert_eq!(fx.audr(Some(&open_key), None, None).await.0, Http::OK, "open state: the key works");

    // the operator sets PRICELAB_INGEST_TOKEN and restarts
    let base = fixture::serve(fixture::reopen(&fx, "acct_fixture", true)).await;
    let (status, body) = send(fx.http.post(format!("{base}/api/audr")).bearer_auth(&open_key).body(record())).await;
    assert_eq!(status, Http::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "invalid_key");
    assert!(body["error"].as_str().unwrap().contains("made before an ingest token was set"), "{body}");
    // the token works, and a key made with it works
    assert_eq!(send(fx.http.post(format!("{base}/api/audr")).bearer_auth(LEGACY).body(record())).await.0, Http::OK);
    let (status, made) = send(fx.http.post(format!("{base}/api/keys")).bearer_auth(LEGACY).json(&json!({}))).await;
    assert_eq!(status, Http::OK, "{made}");
    let key = made["key"].as_str().unwrap();
    assert_eq!(send(fx.http.post(format!("{base}/api/audr")).bearer_auth(key).body(record())).await.0, Http::OK);
    assert_eq!(stored(&fx.a), 3, "the open key's call after the token did not land");
}

/// T2: a scoped key opens only the routes its scopes name. every browser route that picks a
/// workspace (cookie or the server's own) refuses it, and nothing changes behind the refusal
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_api_key_is_refused_on_browser_routes() {
    let fx = Fx::start(Opts::default()).await;
    let key = fixture::mint(&fx, None, Some(&["ingest:write", "policy:read", "ontology:read", "read"])).await;
    let cap = json!(crate::harness::Rule { action: crate::harness::Action::Cap, ..Default::default() });
    let calls = [
        (reqwest::Method::POST, "/api/harness/rule", Some(cap.clone())),
        (reqwest::Method::POST, "/api/mcp/token", None),
        (reqwest::Method::POST, "/api/ontology/approve", Some(json!({}))),
        (reqwest::Method::POST, "/api/sources/run", Some(json!({}))),
        (reqwest::Method::GET, "/api/state", None),
        (reqwest::Method::GET, "/api/auth", None),
        (reqwest::Method::POST, "/api/connect", Some(json!({"stripe_key": "sk_test_fixture"}))),
        (reqwest::Method::POST, "/api/disconnect", None),
    ];
    for (method, path, body) in calls {
        for cookie in [None, Some(fx.cookie())] {
            let mut r = fx.req(method.clone(), path, Some(&key));
            if let Some(b) = &body {
                r = r.json(b);
            }
            if let Some(c) = &cookie {
                r = r.header("cookie", c);
            }
            let (status, answer) = send(r).await;
            assert_eq!(status, Http::FORBIDDEN, "{method} {path} cookie={}: {answer}", cookie.is_some());
        }
    }
    assert_eq!(crate::harness::rule(&fx.a.db).unwrap().action, crate::harness::Action::Allow, "the rule did not change");
    assert!(fx.a.db.get::<String>("mcp_token_hash").unwrap().is_none(), "no mcp token was made");
    assert!(fx.app.get(&fx.b.id).is_some(), "the visitor workspace was not disconnected");
}

/// T3: the bearer scheme is read in any letter case, the same way on every route
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bearer_scheme_is_read_in_any_case() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    let key = fixture::mint(&fx, None, None).await;
    fixture::revoke(&fx, &key).await;
    let auth = |scheme: &str, token: &str| format!("{scheme} {token}");
    for scheme in ["bearer", "BEARER", "BeArEr"] {
        let (status, body) = send(fx.req(reqwest::Method::POST, "/api/audr", None).header("authorization", auth(scheme, &key)).body(record())).await;
        assert_eq!((status, body["code"].as_str()), (Http::UNAUTHORIZED, Some("key_revoked")), "{scheme}: {body}");
        // a key cannot manage keys, whatever the case of the scheme
        let (status, body) = send(fx.req(reqwest::Method::POST, "/api/keys", None).header("authorization", auth(scheme, &key)).json(&json!({}))).await;
        assert_eq!(status, Http::FORBIDDEN, "{scheme}: {body}");
        // the legacy token is read the same way
        let (status, body) = send(fx.req(reqwest::Method::POST, "/api/audr", None).header("authorization", auth(scheme, LEGACY)).body(record())).await;
        assert_eq!(status, Http::OK, "{scheme}: {body}");
    }
    // a key typed in capitals is still a key: refused, never another login
    let (status, body) = fx.audr(Some(&key.to_uppercase()), None, None).await;
    assert_eq!((status, body["code"].as_str()), (Http::UNAUTHORIZED, Some("invalid_key")), "{body}");
    assert_eq!(stored(&fx.a), 3, "only the three legacy calls landed");
}

/// T4: a key is bound to the Stripe account its workspace ran on. the server's own workspace
/// reopened on another account (same id, same mode) is another workspace to the key
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_stops_when_its_workspace_runs_on_another_stripe_account() {
    let fx = Fx::start(Opts::default()).await;
    let key = fixture::mint(&fx, None, None).await;
    let same = fixture::serve(fixture::reopen(&fx, "acct_fixture", false)).await;
    assert_eq!(send(fx.http.post(format!("{same}/api/audr")).bearer_auth(&key).body(record())).await.0, Http::OK);
    let other = fixture::serve(fixture::reopen(&fx, "acct_other", false)).await;
    let (status, body) = send(fx.http.post(format!("{other}/api/audr")).bearer_auth(&key).body(record())).await;
    assert_eq!((status, body["code"].as_str()), (Http::UNAUTHORIZED, Some("invalid_key")), "{body}");
    assert_eq!(stored(&fx.a), 1);
}

/// T4: signing in to the same Stripe account in the other mode never reuses (or restores) the
/// workspace the first mode's data went into
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_in_the_other_mode_gets_its_own_workspace() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    let signed = |livemode: bool, ws: &str| oauth::Account {
        account: "acct_fixture".into(),
        email: String::new(),
        name: String::new(),
        livemode,
        app: oauth::AppKind::Reader,
        access: String::new(),
        refresh: String::new(),
        expires_at: 0,
        connected_at: 0,
        ws: ws.into(),
    };
    // same mode: the test-mode workspace is reused, from the account record or from the browser
    assert_eq!(signed_in_ws(&fx.app, Some(&signed(false, &b)), "acct_fixture", false, None), Some(b.clone()));
    assert_eq!(signed_in_ws(&fx.app, None, "acct_fixture", false, Some(b.clone())), Some(b.clone()));
    // the other mode: neither
    assert_eq!(signed_in_ws(&fx.app, Some(&signed(false, &b)), "acct_fixture", true, Some(b.clone())), None);
    // a session restores its workspace only while the account's sign-in still points at it
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    fx.app.accounts.put(&oauth::key("acct_fixture"), &signed(false, &b)).unwrap();
    assert_eq!(restorable_account(&fx.app, &b).as_deref(), Some("acct_fixture"));
    fx.app.accounts.put(&oauth::key("acct_fixture"), &signed(true, "ws-live")).unwrap();
    assert_eq!(restorable_account(&fx.app, &b), None);
}

/// T5: disconnect is the end of a signed-in workspace: its keys and its session record go, so
/// no key can bring it back
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_ends_a_signed_in_workspaces_keys_and_session() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let key = fixture::mint(&fx, Some(fx.cookie()), None).await;
    fx.app.accounts.put(&oauth::session_key(&fx.b.id), &"acct_fixture").unwrap();
    let (status, _) = send(fx.req(reqwest::Method::POST, "/api/disconnect", None).header("cookie", fx.cookie())).await;
    assert_eq!(status, Http::OK);
    assert!(fx.app.keys.find(&key).unwrap().is_none(), "the workspace's keys are gone");
    assert!(fx.app.accounts.get::<String>(&oauth::session_key(&fx.b.id)).unwrap().is_none(), "nothing can restore it");
    assert_eq!(fx.audr(Some(&key), None, None).await.0, Http::UNAUTHORIZED);
}

/// T5: an idle signed-in workspace leaves memory but keeps its database and keys, since a key
/// or the browser brings it back; an idle pasted-key workspace is still closed for good
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_signed_in_workspace_keeps_its_data() {
    for linked in [true, false] {
        let fx = Fx::start(Opts { linked, ..Default::default() }).await;
        let key = fixture::mint(&fx, Some(fx.cookie()), None).await;
        assert_eq!(fx.audr(Some(&key), None, None).await.0, Http::OK);
        fx.b.last_seen.store(0, std::sync::atomic::Ordering::Relaxed);
        drop_idle(&fx.app);
        assert!(fx.app.get(&fx.b.id).is_none(), "linked={linked}: left memory");
        let file = fx.dir.join(format!("ws/{}.db", fx.b.id));
        assert_eq!(file.exists(), linked, "linked={linked}: database kept only when it can come back");
        assert_eq!(fx.app.keys.find(&key).unwrap().is_some(), linked, "linked={linked}: keys kept only when it can come back");
        if linked {
            assert_eq!(Db::open(&file.display().to_string()).unwrap().cost_count().unwrap(), 1, "its data is still there");
        }
    }
}

/// T7: with keys off (no pepper) a key-shaped bearer gets a clear 503, and the legacy token works
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys_off_answers_503_for_a_key_and_the_legacy_token_still_works() {
    let fx = Fx::start(Opts { keys_off: true, legacy: true, ..Default::default() }).await;
    let key = format!("pl_test_{}", "a".repeat(43));
    for path in ["/api/harness/rule", "/api/ontology", "/api/analysis"] {
        let (status, body) = fx.get(path, Some(&key), None).await;
        assert_eq!((status, body["code"].as_str()), (Http::SERVICE_UNAVAILABLE, Some("keys_off")), "{path}: {body}");
    }
    let (status, body) = fx.audr(Some(&key), None, None).await;
    assert_eq!((status, body["code"].as_str()), (Http::SERVICE_UNAVAILABLE, Some("keys_off")), "{body}");
    assert_eq!(fx.audr(Some(LEGACY), None, None).await.0, Http::OK);
    assert_eq!(stored(&fx.a), 1);
}

/// no refusal for who works today: a self-hoster with only PRICELAB_INGEST_TOKEN (no pepper),
/// and a visitor with a browser cookie
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn todays_self_hoster_and_visitor_keep_working() {
    let fx = Fx::start(Opts { legacy: true, keys_off: true, ..Default::default() }).await;
    let cap = json!(crate::harness::Rule { action: crate::harness::Action::Cap, ..Default::default() });
    assert_eq!(fx.audr(Some(LEGACY), None, None).await.0, Http::OK);
    assert_eq!(fx.get("/api/harness/check?customer=cus_fixture&model=m", Some(LEGACY), None).await.0, Http::OK);
    // a browser route with the token as bearer, as a script would call it
    assert_eq!(send(fx.req(reqwest::Method::POST, "/api/harness/rule", Some(LEGACY)).json(&cap)).await.0, Http::OK);
    assert_eq!(fx.get("/api/state", Some(LEGACY), None).await.0, Http::OK);
    assert_eq!(stored(&fx.a), 1);

    let fx = Fx::start(Opts::default()).await;
    let (status, state) = fx.get("/api/state", None, Some(fx.cookie())).await;
    assert_eq!((status, state["visitor"].as_bool()), (Http::OK, Some(true)), "{state}");
    assert_eq!(send(fx.req(reqwest::Method::POST, "/api/harness/rule", None).header("cookie", fx.cookie()).json(&cap)).await.0, Http::OK);
    assert_eq!(fx.audr(None, Some(fx.cookie()), None).await.0, Http::OK);
    assert_eq!(fixture::mint(&fx, Some(fx.cookie()), None).await.len(), 51);
    assert_eq!(stored(&fx.b), 1);
}

/// C9: a visitor's source run never reads the server owner's pricelab.config.json: an owner
/// config with custom mapping rules and allocation gives the visitor the defaults
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_visitor_source_run_gets_the_default_mapping_not_the_owners() {
    let fx = Fx::start(Opts::default()).await;
    let owner: crate::sources::FileConfig = serde_json::from_value(json!({
        "stripe": {"key_env": "STRIPE_SECRET_KEY"},
        "mapping": {"rules": [{"provider": "openai", "kind": "project", "id": "proj_owner", "customer": "cus_owner", "how": "confirmed"}],
                    "allocate": {"by": "none", "meter": "owner_meter"}},
        "pricing": {"page_url": "https://owner.example/pricing"}
    }))
    .unwrap();
    let mapping = |ws: &Ws| own_file(ws, Some(owner.clone())).map(|f| f.mapping).unwrap_or_default();
    let (visitor, own, default) = (mapping(&fx.b), mapping(&fx.a), crate::sources::MappingCfg::default());
    assert_eq!((visitor.allocate.by.as_str(), visitor.allocate.meter.as_str(), visitor.rules.len()),
               (default.allocate.by.as_str(), default.allocate.meter.as_str(), 0), "the visitor gets the defaults");
    assert_eq!((own.allocate.by.as_str(), own.allocate.meter.as_str(), own.rules.len()), ("none", "owner_meter", 1), "the owner keeps its file");
    assert!(own_file(&fx.b, Some(owner.clone())).and_then(|f| f.pricing).is_none(), "nor the owner's pricing addresses");
}

/// T12: the legacy ingest token compares byte for byte as before workspace keys existed. a token
/// with a leading space (a self-hoster's PRICELAB_INGEST_TOKEN is read untrimmed) still works, on
/// ingest, on a browser route and for key management; the trimmed form is not that token
#[tokio::test]
async fn a_legacy_token_with_a_leading_space_still_works() {
    let fx = Fx::start(Opts { keys_off: true, ..Default::default() }).await;
    let token = " spaced-legacy-token";
    let base = fixture::serve(App { ingest_token: Some(token.into()), ..fx.app.clone() }).await;
    let auth = format!("Bearer {token}");
    let (status, body) = send(fx.http.post(format!("{base}/api/audr")).header("authorization", &auth).body(record())).await;
    assert_eq!(status, Http::OK, "{body}");
    let cap = json!(crate::harness::Rule { action: crate::harness::Action::Cap, ..Default::default() });
    let (status, body) = send(fx.http.post(format!("{base}/api/harness/rule")).header("authorization", &auth).json(&cap)).await;
    assert_eq!(status, Http::OK, "{body}");
    let (status, body) = send(fx.http.get(format!("{base}/api/harness/check?customer=cus_fixture&model=m")).header("authorization", &auth)).await;
    assert_eq!(status, Http::OK, "{body}");
    let (status, body) = send(fx.http.post(format!("{base}/api/audr")).header("authorization", "Bearer spaced-legacy-token").body(record())).await;
    assert_eq!(status, Http::UNAUTHORIZED, "the trimmed token is another token: {body}");
    assert_eq!(stored(&fx.a), 1);
}

/// T3: an Authorization header the server cannot read with certainty (two fields, or bytes that
/// are not text) is refused with 400 before any workspace is picked: never read as "no
/// credential" and sent on to the cookie session or the server's own workspace
#[tokio::test]
async fn an_unreadable_authorization_header_is_refused_before_any_workspace() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    let key = fixture::mint(&fx, Some(fx.cookie()), None).await;
    let two = |r: reqwest::RequestBuilder, first: &str, second: &str| r.header("authorization", first).header(reqwest::header::AUTHORIZATION, second);
    let unreadable = reqwest::header::HeaderValue::from_bytes(b"Bearer \xffnot-text").unwrap();
    let cap = json!(crate::harness::Rule { action: crate::harness::Action::Cap, ..Default::default() });
    let post = |path: &str| fx.req(reqwest::Method::POST, path, None).header("cookie", fx.cookie());
    let cases = [
        ("two bearers, scoped route, cookie", two(post("/api/audr").body(record()), "Bearer something", "Bearer else")),
        ("legacy token then a key", two(post("/api/audr").body(record()), &format!("Bearer {LEGACY}"), &format!("Bearer {key}"))),
        ("a key then the legacy token", two(post("/api/audr").body(record()), &format!("Bearer {key}"), &format!("Bearer {LEGACY}"))),
        ("two bearers, browser route", two(post("/api/harness/rule").json(&cap), "Bearer something", "Bearer else")),
        ("not text, scoped route", post("/api/audr").header(reqwest::header::AUTHORIZATION, unreadable.clone()).body(record())),
        ("not text, browser route", post("/api/harness/rule").header(reqwest::header::AUTHORIZATION, unreadable.clone()).json(&cap)),
        ("not text, state", fx.req(reqwest::Method::GET, "/api/state", None).header("cookie", fx.cookie()).header(reqwest::header::AUTHORIZATION, unreadable.clone())),
        ("two bearers, state, no cookie", two(fx.req(reqwest::Method::GET, "/api/state", None), "Bearer something", "Bearer else")),
    ];
    for (what, r) in cases {
        let (status, body) = send(r).await;
        assert_eq!(status, Http::BAD_REQUEST, "{what}: {body}");
    }
    assert_eq!((stored(&fx.a), stored(&fx.b)), (0, 0), "nothing landed anywhere");
    assert!(fx.b.db.get::<crate::harness::Rule>("harness_rule").unwrap().is_none(), "no rule was written");
    // no Authorization header at all is still no credential: the cookie session as before
    assert_eq!(send(post("/api/harness/rule").json(&cap)).await.0, Http::OK);
    assert!(fx.b.db.get::<crate::harness::Rule>("harness_rule").unwrap().is_some());
}

/// T5: disconnect closes a signed-in workspace that is not in memory (idle eviction or a restart
/// left it on disk): its session, keys and database go and its id is retired, so a later sign-in
/// of the same account in the same mode does not reuse it and nothing restores it
#[tokio::test]
async fn disconnect_closes_a_signed_in_workspace_that_is_not_in_memory() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    let key = fixture::mint(&fx, Some(fx.cookie()), None).await;
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    let record = fixture::signed(false, &b);
    fx.app.accounts.put(&oauth::key("acct_fixture"), &record).unwrap();
    fx.b.last_seen.store(0, std::sync::atomic::Ordering::Relaxed);
    drop_idle(&fx.app);
    assert!(fx.app.get(&b).is_none(), "left memory, as a restart would");

    let (status, _) = send(fx.req(reqwest::Method::POST, "/api/disconnect", None).header("cookie", fx.cookie())).await;
    assert_eq!(status, Http::OK);
    assert!(fx.app.accounts.get::<String>(&oauth::session_key(&b)).unwrap().is_none(), "its session is gone");
    assert!(fx.app.keys.find(&key).unwrap().is_none(), "its keys are gone");
    assert!(!fx.dir.join(format!("ws/{b}.db")).exists(), "its database is gone");
    assert_eq!(restorable_account(&fx.app, &b), None, "its old cookie cannot restore it");
    assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, None), None, "a new sign-in gets a new workspace");
    // even if a session record for it came back, the retired id stays closed
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    assert_eq!(restorable_account(&fx.app, &b), None);
    assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, None), None);
}

/// T5: disconnect fails closed. when the accounts database cannot retire the id (a write that
/// fails) or cannot read the session (a read that fails), disconnect answers 500, keeps the cookie,
/// and removes nothing: the session, keys and database stay, the id is not retired, and a
/// sign-in still finds the same open workspace. once the database works again, disconnect closes it
#[tokio::test]
async fn disconnect_that_cannot_retire_the_id_removes_nothing_and_says_so() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    let key = fixture::mint(&fx, Some(fx.cookie()), None).await;
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    let record = fixture::signed(false, &b);
    fx.app.accounts.put(&oauth::key("acct_fixture"), &record).unwrap();
    fx.b.last_seen.store(0, std::sync::atomic::Ordering::Relaxed);
    drop_idle(&fx.app);
    assert!(fx.app.get(&b).is_none(), "left memory, as a restart would");
    let disconnect = || send(fx.req(reqwest::Method::POST, "/api/disconnect", None).header("cookie", fx.cookie()));
    let still_open = |what: &str| {
        assert!(fx.app.accounts.get::<i64>(&closed_key(&b)).unwrap().is_none(), "{what}: the id is not retired");
        assert_eq!(fx.app.accounts.get::<String>(&oauth::session_key(&b)).unwrap().as_deref(), Some("acct_fixture"), "{what}: its session stays");
        assert!(fx.app.keys.find(&key).unwrap().is_some(), "{what}: its keys stay");
        assert!(fx.dir.join(format!("ws/{b}.db")).exists(), "{what}: its database stays");
        assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, None), Some(b.clone()), "{what}: still the open workspace");
    };

    // the write that retires the id fails
    fx.app.accounts.conn().execute_batch("pragma query_only = on").unwrap();
    let raw = fx.req(reqwest::Method::POST, "/api/disconnect", None).header("cookie", fx.cookie()).send().await.unwrap();
    fx.app.accounts.conn().execute_batch("pragma query_only = off").unwrap();
    assert!(raw.headers().get("set-cookie").is_none(), "the cookie is not cleared");
    let res = (raw.status(), raw.json::<Value>().await.unwrap_or(Value::Null));
    assert_eq!(res.0, Http::INTERNAL_SERVER_ERROR, "a failed retirement is not a success: {}", res.1);
    still_open("failed write");

    // the read of the session fails: an error, not "no session"
    fx.app.accounts.conn().execute_batch("alter table kv rename to kv_away").unwrap();
    let res = disconnect().await;
    fx.app.accounts.conn().execute_batch("alter table kv_away rename to kv").unwrap();
    assert_eq!(res.0, Http::INTERNAL_SERVER_ERROR, "a failed read is not a missing session: {}", res.1);
    still_open("failed read");

    let (status, _) = disconnect().await;
    assert_eq!(status, Http::OK, "the retry closes it");
    assert!(fx.app.accounts.get::<String>(&oauth::session_key(&b)).unwrap().is_none(), "its session is gone");
    assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, None), None, "a new sign-in gets a new workspace");
}

/// T5: a restore that finishes after a disconnect does not put the workspace back in memory or
/// leave its database behind
#[tokio::test]
async fn a_restore_that_lands_after_disconnect_is_dropped() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    fx.app.accounts.put(&oauth::key("acct_fixture"), &fixture::signed(false, &b)).unwrap();
    let restored = fx.b.clone();
    // the restore read the session, then the browser disconnected while Stripe answered
    let (status, _) = send(fx.req(reqwest::Method::POST, "/api/disconnect", None).header("cookie", fx.cookie())).await;
    assert_eq!(status, Http::OK);
    std::fs::write(fx.dir.join(format!("ws/{b}.db")), b"").unwrap();
    assert!(install_restored(&fx.app, &b, "acct_fixture", restored).is_none());
    assert!(fx.app.get(&b).is_none(), "not back in memory");
    assert!(!fx.dir.join(format!("ws/{b}.db")).exists(), "the file the restore opened again is removed");
}

/// no refusal for a signed-in Stripe user after a restart: the workspace is not in memory, its
/// session is on disk, so a restore goes back in memory and a new sign-in reuses the same workspace
#[tokio::test]
async fn a_signed_in_user_after_a_restart_keeps_their_workspace() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    let record = fixture::signed(false, &b);
    fx.app.accounts.put(&oauth::key("acct_fixture"), &record).unwrap();
    let restored = fx.app.workspaces.write().unwrap().remove(&b).unwrap();
    assert_eq!(restorable_account(&fx.app, &b).as_deref(), Some("acct_fixture"));
    assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, None), Some(b.clone()));
    assert!(install_restored(&fx.app, &b, "acct_fixture", restored).is_some());
    let (status, state) = fx.get("/api/state", None, Some(fx.cookie())).await;
    assert_eq!((status, state["visitor"].as_bool()), (Http::OK, Some(true)), "{state}");
    // a restore in the other mode than the sign-in is not put back
    let live = fx.app.workspaces.write().unwrap().remove(&b).unwrap();
    fx.app.accounts.put(&oauth::key("acct_fixture"), &fixture::signed(true, &b)).unwrap();
    assert!(install_restored(&fx.app, &b, "acct_fixture", live).is_none(), "a test-mode client for a live sign-in");
    assert!(fx.dir.join(format!("ws/{b}.db")).exists(), "moved, not closed: its data stays");
}

/// C9: for a visitor workspace the server owner's pricelab.config.json is not opened at all
#[tokio::test]
async fn a_visitor_workspace_never_opens_the_owners_config_file() {
    let fx = Fx::start(Opts::default()).await;
    let opened = std::cell::Cell::new(0);
    let load = || {
        opened.set(opened.get() + 1);
        None
    };
    assert!(owner_file_with(&fx.b, load).is_none());
    assert_eq!(opened.get(), 0, "a visitor workspace did not read the file");
    owner_file_with(&fx.a, load);
    assert_eq!(opened.get(), 1, "the server's own workspace reads it");
}

/// T13: a workspace cookie that is not a workspace id as the server makes them never becomes a
/// file path. disconnect with `../` or `/` in the cookie retires nothing and deletes no file
/// outside the workspace folder (here: the server's own database and the accounts database)
#[tokio::test]
async fn a_cookie_with_a_path_in_it_never_deletes_a_file() {
    let fx = Fx::start(Opts::default()).await;
    std::fs::create_dir_all(fx.dir.join("ws/a")).unwrap();
    let targets = [fx.dir.join("pricelab.db"), fx.dir.join("accounts.db")];
    let ids = [format!("..//{}pricelab", "./".repeat(12)), format!("a/../../{}accounts", "./".repeat(10))];
    for id in &ids {
        assert_eq!(id.len(), 36, "{id}: as long as a real id");
        let (status, _) = send(fx.req(reqwest::Method::POST, "/api/disconnect", None).header("cookie", format!("pl_ws={id}"))).await;
        assert_eq!(status, Http::OK);
        assert!(fx.app.accounts.get::<i64>(&closed_key(id)).unwrap().is_none(), "{id}: nothing retired");
        // the deletion step itself refuses it too, whoever calls it
        remove_ws_files(&fx.app, id);
    }
    for t in &targets {
        assert!(t.exists(), "{} is still there", t.display());
    }
    assert!(fx.dir.join(format!("ws/{}.db", fx.b.id)).exists(), "the visitor's database is still there");
    assert_eq!(fx.audr(None, Some(fx.cookie()), None).await.0, Http::OK, "the visitor still works");
}

/// T14: two idle sweeps that overlap on one signed-in workspace (the reaper and a connect both
/// listed it) never close it. the steps run in the racing order: both listed it, the first takes
/// it out of memory, the second finds it gone and does nothing. its session, keys and database stay
#[tokio::test]
async fn two_idle_sweeps_never_close_a_signed_in_workspace() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    let key = fixture::mint(&fx, Some(fx.cookie()), None).await;
    assert_eq!(fx.audr(Some(&key), None, None).await.0, Http::OK);
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    fx.app.accounts.put(&oauth::key("acct_fixture"), &fixture::signed(false, &b)).unwrap();
    // a sweep listed it, then a request used it before the sweep got to it: it stays
    evict_idle(&fx.app, &b);
    assert!(fx.app.get(&b).is_some(), "in use, so not evicted");
    fx.b.last_seen.store(0, std::sync::atomic::Ordering::Relaxed);
    evict_idle(&fx.app, &b);
    evict_idle(&fx.app, &b);
    assert!(fx.app.get(&b).is_none(), "left memory");
    assert_eq!(fx.app.accounts.get::<String>(&oauth::session_key(&b)).unwrap().as_deref(), Some("acct_fixture"), "its session stays");
    assert!(fx.app.keys.find(&key).unwrap().is_some(), "its keys stay");
    let file = fx.dir.join(format!("ws/{b}.db"));
    assert_eq!(Db::open(&file.display().to_string()).unwrap().cost_count().unwrap(), 1, "its database and data stay");
    assert_eq!(restorable_account(&fx.app, &b).as_deref(), Some("acct_fixture"), "its cookie can bring it back");
}

/// T5: a Stripe sign-in whose workspace is closed (disconnect) while Stripe answers never brings
/// it back. the steps run in the racing order: the sign-in chose the id, disconnect closed it,
/// then the sign-in commits. the commit finds the id retired, stores nothing, and a fresh id commits
#[tokio::test]
async fn a_sign_in_never_reopens_a_workspace_closed_while_it_waited() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    let record = fixture::signed(false, &b);
    fx.app.accounts.put(&oauth::key("acct_fixture"), &record).unwrap();
    assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, Some(b.clone())), Some(b.clone()));
    let built = fixture::ws(&b, fx.app.base.clone(), fx.b.db.clone(), true, false);
    let (status, _) = send(fx.req(reqwest::Method::POST, "/api/disconnect", None).header("cookie", fx.cookie())).await;
    assert_eq!(status, Http::OK);

    let vault = Vault::from_b64("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
    let tok = oauth::TokenResponse {
        access_token: "at".into(),
        refresh_token: "rt".into(),
        stripe_user_id: "acct_fixture".into(),
        livemode: false,
        expires_in: Some(3600),
    };
    assert!(commit_sign_in(&fx.app, &vault, &tok, oauth::AppKind::Reader, built).unwrap().is_some(), "the closed id is handed back");
    assert!(fx.app.get(&b).is_none(), "not back in memory");
    assert!(fx.app.accounts.get::<String>(&oauth::session_key(&b)).unwrap().is_none(), "no session for it");
    let (status, state) = fx.get("/api/state", None, Some(fx.cookie())).await;
    assert_eq!((status, state["connected"].as_bool()), (Http::OK, Some(false)), "the old cookie stays closed: {state}");

    let fresh = uuid::Uuid::new_v4().to_string();
    let db = Db::open(&fx.dir.join(format!("ws/{fresh}.db")).display().to_string()).unwrap();
    assert!(commit_sign_in(&fx.app, &vault, &tok, oauth::AppKind::Reader, fixture::ws(&fresh, fx.app.base.clone(), db, true, false)).unwrap().is_none());
    assert!(fx.app.get(&fresh).is_some(), "the fresh workspace is in memory");
    assert_eq!(restorable_account(&fx.app, &fresh).as_deref(), Some("acct_fixture"), "and its session points at it");
}

/// T17: a sign-in that reuses an open workspace and cannot read the retirement record at commit
/// fails. a failed read is not "closed": the workspace keeps its database, session and place in
/// memory, its id is not retired, and the next sign-in reuses it
#[tokio::test]
async fn a_sign_in_that_cannot_read_the_retirement_record_keeps_the_open_workspace() {
    let fx = Fx::start(Opts { linked: true, ..Default::default() }).await;
    let b = fx.b.id.clone();
    fx.app.accounts.put(&oauth::session_key(&b), &"acct_fixture").unwrap();
    let record = fixture::signed(false, &b);
    fx.app.accounts.put(&oauth::key("acct_fixture"), &record).unwrap();
    assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, Some(b.clone())), Some(b.clone()), "the sign-in reuses b");
    let built = fixture::ws(&b, fx.app.base.clone(), fx.b.db.clone(), true, false);
    let vault = Vault::from_b64("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
    let tok = oauth::TokenResponse {
        access_token: "at".into(),
        refresh_token: "rt".into(),
        stripe_user_id: "acct_fixture".into(),
        livemode: false,
        expires_in: Some(3600),
    };

    // the accounts store fails to read after Stripe answered
    fx.app.accounts.conn().execute_batch("alter table kv rename to kv_away").unwrap();
    let res = commit_sign_in(&fx.app, &vault, &tok, oauth::AppKind::Reader, built);
    fx.app.accounts.conn().execute_batch("alter table kv_away rename to kv").unwrap();
    assert!(res.is_err(), "a failed read fails the sign-in, it does not hand b back as closed");

    assert!(fx.app.get(&b).is_some(), "b stays in memory");
    assert!(fx.app.accounts.get::<i64>(&closed_key(&b)).unwrap().is_none(), "b is not retired");
    assert_eq!(fx.app.accounts.get::<String>(&oauth::session_key(&b)).unwrap().as_deref(), Some("acct_fixture"), "its session stays");
    assert!(fx.dir.join(format!("ws/{b}.db")).exists(), "its database stays");
    assert_eq!(signed_in_ws(&fx.app, Some(&record), "acct_fixture", false, None), Some(b.clone()), "the next sign-in reuses b");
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
pub(super) mod fixture {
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
            money_levers: false,
            count_meters: vec![],
        }
    }

    pub fn ws(id: &str, cfg: Config, db: Db, visitor: bool, live: bool) -> Ws {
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
        let st = st.owned_by(id);
        let billing: Arc<dyn BillingSource> = Arc::new(sync::stripe_billing(&st.clone().read_only(), &cfg));
        let cost_sources = crate::sources::workspace_sources(id, &cfg);
        Ws {
            id: id.into(),
            cfg,
            st,
            db,
            metronome: None,
            billing,
            usage: None,
            cost_sources,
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

    /// a running server on its own port, for the same app or one reopened from the same files
    pub async fn serve(app: App) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(app)).await.unwrap() });
        base
    }

    /// the same data dir and key store after a restart: the server's own workspace on `account`,
    /// with or without the legacy ingest token
    pub fn reopen(fx: &Fx, account: &str, legacy: bool) -> App {
        let mut own = ws(DEFAULT_WS, fx.app.base.clone(), fx.a.db.clone(), false, false);
        own.account = json!({"id": account});
        let mut map = HashMap::new();
        map.insert(DEFAULT_WS.to_string(), Arc::new(own));
        App { workspaces: Arc::new(RwLock::new(map)), ingest_token: legacy.then(|| LEGACY.to_string()), ..fx.app.clone() }
    }

    /// with `PRICELAB_TEST_KEYS_ON_PG=1` and `PRICELAB_TEST_PG_URL` set, the same tests run with the
    /// api keys stored on postgres (keys_pg.rs) instead of sqlite. every test uses the server's own
    /// workspace id, so the run must be one test at a time (`RUST_TEST_THREADS=1`) and each fixture
    /// starts with that workspace's keys cleared. postgres calls block a worker thread, so only a
    /// multi-thread runtime switches
    pub async fn keys_on_postgres(app: &mut App, opts: Opts) {
        if std::env::var("PRICELAB_TEST_KEYS_ON_PG").ok().as_deref() != Some("1")
            || tokio::runtime::Handle::current().runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread
        {
            return;
        }
        assert_eq!(std::env::var("RUST_TEST_THREADS").ok().as_deref(), Some("1"), "the key tests on postgres share the server's own workspace: run them with RUST_TEST_THREADS=1");
        let Some(pg) = crate::platform::pg_tests::app_pool().await else { return };
        crate::keys_pg::forget_workspace(&pg, &crate::keys::WorkspaceId::new(DEFAULT_WS)).unwrap();
        let store = Db::pg(pg, crate::platform::SERVER_TENANT).unwrap();
        app.keys = Arc::new(crate::keys::Keyring::open(store, (!opts.keys_off).then(|| PEPPER.to_string())).unwrap());
    }

    pub fn app(opts: Opts) -> (App, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("pricelab-key-tests-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("ws")).unwrap();
        let cfg = config(&dir, opts);
        let visitor = uuid::Uuid::new_v4().to_string();
        let open = |p: std::path::PathBuf| Db::open(&p.display().to_string()).unwrap();
        let mut map = HashMap::new();
        map.insert(DEFAULT_WS.to_string(), Arc::new(ws(DEFAULT_WS, cfg.clone(), open(dir.join("pricelab.db")), false, opts.live)));
        let mut b = ws(&visitor, cfg.clone(), open(dir.join(format!("ws/{visitor}.db"))), true, false);
        if opts.linked {
            b.link = Some(("acct_fixture".into(), oauth::AppKind::Reader));
        }
        map.insert(visitor.clone(), Arc::new(b));
        let accounts = open(dir.join("accounts.db"));
        let keys = crate::keys::Keyring::open(accounts.clone(), (!opts.keys_off).then(|| PEPPER.to_string())).unwrap();
        let gov = crate::platform::Gov::sqlite(accounts.clone()).unwrap();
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
            gov,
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
        fx.app.keys.create(&ws, env, "acct_fixture", false, &crate::keys::Scope::HARNESS_DEFAULT, "test", 1).unwrap().0
    }

    /// the account's Stripe sign-in record, pointing at workspace `ws` in one mode
    pub fn signed(livemode: bool, ws: &str) -> oauth::Account {
        oauth::Account {
            account: "acct_fixture".into(),
            email: String::new(),
            name: String::new(),
            livemode,
            app: oauth::AppKind::Reader,
            access: String::new(),
            refresh: String::new(),
            expires_at: 0,
            connected_at: 0,
            ws: ws.into(),
        }
    }

    pub async fn revoke(fx: &Fx, key: &str) {
        let rec = fx.app.keys.find(key).unwrap().unwrap();
        let bearer = fx.app.ingest_token.clone();
        let (status, body) = send(fx.req(reqwest::Method::DELETE, &format!("/api/keys/{}", rec.id), bearer.as_deref())).await;
        assert_eq!(status, Http::OK, "{body}");
    }
}
