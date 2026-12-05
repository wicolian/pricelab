//! /v1 over real http: the error shape, scopes, roles, tenants, idempotency, cursors,
//! the propose and confirm step, signed webhooks and the served OpenAPI document.
//! each test serves the real router (gate, idempotency and error layers included) on a local
//! port. the workspace data is built from small made-up tables with the same margin and
//! pricing code the server runs; nothing calls Stripe or an llm.

use super::super::key_tests::{Fx, Opts, fixture, send};
use super::super::*;
use crate::platform::{audit::Actor, flags, flags::Flag, roles::Role};
use reqwest::{Method as M, StatusCode as Http};

/// four made-up customers: two lose money (Hollow Pine loses the most), two do not
fn tables() -> crate::playground::Tables {
    use crate::playground::{BillRow, CustomerRow, Tables, UsageRow};
    let people = [("cus_v1_aster", "Aster Bakery", 50.0, 10.0), ("cus_v1_brook", "Brookline Tutors", 20.0, 35.0), ("cus_v1_hollow", "Hollow Pine Labs", 20.0, 90.0), ("cus_v1_quill", "Quill and Ferry", 80.0, 5.0)];
    let mut t = Tables::default();
    for (id, name, billed, cost) in people {
        t.customers.push(CustomerRow { id: id.into(), name: name.into(), plan: "pro".into(), seats: 1 });
        for m in 1..=3 {
            t.bills.push(BillRow { customer: id.into(), month: m, billed_usd: billed, paid_usd: None });
            t.usage.push(UsageRow { customer: id.into(), month: m, meter: "app_events".into(), units: 1000.0, ai_cost_usd: cost });
        }
    }
    t
}

/// the visitor workspace gets a margin check, drafts and a finished replay of those drafts
async fn seed(fx: &Fx) -> crate::pricing::Proposals {
    let ws = &fx.b;
    let snap = crate::playground::to_snapshot(&tables(), chrono::Utc::now().timestamp()).unwrap();
    let a = crate::margin::analyse(&snap, &ws.db).unwrap();
    let p = crate::pricing::generate(&ws.id, &ws.cfg, &snap, &a, None, 60.0, &mut |_| {}).await.unwrap();
    let model = p.models[0].id.clone();
    let rows: Vec<crate::replay::Row> = snap
        .customers
        .iter()
        .map(|c| {
            let billed = c.months[2].billed_cents;
            let mut row = crate::replay::Row { customer: c.id.clone(), name: c.name.clone(), plan: c.plan_name.clone(), actual_cents: vec![billed], cost_cents: vec![0], ..Default::default() };
            row.models.insert(model.clone(), vec![billed + 700]);
            row
        })
        .collect();
    let r = crate::replay::Replay {
        status: "done".into(),
        done: 4,
        total: 4,
        started_at: 1_800_000_000,
        finished_at: 1_800_000_060,
        proposals_hash: p.hash.clone(),
        rows,
        stripe_previews: 12,
        ..Default::default()
    };
    ws.db.put("snapshot", &snap).unwrap();
    ws.db.put("analysis", &a).unwrap();
    ws.db.put("proposals", &p).unwrap();
    ws.db.put("replay", &r).unwrap();
    p
}

/// a key for the visitor workspace, made over http by its session
async fn key(fx: &Fx, scopes: &[&str]) -> String {
    fixture::mint(fx, Some(fx.cookie()), Some(scopes)).await
}

async fn flag(fx: &Fx, f: Flag) {
    fx.app.gov.set_flag(f, flags::Scope::Workspace(fx.b.id.clone()), true, Actor::new("test", "t", "owner")).await.unwrap();
}

async fn member(fx: &Fx, role: Role) -> String {
    fx.app.gov.add_member(&fx.b.id, role, "test", Actor::new("test", "t", "owner")).await.unwrap().0
}

/// the /v1 error shape: one object with a stable code and words, and the code mirrored at the top
fn code(body: &Value) -> &str {
    assert!(body["error"].is_object(), "not the /v1 error shape: {body}");
    assert_eq!(body["error"]["code"], body["code"], "{body}");
    assert!(body["error"]["message"].as_str().is_some_and(|m| !m.is_empty()), "{body}");
    body["error"]["code"].as_str().unwrap()
}

