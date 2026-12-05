//! /v1 over real http: the error shape, scopes, roles, tenants, idempotency, cursors,
//! the propose and confirm step, signed webhooks and the served OpenAPI document.
//! each test serves the real router (gate, idempotency and error layers included) on a local
//! port. the workspace data is built from small made-up tables with the same margin and
//! pricing code the server runs; nothing calls Stripe or an llm.

mod findings_screen;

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
    let unknown = fx.app.keys.create(&crate::keys::WorkspaceId::new(&fx.b.id), crate::keys::Environment::Test, &super::super::ws_account(&fx.b), false, &[crate::keys::Scope::SwitchApprove], "old", 1).unwrap().0;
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

#[tokio::test]
async fn review_a1_switch_actors_and_ontology_use_public_handles() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    flag(&fx, Flag::Approvals).await;
    flag(&fx, Flag::OntologyApprove).await;
    flag(&fx, Flag::McpToolsV2).await;
    let (id, _) = propose(&fx, &p.models[0].id).await;

    // Rows saved by an earlier release also use the public projection.
    let mut proposals: Vec<Value> = fx.b.db.get("v1_switches").unwrap().unwrap();
    proposals[0]["proposed_by"] = json!(format!("session:{}", fx.b.id));
    fx.b.db.put("v1_switches", &proposals).unwrap();

    let finance = member(&fx, Role::Finance).await;
    let read = key(&fx, &["read", "ontology:read"]).await;
    let (status, info) = fx.get(&format!("/v1/switches/{id}"), Some(&finance), None).await;
    assert_eq!(status, Http::OK);
    assert!(info["proposed_by"].as_str().unwrap().starts_with("session:wsh_"));
    assert!(!info.to_string().contains(&fx.b.id));
    let mcp = rpc(&fx, &read, "tools/call", json!({"name": "switch_status", "arguments": {"switch": id}})).await;
    assert_eq!(mcp["result"]["structuredContent"]["switch"]["proposed_by"], info["proposed_by"]);

    let (status, draft) = send(fx.req(M::POST, "/v1/ontology/drafts", None).header("cookie", fx.cookie())).await;
    assert_eq!(status, Http::CREATED, "{draft}");
    let (status, approved) = send(fx.req(M::POST, &format!("/v1/ontology/drafts/{}/approve", draft["id"].as_str().unwrap()), None).header("cookie", fx.cookie())).await;
    assert_eq!(status, Http::OK, "{approved}");
    assert!(approved["ontology"]["approved_by"].as_str().unwrap().starts_with("session:wsh_"));
    let stored = serde_json::to_value(crate::ontology::approved(&fx.b.db).unwrap().unwrap()).unwrap();
    assert_eq!(stored["approved_by"], approved["ontology"]["approved_by"]);
    let (status, audit) = fx.get("/api/audit", Some(&finance), None).await;
    assert_eq!(status, Http::OK, "{audit}");
    assert_eq!(audit["intact"], true);
    assert!(!audit.to_string().contains(&fx.b.id));
}

#[tokio::test]
async fn review_a2_webhook_payloads_and_audit_hide_private_identifiers() {
    let fx = Fx::start(Opts::default()).await;
    flag(&fx, Flag::WebhooksOut).await;
    let hooks = key(&fx, &["webhooks:write"]).await;
    let (url, got) = receiver().await;
    let (status, endpoint) = send(fx.req(M::POST, "/v1/webhooks", Some(&hooks)).json(&json!({"url": format!("{url}?tag=private-path-marker"), "events": ["*"]}))).await;
    assert_eq!(status, Http::CREATED, "{endpoint}");
    let id = endpoint["id"].as_str().unwrap();
    let (status, delivery) = send(fx.req(M::POST, &format!("/v1/webhooks/{id}/test"), Some(&hooks))).await;
    assert_eq!(status, Http::OK, "{delivery}");
    assert!(delivery["payload"]["workspace"].as_str().unwrap().starts_with("wsh_"));
    let body: Value = serde_json::from_str(&got.lock().unwrap()[0].1).unwrap();
    assert_eq!(body["workspace"], delivery["payload"]["workspace"]);

    let finance = member(&fx, Role::Finance).await;
    let (status, audit) = fx.get("/api/audit", Some(&finance), None).await;
    assert_eq!(status, Http::OK);
    let created = audit["entries"].as_array().unwrap().iter().find(|row| row["action"] == "webhook.created").unwrap();
    assert_eq!(created["detail"]["host"], "127.0.0.1");
    assert!(!created.to_string().contains("private-path-marker"));
}

#[tokio::test]
async fn review_a3_ingest_bearer_and_implicit_session_are_not_v1_principals() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    for credential in [None, Some("legacy-ingest-token-fixture")] {
        let (status, response) = fx.get("/v1/margin", credential, None).await;
        assert_eq!((status, code(&response)), (Http::UNAUTHORIZED, "invalid_key"));
        let (status, response) = send(fx.req(M::POST, "/v1/ontology/drafts", credential)).await;
        assert_eq!((status, code(&response)), (Http::UNAUTHORIZED, "invalid_key"));
    }
    let (status, _) = fx.get("/api/keys", Some("legacy-ingest-token-fixture"), None).await;
    assert_eq!(status, Http::OK);
}

