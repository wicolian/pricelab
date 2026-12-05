//! Requests pass through the production router. Stripe calls stay on a
//! loopback fixture that serves only GET responses.
use super::*;
use crate::api::key_tests::{Opts, fixture, send};
use crate::platform::{flags, roles::Role};
use axum::{Router, extract::Query, routing::get};
use reqwest::{Method as M, StatusCode as Http};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicUsize},
};

const HOST: &str = "https://billing.pipwick.example";
const CUSTOMER_A: &str = "cus_moss";
const CUSTOMER_B: &str = "cus_finch";
const INVOICE: &str = "in_moss";
const LINE: &str = "il_moss_usage";

struct Lab {
    app: App,
    area: Arc<Ws>,
    ws: String,
    other: String,
    base: String,
    key: String,
    key_id: String,
    read: String,
    signing: Arc<Signing>,
    dir: PathBuf,
    finalized: Arc<AtomicBool>,
    stripe_calls: Arc<AtomicUsize>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Lab {
    async fn new() -> Self {
        let (app, dir) = fixture::app(Opts::default());
        let (mock, finalized, stripe_calls) = stripe().await;
        {
            let mut map = app.workspaces.write().unwrap();
            for value in map.values_mut() {
                let ws = Arc::get_mut(value).unwrap();
                ws.st = ws.st.clone().for_test_server(mock).unwrap();
            }
        }
        let area = app
            .workspaces
            .read()
            .unwrap()
            .values()
            .find(|w| w.visitor)
            .unwrap()
            .clone();
        let other = crate::platform::handle(crate::api::DEFAULT_WS);
        let ws = crate::platform::handle(&area.id);
        let id = WorkspaceId::new(&area.id);
        let (_, member) = app
            .gov
            .add_member(
                &area.id,
                Role::Owner,
                "Fixture owner",
                Actor::system("embed tests"),
            )
            .await
            .unwrap();
        let scopes = [
            Scope::Read,
            Scope::PolicyRead,
            Scope::OntologyRead,
            Scope::Write,
            Scope::Embed,
        ];
        let (key, record) = app
            .keys
            .create(
                &id,
                crate::keys::Environment::Test,
                "acct_fixture",
                false,
                &scopes,
                "Embed host",
                now(),
            )
            .unwrap();
        super::super::remember_key_person(&app, &record.id, &format!("member:{}", member.id))
            .unwrap();
        let read = app
            .keys
            .create(
                &id,
                crate::keys::Environment::Test,
                "acct_fixture",
                false,
                &[Scope::Read, Scope::Embed],
                "Customer reader",
                now(),
            )
            .unwrap()
            .0;
        let signing = Arc::new(Signing::new(&STANDARD.encode([87_u8; 32])).unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = crate::api::router_with_embed(app.clone(), Some(signing.clone()));
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        seed(&area).await;
        let lab = Self {
            app,
            area,
            ws,
            other,
            base,
            key,
            key_id: record.id,
            read,
            signing,
            dir,
            finalized,
            stripe_calls,
        };
        lab.flag(Flag::Embed, true).await;
        lab.flag(Flag::EmbedEndCustomer, true).await;
        lab.flag(Flag::LedgerCheck, true).await;
        lab.flag(Flag::Approvals, true).await;
        lab
    }

    async fn flag(&self, flag: Flag, on: bool) {
        self.app
            .gov
            .set_flag(
                flag,
                flags::Scope::Workspace(self.area.id.clone()),
                on,
                Actor::system("embed tests"),
            )
            .await
            .unwrap();
    }

    async fn issue(&self, customer: Option<&str>, write: bool) -> String {
        let key = if customer.is_some() && !write {
            &self.read
        } else {
            &self.key
        };
        let (status, result) = send(
            reqwest::Client::new()
                .post(format!("{}{ISSUE}", self.base))
                .bearer_auth(key)
                .json(&json!({"audience": HOST, "customer": customer, "question:create": write})),
        )
        .await;
        assert_eq!(status, Http::CREATED, "{result}");
        assert_eq!(result["workspace"], self.ws);
        assert_eq!(result["audience"], HOST);
        assert!(!result.to_string().contains(&self.area.id));
        result["token"].as_str().unwrap().into()
    }

    fn request(&self, method: M, path: &str, token: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token)
            .header(AUDIENCE, HOST)
            .header("origin", HOST)
            .header(WORKSPACE, &self.ws)
    }

    fn margin(&self) -> String {
        format!("/v1/embed/{}/margin", self.ws)
    }

    fn customer(&self, id: &str) -> String {
        format!("/v1/embed/{}/customers/{id}", self.ws)
    }

    fn question(&self, invoice: &str, token: &str) -> reqwest::RequestBuilder {
        self.request(M::POST, &format!("/v1/invoices/{invoice}/questions"), token)
            .json(&json!({"line_id": LINE, "text": "What counts as a document review?"}))
    }
}

async fn refuse(r: reqwest::RequestBuilder, wanted: Http, code: &str) {
    let response = r.send().await.unwrap();
    assert_eq!(response.status(), wanted);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], code, "{body}");
    let object = body.as_object().unwrap();
    assert!(
        object
            .keys()
            .all(|k| matches!(k.as_str(), "error" | "code" | "message")),
        "{body}"
    );
    assert!(!body.to_string().contains("Moss & Finch"));
    assert!(!body.to_string().contains("Nightjar Studio"));
}

