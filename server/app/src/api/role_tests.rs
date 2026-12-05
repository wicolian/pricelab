//! roles over real http. the sweep is generated from the route table, so a new
//! route is covered the day it is added.

use super::key_tests::{Fx, Opts, send};
use super::*;
use crate::platform::roles::{Role, Rule};
use reqwest::StatusCode as Http;

pub(super) async fn call(fx: &Fx, method: reqwest::Method, path: &str, bearer: Option<&str>, cookie: Option<String>, body: Value) -> (Http, Value) {
    let mut r = fx.req(method, path, bearer).json(&body);
    if let Some(c) = cookie {
        r = r.header("cookie", c);
    }
    send(r).await
}

/// a member of the visitor workspace, invited over http by its owner session
pub(super) async fn invite(fx: &Fx, role: &str) -> (String, String) {
    let (status, body) = call(fx, reqwest::Method::POST, "/api/members", None, Some(fx.cookie()), json!({"role": role, "name": role})).await;
    assert_eq!(status, Http::OK, "{body}");
    (body["token"].as_str().unwrap().to_string(), body["id"].as_str().unwrap().to_string())
}

fn concrete(path: &str) -> String {
    path.split('/').map(|p| if p.starts_with('{') { "x" } else { p }).collect::<Vec<_>>().join("/")
}

fn method(m: &axum::http::Method) -> reqwest::Method {
    reqwest::Method::from_bytes(m.as_str().as_bytes()).unwrap()
}

#[test]
fn every_route_in_the_router_has_exactly_one_rule() {
    let t = table();
    let mut seen = std::collections::HashSet::new();
    for (m, p, rule) in &t.rules {
        assert!(seen.insert((m.clone(), *p)), "{m} {p} has two rules");
        if let Rule::Public(why) = rule {
            assert!(!why.trim().is_empty(), "{m} {p} is public without a reason");
        }
    }
    // the governed routes this layer adds are in the table with the PRD role
    let rule = |m: axum::http::Method, p: &str| t.rules.iter().find(|r| r.0 == m && r.1 == p).map(|r| r.2);
    assert!(matches!(rule(axum::http::Method::POST, "/api/switch"), Some(Rule::Roles(s)) if !s.has(Role::Developer) && s.has(Role::Finance)));
    assert!(matches!(rule(axum::http::Method::POST, "/api/ontology/approve"), Some(Rule::Roles(s)) if !s.has(Role::Finance) && s.has(Role::Admin)));
}

/// for every route a role may not use, that role is refused at the gate, before the handler runs
#[tokio::test]
async fn every_route_refuses_the_roles_its_rule_leaves_out() {
    let fx = Fx::start(Opts::default()).await;
    for role in ["viewer", "developer", "finance"] {
        let (token, _) = invite(&fx, role).await;
        let r = Role::parse(role).unwrap();
        let mut refused = 0;
        for (m, p, rule) in table().rules {
            if matches!(rule, Rule::Public(_)) || rule.allows(r, false) {
                continue;
            }
            let (status, body) = call(&fx, method(&m), &concrete(p), Some(&token), None, json!({})).await;
            assert_eq!(status, Http::FORBIDDEN, "{role} {m} {p}: {body}");
            assert_eq!(body["code"], json!("forbidden_role"), "{role} {m} {p}");
            refused += 1;
        }
        assert!(refused > 0, "{role} is refused somewhere");
    }
}

#[tokio::test]
async fn the_owner_session_writes_and_an_invited_viewer_reads_only() {
    let fx = Fx::start(Opts::default()).await;
    // the browser session is the owner, recorded on first use
    let (status, body) = call(&fx, reqwest::Method::PUT, "/api/flags/embed", None, Some(fx.cookie()), json!({"on": true})).await;
    assert_eq!(status, Http::OK, "{body}");
    let (viewer, _) = invite(&fx, "viewer").await;
    let (_, list) = call(&fx, reqwest::Method::GET, "/api/members", None, Some(fx.cookie()), json!({})).await;
    let roles: Vec<(String, String)> = list["members"].as_array().unwrap().iter().map(|m| (m["kind"].as_str().unwrap().into(), m["role"].as_str().unwrap().into())).collect();
    assert!(roles.contains(&("session".into(), "owner".into())), "{list}");
    assert!(roles.contains(&("member".into(), "viewer".into())), "{list}");
    assert!(!list.to_string().contains(&viewer), "the token is shown once, never listed");

    // the viewer reads its own workspace's flags (no cookie needed) and cannot change them
    let (status, flags) = call(&fx, reqwest::Method::GET, "/api/flags", Some(&viewer), None, json!({})).await;
    assert_eq!(status, Http::OK);
    // the member's own workspace, its id hidden: its handle is written only where the body held that id
    assert_eq!(flags["workspace"], json!(crate::platform::handle(&fx.b.id)));
    assert_eq!(flags["flags"]["embed"], json!(true));
    let (status, body) = call(&fx, reqwest::Method::PUT, "/api/flags/embed", Some(&viewer), None, json!({"on": false})).await;
    assert_eq!((status, body["code"].clone()), (Http::FORBIDDEN, json!("forbidden_role")));
    let (status, _) = call(&fx, reqwest::Method::POST, "/api/sync", Some(&viewer), None, json!({})).await;
    assert_eq!(status, Http::FORBIDDEN);
    // the flag did not move
    assert!(fx.app.gov.flags(Some(&fx.b.id)).await.unwrap().on(crate::platform::flags::Flag::Embed));
}