#[tokio::test]
async fn review_a4_idempotency_rechecks_target_workspace_and_feature_flag() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    flag(&fx, Flag::Approvals).await;
    let writer = key(&fx, &["switch:write"]).await;
    let call = || fx.req(M::POST, "/v1/switches", Some(&writer)).header("idempotency-key", "same-proposal")
        .json(&json!({"model": p.models[0].id, "customers": ["cus_v1_hollow"]}));
    let (status, first) = send(call()).await;
    assert_eq!(status, Http::CREATED, "{first}");
    assert!(first["confirmation_id"].is_string());
    let (status, replay) = send(call()).await;
    assert_eq!(status, Http::CREATED);
    assert_eq!(replay["id"], first["id"]);
    assert!(replay["confirmation_id"].is_null());
    let (status, wrong_workspace) = send(call().header("x-pricelab-workspace", DEFAULT_WS)).await;
    assert_eq!((status, code(&wrong_workspace)), (Http::NOT_FOUND, "not_found"));
    fx.app.gov.set_flag(Flag::Approvals, flags::Scope::Workspace(fx.b.id.clone()), false, Actor::system("test")).await.unwrap();
    let (status, disabled) = send(call()).await;
    assert_eq!((status, code(&disabled)), (Http::FORBIDDEN, "flag_off"));
}

#[tokio::test]
async fn review_a5_revoking_a_maker_revokes_delegated_http_and_mcp_access() {
    let fx = Fx::start(Opts::default()).await;
    let (admin, maker) = fx.app.gov.add_member(&fx.b.id, Role::Admin, "delegator", Actor::system("test")).await.unwrap();
    let (status, created) = send(fx.req(M::POST, "/v1/keys", Some(&admin)).json(&json!({"scopes": ["read", "write", "switch:approve"]}))).await;
    assert_eq!(status, Http::OK, "{created}");
    let delegated = created["key"].as_str().unwrap();
    let draft = || fx.req(M::POST, "/v1/ontology/drafts", Some(delegated)).header("idempotency-key", "old-draft");
    assert_eq!(draft().send().await.unwrap().status(), Http::CREATED);
    fx.app.gov.revoke_member(&fx.b.id, &maker.id, Actor::system("test")).await.unwrap();
    let (status, cached) = send(draft()).await;
    assert_eq!((status, code(&cached)), (Http::FORBIDDEN, "forbidden_role"));
    let (status, _) = send(fx.req(M::POST, "/mcp", Some(delegated)).json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))).await;
    assert_eq!(status, Http::FORBIDDEN);
}

#[tokio::test]
async fn review_a6_mcp_ontology_checks_the_ontology_scope_at_call_time() {
    let fx = Fx::start(Opts::default()).await;
    let read = key(&fx, &["read"]).await;
    let ontology = key(&fx, &["read", "ontology:read"]).await;
    let arguments = json!({"name": "pricing_ontology", "arguments": {}});
    let forbidden = rpc(&fx, &read, "tools/call", arguments.clone()).await;
    assert_eq!(forbidden["error"]["code"], -32602);
    let allowed = rpc(&fx, &ontology, "tools/call", arguments).await;
    assert_eq!(allowed["result"]["isError"], false);
}

#[tokio::test]
async fn review_a8_digest_needs_an_operator_catcher_even_on_a_loopback_public_url() {
    let fx = Fx::start(Opts::default()).await;
    flag(&fx, Flag::DigestDecision).await;
    let write = key(&fx, &["write"]).await;
    let (url, _) = receiver().await;
    let (status, refused) = send(fx.req(M::PUT, "/v1/digest", Some(&write)).json(&json!({"enabled":true, "slack_webhook_url":url}))).await;
    assert_eq!((status, code(&refused)), (Http::BAD_REQUEST, "destination_not_allowed"));
}