#[tokio::test]
async fn margin_answers_with_the_worst_customer_and_every_refusal_has_one_shape() {
    let fx = Fx::start(Opts::default()).await;
    let read = key(&fx, &["read"]).await;
    let (s, b) = fx.get("/v1/margin", Some(&read), None).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "not_ready"), "before any margin check");

    seed(&fx).await;
    let (s, b) = fx.get("/v1/margin", Some(&read), None).await;
    assert_eq!(s, Http::OK, "{b}");
    assert_eq!(b["worst_customer"]["id"], "cus_v1_hollow");
    assert_eq!(b["customers_losing_money"], 2);
    // (90 - 20) * 3 / 3 + (35 - 20) * 3 / 3 dollars a month
    assert_eq!(b["loss_per_month_cents"], 8_500);
    assert_eq!(b["meta"]["basis"], "billed");

    // a key without the read scope, a key on a browser-only route, an unknown key, an unknown route
    let ingest = key(&fx, &["ingest:write"]).await;
    let (s, b) = fx.get("/v1/margin", Some(&ingest), None).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "missing_scope"));
    let (s, b) = fx.get("/v1/keys", Some(&read), None).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "key_not_allowed"));
    let (s, b) = fx.get("/v1/margin", Some("pl_test_0000000000000000000000000000000000000000"), None).await;
    assert_eq!((s, code(&b)), (Http::UNAUTHORIZED, "invalid_key"));
    let (s, b) = fx.get("/v1/customers/cus_nobody", Some(&read), None).await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
    // a write with only read
    let (s, b) = send(fx.req(M::POST, "/v1/switches", Some(&read)).json(&json!({"model": "x", "customers": ["cus_v1_hollow"]}))).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "missing_scope"));
}

#[tokio::test]
async fn a_key_never_reads_another_workspace() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    // a key of the server's own workspace, pointed at the visitor's by cookie and by header
    let other = fixture::mint(&fx, None, Some(&["read"])).await;
    let (s, b) = fx.get("/v1/customers", Some(&other), Some(fx.cookie())).await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
    let (s, b) = send(fx.req(M::GET, "/v1/customers", Some(&other)).header("x-pricelab-workspace", fx.b.id.clone())).await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
    assert!(!b.to_string().contains("cus_v1_"), "no customer of the other workspace leaks: {b}");
    // and on its own workspace it reads nothing of the visitor's
    let (s, b) = fx.get("/v1/customers", Some(&other), None).await;
    assert!(!b.to_string().contains("cus_v1_"), "{s} {b}");
}

#[tokio::test]
async fn customers_walk_in_pages_worst_margin_first() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    let read = key(&fx, &["read"]).await;
    let mut seen = vec![];
    let mut cursor: Option<String> = None;
    for _ in 0..5 {
        let path = match &cursor {
            Some(c) => format!("/v1/customers?limit=3&cursor={c}"),
            None => "/v1/customers?limit=3".into(),
        };
        let (s, b) = fx.get(&path, Some(&read), None).await;
        assert_eq!(s, Http::OK, "{b}");
        seen.extend(b["data"].as_array().unwrap().iter().map(|r| (r["margin_cents"].as_i64().unwrap(), r["id"].as_str().unwrap().to_string())));
        if !b["has_more"].as_bool().unwrap() {
            assert!(b["next_cursor"].is_null());
            break;
        }
        cursor = b["next_cursor"].as_str().map(str::to_string);
    }
    assert_eq!(seen.len(), 4, "every customer once: {seen:?}");
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "worst margin first: {seen:?}");
    assert_eq!(seen[0].1, "cus_v1_hollow");
    let (s, b) = fx.get("/v1/customers?losing=true", Some(&read), None).await;
    assert_eq!((s, b["data"].as_array().unwrap().len()), (Http::OK, 2));
    let (s, b) = fx.get("/v1/customers?cursor=not-a-cursor", Some(&read), None).await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "invalid_cursor"));
    let (s, b) = fx.get("/v1/customers?limit=0", Some(&read), None).await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "bad_request"));
}

