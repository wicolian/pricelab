//! export (T13) and delete (T14) over real http, plus the health check and metrics.

use super::key_tests::{Fx, Opts};
use super::role_tests::{call, invite};
use super::*;
use reqwest::Method as M;
use reqwest::StatusCode as Http;

fn ev(id: &str, customer: &str) -> pricelab_core::cost::CostEvent {
    pricelab_core::cost::CostEvent { id: id.into(), customer: customer.into(), feature: "chat".into(), model: "m".into(), input_tokens: 1, output_tokens: 1, cost_micros: 42, ts: 1_000 }
}

/// serve the same app again with a changed governed store (a new port)
async fn serve_again(fx: &mut Fx) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fx.base = format!("http://{}", listener.local_addr().unwrap());
    let served = fx.app.clone();
    tokio::spawn(async move { axum::serve(listener, router(served)).await.unwrap() });
}

#[tokio::test]
async fn an_export_holds_this_workspaces_rows_and_no_other_workspaces() {
    let fx = Fx::start(Opts::default()).await;
    fx.b.db.put("pricing_context", &json!({"note": "visitor b"})).unwrap();
    fx.b.db.insert_costs(&[ev("b-1", "cus_b")]).unwrap();
    fx.a.db.put("pricing_context", &json!({"note": "server a"})).unwrap();
    fx.a.db.insert_costs(&[ev("a-1", "cus_a"), ev("a-2", "cus_a")]).unwrap();

    let (status, body) = call(&fx, M::GET, "/api/workspace/export", None, Some(fx.cookie()), json!({})).await;
    assert_eq!(status, Http::OK, "{body}");
    assert_eq!(body["format"], "pricelab.workspace-export.v1");
    assert_eq!(body["workspace"], json!(fx.b.id));
    assert_eq!(body["counts"]["cost_events"], 1);
    let text = body.to_string();
    assert!(text.contains("visitor b") && text.contains("cus_b"));
    assert!(!text.contains("server a") && !text.contains("cus_a"), "nothing from the server's own workspace");
    assert_eq!(body["audit_log"]["intact"], true);
    // the export itself is on the record
    let rows = fx.app.gov.audit(&fx.b.id).await.unwrap();
    assert_eq!(rows.last().map(|e| e.action.as_str()), Some("workspace.exported"));

    // finance may export; a viewer and a developer may not
    let (finance, _) = invite(&fx, "finance").await;
    assert_eq!(call(&fx, M::GET, "/api/workspace/export", Some(&finance), None, json!({})).await.0, Http::OK);
    for role in ["viewer", "developer"] {
        let (token, _) = invite(&fx, role).await;
        let (status, body) = call(&fx, M::GET, "/api/workspace/export", Some(&token), None, json!({})).await;
        assert_eq!((status, body["code"].clone()), (Http::FORBIDDEN, json!("forbidden_role")), "{role}");
    }
}

#[tokio::test]
async fn the_public_demo_cannot_be_exported_or_deleted() {
    let fx = Fx::start(Opts { demo: true, ..Default::default() }).await;
    assert_eq!(call(&fx, M::GET, "/api/workspace/export", None, None, json!({})).await.0, Http::FORBIDDEN);
    assert_eq!(call(&fx, M::POST, "/api/workspace/delete", None, None, json!({})).await.0, Http::FORBIDDEN);
}