#[tokio::test]
async fn review_a9_disabling_webhooks_pauses_queued_deliveries() {
    let fx = Fx::start(Opts::default()).await;
    flag(&fx, Flag::WebhooksOut).await;
    let hooks = key(&fx, &["webhooks:write"]).await;
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    let catcher = axum::Router::new().route("/retry", axum::routing::post(move || {
        let count = count.clone();
        async move {
            if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Http::SERVICE_UNAVAILABLE
            } else {
                Http::OK
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/retry", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, catcher).await.unwrap() });
    let (status, endpoint) = send(fx.req(M::POST, "/v1/webhooks", Some(&hooks)).json(&json!({"url": url, "events": ["*"]}))).await;
    assert_eq!(status, Http::CREATED, "{endpoint}");
    super::webhooks::emit(&fx.app, &fx.b, "switch.approval_requested", json!({})).await;
    super::webhooks::deliver_due(&fx.app).await;
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Make the retry due without sleeping through the backoff.
    fx.b.db.conn().execute("update v1_webhook_deliveries set next_at = 0", []).unwrap();
    fx.app.gov.set_flag(Flag::WebhooksOut, flags::Scope::Workspace(fx.b.id.clone()), false, Actor::system("test")).await.unwrap();
    super::webhooks::deliver_due(&fx.app).await;
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    flag(&fx, Flag::WebhooksOut).await;
    super::webhooks::deliver_due(&fx.app).await;
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
    let (status, log) = fx.get(&format!("/v1/webhooks/{}/deliveries", endpoint["id"].as_str().unwrap()), Some(&hooks), None).await;
    assert_eq!(status, Http::OK);
    assert_eq!(log["data"][0]["attempts"], 2);
    assert_eq!(log["data"][0]["status"], "delivered");
}

#[tokio::test]
async fn review_a10_confirmation_binds_account_ontology_subscriptions_and_price_inputs() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    flag(&fx, Flag::Approvals).await;
    flag(&fx, Flag::OntologyApprove).await;
    let admin = member(&fx, Role::Admin).await;
    let model = p.models[0].id.clone();
    let snapshot: crate::sync::Snapshot = fx.b.db.get("snapshot").unwrap().unwrap();
    for changed in ["account", "subscription", "schedule", "component", "ontology"] {
        let (id, confirmation) = propose(&fx, &model).await;
        let mut modified = snapshot.clone();
        match changed {
            "account" => modified.account_id = "acct_other".into(),
            "subscription" => modified.customers[1].subscription_id = Some("sub_other".into()),
            "schedule" => modified.customers[1].schedule_id = Some("sub_sched_other".into()),
            "component" => {
                let mut pricing = p.clone();
                pricing.models[0].tiers[0].components[0].amount_cents += 101;
                fx.b.db.put("proposals", &pricing).unwrap();
            }
            "ontology" => {
                let (status, draft) = send(fx.req(M::POST, "/v1/ontology/drafts", None).header("cookie", fx.cookie())).await;
                assert_eq!(status, Http::CREATED);
                let path = format!("/v1/ontology/drafts/{}/approve", draft["id"].as_str().unwrap());
                assert_eq!(fx.req(M::POST, &path, Some(&admin)).send().await.unwrap().status(), Http::OK);
            }
            _ => unreachable!(),
        }
        fx.b.db.put("snapshot", &modified).unwrap();
        let (status, refused) = send(confirm(&fx, &id, Some(&admin), &confirmation, changed)).await;
        assert_eq!((status, code(&refused)), (Http::CONFLICT, "stale_proposal"), "{changed}: {refused}");
        fx.b.db.put("snapshot", &snapshot).unwrap();
        fx.b.db.put("proposals", &p).unwrap();
    }
    assert!(fx.b.db.get::<crate::switch::Run>("switch_run").unwrap().is_none());
}

#[tokio::test]
async fn review_a11_a_confirmation_claim_keeps_one_durable_execution_id() {
    let fx = Fx::start(Opts::default()).await;
    let p = seed(&fx).await;
    flag(&fx, Flag::Approvals).await;
    let admin = member(&fx, Role::Admin).await;
    let (id, confirmation) = propose(&fx, &p.models[0].id).await;
    // This fixture has no billable subscriptions. The failed execution still consumes the claim.
    let _ = tokio::join!(
        send(confirm(&fx, &id, Some(&admin), &confirmation, "first")),
        send(confirm(&fx, &id, Some(&admin), &confirmation, "overlap")),
    );
    let audit = fx.app.gov.audit(&fx.b.id).await.unwrap();
    assert_eq!(audit.iter().filter(|row| row.action == "switch.confirm_failed" && row.target_id == id).count(), 1);
    let all: Vec<Value> = fx.b.db.get("v1_switches").unwrap().unwrap();
    let run = all[0]["run_id"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(run).is_ok());
    let (status, refusal) = send(confirm(&fx, &id, Some(&admin), &confirmation, "second")).await;
    assert_eq!((status, code(&refusal)), (Http::CONFLICT, "conflict"));
    let all: Vec<Value> = fx.b.db.get("v1_switches").unwrap().unwrap();
    assert_eq!(all[0]["run_id"], run);
}

#[tokio::test]
async fn review_a14_v1_ontology_approval_checks_its_flag_even_on_replay() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    let admin = member(&fx, Role::Admin).await;
    let (status, draft) = send(fx.req(M::POST, "/v1/ontology/drafts", None).header("cookie", fx.cookie())).await;
    assert_eq!(status, Http::CREATED);
    let path = format!("/v1/ontology/drafts/{}/approve", draft["id"].as_str().unwrap());
    let approve = || fx.req(M::POST, &path, Some(&admin)).header("idempotency-key", "approval");
    let (status, off) = send(approve()).await;
    assert_eq!((status, code(&off)), (Http::FORBIDDEN, "flag_off"));
    flag(&fx, Flag::OntologyApprove).await;
    assert_eq!(approve().send().await.unwrap().status(), Http::OK);
    fx.app.gov.set_flag(Flag::OntologyApprove, flags::Scope::Workspace(fx.b.id.clone()), false, Actor::system("test")).await.unwrap();
    let (status, off) = send(approve()).await;
    assert_eq!((status, code(&off)), (Http::FORBIDDEN, "flag_off"));

    assert_eq!(fx.req(M::POST, "/api/ontology/draft", Some(&admin)).send().await.unwrap().status(), Http::OK);
    assert_eq!(fx.req(M::POST, "/api/ontology/approve", Some(&admin)).json(&json!({"approved_by":"fixture admin"})).send().await.unwrap().status(), Http::OK);
}

async fn serve_round_two(router: Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    address
}

#[tokio::test]
async fn round_two_a4_revoked_member_cannot_replay_after_body_receipt() {
    use axum::body::Body;
    use axum::extract::Request;
    use futures::StreamExt;

    let fx = Fx::start(Opts::default()).await;
    let writer = member(&fx, Role::Admin).await;
    let who = fx.app.gov.find_member(&writer).await.unwrap().unwrap();
    let path = "/v1/ontology/drafts";
    let body = json!({"note": "preexisting receipt"});
    let first = fx.req(M::POST, path, Some(&writer)).header("idempotency-key", "draft").json(&body);
    assert_eq!(first.send().await.unwrap().status(), Http::CREATED);

    let gov = fx.app.gov.clone();
    let paused_body = axum::middleware::map_request(move |req: Request| {
        let gov = gov.clone();
        let who = who.clone();
        async move {
            let (parts, body) = req.into_parts();
            let stream = futures::stream::once(async move {
                assert!(gov.revoke_member(&who.workspace, &who.id, Actor::system("test")).await.unwrap());
                body.into_data_stream()
            }).flatten();
            Request::from_parts(parts, Body::from_stream(stream))
        }
    });
    let address = serve_round_two(router(fx.app.clone()).layer(paused_body)).await;
    let response = fx.http.post(format!("http://{address}{path}")).bearer_auth(&writer)
        .header("idempotency-key", "draft").json(&body).send().await.unwrap();
    assert_eq!(response.status(), Http::UNAUTHORIZED);
    assert!(response.headers().get("idempotent-replayed").is_none());
    assert_eq!(code(&response.json().await.unwrap()), "invalid_member");
}

#[derive(Default)]
struct SwitchStripe {
    customers: Mutex<HashMap<String, crate::sync::Customer>>,
    unpaid: Mutex<Option<String>>,
    account_reads: std::sync::atomic::AtomicUsize,
    dispatch_read: tokio::sync::Notify,
    release: tokio::sync::Notify,
    pause_dispatch: bool,
    pause_meters: std::sync::atomic::AtomicBool,
    meter_read: tokio::sync::Notify,
    release_meters: tokio::sync::Notify,
    mutations: Mutex<Vec<(String, String)>>,
}

impl SwitchStripe {
    async fn respond(self: Arc<Self>, req: axum::extract::Request) -> Response {
        use std::sync::atomic::Ordering::SeqCst;
        let path = req.uri().path().to_string();
        if req.method() == M::GET {
            let payload = match path.as_str() {
                "/v1/account" => {
                    if self.account_reads.fetch_add(1, SeqCst) == 2 && self.pause_dispatch {
                        self.dispatch_read.notify_one();
                        self.release.notified().await;
                    }
                    json!({"id": "acct_fixture"})
                }
                "/v1/invoices" if self.unpaid.lock().unwrap().as_ref().is_some_and(|id| {
                    req.uri().query().is_some_and(|query| query.contains(id))
                }) => json!({"data": [{"id": "in_held", "amount_remaining": 1200}]}),
                "/v1/invoices" | "/v1/prices" | "/v1/charges" => json!({"data": []}),
                "/v1/billing/meters" => {
                    if self.pause_meters.load(SeqCst) {
                        self.meter_read.notify_one();
                        self.release_meters.notified().await;
                    }
                    json!({"data": []})
                }
                path if path.starts_with("/v1/subscriptions/") => {
                    let id = path.trim_start_matches("/v1/subscriptions/");
                    let customers = self.customers.lock().unwrap();
                    let c = &customers[id];
                    json!({
                        "id": id, "customer": c.id, "status": c.sub_status, "currency": c.currency,
                        "items": {"data": [{
                            "id": c.subscription_item_id, "price": {"id": c.price_id}, "quantity": c.quantity,
                            "current_period_start": c.period_end - 30 * 86_400, "current_period_end": c.period_end
                        }]},
                    })
                }
                _ => return Http::BAD_REQUEST.into_response(),
            };
            return Json(payload).into_response();
        }
        let body = axum::body::to_bytes(req.into_body(), 32 * 1024).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        self.mutations.lock().unwrap().push((path.clone(), body));
        let payload = match path.as_str() {
            "/v1/products" => json!({"id": "prod_fixture"}),
            "/v1/billing/meters" => json!({"id": "meter_fixture"}),
            "/v1/prices" => json!({"id": "price_proposed"}),
            "/v1/invoices/create_preview" => json!({"id": "upcoming_fixture", "total": 2100}),
            "/v1/subscription_schedules" => json!({"id": "sub_sched_fixture"}),
            "/v1/subscription_schedules/sub_sched_fixture" => json!({"id": "sub_sched_fixture"}),
            _ => return Http::BAD_REQUEST.into_response(),
        };
        Json(payload).into_response()
    }
}

async fn switch_fixture(pause_dispatch: bool) -> (Fx, Arc<SwitchStripe>, String) {
    let stripe = Arc::new(SwitchStripe { pause_dispatch, ..Default::default() });
    let mock = stripe.clone();
    let address = serve_round_two(Router::new().fallback(move |req| mock.clone().respond(req))).await;
    let (app, dir) = fixture::app(Opts::default());
    for ws in app.workspaces.write().unwrap().values_mut() {
        let ws = Arc::get_mut(ws).unwrap();
        ws.st = ws.st.clone().for_test_server(address).unwrap();
    }
    let fx = Fx::serve(app, dir).await;
    let mut p = seed(&fx).await;
    let mut snap: crate::sync::Snapshot = fx.b.db.get("snapshot").unwrap().unwrap();
    snap.account_id = "acct_fixture".into();
    for c in snap.customers.iter_mut().filter(|c| matches!(c.id.as_str(), "cus_v1_brook" | "cus_v1_hollow")) {
        let label = c.id.trim_start_matches("cus_v1_");
        let sub = format!("sub_{label}");
        c.subscription_id = Some(sub.clone());
        c.subscription_item_id = Some(format!("si_{label}"));
        c.price_id = format!("price_{label}");
        c.items = 1;
        c.quantity = 1;
        c.sub_status = "active".into();
        c.period_end = chrono::Utc::now().timestamp() + 21 * 86_400;
        stripe.customers.lock().unwrap().insert(sub, c.clone());
    }
    // One flat price keeps this fixture focused on the subscription schedule.
    p.models.truncate(1);
    for tier in &mut p.models[0].tiers {
        tier.components.truncate(1);
        tier.components[0].kind = crate::pricing::Kind::Flat;
        tier.components[0].source = None;
    }
    let model = p.models[0].id.clone();
    fx.b.db.put("snapshot", &snap).unwrap();
    fx.b.db.put("proposals", &p).unwrap();
    fx.b.replay.lock().unwrap().proposals_hash = p.hash.clone();
    let replay = crate::replay::run(fx.b.st.clone(), false, snap, p, fx.b.replay.clone()).await.unwrap();
    fx.b.db.put("replay", &replay).unwrap();
    stripe.mutations.lock().unwrap().clear();
    flag(&fx, Flag::Approvals).await;
    (fx, stripe, model)
}

async fn propose_round_two(fx: &Fx, model: &str) -> (Http, Value) {
    send(fx.req(M::POST, "/v1/switches", None).header("cookie", fx.cookie())
        .json(&json!({"model": model, "customers": ["cus_v1_brook", "cus_v1_hollow"]}))).await
}

fn confirmation(proposal: &Value) -> (&str, &str) {
    (proposal["id"].as_str().unwrap(), proposal["confirmation_id"].as_str().unwrap())
}

async fn wait_for_dispatch_read(stripe: &SwitchStripe) {
    tokio::time::timeout(std::time::Duration::from_secs(3), stripe.dispatch_read.notified())
        .await.expect("confirmation should reach the final Stripe reads");
}

#[tokio::test]
async fn round_two_a5_revalidates_http_credential_and_mcp_maker_before_dispatch() {
    let mut results = Vec::new();
    for mcp in [false, true] {
        let (fx, stripe, model) = switch_fixture(true).await;
        flag(&fx, Flag::McpWrite).await;
        let (admin, maker) = fx.app.gov.add_member(&fx.b.id, Role::Admin, "approver", Actor::system("test")).await.unwrap();
        let (status, created) = send(fx.req(M::POST, "/v1/keys", Some(&admin))
            .json(&json!({"scopes": ["read", "switch:approve"]}))).await;
        assert_eq!(status, Http::OK, "{created}");
        let key_id = created["id"].as_str().unwrap();
        let key = created["key"].as_str().unwrap();
        let (status, proposal) = propose_round_two(&fx, &model).await;
        assert_eq!(status, Http::CREATED, "{proposal}");
        let (id, confirmation) = confirmation(&proposal);
        let request = if mcp {
            fx.req(M::POST, "/mcp", Some(key)).json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "confirm_switch", "arguments": {"switch": id, "confirmation_id": confirmation}}}))
        } else {
            confirm(&fx, id, Some(key), confirmation, "revoke-at-dispatch")
        };
        let sent = tokio::spawn(send(request));
        wait_for_dispatch_read(&stripe).await;
        if mcp {
            assert!(fx.app.gov.revoke_member(&fx.b.id, &maker.id, Actor::system("test")).await.unwrap());
        } else {
            let response = fx.req(M::DELETE, &format!("/v1/keys/{key_id}"), None)
                .header("cookie", fx.cookie()).send().await.unwrap();
            assert!(response.status().is_success());
        }
        stripe.release.notify_one();
        let (status, body) = sent.await.unwrap();
        let refused = if mcp {
            status == Http::OK && body["result"]["isError"] == true
                && body["result"]["content"][0]["text"].as_str().is_some_and(|text| text.contains("forbidden_role"))
        } else {
            status == Http::UNAUTHORIZED && body["code"] == "key_revoked"
        };
        let wrote = !stripe.mutations.lock().unwrap().is_empty();
        results.push((mcp, refused, wrote, status, body));
    }
    assert!(results.iter().all(|(_, refused, wrote, _, _)| *refused && !wrote), "{results:?}");
}