#[tokio::test]
async fn the_same_idempotency_key_gives_the_same_answer_once() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    let write = key(&fx, &["write"]).await;
    let post = |k: &str, body: Value| fx.req(M::POST, "/v1/ontology/drafts", Some(&write)).header("idempotency-key", k).json(&body);
    let first = post("draft-1", json!({"note": "a"})).send().await.unwrap();
    assert_eq!(first.status(), Http::CREATED);
    assert!(first.headers().get("idempotent-replayed").is_none());
    let first: Value = first.json().await.unwrap();
    let again = post("draft-1", json!({"note": "a"})).send().await.unwrap();
    assert_eq!(again.status(), Http::CREATED);
    assert_eq!(again.headers().get("idempotent-replayed").map(|v| v.to_str().unwrap()), Some("true"));
    assert_eq!(again.json::<Value>().await.unwrap(), first, "the stored answer, byte for byte");
    let (s, b) = send(post("draft-1", json!({"note": "b"}))).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "idempotency_key_reused"));
    // the replay ran nothing: one audit row for the draft
    let rows = fx.app.gov.audit(&fx.b.id).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.action == "ontology.drafted").count(), 1);
    // a key is per workspace: another workspace may use the same words
    let other = fixture::mint(&fx, None, Some(&["write"])).await;
    let (s, _) = send(fx.req(M::POST, "/v1/ontology/drafts", Some(&other)).header("idempotency-key", "draft-1").json(&json!({"note": "b"}))).await;
    assert_eq!(s, Http::CREATED);
    // a write that moves money needs one
    let (s, b) = send(fx.req(M::POST, "/v1/switches/sw_x/confirm", None).header("cookie", fx.cookie()).json(&json!({"confirmation_id": "x"}))).await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "idempotency_key_required"));
}

/// a proposal from the session (the owner); returns (switch id, confirmation id)
async fn propose(fx: &Fx, model: &str) -> (String, String) {
    let (s, b) = send(fx.req(M::POST, "/v1/switches", None).header("cookie", fx.cookie()).json(&json!({"model": model, "customers": ["cus_v1_hollow", "cus_v1_brook"]}))).await;
    assert_eq!(s, Http::CREATED, "{b}");
    assert_eq!(b["status"], "proposed");
    assert_eq!(b["diff"]["customers"], json!(["cus_v1_brook", "cus_v1_hollow"]));
    assert_eq!(b["diff"]["rows"][1]["would_pay_cents"].as_i64().unwrap() - b["diff"]["rows"][1]["pays_now_cents"].as_i64().unwrap(), 700, "from the replay rows");
    (b["id"].as_str().unwrap().into(), b["confirmation_id"].as_str().unwrap().into())
}

fn confirm(fx: &Fx, id: &str, bearer: Option<&str>, confirmation: &str, idem: &str) -> reqwest::RequestBuilder {
    let r = fx.req(M::POST, &format!("/v1/switches/{id}/confirm"), bearer).header("idempotency-key", idem).json(&json!({"confirmation_id": confirmation}));
    if bearer.is_none() { r.header("cookie", fx.cookie()) } else { r }
}

#[tokio::test]
async fn a_switch_runs_only_after_another_owner_or_admin_confirms_the_exact_proposal() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    let model = p.models[0].id.clone();
    let body = json!({"model": model, "customers": ["cus_v1_hollow"]});
    let (s, b) = send(fx.req(M::POST, "/v1/switches", None).header("cookie", fx.cookie()).json(&body)).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"), "approvals are off by default");
    flag(&fx, Flag::Approvals).await;

    let admin = member(&fx, Role::Admin).await;
    let finance = member(&fx, Role::Finance).await;
    let (id, confirmation) = propose(&fx, &model).await;
    // the proposal never shows the confirmation id again
    let (_, b) = fx.get(&format!("/v1/switches/{id}"), None, Some(fx.cookie())).await;
    assert!(b["confirmation_id"].is_null(), "{b}");

    let (s, b) = send(confirm(&fx, &id, Some(&finance), &confirmation, "c1")).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "forbidden_role"), "finance proposes but never confirms");
    let (s, b) = send(confirm(&fx, &id, Some(&admin), "swc_wrong", "c2")).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "confirmation_mismatch"));
    let (s, b) = send(confirm(&fx, &id, None, &confirmation, "c3")).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "second_approver_needed"), "four eyes: the proposer cannot confirm");
    // a key with every scope but switch:approve cannot either
    let k = key(&fx, &["read", "write", "switch:write"]).await;
    let (s, b) = send(confirm(&fx, &id, Some(&k), &confirmation, "c4")).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "missing_scope"));

    // the admin confirms: it is used once, whatever Stripe says after
    let (s, b) = send(confirm(&fx, &id, Some(&admin), &confirmation, "c5")).await;
    assert!(!matches!(b["code"].as_str(), Some("confirmation_mismatch" | "second_approver_needed" | "forbidden_role" | "stale_proposal")), "{s} {b}");
    let (_, b) = fx.get(&format!("/v1/switches/{id}"), None, Some(fx.cookie())).await;
    assert_ne!(b["status"], "proposed", "{b}");
    let (s, b) = send(confirm(&fx, &id, Some(&admin), &confirmation, "c6")).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "conflict"), "a confirmation works once");
    let rows = fx.app.gov.audit(&fx.b.id).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.action == "switch.proposed").count(), 1);
    assert!(rows.iter().any(|r| r.action.starts_with("switch.confirm") && r.target_id == id));
}