#[tokio::test]
async fn a_delete_waits_for_the_grace_period_can_be_cancelled_and_then_removes_everything() {
    let mut fx = Fx::start(Opts::default()).await;
    let b = fx.b.id.clone();
    fx.b.db.put("pricing_context", &json!({"note": "visitor b"})).unwrap();
    fx.b.db.insert_costs(&[ev("b-1", "cus_b")]).unwrap();
    let key = super::key_tests::fixture::mint(&fx, Some(fx.cookie()), None).await;
    let (admin, _) = invite(&fx, "admin").await;

    // only the owner asks; an admin member and an api key cannot
    assert_eq!(call(&fx, M::POST, "/api/workspace/delete", Some(&admin), None, json!({})).await.0, Http::FORBIDDEN);
    assert_eq!(call(&fx, M::POST, "/api/workspace/delete", Some(&key), Some(fx.cookie()), json!({})).await.0, Http::FORBIDDEN);
    // the server's own workspace is not deleted from here
    assert_eq!(call(&fx, M::POST, "/api/workspace/delete", None, None, json!({})).await.0, Http::CONFLICT);

    let (status, body) = call(&fx, M::POST, "/api/workspace/delete", None, Some(fx.cookie()), json!({})).await;
    assert_eq!(status, Http::OK, "{body}");
    let after = body["deletion"]["purge_after"].as_i64().unwrap() - body["deletion"]["requested_at"].as_i64().unwrap();
    assert_eq!(after, 7 * 86_400, "the default grace period");
    // in the grace period nothing is removed
    assert_eq!(workspace_routes::purge_due(&fx.app).await.unwrap(), 0);
    assert_eq!(fx.b.db.cost_count().unwrap(), 1);
    // the owner changes their mind
    let (status, body) = call(&fx, M::DELETE, "/api/workspace/delete", None, Some(fx.cookie()), json!({})).await;
    assert_eq!(status, Http::OK, "{body}");
    assert!(body["deletion"]["cancelled_at"].is_i64());

    // asked again with no grace period: the job removes it
    fx.app.gov.delete_grace_secs = 0;
    serve_again(&mut fx).await;
    let (status, _) = call(&fx, M::POST, "/api/workspace/delete", None, Some(fx.cookie()), json!({})).await;
    assert_eq!(status, Http::OK);
    assert_eq!(workspace_routes::purge_due(&fx.app).await.unwrap(), 1);
    assert_eq!(workspace_routes::purge_due(&fx.app).await.unwrap(), 0, "a purge runs once");

    // unreadable: not in memory, no file, no keys, no members; the cookie finds nothing
    assert!(fx.app.get(&b).is_none());
    let file = std::path::Path::new(&fx.app.base.db_path).parent().unwrap().join(format!("ws/{b}.db"));
    assert!(!file.exists());
    assert!(fx.app.keys.list(&crate::keys::WorkspaceId::new(b.clone())).unwrap().is_empty());
    assert!(fx.app.keys.find(&key).unwrap().is_none());
    assert!(fx.app.gov.members(&b).await.unwrap().is_empty());
    let (status, _) = call(&fx, M::GET, "/api/workspace/export", None, Some(fx.cookie()), json!({})).await;
    assert_ne!(status, Http::OK);
    let events = json!([{"id": "late", "customer": "cus_b", "feature": "chat", "model": "m", "cost_micros": 5, "ts": chrono::Utc::now().timestamp() - 60}]);
    assert_eq!(call(&fx, M::POST, "/api/cost-events", Some(&key), None, events).await.0, Http::UNAUTHORIZED, "the key is gone");
    // the audit log keeps the story, and its chain holds
    let rows = fx.app.gov.audit(&b).await.unwrap();
    let actions: Vec<&str> = rows.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.ends_with(&["workspace.delete_requested", "workspace.delete_cancelled", "workspace.delete_requested", "workspace.purged"]), "{actions:?}");
    assert_eq!(rows.last().unwrap().actor.kind, "system");
    assert!(crate::platform::audit::verify(&rows).is_ok());
    // the server's own workspace is untouched
    assert!(fx.app.get(DEFAULT_WS).is_some());
}

#[tokio::test]
async fn health_and_metrics_answer_without_a_session_and_name_no_workspace() {
    let fx = Fx::start(Opts::default()).await;
    let (status, body) = call(&fx, M::GET, "/healthz", None, None, json!({})).await;
    assert_eq!((status, body["ok"].clone(), body["store"].clone()), (Http::OK, json!(true), json!("sqlite")));
    let res = fx.req(M::GET, "/metrics", None).send().await.unwrap();
    assert_eq!(res.status(), Http::OK);
    let text = res.text().await.unwrap();
    assert!(text.contains("pricelab_http_responses_total{class=\"2xx\"}"), "{text}");
    assert!(!text.contains(&fx.b.id), "no workspace ids in metrics");
}

/// on postgres a pasted-key workspace is sealed so another server can rebuild it. closing it
/// (disconnect, or a browser that connects another one) retires the id and removes the sealed
/// keys even when this server does not hold the workspace in memory, and no sealed restore brings
/// a closed id back
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_postgres_a_closed_workspace_loses_its_sealed_keys_even_when_not_in_memory() {
    use base64::Engine as _;
    let Some(pg) = crate::platform::pg_tests::app_pool().await else { return };
    let mut fx = Fx::start(Opts::default()).await;
    let kek = crate::platform::envelope::LocalKek::from_b64(&base64::engine::general_purpose::STANDARD.encode([9u8; 32])).unwrap();
    fx.app.gov = crate::platform::Gov::postgres(pg).with_envelope(Some(crate::platform::envelope::Envelope { kek: Arc::new(kek) }));
    let id = uuid::Uuid::new_v4().to_string();
    fx.app.gov.put_secret(&id, CONNECT_SECRET, "{}").await.unwrap();
    assert!(fx.app.get(&id).is_none(), "made on another server: not in this one's memory");

    drop_ws(&fx.app, &id).unwrap();
    let mut gone = false;
    for _ in 0..100 {
        if fx.app.gov.get_secret(&id, CONNECT_SECRET).await.unwrap().is_none() {
            gone = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(gone, "the sealed keys are removed");
    // even with the sealed keys put back, a closed id is never rebuilt
    fx.app.gov.put_secret(&id, CONNECT_SECRET, "{}").await.unwrap();
    assert!(restore_sealed(&fx.app, &id).await.is_none());
    assert!(fx.app.get(&id).is_none());
}
