#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
use pricelab_sdk::{CallCost, Client, Environment, Error, GuardAction, Operation, Usage};
use serde_json::{Value, json};

#[tokio::test]
async fn a_guard_refusal_fails_open_or_caps_according_to_the_server_decision() {
    let router = Router::new().route("/api/harness/check", post(|Json(q): Json<Value>| async move {
        match q["customer"].as_str() {
            Some("downgrade") => Json(json!({"decision":"downgrade","model":"cheaper","losing":true,"reason":"lower cost"})).into_response(),
            Some("cap") => Json(json!({"decision":"cap","model":"model","losing":true,"reason":"capped"})).into_response(),
            _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
    }));
    let client = serve(router).await;
    assert_eq!(client.guard("downgrade", "model").await.unwrap(), "cheaper");
    assert!(matches!(
        client.guard("cap", "model").await,
        Err(Error::Cap { .. })
    ));
    let fallback = client.check("unavailable", "model").await;
    assert_eq!(
        (
            fallback.decision,
            fallback.model.as_str(),
            fallback.failed_open
        ),
        (GuardAction::Allow, "model", true)
    );
}

#[tokio::test]
async fn a_lost_audr_ack_is_retried_with_the_same_record_and_counted_once() {
    let ids = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let attempts = std::sync::Arc::new(AtomicUsize::new(0));
    let router = Router::new().route("/api/audr", post({
        let ids = ids.clone();
        let attempts = attempts.clone();
        move |Json(records): Json<Vec<Value>>| {
            let ids = ids.clone();
            let attempts = attempts.clone();
            async move {
                let [record] = &records[..] else { return StatusCode::BAD_REQUEST.into_response() };
                assert_eq!(record["cost"]["total_cost"], 0.025);
                assert_eq!(record["attribution"]["account_id"], "cus_fixture");
                let id = record["record_id"].as_str().unwrap();
                let inserted = ids.lock().unwrap().insert(id.to_owned());
                // Simulate a failure after the ingest is committed.
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                Json(json!({"stored":usize::from(inserted),"duplicates":usize::from(!inserted),"unpriced":0,
                    "ignored":[],"tasks":{"resolved":0,"total":1}})).into_response()
            }
        }
    }));
    let client = serve(router).await;
    let result = client
        .report_cost(CallCost {
            customer: "cus_fixture",
            feature: None,
            model: "fixture-model",
            provider: "openai",
            environment: Environment::Test,
            operation: Operation::Generation,
            usage: Usage {
                input_tokens: Some(7),
                ..Usage::default()
            },
            cost_usd: Some(0.025),
        })
        .await
        .unwrap();
    assert_eq!((result.stored, result.duplicates), (0, 1));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(ids.lock().unwrap().len(), 1);
}

async fn serve(router: Router) -> Client {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Client::new(&origin, None).unwrap()
}