#[tokio::test]
async fn a_proposal_is_refused_once_it_expires_or_its_replay_changes() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    flag(&fx, Flag::Approvals).await;
    let admin = member(&fx, Role::Admin).await;
    let model = p.models[0].id.clone();

    // expired: the 15 minutes passed
    let (id, confirmation) = propose(&fx, &model).await;
    let mut all: Vec<Value> = fx.b.db.get("v1_switches").unwrap().unwrap();
    all.iter_mut().for_each(|s| s["expires_at"] = json!(chrono::Utc::now().timestamp() - 1));
    fx.b.db.put("v1_switches", &all).unwrap();
    let (s, b) = send(confirm(&fx, &id, Some(&admin), &confirmation, "e1")).await;
    assert_eq!((s, code(&b)), (Http::GONE, "confirmation_expired"));

    // stale: the replay the diff came from changed after the proposal
    let (id, confirmation) = propose(&fx, &model).await;
    let mut r: crate::replay::Replay = fx.b.db.get("replay").unwrap().unwrap();
    r.started_at += 1;
    fx.b.db.put("replay", &r).unwrap();
    let (s, b) = send(confirm(&fx, &id, Some(&admin), &confirmation, "e2")).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "stale_proposal"));
    let (_, b) = fx.get(&format!("/v1/switches/{id}"), None, Some(fx.cookie())).await;
    assert_eq!(b["status"], "stale");
}

/// a local receiver that keeps what it was sent
async fn receiver() -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let got: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let keep = got.clone();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move |headers: HeaderMap, body: String| {
            let keep = keep.clone();
            async move {
                let sig = headers.get(super::webhooks::SIGNATURE_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                keep.lock().unwrap().push((sig, body));
                "ok"
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, got)
}

#[tokio::test]
async fn webhooks_are_signed_and_a_new_loss_is_sent_once() {
    let fx = Fx::start(Opts::default()).await;
    let hooks = key(&fx, &["webhooks:write"]).await;
    let (url, got) = receiver().await;
    let create = |u: &str| fx.req(M::POST, "/v1/webhooks", Some(&hooks)).json(&json!({"url": u, "events": ["*"]}));
    let (s, b) = send(create(&url)).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
    flag(&fx, Flag::WebhooksOut).await;
    let (s, b) = send(create("https://169.254.169.254/latest/meta-data")).await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "destination_not_allowed"));
    let (s, ep) = send(create(&url)).await;
    assert_eq!(s, Http::CREATED, "{ep}");
    let secret = ep["secret"].as_str().unwrap().to_string();
    assert!(secret.starts_with("whsec_"));
    let id = ep["id"].as_str().unwrap();
    let (_, list) = fx.get("/v1/webhooks", Some(&hooks), None).await;
    assert!(list["data"][0]["secret"].is_null(), "a secret is shown once: {list}");

    // test send: the receiver gets a body it can prove came from pricelab
    let (s, d) = send(fx.req(M::POST, &format!("/v1/webhooks/{id}/test"), Some(&hooks))).await;
    assert_eq!((s, d["status"].as_str()), (Http::OK, Some("delivered")), "{d}");
    let (sig, body) = got.lock().unwrap()[0].clone();
    let now = chrono::Utc::now().timestamp();
    assert_eq!(super::webhooks::verify(&secret, &sig, body.as_bytes(), now), Ok(()));
    assert_eq!(super::webhooks::verify("whsec_other", &sig, body.as_bytes(), now), Err(super::webhooks::VerifyError::Mismatch));
    assert_eq!(super::webhooks::verify(&secret, &sig, body.as_bytes(), now + 301), Err(super::webhooks::VerifyError::TooOld));

    // a customer who starts losing money at a sync: one customer.went_negative, only for that customer
    let snap = crate::playground::to_snapshot(&tables(), now).unwrap();
    let after = crate::margin::analyse(&snap, &fx.b.db).unwrap();
    let mut before = after.clone();
    before.customers.iter_mut().filter(|c| c.id == "cus_v1_brook").for_each(|c| c.loss = false);
    super::webhooks::analysis_changed(&fx.app, &fx.b, Some(&before), &after).await;
    super::webhooks::analysis_changed(&fx.app, &fx.b, None, &after).await;
    super::webhooks::deliver_due(&fx.app).await;
    let sent: Vec<Value> = got.lock().unwrap().iter().map(|(_, b)| serde_json::from_str(b).unwrap()).collect();
    let neg: Vec<&Value> = sent.iter().filter(|e| e["type"] == "customer.went_negative").collect();
    assert_eq!(neg.len(), 1, "{sent:?}");
    assert_eq!(neg[0]["data"]["customer"], "cus_v1_brook");
    assert_eq!(neg[0]["data"]["loss_per_month_cents"], 1_500);
    let (_, log) = fx.get(&format!("/v1/webhooks/{id}/deliveries"), Some(&hooks), None).await;
    assert_eq!(log["data"].as_array().unwrap().len(), 2, "{log}");
}

