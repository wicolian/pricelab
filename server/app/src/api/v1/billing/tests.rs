use super::*;
use crate::{
    api::{
        DEFAULT_WS,
        key_tests::{Fx, Opts, fixture, send},
        make_csv_ws,
    },
    db::CostEvent,
    platform::{audit::Actor, flags, roles::Role},
};
use axum::{
    Router,
    extract::{Query, State},
    http::Uri,
    routing::get,
};
use reqwest::{Method, StatusCode as Http};
use serde_json::Value;
use std::{collections::HashMap, net::SocketAddr, sync::Arc};

const AS_OF: &str = "2026-10-01";
const CUSTOMERS: &str = include_str!("../../../../tests/fixtures/csv_billing/customers.csv");
const PRICES: &str = include_str!("../../../../tests/fixtures/csv_billing/prices.csv");
const INVOICES: &str = include_str!("../../../../tests/fixtures/csv_billing/invoices.csv");
const USAGE: &str = include_str!("../../../../tests/fixtures/csv_billing/usage.csv");
const LINES: &str = include_str!("../../../../tests/fixtures/csv_billing/invoice_lines.csv");
const JSON: &str = include_str!("../../../../tests/fixtures/csv_billing/push.json");
const STRIPE: &str = include_str!("../../../../tests/fixtures/csv_billing/stripe-responses.json");

#[test]
fn import_openapi_schemas_preserve_the_existing_price_and_receipt() {
    let doc: Value = serde_json::from_str(&crate::api::v1::openapi::spec_json()).unwrap();
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["Price"]["properties"]["price_cents"]["type"],
        "integer"
    );
    assert_eq!(schemas["Receipt"]["properties"]["steps"]["type"], "array");
    assert_eq!(
        schemas["BillingImportPrice"]["properties"]["monthly_cents"]["type"],
        "integer"
    );
    assert_eq!(
        schemas["BillingImportReceipt"]["properties"]["import_id"]["type"],
        "string"
    );
}

async fn replay(
    State(cassette): State<Value>,
    uri: Uri,
    Query(q): Query<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let mut key = uri.path().to_string();
    if let Some(clock) = q.get("test_clock") {
        key.push_str(&format!("?test_clock={clock}"));
    }
    if let Some(id) = q.get("customer") {
        key.push_str(&format!("?customer={id}"));
        if uri.path() == "/v1/invoices" && q.get("status").is_some_and(|s| s == "open") {
            key.push_str("&status=open");
        }
    }
    match cassette.get(&key) {
        Some(body) => (StatusCode::OK, Json(body.clone())),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"unrecorded_request": key})),
        ),
    }
}

async fn stripe_fixture() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new()
        .fallback(get(replay))
        .with_state(serde_json::from_str(STRIPE).unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, task)
}

async fn lab(stripe_fixture: Option<SocketAddr>) -> Fx {
    let (app, dir) = fixture::app(Opts {
        legacy: true,
        ..Opts::default()
    });
    {
        let mut map = app.workspaces.write().unwrap();
        let old = &map[DEFAULT_WS];
        let mut cfg = old.cfg.clone();
        cfg.stripe_key = None;
        let csv = make_csv_ws(DEFAULT_WS, cfg, old.db.clone(), false).unwrap();
        map.insert(DEFAULT_WS.into(), Arc::new(csv));
        if let Some(addr) = stripe_fixture {
            let b = Arc::get_mut(map.values_mut().find(|w| w.visitor).unwrap()).unwrap();
            b.st = b.st.clone().for_test_server(addr).unwrap();
            b.billing = Arc::new(crate::sync::stripe_billing(
                &b.st.clone().read_only(),
                &b.cfg,
            ));
        }
    }
    Fx::serve(app, dir).await
}

async fn owner_flag(fx: &Fx, flag: Flag, on: bool) {
    let path = format!("/api/flags/{}", flag.as_str());
    let (status, body) = send(
        fx.req(Method::PUT, &path, fx.app.ingest_token.as_deref())
            .json(&json!({"on": on})),
    )
    .await;
    assert_eq!(
        (status, &body["flags"][flag.as_str()]),
        (Http::OK, &json!(on)),
        "{body}"
    );
}