#[tokio::test]
async fn an_admin_cannot_make_an_owner_and_a_revoked_member_is_out() {
    let fx = Fx::start(Opts::default()).await;
    let (admin, _) = invite(&fx, "admin").await;
    let (status, _) = call(&fx, reqwest::Method::POST, "/api/members", Some(&admin), None, json!({"role": "owner"})).await;
    assert_eq!(status, Http::FORBIDDEN);
    let (status, body) = call(&fx, reqwest::Method::POST, "/api/members", Some(&admin), None, json!({"role": "finance"})).await;
    assert_eq!(status, Http::OK, "{body}");
    let (finance, finance_id) = (body["token"].as_str().unwrap().to_string(), body["id"].as_str().unwrap().to_string());
    let (status, _) = call(&fx, reqwest::Method::DELETE, &format!("/api/members/{finance_id}"), Some(&admin), None, json!({})).await;
    assert_eq!(status, Http::OK);
    let (status, body) = call(&fx, reqwest::Method::GET, "/api/flags", Some(&finance), None, json!({})).await;
    assert_eq!((status, body["code"].clone()), (Http::UNAUTHORIZED, json!("invalid_member")));
    let actions: Vec<String> = fx.app.gov.audit(&fx.b.id).await.unwrap().into_iter().map(|e| e.action).collect();
    assert_eq!(actions, vec!["member.invited", "member.invited", "member.revoked"]);
}

#[tokio::test]
async fn the_demo_workspace_is_viewer_for_everyone() {
    let fx = Fx::start(Opts { demo: true, ..Default::default() }).await;
    for (m, p) in [(reqwest::Method::POST, "/api/sync"), (reqwest::Method::POST, "/api/members"), (reqwest::Method::PUT, "/api/flags/embed"), (reqwest::Method::POST, "/api/switch")] {
        let (status, _) = call(&fx, m.clone(), p, None, None, json!({"role": "viewer", "on": true})).await;
        assert_eq!(status, Http::FORBIDDEN, "{m} {p}");
    }
    let (status, _) = call(&fx, reqwest::Method::GET, "/api/flags", None, None, json!({})).await;
    assert_eq!(status, Http::OK);
    assert!(fx.app.gov.members(DEFAULT_WS).await.unwrap().is_empty(), "nobody becomes the demo's owner");
}

#[tokio::test]
async fn a_member_or_a_session_never_reaches_another_workspace() {
    let fx = Fx::start(Opts::default()).await;
    let (viewer, viewer_id) = invite(&fx, "viewer").await;
    // a member token with another workspace's cookie or header still lands in its own
    let (_, flags) = call(&fx, reqwest::Method::GET, "/api/flags", Some(&viewer), Some("pl_ws=00000000-0000-0000-0000-000000000000".into()), json!({})).await;
    // its own workspace, id hidden: its handle is written only where the body held fx.b's id
    assert_eq!(flags["workspace"], json!(crate::platform::handle(&fx.b.id)));
    // the server's own workspace session cannot revoke the visitor's member
    let (status, _) = call(&fx, reqwest::Method::DELETE, &format!("/api/members/{viewer_id}"), None, None, json!({})).await;
    assert_eq!(status, Http::NOT_FOUND);
    let (status, _) = call(&fx, reqwest::Method::GET, "/api/flags", Some(&viewer), None, json!({})).await;
    assert_eq!(status, Http::OK, "still a member");
    // and its members list does not show the visitor's members
    let (_, list) = call(&fx, reqwest::Method::GET, "/api/members", None, None, json!({})).await;
    assert!(!list.to_string().contains(&viewer_id));
}