#[tokio::test]
async fn the_served_openapi_document_is_public_and_the_generated_one() {
    let fx = Fx::start(Opts::default()).await;
    let res = fx.req(M::GET, "/v1/openapi.json", None).send().await.unwrap();
    assert_eq!(res.status(), Http::OK);
    assert_eq!(res.text().await.unwrap(), super::openapi::spec_json());
}

#[tokio::test]
async fn a_stored_answer_goes_back_only_to_the_caller_that_made_it() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    let one = key(&fx, &["write"]).await;
    let two = key(&fx, &["write"]).await;
    let post = |k: &str| fx.req(M::POST, "/v1/ontology/drafts", Some(k)).header("idempotency-key", "same-words").json(&json!({}));
    let first = post(&one).send().await.unwrap();
    assert_eq!(first.status(), Http::CREATED);
    // a teammate's key with the same words runs its own request, it is not handed the first answer
    let other = post(&two).send().await.unwrap();
    assert_eq!(other.status(), Http::CREATED);
    assert!(other.headers().get("idempotent-replayed").is_none());
    // a revoked key gets a refusal, never the stored answer
    let rec = fx.app.keys.find(&one).unwrap().unwrap();
    assert!(fx.app.keys.revoke(&crate::keys::WorkspaceId::new(&fx.b.id), &rec.id, chrono::Utc::now().timestamp()).unwrap());
    let (s, b) = send(post(&one)).await;
    assert_eq!((s, code(&b)), (Http::UNAUTHORIZED, "key_revoked"));
}

#[tokio::test]
async fn a_key_never_opens_more_than_its_makers_role_does() {
    let fx = Fx::start(Opts::default()).await;
    let developer = member(&fx, Role::Developer).await;
    let finance = member(&fx, Role::Finance).await;
    let admin = member(&fx, Role::Admin).await;
    let make = |tok: &str, scope: &str| {
        let body = json!({"name": "t", "scopes": [scope]});
        fx.req(M::POST, "/v1/keys", Some(tok)).json(&body)
    };
    // a developer may make keys, but only for what a developer does in the app
    for (tok, scope, want) in [
        (&developer, "read", Http::OK),
        (&developer, "write", Http::OK),
        (&developer, "switch:write", Http::FORBIDDEN),
        (&developer, "webhooks:write", Http::FORBIDDEN),
        (&developer, "quote:write", Http::FORBIDDEN),
        (&developer, "switch:approve", Http::FORBIDDEN),
        (&finance, "switch:write", Http::FORBIDDEN),
        (&finance, "webhooks:write", Http::FORBIDDEN),
        (&admin, "switch:write", Http::OK),
        (&admin, "webhooks:write", Http::OK),
        (&admin, "switch:approve", Http::OK),
    ] {
        let (s, b) = send(make(tok, scope)).await;
        assert_eq!(s, want, "{scope}: {b}");
        if want == Http::FORBIDDEN {
            assert_eq!(code(&b), "forbidden_role", "{scope}");
        }
    }

    // a replay makes shadow prices in Stripe: a money action, so a plain write key cannot start one
    seed(&fx).await;
    let write = key(&fx, &["read", "write"]).await;
    let (s, b) = send(fx.req(M::POST, "/v1/replays", Some(&write)).header("idempotency-key", "r1")).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "missing_scope"));
}