#[tokio::test]
async fn embed_expired_token_refuses_a_previous_valid_read() {
    let lab = Lab::new().await;
    let token = lab.issue(None, false).await;
    let response = lab
        .request(M::GET, &lab.margin(), &token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["access-control-allow-origin"], HOST);
    assert!(
        !response
            .headers()
            .contains_key("access-control-allow-credentials")
    );
    assert_eq!(response.status(), Http::OK);
    let mut expired = lab.signing.verify(&token, now()).unwrap();
    expired.expires_at = now();
    let expired = lab.signing.mint(&expired).unwrap();
    refuse(
        lab.request(M::GET, &lab.margin(), &expired),
        Http::UNAUTHORIZED,
        "invalid_key",
    )
    .await;
}

#[tokio::test]
async fn embed_workspace_and_audience_are_bound_on_every_read() {
    let lab = Lab::new().await;
    let token = lab.issue(None, false).await;
    let (status, own) = send(lab.request(M::GET, &lab.margin(), &token)).await;
    assert_eq!(status, Http::OK);
    assert_eq!(own["totals"]["customers"], 4);
    refuse(
        lab.request(M::GET, &format!("/v1/embed/{}/margin", lab.other), &token),
        Http::FORBIDDEN,
        "forbidden",
    )
    .await;
    let foreign_origin = reqwest::Client::new()
        .get(format!("{}{}", lab.base, lab.margin()))
        .bearer_auth(&token)
        .header(AUDIENCE, HOST)
        .header("origin", "https://somewhere-else.example");
    refuse(foreign_origin, Http::FORBIDDEN, "forbidden").await;
}

#[tokio::test]
async fn embed_customer_reads_only_the_customer_and_draft_in_the_claim() {
    let lab = Lab::new().await;
    let token = lab.issue(Some(CUSTOMER_A), false).await;
    let (status, own) = send(lab.request(M::GET, &lab.customer(CUSTOMER_A), &token)).await;
    assert_eq!(status, Http::OK, "{own}");
    assert_eq!(own["customer"], CUSTOMER_A);
    assert_eq!(own["invoice"]["id"], INVOICE);
    assert_eq!(own["usage"][0]["used"], 784.0);
    assert_eq!(own["change"]["new_plan"], "Studio with usage");
    assert!(!own.to_string().contains(CUSTOMER_B));
    assert!(!own.to_string().contains("Nightjar Studio"));
    refuse(
        lab.request(M::GET, &lab.customer(CUSTOMER_B), &token),
        Http::FORBIDDEN,
        "forbidden",
    )
    .await;
    refuse(
        lab.request(M::GET, &lab.margin(), &token),
        Http::FORBIDDEN,
        "forbidden",
    )
    .await;
}