#[tokio::test]
async fn a_successful_write_lands_in_the_audit_log_and_a_refused_one_does_not() {
    let fx = Fx::start(Opts::default()).await;
    let (viewer, _) = invite(&fx, "viewer").await;
    let (status, _) = call(&fx, reqwest::Method::POST, "/api/target-margin", Some(&viewer), None, json!({"target_margin_pct": 70.0})).await;
    assert_eq!(status, Http::FORBIDDEN);
    let (status, body) = call(&fx, reqwest::Method::POST, "/api/target-margin", None, Some(fx.cookie()), json!({"target_margin_pct": 70.0})).await;
    assert!(status.is_success(), "{status} {body}");
    let rows = fx.app.gov.audit(&fx.b.id).await.unwrap();
    let writes: Vec<_> = rows.iter().filter(|e| e.target_id == "/api/target-margin").collect();
    assert_eq!(writes.len(), 1, "one row for the owner's write, none for the viewer's refused one");
    assert_eq!(writes[0].actor.role, "owner");
    assert!(crate::platform::audit::verify(&rows).is_ok());
    let (status, body) = call(&fx, reqwest::Method::GET, "/api/audit", None, Some(fx.cookie()), json!({})).await;
    assert_eq!(status, Http::OK);
    assert_eq!(body["intact"], json!(true));
    let (status, _) = call(&fx, reqwest::Method::GET, "/api/audit", Some(&viewer), None, json!({})).await;
    assert_eq!(status, Http::FORBIDDEN, "viewers do not read the audit log");
}

#[tokio::test]
async fn a_key_over_its_rate_gets_429_with_retry_after_and_other_keys_carry_on() {
    let mut fx = Fx::start(Opts::default()).await;
    let cfg = crate::platform::limits::LimitConfig { ingest_per_sec: 1.0, ingest_burst: 1.0, reads_per_min: 2.0, reads_burst: 2.0 };
    fx.app.gov = fx.app.gov.clone().with_limits(cfg);
    // serve this app (with the small limits) on a new port
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fx.base = format!("http://{}", listener.local_addr().unwrap());
    let served = fx.app.clone();
    tokio::spawn(async move { axum::serve(listener, router(served)).await.unwrap() });

    let a = super::key_tests::fixture::mint(&fx, Some(fx.cookie()), Some(&["policy:read"])).await;
    let b = super::key_tests::fixture::mint(&fx, None, Some(&["policy:read"])).await;
    for _ in 0..2 {
        assert_eq!(fx.get("/api/harness/rule", Some(&a), None).await.0, Http::OK);
    }
    let r = fx.req(reqwest::Method::GET, "/api/harness/rule", Some(&a)).send().await.unwrap();
    assert_eq!(r.status(), Http::TOO_MANY_REQUESTS);
    let wait: u64 = r.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!((1..=60).contains(&wait), "{wait}");
    assert_eq!(r.json::<Value>().await.unwrap()["code"], json!("rate_limited"));
    assert_eq!(fx.get("/api/harness/rule", Some(&b), None).await.0, Http::OK, "another key is not slowed");
}