fn multipart(customers: &str, invoices: &str) -> (String, String) {
    let boundary = "pricelab-fixture-boundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"as_of\"\r\n\r\n{AS_OF}\r\n"
    );
    for (name, data) in [
        ("customers", customers),
        ("prices", PRICES),
        ("invoices", invoices),
        ("usage", USAGE),
        ("invoice_lines", LINES),
    ] {
        body.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{name}.csv\"\r\nContent-Type: text/csv\r\n\r\n{data}\r\n",
        ));
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    (format!("multipart/form-data; boundary={boundary}"), body)
}

fn upload_request(
    fx: &Fx,
    token: &str,
    customers: &str,
    invoices: &str,
) -> reqwest::RequestBuilder {
    let (ct, body) = multipart(customers, invoices);
    fx.req(Method::POST, UPLOAD, Some(token))
        .header("content-type", ct)
        .body(body)
}

fn push_request(fx: &Fx, token: Option<&str>) -> reqwest::RequestBuilder {
    fx.req(Method::POST, PUSH, token)
        .header("content-type", "application/json")
        .body(JSON)
}

async fn outcome(fx: &Fx, key: &str, path: &str) -> Value {
    let (status, body) = fx.get(path, Some(key), None).await;
    assert_eq!(status, Http::OK, "{body}");
    body
}

fn seed_costs(ws: &Ws) {
    let rows = [
        ("cus_redwillow", 1_784_505_600, 13_500_000),
        ("cus_redwillow", 1_787_184_000, 13_500_000),
        ("cus_redwillow", 1_789_862_400, 13_500_000),
        ("cus_foxthimble", 1_790_380_800, 2_120_000),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (customer, ts, micros))| CostEvent {
        id: format!("fixture_cost_{i}"),
        customer: customer.into(),
        feature: "workshop_run".into(),
        model: "fictional-model".into(),
        ts,
        cost_micros: micros,
        input_tokens: 2,
        output_tokens: 1,
    })
    .collect::<Vec<_>>();
    ws.db.insert_costs(&rows).unwrap();
}

