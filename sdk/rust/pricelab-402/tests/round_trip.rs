#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used)]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use mpp::protocol::core::Base64UrlJson;
use pricelab_402::{
    NoRoutes, QUOTE_ID_HEADER, Sandbox, SimulationKey, TEST_KEY_HEADER, TEST_RECEIPT_HEADER,
};
use pricelab_sdk::{Client, PaidRequest, QuoteRequest};
use serde_json::{Value, json};
use x402_types::util::Base64Bytes;

const ID: &str = "pq_00000000000000000000000000000001";

#[tokio::test]
async fn sandbox_retries_keep_one_receipt_and_one_handler_execution() {
    let posts = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let source = Router::new()
        .route("/v1/quotes", post(|Json(q): Json<QuoteRequest>| async move {
            assert_eq!((q.feature.as_str(), q.expected_cost_micros), ("app_events", 20_001));
            (StatusCode::CREATED, Json(quote()))
        }))
        .route("/v1/paid-requests", post({
            let posts = posts.clone();
            move |headers: HeaderMap, Json(paid): Json<PaidRequest>| {
                let posts = posts.clone();
                async move {
                    assert_eq!(paid.quote_id, ID);
                    assert_eq!((paid.amount_cents, paid.currency.as_str()), (6, "usd"));
                    assert_eq!(headers["idempotency-key"].to_str().unwrap(), paid.payment_reference);
                    // First ack is interrupted. The same idempotency key must be reused.
                    if posts.fetch_add(1, Ordering::SeqCst) == 0 {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    (StatusCode::CREATED, Json(json!({
                        "quote_id": paid.quote_id, "payment_reference": paid.payment_reference,
                        "recorded_at": 1_796_472_000, "mode": "simulation", "price": sandbox_price(),
                    }))).into_response()
                }
            }
        }));
    let api = Client::new(&serve(source).await, None).unwrap();
    let key = SimulationKey::generate();
    let input = QuoteRequest {
        feature: "app_events".into(),
        expected_cost_micros: 20_001,
        customer: None,
    };
    let handler = get({
        let calls = calls.clone();
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { "done" }
        }
    });
    let sandbox = Sandbox::new(api, input, key.clone());
    assert!(matches!(
        sandbox.protect(Router::<()>::new()),
        Err(NoRoutes)
    ));
    let protected = sandbox
        .protect(Router::new().route("/answer", handler))
        .unwrap();
    let url = format!("{}/answer", serve(protected).await);
    let http = reqwest::Client::new();
    let id = get_challenge(&http, &url).await;

    assert_refused_retries(&http, &url, &id, &key).await;
    assert_eq!(
        (posts.load(Ordering::SeqCst), calls.load(Ordering::SeqCst)),
        (0, 0)
    );

    let paid = || {
        http.get(&url)
            .header(QUOTE_ID_HEADER, &id)
            .header(TEST_KEY_HEADER, key.expose())
            .send()
    };
    let (first, second) = tokio::join!(paid(), paid());
    let mut statuses = Vec::new();
    for response in [first.unwrap(), second.unwrap()] {
        statuses.push(response.status());
        if response.status() == StatusCode::OK {
            assert_eq!(
                response.headers()[TEST_RECEIPT_HEADER].to_str().unwrap(),
                format!("test_{ID}")
            );
            assert_eq!(response.text().await.unwrap(), "done");
        }
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(
        (posts.load(Ordering::SeqCst), calls.load(Ordering::SeqCst)),
        (2, 1)
    );
}

async fn get_challenge(http: &reqwest::Client, url: &str) -> String {
    let challenge = http.get(url).send().await.unwrap();
    assert_eq!(challenge.status(), StatusCode::PAYMENT_REQUIRED);
    assert_eq!(challenge.headers()["cache-control"], "no-store");
    assert!(challenge.headers().contains_key("payment-required"));
    assert!(
        challenge.headers()["www-authenticate"]
            .to_str()
            .unwrap()
            .starts_with("Payment ")
    );
    let id = challenge.headers()[QUOTE_ID_HEADER]
        .to_str()
        .unwrap()
        .to_owned();
    let price: Value = challenge.json().await.unwrap();
    assert_eq!(price["price"]["price_cents"], 6);
    id
}

async fn assert_refused_retries(http: &reqwest::Client, url: &str, id: &str, key: &SimulationKey) {
    let bad = http
        .get(url)
        .header(QUOTE_ID_HEADER, id)
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::FORBIDDEN);
    let protocol = http
        .get(url)
        .header("payment-signature", "fixture")
        .send()
        .await
        .unwrap();
    assert_eq!(protocol.status(), StatusCode::BAD_REQUEST);
    let different_resource = http
        .get(format!("{url}?changed=1"))
        .header(QUOTE_ID_HEADER, id)
        .header(TEST_KEY_HEADER, key.expose())
        .send()
        .await
        .unwrap();
    assert_eq!(different_resource.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_challenge_with_a_different_body_and_header_is_refused() {
    let source = Router::new().route(
        "/v1/quotes",
        post(|| async {
            let mut mismatched = quote();
            mismatched["x402"]["accepts"][0]["payTo"] = json!("different_recipient");
            (StatusCode::CREATED, Json(mismatched))
        }),
    );
    let api = Client::new(&serve(source).await, None).unwrap();
    let input = QuoteRequest {
        feature: "app_events".into(),
        expected_cost_micros: 20_001,
        customer: None,
    };
    let sandbox = Sandbox::new(api, input, SimulationKey::generate());
    let router = sandbox
        .protect(Router::new().route("/answer", get(|| async { "done" })))
        .unwrap();
    let response = reqwest::get(format!("{}/answer", serve(router).await))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(!response.headers().contains_key("payment-required"));
    assert!(!response.headers().contains_key("www-authenticate"));
}

fn sandbox_price() -> Value {
    json!({
        "feature":"app_events", "unit":"one app_events meter event", "price_cents":6,
        "expected_cost_micros":20_001, "target_margin_bps":6000, "customer":null, "currency":"usd"
    })
}

fn quote() -> Value {
    let expires = (chrono::Utc::now() + chrono::TimeDelta::minutes(5)).to_rfc3339();
    let request = Base64UrlJson::from_value(&json!({"amount":"6", "currency":"usd", "decimals":2,
        "methodDetails":{"networkId":"profile_pricelab_fixture","paymentMethodTypes":["card"]}}))
    .unwrap();
    let x402 = json!({"x402Version":2, "resource":{"url":"https://sandbox.pricelab.invalid/agent-request"},
        "accepts":[{"scheme":"exact","network":"eip155:84532","amount":"60000",
                    "asset":"0x036CbD53842c5426634e7929541eC2318f3dCF7e",
                    "payTo":"0x0000000000000000000000000000000000000000","maxTimeoutSeconds":300}]});
    let encoded = Base64Bytes::encode(serde_json::to_vec(&x402).unwrap());
    json!({
        "id":ID, "expires_at":expires, "mode":"simulation", "price":sandbox_price(), "x402":x402,
        "payment_required":encoded.to_string(), "mpp":{},
        "www_authenticate":format!(
            "Payment id=\"{ID}\", realm=\"sandbox.pricelab.invalid\", method=\"stripe\", intent=\"charge\", request=\"{}\", expires=\"{expires}\", header=\"Payment-Authorization\"",
            request.raw()
        ),
    })
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    origin
}