/// the http role rules hold with the governed tables on postgres (skips without `PRICELAB_TEST_PG_URL`)
#[tokio::test(flavor = "multi_thread")]
async fn on_postgres_the_owner_writes_a_viewer_cannot_and_members_stay_in_their_workspace() {
    let Some(pg) = crate::platform::pg_tests::app_pool().await else { return };
    let mut fx = Fx::start(Opts::default()).await;
    fx.app.gov = crate::platform::Gov::postgres(pg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fx.base = format!("http://{}", listener.local_addr().unwrap());
    let served = fx.app.clone();
    tokio::spawn(async move { axum::serve(listener, router(served)).await.unwrap() });

    let (status, body) = call(&fx, reqwest::Method::PUT, "/api/flags/ledger_check", None, Some(fx.cookie()), json!({"on": true})).await;
    assert_eq!(status, Http::OK, "{body}");
    let (viewer, _) = invite(&fx, "viewer").await;
    let (status, body) = call(&fx, reqwest::Method::PUT, "/api/flags/ledger_check", Some(&viewer), None, json!({"on": false})).await;
    assert_eq!((status, body["code"].clone()), (Http::FORBIDDEN, json!("forbidden_role")));
    let (_, flags) = call(&fx, reqwest::Method::GET, "/api/flags", Some(&viewer), Some("pl_ws=00000000-0000-0000-0000-000000000000".into()), json!({})).await;
    assert_eq!((flags["workspace"].clone(), flags["flags"]["ledger_check"].clone()), (json!(crate::platform::handle(&fx.b.id)), json!(true)));
    let (_, own) = call(&fx, reqwest::Method::GET, "/api/flags", None, None, json!({})).await;
    assert_eq!(own["flags"]["ledger_check"], json!(false), "the server's own workspace is untouched");
    let rows = fx.app.gov.audit(&fx.b.id).await.unwrap();
    assert!(crate::platform::audit::verify(&rows).is_ok());
    assert_eq!(rows.iter().map(|e| e.action.as_str()).collect::<Vec<_>>(), vec!["flag.changed", "member.invited"]);
}

/// an api key has scopes, never a role: on a browser route it is refused, it does not
/// fall back to the cookie's session or the server's own workspace
#[tokio::test]
async fn an_api_key_is_refused_on_browser_routes_instead_of_acting_as_the_session() {
    let fx = Fx::start(Opts::default()).await;
    let key = super::key_tests::fixture::mint(&fx, Some(fx.cookie()), None).await;
    for (method, path) in [(reqwest::Method::GET, "/api/flags"), (reqwest::Method::PUT, "/api/flags/embed"), (reqwest::Method::GET, "/api/members")] {
        let (status, body) = call(&fx, method.clone(), path, Some(&key), Some(fx.cookie()), json!({"on": true})).await;
        assert_eq!((status, body["code"].clone()), (Http::FORBIDDEN, json!("key_not_allowed")), "{method} {path} with a key and a cookie");
        let (status, _) = call(&fx, method.clone(), path, Some(&key), None, json!({"on": true})).await;
        assert_eq!(status, Http::FORBIDDEN, "{method} {path} with a key and no cookie");
    }
    assert!(!fx.app.gov.flag_on(crate::platform::flags::Flag::Embed, &fx.b.id).await);
    assert!(!fx.app.gov.flag_on(crate::platform::flags::Flag::Embed, DEFAULT_WS).await);
}

/// a known path with a method it does not take is 405, not a server error
#[tokio::test]
async fn a_wrong_method_on_a_known_path_is_405() {
    let fx = Fx::start(Opts::default()).await;
    assert_eq!(call(&fx, reqwest::Method::GET, "/api/audr", None, Some(fx.cookie()), json!({})).await.0, Http::METHOD_NOT_ALLOWED);
    assert_eq!(call(&fx, reqwest::Method::PATCH, "/api/flags", None, Some(fx.cookie()), json!({})).await.0, Http::METHOD_NOT_ALLOWED);
}

/// the workspace id is the browser session's credential (the `pl_ws` cookie), and that session is
/// the workspace's owner. so an invited member never sees the id: not in flags, audit rows,
/// `created_by`, export, delete status or any other answer, or a member could become the owner
#[tokio::test]
async fn an_invited_member_never_sees_the_workspace_id() {
    let fx = Fx::start(Opts::default()).await;
    // the visitor workspace the owner session (fx.cookie()) holds
    let id = fx.b.id.clone();
    assert_ne!(id, DEFAULT_WS);
    // session writes put rows in the audit log and a created_by on each member
    let (admin, _) = invite(&fx, "admin").await;
    let (finance, _) = invite(&fx, "finance").await;
    let (status, _) = call(&fx, reqwest::Method::PUT, "/api/flags/what_if", None, Some(fx.cookie()), json!({"on": true})).await;
    assert_eq!(status, Http::OK);
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().unwrap();
    let mut checked = 0;
    for token in [&admin, &finance] {
        for (m, p, _) in table().rules {
            if m != axum::http::Method::GET {
                continue;
            }
            let res = match http.get(format!("{}{}", fx.base, concrete(p))).bearer_auth(token).send().await {
                Ok(r) => r,
                Err(e) => panic!("GET {p}: {e}"),
            };
            for c in res.headers().get_all("set-cookie") {
                assert!(!c.to_str().unwrap_or("").contains(&id), "GET {p} sets a cookie with the workspace id");
            }
            let body = res.text().await.unwrap_or_default();
            assert!(!body.contains(&id), "GET {p} shows the workspace id to a member: {}", body.find(&id).map_or("", |i| &body[i.saturating_sub(200)..(i + 60).min(body.len())]));
            checked += 1;
        }
    }
    assert!(checked > 20, "the GET routes were called");
}

/// a log line is read by whoever reads the server's logs, not only the workspace's owner: it
/// names a workspace by handle. a whole run (key, member, export, delete, purge) logs no id
#[tokio::test]
async fn no_log_line_holds_a_workspace_id() {
    #[derive(Clone, Default)]
    struct Buf(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let out = buf.clone();
    let sub = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || out.clone()).finish();
    // current-thread runtime: the server's tasks log on this thread, under this subscriber
    let _guard = tracing::subscriber::set_default(sub);

    let fx = Fx::start(Opts::default()).await;
    let id = fx.b.id.clone();
    let key = super::key_tests::fixture::mint(&fx, Some(fx.cookie()), Some(&["ingest:write", "read"])).await;
    let (status, _) = call(&fx, reqwest::Method::GET, "/api/analysis", Some(&key), None, json!({})).await;
    assert_ne!(status, Http::UNAUTHORIZED);
    let (admin, _) = invite(&fx, "admin").await;
    let (status, _) = call(&fx, reqwest::Method::GET, "/api/workspace/export", Some(&admin), None, json!({})).await;
    assert_eq!(status, Http::OK);
    let (status, body) = call(&fx, reqwest::Method::POST, "/api/workspace/delete", None, Some(fx.cookie()), json!({})).await;
    assert_eq!(status, Http::OK, "{body}");
    let keys = fx.app.keys.list(&crate::keys::WorkspaceId::new(id.clone())).unwrap();
    let (status, _) = call(&fx, reqwest::Method::DELETE, &format!("/api/keys/{}", keys[0].id), None, Some(fx.cookie()), json!({})).await;
    assert_eq!(status, Http::OK);
    super::workspace_routes::purge_workspace(&fx.app, &crate::platform::pg::TenantId::new(&id).unwrap()).await.unwrap();

    let logs = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
    assert!(logs.contains(&crate::platform::handle(&id)), "the run logged the workspace by handle");
    let hit = logs.lines().find(|l| l.contains(&id));
    assert!(hit.is_none(), "a log line holds the workspace id: {}", hit.unwrap_or(""));
}

/// the visitor's own Stripe sandbox calls back at a url that names the workspace by handle; an
/// endpoint made before handles names the id and still reaches it. a made-up handle reaches nothing
#[tokio::test]
async fn the_workspace_webhook_finds_its_workspace_by_handle_or_old_id() {
    let fx = Fx::start(Opts::default()).await;
    let h = crate::platform::handle(&fx.b.id);
    assert!(h.starts_with("wsh_") && !h.contains(&fx.b.id));
    assert_eq!(crate::platform::handle(&fx.b.id), h, "the same every time");
    assert_eq!(crate::platform::handle(DEFAULT_WS), DEFAULT_WS);
    let post = |r: &str| fx.req(reqwest::Method::POST, &format!("/api/stripe/webhook/{r}"), None).body("{}");
    for r in [h.as_str(), fx.b.id.as_str()] {
        let (status, body) = send(post(r)).await;
        assert_eq!(status, Http::NOT_FOUND);
        assert_eq!(body["error"], json!("No webhook for this workspace"), "{r} found its workspace");
    }
    let (status, body) = send(post("wsh_000000000000000000000000")).await;
    assert_eq!((status, body["error"].clone()), (Http::NOT_FOUND, json!("No such workspace")));
}

/// a self-hoster with a read-only default workspace and an ingest token still sends cost events
/// with that token, as on the base: the token's own check decides, not the demo viewer role
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_legacy_ingest_token_sends_cost_events_on_a_read_only_default_workspace() {
    let fx = Fx::start(Opts { legacy: true, demo: true, ..Default::default() }).await;
    let token = fx.app.ingest_token.clone().unwrap();
    let events = json!([{"id": "legacy-1", "customer": "cus_fixture", "feature": "chat", "model": "m", "cost_micros": 5,
                         "ts": chrono::Utc::now().timestamp() - 60}]);
    let (status, body) = call(&fx, reqwest::Method::POST, "/api/cost-events", Some(&token), None, events).await;
    assert_eq!(status, Http::OK, "{body}");
    assert_eq!(body["stored"], 1);
    assert_eq!(fx.a.db.cost_count().unwrap(), 1, "the rows landed in the server's own workspace");
    // with no token, the demo still refuses the write
    let none = json!([{"id": "legacy-2", "customer": "cus_fixture", "feature": "chat", "model": "m", "cost_micros": 5, "ts": 1}]);
    assert_ne!(call(&fx, reqwest::Method::POST, "/api/cost-events", None, None, none).await.0, Http::OK);
}

/// "Connect Slack" is a browser navigation: on the demo it answers with the base's redirect back
/// to the finance page, never a json refusal
#[tokio::test]
async fn connect_slack_on_the_demo_redirects_to_the_finance_page() {
    let fx = Fx::start(Opts { demo: true, ..Default::default() }).await;
    let browser = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let res = browser.get(format!("{}/auth/slack/start", fx.base)).send().await.unwrap();
    assert_eq!(res.status(), Http::SEE_OTHER);
    let to = res.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    assert!(to.starts_with("/finance?slack="), "{to}");
}