#[tokio::test]
async fn an_owner_cannot_be_the_second_pair_of_eyes_with_their_own_key() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    flag(&fx, Flag::Approvals).await;
    let admin = member(&fx, Role::Admin).await;
    // the owner's session makes a key that may confirm, then proposes in the session
    let own_key = key(&fx, &["read", "switch:approve"]).await;
    let (id, confirmation) = propose(&fx, &p.models[0].id).await;
    let (s, b) = send(confirm(&fx, &id, Some(&own_key), &confirmation, "k1")).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "second_approver_needed"), "a key is the person who made it");
    // a key made before pricelab kept its maker never counts as a second person either
    let unknown = fx.app.keys.create(&crate::keys::WorkspaceId::new(&fx.b.id), crate::keys::Environment::Test, &[crate::keys::Scope::SwitchApprove], "old", 1).unwrap().0;
    let (s, b) = send(confirm(&fx, &id, Some(&unknown), &confirmation, "k2")).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "second_approver_needed"));
    // the other admin can
    let (_, b) = send(confirm(&fx, &id, Some(&admin), &confirmation, "k3")).await;
    assert_ne!(b["code"], "second_approver_needed", "{b}");
}

async fn rpc(fx: &Fx, bearer: &str, method: &str, params: Value) -> Value {
    let (s, b) = send(fx.req(M::POST, "/mcp", Some(bearer)).json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))).await;
    assert_eq!(s, Http::OK, "{b}");
    b
}

fn tool_names(list: &Value) -> Vec<String> {
    list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn mcp_write_tools_appear_only_for_a_scoped_key_with_the_flags_on() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    let reader = key(&fx, &["read"]).await;
    let switcher = key(&fx, &["read", "write", "switch:write"]).await;
    // flags off: a key sees the same six read-only tools as before
    let list = rpc(&fx, &switcher, "tools/list", json!({})).await;
    assert_eq!(tool_names(&list).len(), 6);
    let (s, b) = send(fx.req(M::POST, "/mcp", Some(&switcher)).json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "propose_switch", "arguments": {}}}))).await;
    assert_eq!(s, Http::OK);
    assert_eq!(b["error"]["code"], -32602, "an unlisted tool is unknown: {b}");

    flag(&fx, Flag::McpToolsV2).await;
    flag(&fx, Flag::McpWrite).await;
    flag(&fx, Flag::Approvals).await;
    let names = tool_names(&rpc(&fx, &reader, "tools/list", json!({})).await);
    assert!(names.contains(&"customer_margin".into()) && names.contains(&"switch_status".into()));
    assert!(!names.iter().any(|n| ["draft_prices", "run_replay", "propose_switch", "confirm_switch"].contains(&n.as_str())), "a read key gets no write tool: {names:?}");
    let list = rpc(&fx, &switcher, "tools/list", json!({})).await;
    let names = tool_names(&list);
    assert!(names.contains(&"propose_switch".into()) && names.contains(&"draft_prices".into()));
    assert!(!names.contains(&"confirm_switch".into()), "no switch:approve scope, no confirm tool");
    let confirm_listed = list["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "propose_switch").unwrap();
    assert_eq!(confirm_listed["annotations"]["readOnlyHint"], false);

    // propose over MCP: the diff and a confirmation id, nothing in Stripe
    let b = rpc(&fx, &switcher, "tools/call", json!({"name": "propose_switch", "arguments": {"model": p.models[0].id, "customers": ["cus_v1_hollow"]}})).await;
    assert_eq!(b["result"]["isError"], false, "{b}");
    let out = &b["result"]["structuredContent"];
    assert_eq!(out["status"], "proposed");
    assert!(out["confirmation_id"].as_str().is_some_and(|c| c.starts_with("swc_")));
    let b = rpc(&fx, &reader, "tools/call", json!({"name": "switch_status", "arguments": {"switch": out["id"]}})).await;
    assert_eq!(b["result"]["structuredContent"]["switch"]["status"], "proposed", "{b}");
    assert!(b["result"]["structuredContent"]["switch"]["confirmation_id"].is_null());
    let b = rpc(&fx, &reader, "tools/call", json!({"name": "customer_margin", "arguments": {"customer": "cus_v1_hollow"}})).await;
    assert_eq!(b["result"]["structuredContent"]["customer"]["loss_per_month_cents"], 7_000, "{b}");
    // an MCP connector token reads but never writes, even with every flag on
    let (s, tok) = send(fx.req(M::POST, "/api/mcp/token", None).header("cookie", fx.cookie())).await;
    assert_eq!(s, Http::OK, "{tok}");
    let t = tok["token"].as_str().unwrap();
    let names = tool_names(&rpc(&fx, t, "tools/list", json!({})).await);
    assert!(!names.contains(&"propose_switch".into()), "{names:?}");
}