#[tokio::test]
async fn embed_read_only_token_cannot_write_even_with_a_session_cookie() {
    let lab = Lab::new().await;
    let token = lab.issue(Some(CUSTOMER_A), false).await;
    refuse(lab.question(INVOICE, &token), Http::FORBIDDEN, "forbidden").await;
    let attempt = lab
        .request(M::POST, "/v1/drafts", &token)
        .header("cookie", format!("pl_ws={}", lab.area.id))
        .json(&json!({}));
    refuse(attempt, Http::FORBIDDEN, "forbidden").await;
    assert!(crate::invoice::questions(&lab.area.db, None).is_empty());
}

#[tokio::test]
async fn embed_rejects_tampering_and_revoked_issuers() {
    let lab = Lab::new().await;
    let token = lab.issue(None, false).await;
    let (body, signature) = token.split_once('.').unwrap();
    let mut bytes = URL_SAFE_NO_PAD.decode(signature).unwrap();
    bytes[0] ^= 1;
    let tampered = format!("{body}.{}", URL_SAFE_NO_PAD.encode(bytes));
    refuse(
        lab.request(M::GET, &lab.margin(), &tampered),
        Http::UNAUTHORIZED,
        "invalid_key",
    )
    .await;
    assert!(
        lab.app
            .keys
            .revoke(&WorkspaceId::new(&lab.area.id), &lab.key_id, now())
            .unwrap()
    );
    refuse(
        lab.request(M::GET, &lab.margin(), &token),
        Http::UNAUTHORIZED,
        "invalid_key",
    )
    .await;
}

#[tokio::test]
async fn embed_invoice_question_requires_permission_and_an_editable_own_invoice() {
    let lab = Lab::new().await;
    let token = lab.issue(Some(CUSTOMER_A), true).await;
    refuse(
        lab.question("in_finch", &token),
        Http::NOT_FOUND,
        "not_found",
    )
    .await;
    let credit = lab
        .request(
            M::POST,
            &format!("/api/invoices/{CUSTOMER_A}/credit"),
            &token,
        )
        .header("cookie", format!("pl_ws={}", lab.area.id))
        .json(&json!({}));
    refuse(credit, Http::FORBIDDEN, "forbidden").await;
    lab.finalized.store(true, Ordering::Relaxed);
    refuse(lab.question(INVOICE, &token), Http::NOT_FOUND, "not_found").await;
    lab.finalized.store(false, Ordering::Relaxed);
    let (status, receipt) = send(lab.question(INVOICE, &token)).await;
    assert_eq!(status, Http::CREATED, "{receipt}");
    let (status, duplicate) = send(lab.question(INVOICE, &token)).await;
    assert_eq!(status, Http::OK);
    assert_eq!(duplicate, receipt);
    assert_eq!(
        crate::invoice::questions(&lab.area.db, Some(CUSTOMER_A)).len(),
        1
    );
}

#[tokio::test]
async fn embed_feature_flag_disables_issuance_and_existing_tokens() {
    let lab = Lab::new().await;
    let token = lab.issue(None, false).await;
    lab.flag(Flag::Embed, false).await;
    let (read, body) = send(lab.request(M::GET, &lab.margin(), &token)).await;
    let (issue, _) = send(
        reqwest::Client::new()
            .post(format!("{}{ISSUE}", lab.base))
            .bearer_auth(&lab.key)
            .json(&json!({"audience":HOST})),
    )
    .await;
    assert_eq!(read, Http::FORBIDDEN, "{body}");
    assert_eq!(issue, Http::FORBIDDEN);
}

impl Lab {
    fn key_with(&self, scopes: &[Scope]) -> String {
        let id = WorkspaceId::new(&self.area.id);
        let env = crate::keys::Environment::Test;
        let made = self.app.keys.create(&id, env, "acct_fixture", false, scopes, "Host", now());
        made.unwrap().0
    }

    fn issue_with(&self, key: &str, customer: Option<&str>) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("{}{ISSUE}", self.base))
            .bearer_auth(key)
            .json(&json!({"audience": HOST, "customer": customer}))
    }

    /// Write the replay row the switch diff was made from, as a finished replay would.
    fn replay_row_for_moss(&self) {
        let mut replay: crate::replay::Replay = self.area.db.get("replay").unwrap().unwrap();
        let mut models = std::collections::BTreeMap::new();
        models.insert("studio_usage".to_owned(), vec![4100, 4250, 4360]);
        replay.rows.push(pricelab_core::replay::Row {
            customer: CUSTOMER_A.into(),
            name: "Moss & Finch".into(),
            currency: "usd".into(),
            actual_cents: vec![3700, 3800, 3900],
            models,
            ..Default::default()
        });
        self.area.db.put("replay", &replay).unwrap();
    }
}