#[tokio::test]
async fn round_two_a10_refuses_a_replay_for_an_old_subscription_item_and_price() {
    let (fx, stripe, model) = switch_fixture(false).await;
    let (status, proposal) = propose_round_two(&fx, &model).await;
    assert_eq!(status, Http::CREATED, "{proposal}");

    // A sync now sees a replacement item and price. The historical preview still belongs to the old item.
    let mut snap: crate::sync::Snapshot = fx.b.db.get("snapshot").unwrap().unwrap();
    let moved = snap.customers.iter_mut().find(|c| c.id == "cus_v1_hollow").unwrap();
    moved.subscription_item_id = Some("si_new_hollow".into());
    moved.price_id = "price_new_hollow".into();
    stripe.customers.lock().unwrap().insert("sub_hollow".into(), moved.clone());
    fx.b.db.put("snapshot", &snap).unwrap();

    let (status, refused) = propose_round_two(&fx, &model).await;
    assert_eq!(status, Http::CONFLICT, "{refused}");
    assert_eq!(code(&refused), "stale_proposal");
    assert!(refused["confirmation_id"].is_null());
}

#[tokio::test]
async fn round_two_a11_restart_shows_a_claim_as_interrupted_without_dispatching() {
    let (fx, stripe, model) = switch_fixture(true).await;
    let admin = member(&fx, Role::Admin).await;
    let (status, proposal) = propose_round_two(&fx, &model).await;
    assert_eq!(status, Http::CREATED, "{proposal}");
    let (id, confirmation) = confirmation(&proposal);
    let pending = tokio::spawn(send(confirm(&fx, id, Some(&admin), confirmation, "once")));
    wait_for_dispatch_read(&stripe).await;

    // A fresh server starts from the persisted claim, without the old process's run state.
    let (restarted, dir) = fixture::app(Opts::default());
    {
        let mut workspaces = restarted.workspaces.write().unwrap();
        let copy = Arc::get_mut(workspaces.get_mut(DEFAULT_WS).unwrap()).unwrap();
        copy.st = fx.b.st.clone().owned_by(DEFAULT_WS);
    }
    let copy = restarted.get(DEFAULT_WS).unwrap();
    let claims: Value = fx.b.db.get("v1_switches").unwrap().unwrap();
    assert_eq!(claims[0]["status"], "confirmed");
    copy.db.put("v1_switches", &claims).unwrap();
    let (restart_admin, approver) = restarted.gov.add_member(DEFAULT_WS, Role::Admin, "approver", Actor::system("test")).await.unwrap();
    restarted.gov.set_flag(Flag::Approvals, flags::Scope::Workspace(DEFAULT_WS.into()), true, Actor::system("test")).await.unwrap();
    // Copy the in-flight idempotency slot from the original request to the restored principal's scope.
    let (fingerprint, created, schema): (String, i64, String) = fx.app.accounts.conn().query_row(
        "select fingerprint, created, (select sql from sqlite_schema where name = 'v1_idempotency')
         from v1_idempotency where key = 'once' and status = 0", [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    restarted.accounts.conn().execute_batch(&schema).unwrap();
    restarted.accounts.conn().execute(
        "insert into v1_idempotency (scope, key, fingerprint, status, created) values (?1, 'once', ?2, 0, ?3)",
        rusqlite::params![format!("{DEFAULT_WS}|member:{}", approver.id), fingerprint, created],
    ).unwrap();
    let restarted = Fx::serve(restarted, dir).await;

    let (status, row) = restarted.get(&format!("/v1/switches/{id}"), Some(&restart_admin), None).await;
    assert_eq!(status, Http::OK, "{row}");
    assert_eq!(row["status"], "interrupted", "{row}");
    assert!(row["next"].as_str().is_some_and(|next| next.contains("Propose again")));
    let (status, refused) = send(confirm(&restarted, id, Some(&restart_admin), confirmation, "once")).await;
    assert_eq!((status, code(&refused)), (Http::CONFLICT, "conflict"));
    assert!(refused["error"]["message"].as_str().unwrap().contains("interrupted"));
    let saved: Value = copy.db.get("v1_switches").unwrap().unwrap();
    assert_eq!(saved[0]["run_id"], claims[0]["run_id"]);
    assert!(copy.db.get::<crate::switch::Run>("switch_run").unwrap().is_none());
    assert!(stripe.mutations.lock().unwrap().is_empty());
    pending.abort();
}

#[tokio::test]
async fn round_two_a29_switch_batches_keep_known_holds_and_refuse_changed_eligibility() {
    let hold = crate::finance::Note {
        id: "lock".into(), kind: "price_lock".into(), customer_id: Some("cus_v1_brook".into()),
        customer: "Brookline Tutors".into(), summary: "Price held through renewal".into(),
        until: None, channel: "finance".into(), link: None, fictional: true, edited: false,
    };
    let (legacy, _, model) = switch_fixture(false).await;
    legacy.b.db.put("finance_notes", &vec![hold.clone()]).unwrap();
    let (status, run) = send(legacy.req(M::POST, "/api/switch", None).header("cookie", legacy.cookie())
        .json(&json!({"model": model, "customers": ["cus_v1_hollow", "cus_v1_brook"]}))).await;
    assert_eq!(status, Http::OK, "{run}");
    assert_eq!(run["customers"], json!(["cus_v1_hollow"]));
    assert!(run["steps"].as_array().unwrap().iter().any(|step| step["label"] == "held" && step["object"] == "cus_v1_brook"));

    let (fx, stripe, model) = switch_fixture(false).await;
    fx.b.db.put("finance_notes", &vec![hold]).unwrap();
    let admin = member(&fx, Role::Admin).await;
    let (status, proposal) = propose_round_two(&fx, &model).await;
    assert_eq!(status, Http::CREATED, "{proposal}");
    let (id, token) = confirmation(&proposal);
    *stripe.unpaid.lock().unwrap() = Some("cus_v1_hollow".into());
    let (status, refused) = send(confirm(&fx, id, Some(&admin), token, "eligibility-changed")).await;
    assert_eq!(status, Http::CONFLICT, "{refused}");
    assert_eq!(code(&refused), "stale_proposal", "{refused}");
    assert!(stripe.mutations.lock().unwrap().is_empty());

    *stripe.unpaid.lock().unwrap() = None;
    let (status, proposal) = propose_round_two(&fx, &model).await;
    assert_eq!(status, Http::CREATED, "{proposal}");
    assert_eq!(proposal["diff"]["excluded"], json!({"cus_v1_brook": "finance_hold"}));
    let (id, token) = confirmation(&proposal);
    let (status, switched) = send(confirm(&fx, id, Some(&admin), token, "known-hold")).await;
    assert_eq!(status, Http::OK, "{switched}");
    assert!(switched["receipt"]["steps"].as_array().unwrap().iter()
        .any(|step| step["label"] == "held" && step["object"] == "cus_v1_brook"));
    // Wait for the asynchronous switch to report its schedule receipt.
    let completed = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let (_, row) = fx.get(&format!("/v1/switches/{id}"), Some(&admin), None).await;
            if row["status"] != "running" {
                break row;
            }
        }
    }).await.unwrap();
    assert_eq!(completed["status"], "done", "{completed}");
    let mutations = stripe.mutations.lock().unwrap();
    let schedules: Vec<_> = mutations.iter().filter(|(path, _)| path == "/v1/subscription_schedules").collect();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0].1, "from_subscription=sub_hollow");
}

