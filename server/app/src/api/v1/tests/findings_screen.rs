use super::*;
use crate::platform::flags::Scope as FlagScope;

async fn set(app: &App, workspace: &str, flag: Flag, on: bool) {
    app.gov
        .set_flag(
            flag,
            FlagScope::Workspace(workspace.into()),
            on,
            Actor::system("fixture"),
        )
        .await
        .unwrap();
}

async fn list(fx: &Fx, query: &str) -> Value {
    let (status, body) = fx
        .get(&format!("/v1/findings{query}"), None, Some(fx.cookie()))
        .await;
    assert_eq!(status, Http::OK, "{body}");
    body
}

fn review(fx: &Fx, id: &str, action: &str, bearer: Option<&str>) -> reqwest::RequestBuilder {
    let r = fx.req(M::POST, &format!("/v1/findings/{id}/{action}"), bearer);
    if bearer.is_none() {
        r.header("cookie", fx.cookie())
    } else {
        r
    }
}

#[tokio::test]
async fn findings_flag_gates_http_and_mcp_discovery_and_calls() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    let read = key(&fx, &["read"]).await;
    for path in [
        "/v1/findings",
        "/v1/money-found",
        "/v1/findings/fnd_missing",
    ] {
        let (s, b) = fx.get(path, Some(&read), None).await;
        assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
    }
    let (s, b) = send(review(&fx, "fnd_missing", "dismiss", None)).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
    let (_, before) = fx.get("/api/state", None, Some(fx.cookie())).await;
    assert!(before.get("findings_workspace").is_none());

    let before = rpc(&fx, &read, "tools/list", json!({})).await;
    let tools = |value: &Value| {
        value["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(
        !tools(&before)
            .iter()
            .any(|name| matches!(name.as_str(), "money_found" | "list_findings"))
    );

    flag(&fx, Flag::FindingsHome).await;
    let after = rpc(&fx, &read, "tools/list", json!({})).await;
    let new: Vec<_> = tools(&after)
        .into_iter()
        .filter(|n| !tools(&before).contains(n))
        .collect();
    assert_eq!(new, ["list_findings", "money_found"]);
    let money = rpc(
        &fx,
        &read,
        "tools/call",
        json!({"name": "money_found", "arguments": {}}),
    )
    .await;
    assert_eq!(money["result"]["structuredContent"]["monthly_cents"], 8500);
    let page = rpc(
        &fx,
        &read,
        "tools/call",
        json!({"name": "list_findings", "arguments": {"limit": 1}}),
    )
    .await;
    assert_eq!(
        page["result"]["structuredContent"]["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        page["result"]["structuredContent"]["data"][0]["customer_name"],
        "Hollow Pine Labs"
    );

    set(&fx.app, &fx.b.id, Flag::FindingsHome, false).await;
    let direct = rpc(
        &fx,
        &read,
        "tools/call",
        json!({"name": "money_found", "arguments": {}}),
    )
    .await;
    assert_eq!(direct["error"]["code"], -32602, "{direct}");
    assert!(direct["result"]["structuredContent"].is_null(), "{direct}");
}

#[tokio::test]
async fn findings_scope_covers_the_list_id_and_mutation_even_with_identical_customer_inputs() {
    let fx = Fx::start(Opts::default()).await;
    flag(&fx, Flag::FindingsHome).await;
    let empty = list(&fx, "").await;
    assert_eq!(empty["money_found"]["monthly_cents"], Value::Null);
    assert_eq!(empty["data"], json!([]));

    seed(&fx).await;
    set(&fx.app, &fx.a.id, Flag::FindingsHome, true).await;
    let identical: crate::sync::Snapshot = fx.b.db.get("snapshot").unwrap().unwrap();
    fx.a.db.put("snapshot", &identical).unwrap();
    let other = fixture::mint(&fx, None, Some(&["read", "switch:write"])).await;
    let page = list(&fx, "?limit=1").await;
    assert_eq!(page["data"][0]["monthly_cents"], 7000);
    let id = page["data"][0]["id"].as_str().unwrap();
    let next = list(
        &fx,
        &format!("?limit=1&cursor={}", page["next_cursor"].as_str().unwrap()),
    )
    .await;
    assert_eq!(next["data"][0]["monthly_cents"], 1500);
    let (s, b) = fx.get("/v1/findings?limit=1", Some(&other), None).await;
    assert_eq!(s, Http::OK, "{b}");
    assert_ne!(b["data"][0]["id"], id);
    let (s, b) = fx
        .get(&format!("/v1/findings/{id}"), Some(&other), None)
        .await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
    let (s, b) = send(review(&fx, id, "dismiss", Some(&other))).await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
    let (_, money) = fx.get("/v1/money-found", None, Some(fx.cookie())).await;
    assert_eq!(money["monthly_cents"], 8500);
}

#[tokio::test]
async fn a_finding_dismisses_once_and_leaves_the_open_total_once() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    flag(&fx, Flag::FindingsHome).await;
    let before = list(&fx, "?limit=1").await;
    let id = before["data"][0]["id"].as_str().unwrap();
    let (x, y) = tokio::join!(
        send(review(&fx, id, "dismiss", None)),
        send(review(&fx, id, "dismiss", None))
    );
    let (ok, conflict) = if x.0 == Http::OK { (x, y) } else { (y, x) };
    assert_eq!((ok.0, &ok.1["status"]), (Http::OK, &json!("dismissed")));
    assert_eq!(
        (conflict.0, code(&conflict.1)),
        (Http::CONFLICT, "conflict")
    );
    let (_, after) = fx.get("/v1/money-found", None, Some(fx.cookie())).await;
    assert_eq!(after["monthly_cents"], 1500);
    let (_, saved) = fx
        .get(&format!("/v1/findings/{id}"), None, Some(fx.cookie()))
        .await;
    assert_eq!(saved["status"], "dismissed");
}