#[tokio::test]
async fn embed_tokens_need_the_embed_scope_and_an_embed_key_never_moves_money() {
    let lab = Lab::new().await;
    let reader = lab.key_with(&[Scope::Read, Scope::PolicyRead, Scope::OntologyRead]);
    let (status, body) = send(lab.issue_with(&reader, None)).await;
    assert_eq!(status, Http::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "missing_scope", "{body}");

    let embed = lab.key_with(&[Scope::Embed]);
    let (status, issued) = send(lab.issue_with(&embed, None)).await;
    assert_eq!(status, Http::CREATED, "{issued}");
    let token = issued["token"].as_str().unwrap();
    let (status, view) = send(lab.request(M::GET, &lab.margin(), token)).await;
    assert_eq!(status, Http::OK, "{view}");
    let (status, _) = send(lab.issue_with(&embed, Some(CUSTOMER_A))).await;
    assert_eq!(status, Http::CREATED);

    // The key itself opens nothing outside the embed: no reads, no switch, no question.
    for (method, path) in [(M::GET, "/v1/margin"), (M::POST, "/v1/switches")] {
        let request = reqwest::Client::new()
            .request(method, format!("{}{path}", lab.base))
            .bearer_auth(&embed)
            .json(&json!({}));
        let (status, body) = send(request).await;
        assert_eq!(status, Http::FORBIDDEN, "{path} {body}");
    }
    let asks = reqwest::Client::new()
        .post(format!("{}{ISSUE}", lab.base))
        .bearer_auth(&embed)
        .json(&json!({"audience": HOST, "customer": CUSTOMER_A, "question:create": true}));
    let (status, body) = send(asks).await;
    assert_eq!(status, Http::FORBIDDEN, "{body}");

    // A key that holds embed and a money scope is refused at issuance and at creation.
    let mixed = lab.key_with(&[Scope::Embed, Scope::SwitchWrite]);
    let (status, body) = send(lab.issue_with(&mixed, None)).await;
    assert_eq!(status, Http::FORBIDDEN, "{body}");
    let create = |scopes: Value| {
        reqwest::Client::new()
            .post(format!("{}/api/keys", lab.base))
            .header("cookie", format!("pl_ws={}", lab.area.id))
            .json(&json!({"name": "Host", "scopes": scopes}))
    };
    let (status, body) = send(create(json!(["embed", "switch:write"]))).await;
    assert_eq!(status, Http::BAD_REQUEST, "{body}");
    let (status, body) = send(create(json!(["embed"]))).await;
    assert_eq!(status, Http::OK, "{body}");
    assert_eq!(body["scopes"], json!(["embed"]), "{body}");
}

#[tokio::test]
async fn embed_end_customer_flag_gates_customer_tokens_only() {
    let lab = Lab::new().await;
    let customer = lab.issue(Some(CUSTOMER_A), false).await;
    let workspace = lab.issue(None, false).await;
    lab.flag(Flag::EmbedEndCustomer, false).await;
    refuse(
        lab.request(M::GET, &lab.customer(CUSTOMER_A), &customer),
        Http::FORBIDDEN,
        "flag_off",
    )
    .await;
    let (status, body) = send(lab.issue_with(&lab.key, Some(CUSTOMER_A))).await;
    assert_eq!(status, Http::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "flag_off", "{body}");
    let (status, _) = send(lab.request(M::GET, &lab.margin(), &workspace)).await;
    assert_eq!(status, Http::OK);
}

#[tokio::test]
async fn embed_ledger_needs_the_money_levers_flag() {
    let lab = Lab::new().await;
    let token = lab.issue(None, false).await;
    let ledger = format!("/v1/embed/{}/ledger", lab.ws);
    refuse(lab.request(M::GET, &ledger, &token), Http::FORBIDDEN, "flag_off").await;
    lab.flag(Flag::MoneyLevers, true).await;
    let (status, body) = send(lab.request(M::GET, &ledger, &token)).await;
    assert_eq!(status, Http::OK, "{body}");
    assert_eq!(body["gap_count"], 1);
}