async fn replay_metered(fx: &Fx, source: &str) {
    let mut proposals: crate::pricing::Proposals = fx.b.db.get("proposals").unwrap().unwrap();
    let model = &mut proposals.models[0];
    model.credit_rates.insert("app_events".into(), 1.0);
    for tier in &mut model.tiers {
        let mut usage = tier.components[0].clone();
        usage.key = "test-usage".into();
        usage.kind = crate::pricing::Kind::Usage;
        usage.source = Some(source.into());
        tier.components.push(usage);
    }
    fx.b.db.put("proposals", &proposals).unwrap();
    let snapshot = fx.b.db.get("snapshot").unwrap().unwrap();
    let replay = crate::replay::run(fx.b.st.clone(), false, snapshot, proposals, fx.b.replay.clone()).await.unwrap();
    fx.b.db.put("replay", &replay).unwrap();
}

#[tokio::test]
async fn round_three_a5_revocation_during_the_credits_meter_read_prevents_the_first_write() {
    let mut answers = Vec::new();
    for mcp in [false, true] {
        let (fx, stripe, model) = switch_fixture(false).await;
        replay_metered(&fx, "credits").await;
        stripe.mutations.lock().unwrap().clear();
        flag(&fx, Flag::McpWrite).await;
        let (admin, maker) = fx.app.gov.add_member(&fx.b.id, Role::Admin, "approver", Actor::system("test")).await.unwrap();
        let (status, created) = send(fx.req(M::POST, "/v1/keys", Some(&admin))
            .json(&json!({"scopes": ["read", "switch:approve"]}))).await;
        assert_eq!(status, Http::OK, "{created}");
        let key = created["key"].as_str().unwrap();
        let (status, proposal) = propose_round_two(&fx, &model).await;
        assert_eq!(status, Http::CREATED, "{proposal}");
        let (id, token) = confirmation(&proposal);
        let request = if mcp {
            fx.req(M::POST, "/mcp", Some(key)).json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "confirm_switch", "arguments": {"switch": id, "confirmation_id": token}}}))
        } else {
            confirm(&fx, id, Some(key), token, "revoke-during-meter-read")
        };

        stripe.pause_meters.store(true, std::sync::atomic::Ordering::SeqCst);
        let pending = tokio::spawn(send(request));
        tokio::time::timeout(std::time::Duration::from_secs(3), stripe.meter_read.notified())
            .await.expect("the switch should read the credits meter");
        assert!(stripe.mutations.lock().unwrap().is_empty());
        assert!(fx.app.gov.revoke_member(&fx.b.id, &maker.id, Actor::system("test")).await.unwrap());
        stripe.release_meters.notify_one();

        let (status, body) = pending.await.unwrap();
        let refused = if mcp {
            status == Http::OK && body["result"]["isError"] == true
                && body["result"]["content"][0]["text"].as_str().is_some_and(|text| text.contains("forbidden_role"))
        } else {
            status == Http::FORBIDDEN && body["code"] == "forbidden_role"
        };
        let mutations = stripe.mutations.lock().unwrap().clone();
        answers.push((mcp, refused, mutations, status, body));
    }
    assert!(answers.iter().all(|(_, refused, mutations, _, _)| *refused && mutations.is_empty()), "{answers:?}");
}