#[tokio::test]
async fn csv_upload_json_push_and_replayed_stripe_responses_give_the_same_money_findings() {
    let (address, stripe_task) = stripe_fixture().await;
    let fx = lab(Some(address)).await;
    owner_flag(&fx, Flag::CsvBilling, true).await;
    owner_flag(&fx, Flag::MoneyLevers, true).await;
    fx.app
        .gov
        .set_flag(
            Flag::MoneyLevers,
            flags::Scope::Workspace(fx.b.id.clone()),
            true,
            Actor::system("fixture"),
        )
        .await
        .unwrap();
    let csv = fixture::mint(&fx, None, Some(&["read", "write"])).await;
    let stripe = fixture::mint(&fx, Some(fx.cookie()), Some(&["read", "write"])).await;
    seed_costs(&fx.a);
    seed_costs(&fx.b);

    let (status, receipt) = send(upload_request(&fx, &csv, CUSTOMERS, INVOICES)).await;
    assert_eq!(status, Http::OK, "{receipt}");
    assert_eq!(
        (
            &receipt["source"],
            &receipt["customers"],
            &receipt["invoices"]
        ),
        (&json!("csv"), &json!(2), &json!(6))
    );
    let (status, read) = send(fx.req(Method::POST, "/v1/sync", Some(&stripe))).await;
    assert_eq!(status, Http::OK, "{read}");
    assert!(read["stripe_calls"].as_u64().unwrap() >= 10);

    let csv_margin = outcome(&fx, &csv, "/v1/margin").await;
    let stripe_margin = outcome(&fx, &stripe, "/v1/margin").await;
    assert_eq!(csv_margin, stripe_margin);
    // One $10 plan costs $13.50 each month. The other plan invoices $100 each month
    // and incurs $2.12 AI cost after its last payment fell due.
    assert_eq!(csv_margin["billed_cents"], 33_000);
    assert_eq!(csv_margin["ai_cost_cents"], 4_262);
    assert_eq!(csv_margin["loss_per_month_cents"], 350);
    assert_eq!(csv_margin["customers_losing_money"], 1);
    assert_eq!(csv_margin["gross_margin_pct"], 87.1);

    let csv_levers = outcome(&fx, &csv, "/v1/levers").await;
    let stripe_levers = outcome(&fx, &stripe, "/v1/levers").await;
    assert_eq!(csv_levers["stripe_calls"], 0);
    assert!(stripe_levers["stripe_calls"].as_u64().unwrap() > 0);
    assert_eq!(csv_levers["money_found"], stripe_levers["money_found"]);
    assert_eq!(csv_levers["over_billed"], stripe_levers["over_billed"]);
    let stored = |ws: &Ws| {
        ws.db
            .get::<crate::levers::Stored>(crate::levers::KEY)
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        json!(stored(&fx.a).report.findings),
        json!(stored(&fx.b).report.findings)
    );
    // $10.50 loss, six unbilled runs at $0.40, and $2.12 since the missed payment.
    // Rounded down by customer and check per month: 350 + 80 + 70 cents.
    assert_eq!(csv_levers["money_found"]["trailing_cents"], 1_502);
    assert_eq!(csv_levers["money_found"]["monthly_cents"], 500);
    let findings = csv_levers["findings"].as_array().unwrap();
    assert_eq!(
        findings
            .iter()
            .map(|f| f["found_cents"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1_050, 240, 212]
    );
    let mut projected = stripe_levers["findings"].clone();
    let gap = &mut projected[1];
    assert!(
        gap["explanation"]
            .as_str()
            .unwrap()
            .contains("Stripe meter")
    );
    assert_eq!(
        findings[1]["action"]["steps"],
        "Review the missing units and any adjustment in your billing system."
    );
    assert_eq!(findings[1]["action"]["route"], "");
    gap["action"]["steps"] = findings[1]["action"]["steps"].clone();
    gap["action"]["route"] = json!("");
    gap["explanation"] = json!(
        gap["explanation"]
            .as_str()
            .unwrap()
            .replace("Stripe meter", "imported meter")
    );
    assert_eq!(csv_levers["findings"], projected);

    let (status, receipt) = send(push_request(&fx, Some(&csv))).await;
    assert_eq!(status, Http::OK, "{receipt}");
    let (status, sync) = send(fx.req(Method::POST, "/v1/sync", Some(&csv))).await;
    assert_eq!(status, Http::OK, "{sync}");
    assert_eq!(sync["stripe_calls"], 0);
    assert_eq!(sync["margin"], csv_margin);
    assert_eq!(
        outcome(&fx, &csv, "/v1/levers").await["findings"],
        csv_levers["findings"]
    );
    stripe_task.abort();
}

#[tokio::test]
async fn csv_billing_refuses_other_workspaces_read_keys_viewers_anonymous_and_flag_off() {
    let fx = lab(None).await;
    let write = fixture::mint(&fx, None, Some(&["read", "write"])).await;
    let read = fixture::mint(&fx, None, Some(&["read"])).await;
    let visitor = fixture::mint(&fx, Some(fx.cookie()), Some(&["read", "write"])).await;
    let (viewer, _) = fx
        .app
        .gov
        .add_member(
            DEFAULT_WS,
            Role::Viewer,
            "Read only",
            Actor::system("fixture"),
        )
        .await
        .unwrap();
    let (status, body) = send(push_request(&fx, Some(&write))).await;
    assert_eq!(
        (status, &body["code"]),
        (Http::FORBIDDEN, &json!("flag_off"))
    );
    assert_eq!(
        send(upload_request(&fx, &write, CUSTOMERS, INVOICES))
            .await
            .0,
        Http::FORBIDDEN
    );
    owner_flag(&fx, Flag::CsvBilling, true).await;

    for (request, code) in [
        (push_request(&fx, None), "invalid_key"),
        (push_request(&fx, Some(&read)), "missing_scope"),
        (push_request(&fx, Some(&viewer)), "forbidden_role"),
        (
            push_request(&fx, Some(&visitor)).header("x-pricelab-workspace", DEFAULT_WS),
            "not_found",
        ),
        (
            push_request(&fx, Some(&write)).header("x-pricelab-workspace", &fx.b.id),
            "not_found",
        ),
        (push_request(&fx, Some(&visitor)), "conflict"),
    ] {
        let (status, body) = send(request).await;
        assert!(status.is_client_error(), "{status} {body}");
        assert_eq!(body["code"], code, "{status} {body}");
    }
    for token in [&read, &visitor] {
        let (status, body) = fx.get("/v1/margin", Some(token), None).await;
        assert_eq!(
            (status, &body["code"]),
            (Http::CONFLICT, &json!("not_ready"))
        );
    }
    let first =
        send(push_request(&fx, Some(&write)).header("idempotency-key", "csv-fixture-first")).await;
    assert_eq!(first.0, Http::OK, "{}", first.1);
    let repeated =
        send(push_request(&fx, Some(&write)).header("idempotency-key", "csv-fixture-first")).await;
    assert_eq!(repeated, first);
    assert_eq!(
        fx.get("/v1/margin", Some(&visitor), None).await.0,
        Http::CONFLICT
    );
    owner_flag(&fx, Flag::CsvBilling, false).await;
    let (status, body) =
        send(push_request(&fx, Some(&write)).header("idempotency-key", "csv-fixture-first")).await;
    assert_eq!(
        (status, &body["code"]),
        (Http::FORBIDDEN, &json!("flag_off"))
    );
}

#[tokio::test]
async fn csv_bad_rows_identify_the_column_and_keep_the_previously_published_margin() {
    let fx = lab(None).await;
    owner_flag(&fx, Flag::CsvBilling, true).await;
    let key = fixture::mint(&fx, None, Some(&["read", "write"])).await;
    let good = send(upload_request(&fx, &key, CUSTOMERS, INVOICES)).await;
    assert_eq!(good.0, Http::OK, "{}", good.1);
    let before = outcome(&fx, &key, "/v1/margin").await;

    let bad_number = INVOICES.replace("paid,1000,1000", "paid,10.25,1000");
    let bad_customer = INVOICES.replace("cus_foxthimble", "cus_missing");
    let bad_quote = CUSTOMERS.replace("\"Redwillow, Maps\"", "\"Redwillow, Maps\"x");
    for (customers, invoices, file, row, column) in [
        (CUSTOMERS, bad_number.as_str(), "invoices", 2, "total_cents"),
        (
            CUSTOMERS,
            bad_customer.as_str(),
            "invoices",
            5,
            "customer_id",
        ),
        (bad_quote.as_str(), INVOICES, "customers", 2, "name"),
    ] {
        let (status, body) = send(upload_request(&fx, &key, customers, invoices)).await;
        assert_eq!(status, Http::UNPROCESSABLE_ENTITY, "{body}");
        let detail = &body["error"]["issues"][0];
        assert_eq!(
            (&detail["file"], &detail["row"], &detail["column"]),
            (&json!(file), &json!(row), &json!(column)),
            "{body}"
        );
        assert!(detail["reason"].as_str().is_some_and(|s| !s.is_empty()));
    }
    let (content_type, data) = multipart(CUSTOMERS, INVOICES);
    let mut data = data.into_bytes();
    let index = data
        .windows(b"Redwillow".len())
        .position(|s| s == b"Redwillow")
        .unwrap();
    data[index] = 0xff;
    let (status, body) = send(
        fx.req(Method::POST, UPLOAD, Some(&key))
            .header("content-type", content_type)
            .body(data),
    )
    .await;
    assert_eq!(status, Http::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"]["issues"][0],
        json!({
            "file": "customers", "row": 2, "column": "name", "reason": "Save the field as UTF-8"
        })
    );
    assert_eq!(outcome(&fx, &key, "/v1/margin").await, before);

    // Replacing a full import keeps a single copy of each invoice, including on retry.
    let amended = INVOICES.replace("paid,1000,1000", "paid,1200,1200");
    for _ in 0..2 {
        let (status, body) = send(upload_request(&fx, &key, CUSTOMERS, &amended)).await;
        assert_eq!(status, Http::OK, "{body}");
        assert_eq!(
            outcome(&fx, &key, "/v1/margin").await["billed_cents"],
            33_600
        );
    }
}