#[tokio::test]
async fn embed_customer_change_shows_amounts_only_with_its_replay_row() {
    let lab = Lab::new().await;
    let token = lab.issue(Some(CUSTOMER_A), false).await;
    let (status, own) = send(lab.request(M::GET, &lab.customer(CUSTOMER_A), &token)).await;
    assert_eq!(status, Http::OK, "{own}");
    assert_eq!(own["change"]["new_plan"], "Studio with usage");
    assert_eq!(own["change"]["previous"], Value::Null, "{own}");
    assert_eq!(own["change"]["projected"], Value::Null, "{own}");
    assert_eq!(own["change"]["comparison"], json!([]));
    lab.replay_row_for_moss();
    let (_, own) = send(lab.request(M::GET, &lab.customer(CUSTOMER_A), &token)).await;
    assert_eq!(own["change"]["previous"], 3900, "{own}");
    assert_eq!(own["change"]["projected"], 4360);
    assert_eq!(own["change"]["comparison"][2], json!({"previous": 3900, "projected": 4360}));
}

#[tokio::test]
async fn embed_customer_view_reuses_its_stripe_reads_for_a_minute() {
    let lab = Lab::new().await;
    let token = lab.issue(Some(CUSTOMER_A), false).await;
    let (status, first) = send(lab.request(M::GET, &lab.customer(CUSTOMER_A), &token)).await;
    assert_eq!(status, Http::OK, "{first}");
    let calls = lab.stripe_calls.load(Ordering::Relaxed);
    assert!(calls >= 3, "the first read goes to Stripe: {calls}");
    let (status, second) = send(lab.request(M::GET, &lab.customer(CUSTOMER_A), &token)).await;
    assert_eq!(status, Http::OK);
    assert_eq!(lab.stripe_calls.load(Ordering::Relaxed), calls, "no Stripe call on the second read");
    assert_eq!(second["usage"], first["usage"]);
    assert_eq!(second["invoice"], first["invoice"]);
}

#[tokio::test]
async fn embed_rate_limit_is_per_customer_and_questions_have_their_own_bucket() {
    let lab = Lab::new().await;
    let moss = lab.issue(Some(CUSTOMER_A), true).await;
    let finch = lab.issue(Some(CUSTOMER_B), true).await;
    let mut served = 0;
    loop {
        let (status, body) = send(lab.request(M::GET, &lab.customer(CUSTOMER_A), &moss)).await;
        if status == Http::TOO_MANY_REQUESTS {
            assert_eq!(body["error"]["code"], "rate_limited", "{body}");
            break;
        }
        assert_eq!(status, Http::OK, "{body}");
        served += 1;
        assert!(served <= 200, "the read bucket holds 60, plus one a second refilled");
    }
    assert!(served >= 58, "one customer gets the read bucket: {served}");
    let (status, body) = send(lab.request(M::GET, &lab.customer(CUSTOMER_B), &finch)).await;
    assert_eq!(status, Http::OK, "another customer of the same host is not slowed: {body}");
    let (status, receipt) = send(lab.question(INVOICE, &moss)).await;
    assert_eq!(status, Http::CREATED, "{receipt}");
}