#[tokio::test]
async fn round_three_a10_requires_fresh_replay_for_windows_quantities_and_billed_baseline() {
    let (fx, stripe, model) = switch_fixture(false).await;
    replay_metered(&fx, "app_events").await;
    stripe.mutations.lock().unwrap().clear();
    let admin = member(&fx, Role::Admin).await;
    let snapshot: crate::sync::Snapshot = fx.b.db.get("snapshot").unwrap().unwrap();
    let mut answers = Vec::new();
    for changed in ["window", "metered_quantity", "billed_baseline"] {
        let (status, proposal) = propose_round_two(&fx, &model).await;
        assert_eq!(status, Http::CREATED, "{proposal}");
        let (id, token) = confirmation(&proposal);

        let mut newer = snapshot.clone();
        let month = newer.customers.iter_mut().find(|c| c.id == "cus_v1_hollow").unwrap().months.last_mut().unwrap();
        match changed {
            "window" => newer.windows.last_mut().unwrap().start += 86_400,
            "metered_quantity" => *month.usage.get_mut("app_events").unwrap() += 10.0,
            "billed_baseline" => month.billed_cents += 100,
            _ => unreachable!(),
        }
        fx.b.db.put("snapshot", &newer).unwrap();
        let next = propose_round_two(&fx, &model).await;
        let refused = send(confirm(&fx, id, Some(&admin), token, changed)).await;
        answers.push((changed, next, refused));
        fx.b.db.put("snapshot", &snapshot).unwrap();
    }
    let stale = |(status, body): &(Http, Value)| *status == Http::CONFLICT && body["code"] == "stale_proposal";
    assert!(answers.iter().all(|(_, propose, confirm)| stale(propose) && stale(confirm)), "{answers:?}");
    assert!(stripe.mutations.lock().unwrap().is_empty());
}