#[tokio::test]
async fn approval_without_a_backed_proposal_leaves_the_finding_open() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    flag(&fx, Flag::FindingsHome).await;
    flag(&fx, Flag::Approvals).await;
    let findings = list(&fx, "?limit=1").await;
    assert!(findings["data"][0]["action"].is_null());
    let id = findings["data"][0]["id"].as_str().unwrap();
    let (s, b) =
        send(review(&fx, id, "approve", None).json(&json!({"version": "client-supplied"}))).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "not_ready"));
    let (_, switches) = fx.get("/v1/switches", None, Some(fx.cookie())).await;
    assert_eq!(switches["data"], json!([]));
    let (_, still) = fx
        .get(&format!("/v1/findings/{id}"), None, Some(fx.cookie()))
        .await;
    assert_eq!(still["status"], "open");
}

#[tokio::test]
async fn the_ranked_feed_counts_overlapping_levers_once_and_subtracts_overbilling() {
    use pricelab_core::levers::{self, Inputs, RunStore, Settings, fixtures::Leaky};
    use pricelab_core::{engine::Qty, levers::ledger::Discrepancy};

    let fx = Fx::start(Opts::default()).await;
    flag(&fx, Flag::FindingsHome).await;
    flag(&fx, Flag::MoneyLevers).await;
    let biz = Leaky::new();
    let snap = biz.costed().unwrap();
    let facts = levers::fixtures::ready(levers::LeverSource::facts(&biz, &snap)).unwrap();
    let runs = biz
        .runs_between(snap.windows[0].start, snap.windows[2].end)
        .unwrap();
    let target = crate::api::target_margin(&fx.b);
    let mut report = levers::detect(&Inputs {
        snap: &snap,
        facts: &facts,
        runs: &runs,
        costs: &biz,
        settings: &Settings::all_on(target, true),
    })
    .unwrap();
    report.over_billed.push(Discrepancy {
        customer: "cus_quellan".into(),
        meter: "fixture-meter".into(),
        month: 0,
        from: snap.windows[0].start,
        to: snap.windows[0].end,
        recorded: Some(Qty::parse("10").unwrap()),
        metered: Some(Qty::parse("10").unwrap()),
        invoiced: Some(Qty::parse("40").unwrap()),
        units: Qty::parse("30").unwrap(),
        cents: Some(900),
    });
    fx.b.db.put("snapshot", &snap).unwrap();
    fx.b.db
        .put(
            crate::levers::KEY,
            &crate::levers::Stored {
                run_at: snap.synced_at,
                synced_at: snap.synced_at,
                target_bps: levers::pct_to_bps(target),
                stripe_calls: 0,
                report,
            },
        )
        .unwrap();

    let page = list(&fx, "?limit=100").await;
    let rows = page["data"].as_array().unwrap();
    let overbilling = rows.last().unwrap();
    assert_eq!(overbilling["monthly_cents"], -300);
    assert_eq!(overbilling["evidence"][0]["kind"], "usage_line");
    assert!(rows.iter().any(|f| {
        f["customer_id"] == "cus_varnow" && f["kind"] == "margin" && f["monthly_cents"] == 0
    }));
    // The leaky fixture contributes 23,971 cents monthly with overlap attribution.
    assert_eq!(page["money_found"]["monthly_cents"], 23_671);
    let (_, total) = fx.get("/v1/money-found", None, Some(fx.cookie())).await;
    assert_eq!(total["monthly_cents"], 23_671);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_finding_reviews_are_atomic_and_workspace_scoped() {
    use crate::platform::pg_tests::{app_pool, tenant};
    use pricelab_core::finding::{Finding, FindingStatus};

    let Some(pg) = app_pool().await else { return };
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    flag(&fx, Flag::FindingsHome).await;
    let page = list(&fx, "?limit=2").await;
    let first: Finding = serde_json::from_value(page["data"][0].clone()).unwrap();
    let second: Finding = serde_json::from_value(page["data"][1].clone()).unwrap();
    let db = crate::db::Db::pg(pg.clone(), &tenant()).unwrap();
    let other = crate::db::Db::pg(pg, &tenant()).unwrap();
    let one = tokio::task::spawn_blocking({
        let db = db.clone();
        let first = first.clone();
        move || super::super::findings::store::dismiss(&db, &first)
    });
    let two = super::super::findings::store::dismiss(&db, &first);
    let one = one.await.unwrap();
    assert_ne!(one.is_ok(), two.is_ok());
    assert_eq!(one.or(two).unwrap().status, FindingStatus::Dismissed);
    super::super::findings::store::dismiss(&db, &second).unwrap();
    let saved = super::super::findings::store::load(&db).unwrap();
    assert!(saved.contains_key(&first.id) && saved.contains_key(&second.id));
    assert!(
        super::super::findings::store::load(&other)
            .unwrap()
            .is_empty()
    );
}

async fn usable_preview(fx: &Fx, model: &str) {
    let mut p: crate::pricing::Proposals = fx.b.db.get("proposals").unwrap().unwrap();
    p.recommended = model.into();
    fx.b.db.put("proposals", &p).unwrap();
    flag(fx, Flag::FindingsHome).await;
}

#[tokio::test]
async fn a_viewer_cannot_approve_and_finance_can_only_create_one_governed_proposal() {
    let (fx, stripe, model) = switch_fixture(false).await;
    usable_preview(&fx, &model).await;
    let viewer = member(&fx, Role::Viewer).await;
    let finance = member(&fx, Role::Finance).await;
    let (s, mine) = fx.get("/v1/findings?limit=1", Some(&viewer), None).await;
    assert_eq!(s, Http::OK, "{mine}");
    assert_eq!(mine["can_approve"], false);
    let f = &mine["data"][0];
    let id = f["id"].as_str().unwrap();
    assert_eq!(f["customer_name"], "Hollow Pine Labs");
    assert_eq!(f["action"]["invoice_preview"]["billed_cents"], 2000);
    assert_eq!(f["action"]["invoice_preview"]["proposed_cents"], 2100);
    let version = f["action"]["version"].as_str().unwrap();

    let approve = |bearer: &str, version: &str| {
        review(&fx, id, "approve", Some(bearer)).json(&json!({"version": version}))
    };
    let (s, b) = send(approve(&viewer, version)).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "forbidden_role"));
    let (s, b) = send(approve(&finance, "old-version")).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "stale_proposal"));
    let (a, b) = tokio::join!(
        send(approve(&finance, version)),
        send(approve(&finance, version))
    );
    let (ok, conflict) = if a.0 == Http::CREATED { (a, b) } else { (b, a) };
    assert_eq!(ok.0, Http::CREATED, "{}", ok.1);
    assert_eq!(
        (conflict.0, code(&conflict.1)),
        (Http::CONFLICT, "conflict")
    );
    let proposal = &ok.1["proposal"];
    let switch_id = proposal["id"].as_str().unwrap();
    assert_eq!(ok.1["finding"]["switch_proposal_id"], switch_id);
    assert_eq!(ok.1["finding"]["status"], "approved");
    assert_eq!(proposal["status"], "proposed");
    assert_eq!(proposal["diff"]["rows"][0]["would_pay_cents"], 2100);
    let (s, b) = send(confirm(
        &fx,
        switch_id,
        Some(&finance),
        proposal["confirmation_id"].as_str().unwrap(),
        "findings-confirm",
    ))
    .await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "forbidden_role"));
    assert!(stripe.mutations.lock().unwrap().is_empty());
    let (_, switches) = fx.get("/v1/switches", None, Some(fx.cookie())).await;
    assert_eq!(switches["data"].as_array().unwrap().len(), 1);
}
