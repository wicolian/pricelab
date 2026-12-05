//! feature flags over real http: off by default, changed only by who may,
//! one workspace's value never reaches another, and every change is in the audit log.

use super::key_tests::{Fx, Opts, send};
use super::*;
use reqwest::StatusCode as Http;

const LEGACY: &str = "legacy-ingest-token-fixture";

async fn put(fx: &Fx, flag: &str, body: Value, cookie: Option<String>, bearer: Option<&str>) -> (Http, Value) {
    let mut r = fx.req(reqwest::Method::PUT, &format!("/api/flags/{flag}"), bearer).json(&body);
    if let Some(c) = cookie {
        r = r.header("cookie", c);
    }
    send(r).await
}

#[tokio::test]
async fn every_flag_is_off_until_a_workspace_owner_turns_it_on_for_that_workspace_only() {
    let fx = Fx::start(Opts::default()).await;
    let (status, before) = fx.get("/api/flags", None, Some(fx.cookie())).await;
    assert_eq!(status, Http::OK);
    for f in ["embed", "ledger_check", "ontology_approve", "what_if", "harness_enforce"] {
        assert_eq!(before["flags"][f], json!(false), "{f} must start off");
    }

    let (status, after) = put(&fx, "what_if", json!({"on": true}), Some(fx.cookie()), None).await;
    assert_eq!(status, Http::OK, "{after}");
    assert_eq!(after["flags"]["what_if"], json!(true));
    assert_eq!(after["detail"]["what_if"]["source"], json!("workspace"));
    // read again on the next request: no restart, no cache
    assert_eq!(fx.get("/api/flags", None, Some(fx.cookie())).await.1["flags"]["what_if"], json!(true));
    assert!(fx.app.gov.flag_on(crate::platform::flags::Flag::WhatIf, &fx.b.id).await);

    // the server's own workspace did not change
    assert_eq!(fx.get("/api/flags", None, None).await.1["flags"]["what_if"], json!(false));

    // the change is the visitor workspace's first audit row, and the chain holds
    let rows = fx.app.gov.audit(&fx.b.id).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "flag.changed");
    assert_eq!(rows[0].target_id, "what_if");
    assert_eq!(rows[0].detail["on"], json!(true));
    assert_eq!(rows[0].actor.role, "owner");
    assert!(crate::platform::audit::verify(&rows).is_ok());
    assert!(fx.app.gov.audit(DEFAULT_WS).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_demo_workspace_api_keys_and_unknown_flags_cannot_change_a_flag() {
    let fx = Fx::start(Opts { demo: true, ..Default::default() }).await;
    let (status, _) = put(&fx, "embed", json!({"on": true}), None, None).await;
    assert_eq!(status, Http::FORBIDDEN, "the demo is look-only");
    assert_eq!(fx.get("/api/flags", None, None).await.1["flags"]["embed"], json!(false));
    assert!(fx.app.gov.audit(DEFAULT_WS).await.unwrap().is_empty(), "a refused change writes no audit row");

    let key = super::key_tests::fixture::mint(&fx, Some(fx.cookie()), None).await;
    let (status, _) = put(&fx, "embed", json!({"on": true}), Some(fx.cookie()), Some(&key)).await;
    assert_eq!(status, Http::FORBIDDEN, "api keys have scopes, never a role");

    let (status, _) = put(&fx, "not_a_flag", json!({"on": true}), Some(fx.cookie()), None).await;
    assert_eq!(status, Http::NOT_FOUND);
    // a global change without the server owner token: no route for it (owner token unset)
    let (status, _) = put(&fx, "embed", json!({"on": true, "scope": "global"}), Some(fx.cookie()), None).await;
    assert_eq!(status, Http::NOT_FOUND);
    assert_eq!(fx.get("/api/flags", None, Some(fx.cookie())).await.1["flags"]["embed"], json!(false));
}

#[tokio::test]
async fn with_an_ingest_token_set_only_its_holder_changes_the_servers_own_workspace() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    let (status, _) = put(&fx, "embed", json!({"on": true}), None, None).await;
    assert_eq!(status, Http::UNAUTHORIZED);
    let (status, body) = put(&fx, "embed", json!({"on": true}), None, Some(LEGACY)).await;
    assert_eq!(status, Http::OK, "{body}");
    assert_eq!(body["flags"]["embed"], json!(true));
    // the visitor is untouched
    assert_eq!(fx.get("/api/flags", None, Some(fx.cookie())).await.1["flags"]["embed"], json!(false));
}

#[tokio::test]
async fn with_an_ingest_token_set_members_and_audit_of_the_servers_own_workspace_need_it() {
    let fx = Fx::start(Opts { legacy: true, ..Default::default() }).await;
    for path in ["/api/members", "/api/audit"] {
        assert_eq!(fx.get(path, None, None).await.0, Http::UNAUTHORIZED, "{path} without the token");
        assert_eq!(fx.get(path, Some(LEGACY), None).await.0, Http::OK, "{path} with the token");
    }
}