#[tokio::test]
async fn round_three_a29_reports_ineligible_customers_and_refuses_an_all_past_due_batch() {
    let (fx, stripe, model) = switch_fixture(false).await;
    stripe.customers.lock().unwrap().get_mut("sub_brook").unwrap().sub_status = "past_due".into();
    let propose = |customers: &[&str]| {
        fx.req(M::POST, "/v1/switches", None).header("cookie", fx.cookie())
            .json(&json!({"model": model, "customers": customers}))
    };
    let (mixed_status, mixed) = send(propose(&["cus_v1_aster", "cus_v1_brook", "cus_v1_hollow"])).await;
    stripe.customers.lock().unwrap().get_mut("sub_hollow").unwrap().sub_status = "past_due".into();
    let (status, refused) = send(propose(&["cus_v1_aster", "cus_v1_brook", "cus_v1_hollow"])).await;

    assert_eq!(mixed_status, Http::CREATED, "{mixed}");
    assert!(mixed["confirmation_id"].is_string());
    assert_eq!(mixed["diff"]["excluded"], json!({"cus_v1_aster": "no_eligible_subscription", "cus_v1_brook": "unpaid"}));
    assert_eq!((status, code(&refused)), (Http::CONFLICT, "conflict"), "{refused}");
    let reason = refused["error"]["message"].as_str().unwrap();
    for id in ["cus_v1_aster", "cus_v1_brook", "cus_v1_hollow"] {
        assert!(reason.contains(id), "{refused}");
    }
    assert!(refused["confirmation_id"].is_null());
    assert!(stripe.mutations.lock().unwrap().is_empty());
}