#[tokio::test]
#[ignore = "local demo fixture, stays up until its owner file is removed"]
async fn embed_browser_fixture() {
    let path = PathBuf::from(std::env::var_os("PRICELAB_EMBED_FIXTURE_FILE").unwrap());
    let lab = Lab::new().await;
    lab.flag(Flag::MoneyLevers, true).await;
    // PRICELAB_EMBED_FIXTURE_CASE=replay_row writes the replay row behind the switch diff, so
    // the change card can show its amounts. Unset, the replay has no row for the customer.
    if std::env::var("PRICELAB_EMBED_FIXTURE_CASE").as_deref() == Ok("replay_row") {
        lab.replay_row_for_moss();
    }
    let config = json!({ "apiBase": lab.base, "key": lab.key, "customer": CUSTOMER_A });
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.write_all(config.to_string().as_bytes()).unwrap();
    while path.is_file() {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

async fn stripe() -> (std::net::SocketAddr, Arc<AtomicBool>, Arc<AtomicUsize>) {
    let flag = Arc::new(AtomicBool::new(false));
    let state = flag.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let router = Router::new()
        .route("/v1/subscriptions/{id}", get(|| async {
            Json(json!({"customer": CUSTOMER_A, "items":{"data":[
                {"current_period_start":now()-1_450_000, "current_period_end":now()+1_145_000,
                 "price":{"billing_scheme":"tiered","tiers_mode":"graduated","tiers":[{"unit_amount":0,"up_to":1000}],
                    "recurring":{"meter":"mtr_review"}}}
            ]}}))
        }))
        .route("/v1/billing/meters/{meter}/event_summaries", get(|Query(q): Query<HashMap<String,String>>| async move {
            assert_eq!(q.get("customer").map(String::as_str), Some(CUSTOMER_A));
            Json(json!({"data":[{"aggregated_value":"784"}], "has_more":false}))
        }))
        .route("/v1/invoices", get(|Query(q): Query<HashMap<String,String>>| async move {
            assert_eq!(q.get("customer").map(String::as_str), Some(CUSTOMER_A));
            Json(json!({"data":[draft(false)], "has_more":false}))
        }))
        .route("/v1/invoices/in_moss", get(move || {
            let state = state.clone();
            async move { Json(draft(state.load(Ordering::Relaxed))) }
        }))
        .route("/v1/invoices/in_moss/lines", get(|| async {
            Json(json!({"has_more":false,"data":[
                {"id":"il_moss_plan","description":"Studio plan","amount":3900,"quantity":1},
                {"id":LINE,"description":"Document reviews","amount":460,"quantity":23}
            ]}))
        }))
        .layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
            counter.fetch_add(1, Ordering::Relaxed);
            next.run(req)
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (address, flag, calls)
}

fn draft(finalized: bool) -> Value {
    json!({
        "id":INVOICE, "customer":CUSTOMER_A, "status":if finalized {"open"} else {"draft"},
        "currency":"usd", "total":4360, "automatically_finalizes_at":now()+864_000
    })
}

async fn seed(ws: &Ws) {
    use crate::playground::{BillRow, CustomerRow, Tables, UsageRow};
    use pricelab_core::levers::{Action, Basis, Checked, Finding, Lever, Report, Status};
    let people = [
        (CUSTOMER_A, "Moss & Finch", "Studio", 39.0, 9.0),
        (CUSTOMER_B, "Nightjar Studio", "Studio", 39.0, 56.0),
        ("cus_willow", "Willow Ferry", "Team", 82.0, 22.0),
        ("cus_grove", "Grove Lane Cooperative", "Team", 82.0, 11.0),
    ];
    let mut t = Tables::default();
    t.meters
        .insert("document_reviews".into(), "Document reviews".into());
    t.meters
        .insert("assistant_messages".into(), "Assistant messages".into());
    for (id, name, plan, billed, cost) in people {
        t.customers.push(CustomerRow {
            id: id.into(),
            name: name.into(),
            plan: plan.into(),
            seats: 1,
        });
        for (month, multiplier) in [(1, 0.8), (2, 0.9), (3, 1.0)] {
            t.bills.push(BillRow {
                customer: id.into(),
                month,
                billed_usd: billed,
                paid_usd: None,
            });
            for (meter, units, factor) in [
                ("document_reviews", 600.0, 0.7),
                ("assistant_messages", 1100.0, 0.3),
            ] {
                t.usage.push(UsageRow {
                    customer: id.into(),
                    month,
                    meter: meter.into(),
                    units: units * multiplier,
                    ai_cost_usd: cost * factor * multiplier,
                });
            }
        }
    }
    let mut snapshot = crate::playground::to_snapshot(&t, now()).unwrap();
    snapshot
        .meters
        .iter_mut()
        .find(|m| m.event_name == "document_reviews")
        .unwrap()
        .id = "mtr_review".into();
    for window in &mut snapshot.windows {
        window.label = chrono::DateTime::from_timestamp(window.start, 0)
            .unwrap()
            .format("%b")
            .to_string();
    }
    snapshot.customers[0].subscription_id = Some("sub_moss".into());
    let analysis = crate::margin::analyse(&snapshot, &ws.db).unwrap();
    let proposals = crate::pricing::generate(
        &ws.id,
        &ws.cfg,
        &snapshot,
        &analysis,
        None,
        60.0,
        &mut |_| {},
    )
    .await
    .unwrap();
    let status = Status {
        lever: Lever::Unbilled,
        checked: Checked::Found,
        reason: "Recorded usage exceeded billed usage in the last check.".into(),
        fix: None,
        notes: vec![],
        short_of_target: None,
    };
    let finding = Finding {
        id: "gap-finch".into(),
        lever: Lever::Unbilled,
        customer: CUSTOMER_B.into(),
        customer_name: "Nightjar Studio".into(),
        month: 2,
        month_label: snapshot.windows[2].label.clone(),
        found_cents: 460,
        basis: Basis::Confirmed,
        explanation: "23 document reviews were recorded above the billed quantity.".into(),
        numbers: json!({}),
        action: Action {
            kind: "draft_invoice_item".into(),
            steps: "Inspect the recorded reviews.".into(),
            route: "/see/ledger".into(),
            needs_approval: true,
        },
    };
    let report = Report {
        as_of: snapshot.as_of,
        windows: snapshot.windows.clone(),
        target_bps: 6000,
        findings: vec![finding],
        statuses: vec![status],
        over_billed: vec![],
    };
    ws.db
        .put(
            crate::levers::KEY,
            &crate::levers::Stored {
                run_at: now(),
                synced_at: snapshot.synced_at,
                target_bps: 6000,
                stripe_calls: 0,
                report,
            },
        )
        .unwrap();
    ws.db.put("snapshot", &snapshot).unwrap();
    ws.db.put("analysis", &analysis).unwrap();
    ws.db.put("proposals", &proposals).unwrap();
    use crate::replay::{ModelResult, Replay};
    let replay = Replay {
        status: "done".into(),
        started_at: now() - 120,
        finished_at: now() - 60,
        proposals_hash: proposals.hash.clone(),
        done: 12,
        total: 12,
        baseline: ModelResult {
            id: "today".into(),
            name: "Current pricing".into(),
            margin_pct: analysis.totals.margin_pct,
            loss_customers: analysis.totals.loss_customers,
            ..Default::default()
        },
        results: proposals
            .models
            .iter()
            .map(|model| ModelResult {
                id: model.id.clone(),
                name: model.name.clone(),
                margin_pct: 59.0,
                loss_customers: 1,
                priced_by: pricelab_core::engine::PricedBy::Engine,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    ws.db.put("replay", &replay).unwrap();
    crate::harness::save_rule(
        &ws.db,
        &crate::harness::Rule {
            action: crate::harness::Action::Downgrade,
            cheaper_model: Some("pipwick-small".into()),
            source_models: vec!["pipwick-large".into()],
        },
    )
    .unwrap();
    let start = now() + 1_145_000;
    ws.db
        .put(
            "switch_run",
            &crate::switch::Run {
                id: "run_fixture".into(),
                status: "done".into(),
                schedules: vec![(CUSTOMER_A.into(), "sched_moss".into(), start)],
                ..Default::default()
            },
        )
        .unwrap();
    ws.db.put("v1_switches", &json!([{
        "id":"sw_fixture","status":"done","confirm_hash":"","created_at":now()-120,
        "expires_at":now()+300,"proposed_by":"member:finance","confirmed_by":"member:admin",
        "confirmed_at":now()-60,"self_approved":false,"run_id":"run_fixture",
        "diff":{"replay_id":format!("rpl_{}", replay.started_at),"drafts_hash":proposals.hash,
            "model":"studio_usage","model_name":"Studio with usage","customers":[CUSTOMER_A],
            "rows":[{"customer":CUSTOMER_A,"name":"Moss & Finch","pays_now_cents":3900,"would_pay_cents":4360}],
            "rules_version":"fixture"}
    }])).unwrap();
}