/// on postgres the stores that are SQLite tables today (switch proposals, webhooks, key makers,
/// kept idempotency answers) are refused with a clear answer, never kept in one server's memory
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_postgres_the_sqlite_only_v1_stores_are_refused() {
    let Some(pg) = crate::platform::pg_tests::app_pool().await else { return };
    let mut fx = Fx::start(Opts::default()).await;
    fx.app.gov = crate::platform::Gov::postgres(pg);
    fx.base = fixture::serve(fx.app.clone()).await;
    let put_flag = |name: &str| fx.req(M::PUT, &format!("/api/flags/{name}"), None).header("cookie", fx.cookie()).json(&json!({"on": true}));

    // a flag whose store is SQLite only cannot be turned on, and reads off even when a row says on
    let (s, b) = send(put_flag("approvals")).await;
    assert_eq!(s, Http::NOT_IMPLEMENTED, "{b}");
    flag(&fx, Flag::WebhooksOut).await;
    assert!(!fx.app.gov.flag_on(Flag::WebhooksOut, &fx.b.id).await, "off on postgres whatever the row says");
    // a flag with nothing in SQLite still turns on
    let (s, b) = send(put_flag("what_if")).await;
    assert_eq!(s, Http::OK, "{b}");
    assert_eq!(b["flags"]["what_if"], json!(true));

    // a key with a write scope needs its maker kept: refused. a read key is still made
    let (s, b) = send(fx.req(M::POST, "/api/keys", None).header("cookie", fx.cookie()).json(&json!({"scopes": ["write"]}))).await;
    assert_eq!((s, b["code"].as_str()), (Http::NOT_IMPLEMENTED, Some("unavailable")), "{b}");
    let (s, b) = send(fx.req(M::POST, "/api/keys", None).header("cookie", fx.cookie()).json(&json!({"scopes": ["read"]}))).await;
    assert_eq!(s, Http::OK, "{b}");

    // a /v1 write with an Idempotency-Key is refused; without one it reaches the handler
    let sync = || fx.req(M::POST, "/v1/sync", None).header("cookie", fx.cookie());
    let (s, b) = send(sync().header("idempotency-key", "pg-1")).await;
    assert_eq!((s, code(&b)), (Http::NOT_IMPLEMENTED, "unavailable"));
    let (s, b) = send(sync()).await;
    assert_ne!(s, Http::NOT_IMPLEMENTED, "{b}");
}

mod engine_routes;
