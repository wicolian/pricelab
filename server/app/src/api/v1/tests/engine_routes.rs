use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use pricelab_core::{
    engine,
    levers::{Inputs, LeverSource, RunStore, Settings, fixtures::Leaky},
};

fn contract_fixture() -> (engine::Contract, engine::Contract, Value) {
    let current = engine::fixtures::enterprise();
    let mut list = current.clone();
    list.overrides.clear();
    let period = json!({"usage": engine::fixtures::enterprise_usage(), "to": "2026-05-01"});
    (current, list, period)
}

fn save_contract(ws: &Ws, contract: engine::Contract) {
    let mut ontology = crate::ontology::build_draft(None, &ws.db, 60.0, 1).unwrap();
    ontology.pricing.contracts.push(contract);
    ontology.status = "approved".into();
    ontology.version = 1;
    ws.db.put("ontology", &ontology).unwrap();
}

#[tokio::test]
async fn engine_contract_routes_price_lines_and_enforce_flags_scopes_and_saved_contract_tenancy() {
    let fx = Fx::start(Opts::default()).await;
    let pricing = key(&fx, &["ontology:read"]).await;
    let read = key(&fx, &["read"]).await;
    let (current, proposed, period) = contract_fixture();
    let id = current.id.clone();
    save_contract(&fx.b, current.clone());
    let calculate = json!({"contract": id, "period": period});
    let compare =
        json!({"current": id, "proposed": proposed, "period": period, "cost_cents": 20000});
    let replay = json!({"rows": [calculate, {"contract": proposed, "period": period}]});
    let routes = [
        ("/v1/contracts", &calculate),
        ("/v1/whatif", &compare),
        ("/v1/replay", &replay),
    ];
    for (path, args) in routes {
        let (s, b) = send(fx.req(M::POST, path, Some(&pricing)).json(args)).await;
        assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"), "{path}");
    }
    let (s, b) = fx.get("/v1/contracts", Some(&pricing), None).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
    flag(&fx, Flag::WhatIf).await;
    for (path, args) in routes {
        let (s, b) = send(fx.req(M::POST, path, Some(&read)).json(args)).await;
        assert_eq!((s, code(&b)), (Http::FORBIDDEN, "missing_scope"), "{path}");
    }
    let (s, b) = fx.get("/v1/contracts", Some(&pricing), None).await;
    assert_eq!((s, &b["contracts"][0]["id"]), (Http::OK, &json!(id)));

    let (s, b) = send(
        fx.req(M::POST, "/v1/contracts", Some(&pricing))
            .json(&calculate),
    )
    .await;
    assert_eq!(
        (s, &b["stripe_native"], &b["statement"]["total"]),
        (Http::OK, &json!(false), &json!(40_567))
    );
    assert_eq!(b["statement"]["invoices"][0]["lines"][0]["amount"], 40_567);
    let (s, b) = send(fx.req(M::POST, "/v1/whatif", Some(&pricing)).json(&compare)).await;
    assert_eq!((s, &b["change_cents"]), (Http::OK, &json!(4507)));
    assert_eq!(b["current"]["priced_by"], "pricelab");
    let (s, b) = send(fx.req(M::POST, "/v1/replay", Some(&pricing)).json(&replay)).await;
    assert_eq!(
        (s, &b["rows"][1]["statement"]["total"]),
        (Http::OK, &json!(45_074))
    );
    assert_eq!(
        b["rows"][0]["priced_by_words"],
        "priced by pricelab, not by Stripe"
    );

    let mut invalid = current;
    invalid.billing.every_months = 0;
    let (s, b) = send(
        fx.req(M::POST, "/v1/contracts", Some(&pricing))
            .json(&json!({"contract": invalid, "period": period})),
    )
    .await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "bad_request"));

    let elsewhere = fixture::mint(&fx, None, Some(&["ontology:read"])).await;
    fx.app
        .gov
        .set_flag(
            Flag::WhatIf,
            flags::Scope::Workspace(fx.a.id.clone()),
            true,
            Actor::new("test", "t", "owner"),
        )
        .await
        .unwrap();
    let (s, b) = fx.get("/v1/contracts", Some(&elsewhere), None).await;
    assert_eq!((s, &b["contracts"]), (Http::OK, &json!([])));
    let (s, b) = send(
        fx.req(M::POST, "/v1/contracts", Some(&elsewhere))
            .json(&calculate),
    )
    .await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
}

fn save_levers(ws: &Ws) {
    let biz = Leaky::new();
    let snap = biz.costed().unwrap();
    let settings = Settings::all_on(67.0, true);
    let facts = pricelab_core::levers::fixtures::ready(biz.facts(&snap)).unwrap();
    let runs = biz
        .runs_between(snap.windows[0].start, snap.windows[2].end)
        .unwrap();
    let report = pricelab_core::levers::detect(&Inputs {
        snap: &snap,
        facts: &facts,
        runs: &runs,
        costs: &biz,
        settings: &settings,
    })
    .unwrap();
    let recovered = report
        .findings
        .iter()
        .find(|f| f.lever == pricelab_core::levers::Lever::Unpaid)
        .unwrap()
        .id
        .clone();
    ws.db.put("target_margin_pct", &67.0).unwrap();
    ws.db.put("snapshot", &snap).unwrap();
    ws.db
        .put(
            crate::levers::KEY,
            &crate::levers::Stored {
                run_at: snap.as_of,
                synced_at: snap.synced_at,
                target_bps: 6700,
                stripe_calls: 0,
                report,
            },
        )
        .unwrap();
    crate::levers::set_state(
        &ws.db,
        &recovered,
        pricelab_core::levers::found::State::Recovered,
        Some(300),
    )
    .unwrap();
}

#[tokio::test]
async fn engine_levers_find_and_explain_money_and_deliver_two_signed_event_types_once() {
    let fx = Fx::start(Opts::default()).await;
    let read = key(&fx, &["read"]).await;
    let hooks = key(&fx, &["webhooks:write"]).await;
    let viewer = member(&fx, Role::Viewer).await;
    let dev = member(&fx, Role::Developer).await;
    let (s, delegated) = send(
        fx.req(M::POST, "/v1/keys", Some(&dev))
            .json(&json!({"name":"developer reader","scopes":["read"]})),
    )
    .await;
    assert_eq!(s, Http::OK);
    let delegated = delegated["key"].as_str().unwrap();

    let (s, b) = fx.get("/v1/levers", Some(&read), None).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
    flag(&fx, Flag::MoneyLevers).await;
    for credential in [&viewer, delegated] {
        let (s, b) = fx.get("/v1/levers", Some(credential), None).await;
        assert_eq!((s, code(&b)), (Http::FORBIDDEN, "forbidden_role"));
    }
    let (s, b) = fx.get("/v1/levers", Some(&read), None).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "not_ready"));
    save_levers(&fx.b);

    let (url, got) = receiver().await;
    flag(&fx, Flag::WebhooksOut).await;
    let (s, ep) = send(fx.req(M::POST, "/v1/webhooks", Some(&hooks)).json(&json!({
        "url": url, "events": ["lever.found", "ledger.gap_found"],
    })))
    .await;
    assert_eq!(s, Http::CREATED, "{ep}");
    let set_hooks = |on| {
        fx.app.gov.set_flag(
            Flag::WebhooksOut,
            flags::Scope::Workspace(fx.b.id.clone()),
            on,
            Actor::new("test", "t", "owner"),
        )
    };
    set_hooks(false).await.unwrap();
    let (s, b) = fx.get("/v1/levers", Some(&read), None).await;
    assert_eq!(
        (
            s,
            &b["money_found"]["monthly_cents"],
            &b["money_found"]["recovered_cents"]
        ),
        (Http::OK, &json!(23_971), &json!(300))
    );
    assert!(b["findings"][0]["explanation"].is_string());
    assert!(b["findings"][0]["action"]["steps"].is_string());
    set_hooks(true).await.unwrap();
    // A disabled check must not leave messages waiting for the flag to come back on.
    super::super::webhooks::deliver_due(&fx.app).await;
    assert!(got.lock().unwrap().is_empty());
    for _ in 0..2 {
        assert_eq!(fx.get("/v1/levers", Some(&read), None).await.0, Http::OK);
    }
    super::super::webhooks::deliver_due(&fx.app).await;
    let mut ids = std::collections::BTreeSet::new();
    let mut ledger = 0;
    let mut all = 0;
    for (sig, body) in got.lock().unwrap().iter() {
        let ev: Value = serde_json::from_str(body).unwrap();
        let verified = super::super::webhooks::verify(
            ep["secret"].as_str().unwrap(),
            sig,
            body.as_bytes(),
            chrono::Utc::now().timestamp(),
        );
        assert_eq!(verified, Ok(()));
        assert!(
            ids.insert(ev["id"].as_str().unwrap().to_string()),
            "duplicate event {ev}"
        );
        assert_eq!(ev["workspace"], crate::platform::handle(&fx.b.id));
        match ev["type"].as_str().unwrap() {
            "ledger.gap_found" => {
                assert_eq!(ev["data"]["lever"], "unbilled");
                assert_eq!(ev["data"]["found_cents"], 240);
                ledger += 1;
            }
            "lever.found" => all += 1,
            kind => panic!("unexpected event {kind}"),
        }
    }
    assert_eq!((ledger, all), (2, 12));
}

#[tokio::test]
async fn engine_agent_quote_and_receipt_are_scoped_test_only_and_counted_once() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx).await;
    fx.b.db.put("target_margin_pct", &60.0).unwrap();
    let quote_key = key(&fx, &["read", "quote:write"]).await;
    let read = key(&fx, &["read"]).await;
    let who = member(&fx, Role::Developer).await;
    let input =
        json!({"feature":"app_events", "expected_cost_micros":20001, "customer":"cus_v1_aster"});
    let post = |key| fx.req(M::POST, "/v1/quotes", Some(key)).json(&input);
    let (s, b) = send(post(&quote_key)).await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
    flag(&fx, Flag::AgentQuote).await;
    for (credential, expected) in [(&*read, "missing_scope"), (&*who, "forbidden_role")] {
        let (s, b) = send(post(credential)).await;
        assert_eq!((s, code(&b)), (Http::FORBIDDEN, expected));
    }
    let (s, out) = send(post(&quote_key).header("Idempotency-Key", "quote-1")).await;
    assert_eq!(
        (s, &out["mode"], &out["price"]["price_cents"]),
        (Http::CREATED, &json!("simulation"), &json!(6))
    );
    assert_eq!(out["price"]["unit"], "one app_events meter event");
    assert_eq!(
        send(post(&quote_key).header("Idempotency-Key", "quote-1")).await,
        (Http::CREATED, out.clone())
    );
    let x402: Value = serde_json::from_slice(
        &STANDARD
            .decode(out["payment_required"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    let mpp: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(out["mpp"]["request"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(x402["x402Version"], 2);
    assert_eq!(x402["accepts"][0]["network"], "eip155:84532");
    assert_eq!(x402["accepts"][0]["amount"], "60000");
    assert_eq!(mpp["amount"], "6");
    assert_eq!(mpp["currency"], "usd");
    assert_eq!(out["mpp"]["id"], out["id"]);
    assert_eq!(out["mpp"]["expires"], out["expires_at"]);

    let receipt = json!({"quote_id":out["id"], "payment_reference":"test_receipt_1", "amount_cents":6, "currency":"usd"});
    let paid = || {
        fx.req(M::POST, "/v1/paid-requests", Some(&quote_key))
            .json(&receipt)
    };
    let (s, b) = send(paid()).await;
    assert_eq!(
        (s, code(&b)),
        (Http::BAD_REQUEST, "idempotency_key_required")
    );
    let other = fixture::mint(&fx, None, Some(&["quote:write"])).await;
    fx.app
        .gov
        .set_flag(
            Flag::AgentQuote,
            flags::Scope::Workspace(fx.a.id.clone()),
            true,
            Actor::new("test", "t", "owner"),
        )
        .await
        .unwrap();
    let (s, b) = send(
        fx.req(M::POST, "/v1/paid-requests", Some(&other))
            .header("Idempotency-Key", "paid-1")
            .json(&receipt),
    )
    .await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
    let (s, b) = send(post(&other)).await;
    assert_eq!(
        (s, code(&b)),
        (Http::NOT_FOUND, "not_found"),
        "another workspace cannot quote Aster"
    );
    let (s, fresh) = send(post(&quote_key)).await;
    assert_eq!(s, Http::CREATED);
    let mut expired = receipt.clone();
    expired["quote_id"] = fresh["id"].clone();
    fx.b.db
        .conn()
        .execute(
            "update v1_agent_quotes set expires = 1 where id = ?1",
            [fresh["id"].as_str().unwrap()],
        )
        .unwrap();
    let (s, b) = send(
        fx.req(M::POST, "/v1/paid-requests", Some(&quote_key))
            .header("Idempotency-Key", "expired")
            .json(&expired),
    )
    .await;
    assert_eq!((s, code(&b)), (Http::GONE, "quote_expired"));

    let (first, second) = tokio::join!(
        send(paid().header("Idempotency-Key", "paid-1")),
        send(paid().header("Idempotency-Key", "paid-2"))
    );
    assert_eq!(first, second);
    assert_eq!(first.0, Http::CREATED);
    let mut changed = receipt.clone();
    changed["amount_cents"] = json!(7);
    let changed = |k| {
        fx.req(M::POST, "/v1/paid-requests", Some(&quote_key))
            .header("Idempotency-Key", k)
            .json(&changed)
    };
    let (s, b) = send(changed("paid-1")).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "idempotency_key_reused"));
    let (s, b) = send(changed("paid-3")).await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "conflict"));
    let (_, b) = fx.get("/v1/margin", Some(&read), None).await;
    assert_eq!(b["agent_requests"]["paid_requests"], 1);
    assert_eq!(b["agent_requests"]["simulated_revenue_cents"], 6);
    assert_eq!(b["billed_cents"], 51_000);
    assert!(
        (b["agent_requests"]["expected_gross_margin_pct"]
            .as_f64()
            .unwrap()
            - 66.665)
            .abs()
            < 0.0001
    );
    let mut large = input.clone();
    large["expected_cost_micros"] = json!(i64::MAX);
    for n in 0..2 {
        let (s, quote) = send(fx.req(M::POST, "/v1/quotes", Some(&quote_key)).json(&large)).await;
        assert_eq!(s, Http::CREATED);
        let mut paid = json!({"quote_id":quote["id"], "payment_reference":"test_receipt_1",
            "amount_cents":quote["price"]["price_cents"], "currency":"usd"});
        let (s, b) = send(
            fx.req(M::POST, "/v1/paid-requests", Some(&quote_key))
                .header("Idempotency-Key", format!("reused-reference-{n}"))
                .json(&paid),
        )
        .await;
        assert_eq!((s, code(&b)), (Http::CONFLICT, "conflict"));
        paid["payment_reference"] = json!(format!("test_large_{n}"));
        let (s, b) = send(
            fx.req(M::POST, "/v1/paid-requests", Some(&quote_key))
                .header("Idempotency-Key", format!("large-{n}"))
                .json(&paid),
        )
        .await;
        assert_eq!(s, Http::CREATED, "{b}");
    }
    let (s, b) = fx.get("/v1/margin", Some(&read), None).await;
    assert_eq!(s, Http::OK);
    assert_eq!(b["agent_requests"]["paid_requests"], 3);
    assert!(
        b["agent_requests"]["expected_cost_micros"]
            .as_f64()
            .unwrap()
            > i64::MAX as f64
    );
    fx.app
        .gov
        .set_flag(
            Flag::AgentQuote,
            flags::Scope::Workspace(fx.b.id.clone()),
            false,
            Actor::new("test", "t", "owner"),
        )
        .await
        .unwrap();
    let (s, b) = send(paid().header("Idempotency-Key", "paid-1")).await;
    assert_eq!(
        (s, code(&b)),
        (Http::FORBIDDEN, "flag_off"),
        "a cached receipt still checks the flag"
    );
}

#[tokio::test]
async fn engine_mcp_tools_are_read_only_and_match_pricing_and_lever_results_for_this_workspace() {
    let fx = Fx::start(Opts::default()).await;
    let pricing = key(&fx, &["read", "ontology:read", "quote:write"]).await;
    let reader = key(&fx, &["read"]).await;
    let str_call = |name, arguments| json!({"name": name, "arguments": arguments});
    let list = |key| rpc(&fx, key, "tools/list", json!({}));
    assert_eq!(tool_names(&list(&pricing).await).len(), 6);
    let absent = rpc(
        &fx,
        &pricing,
        "tools/call",
        str_call("price_contract", json!({})),
    )
    .await;
    assert_eq!(absent["error"]["code"], -32602);
    flag(&fx, Flag::McpToolsV2).await;
    flag(&fx, Flag::WhatIf).await;
    flag(&fx, Flag::MoneyLevers).await;
    flag(&fx, Flag::AgentQuote).await;
    save_levers(&fx.b);
    let (current, proposed, period) = contract_fixture();
    let id = current.id.clone();
    save_contract(&fx.b, current);
    let mut ontology = crate::ontology::approved(&fx.b.db).unwrap().unwrap();
    ontology.margin_target.default_pct = 67.0;
    ontology.features.push(crate::ontology::Feature {
        event: "agent_run".into(),
        name: "Agent run".into(),
        meter_id: None,
        unit: "one run".into(),
    });
    fx.b.db.put("ontology", &ontology).unwrap();
    let calculation = json!({"contract": id, "period": period});
    let cases = [
        ("pricing_contracts", json!({}), "/contracts/0/id", json!(id)),
        (
            "price_contract",
            calculation.clone(),
            "/statement/total",
            json!(40567),
        ),
        (
            "pricing_whatif",
            json!({"current":id,"proposed":proposed,"period":period,"cost_cents":20000}),
            "/change_cents",
            json!(4507),
        ),
        (
            "replay_contracts",
            json!({"rows":[calculation]}),
            "/rows/0/priced_by_words",
            json!("priced by pricelab, not by Stripe"),
        ),
        (
            "money_levers",
            json!({}),
            "/money_found/recovered_cents",
            json!(300),
        ),
        (
            "quote_request",
            json!({"feature":"agent_run","expected_cost_micros":20001}),
            "/price_cents",
            json!(7),
        ),
        (
            "agent_request_margin",
            json!({}),
            "/paid_requests",
            json!(0),
        ),
    ];
    let tools = list(&pricing).await;
    for (name, args, pointer, expected) in cases {
        let entry = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        assert_eq!(entry["annotations"]["readOnlyHint"], true);
        let answer = rpc(&fx, &pricing, "tools/call", str_call(name, args)).await;
        assert_eq!(
            answer["result"]["structuredContent"].pointer(pointer),
            Some(&expected),
            "{name}: {answer}"
        );
    }
    let names = tool_names(&list(&reader).await);
    for name in [
        "pricing_contracts",
        "price_contract",
        "pricing_whatif",
        "replay_contracts",
        "quote_request",
        "agent_request_margin",
    ] {
        assert!(!names.iter().any(|n| n == name), "{name}: {names:?}");
        let answer = rpc(&fx, &reader, "tools/call", str_call(name, json!({}))).await;
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
    }
    let elsewhere = fixture::mint(&fx, None, Some(&["read", "ontology:read"])).await;
    for f in [Flag::WhatIf, Flag::McpToolsV2] {
        fx.app
            .gov
            .set_flag(
                f,
                flags::Scope::Workspace(fx.a.id.clone()),
                true,
                Actor::new("test", "t", "owner"),
            )
            .await
            .unwrap();
    }
    let answer = rpc(
        &fx,
        &elsewhere,
        "tools/call",
        str_call("price_contract", json!({"contract": id, "period": period})),
    )
    .await;
    assert_eq!(answer["result"]["isError"], true);
    assert!(
        answer["result"]["structuredContent"]["refused"]
            .as_str()
            .unwrap()
            .contains("(not_found)")
    );
}

#[tokio::test]
async fn engine_workspace_replay_runs_the_price_book_and_switch_refuses_the_shape() {
    let fx = Fx::start(Opts::default()).await;
    let mut proposals = seed(&fx).await;
    let mut snap: crate::sync::Snapshot = fx.b.db.get("snapshot").unwrap().unwrap();
    for month in snap.customers.iter_mut().flat_map(|c| &mut c.months) {
        month.usage.insert("api_requests".into(), 2_000_000.0);
    }
    fx.b.db.put("snapshot", &snap).unwrap();
    let mut model = proposals.models.remove(0);
    let plan = engine::fixtures::enterprise().list;
    for tier in &mut model.tiers {
        tier.engine = Some(plan.clone());
    }
    let id = model.id.clone();
    proposals.models = vec![model];
    fx.b.db.put("proposals", &proposals).unwrap();
    let key = key(&fx, &["read", "switch:write"]).await;
    let start = || {
        send(
            fx.req(M::POST, "/v1/replays", Some(&key))
                .header("Idempotency-Key", "engine-replay"),
        )
    };
    let (s, b) = start().await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
    flag(&fx, Flag::WhatIf).await;
    let (s, b) = start().await;
    assert_eq!(s, Http::ACCEPTED, "{b}");
    let replay = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let (s, replay) = fx.get("/v1/replays/latest", Some(&key), None).await;
            assert_eq!(s, Http::OK, "{replay}");
            match replay["status"].as_str().unwrap() {
                "done" => break replay,
                "error" => panic!("engine replay failed: {replay}"),
                _ => tokio::task::yield_now().await,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(replay["stripe_previews"], 0);
    assert_eq!(replay["drafts"][0]["priced_by"], "pricelab");
    assert_eq!(
        replay["drafts"][0]["priced_by_words"],
        "priced by pricelab, not by Stripe"
    );
    assert!(replay["drafts"][0]["revenue_cents"].as_i64().unwrap() > 0);
    let mcp = rpc(
        &fx,
        &key,
        "tools/call",
        json!({"name":"replay_results","arguments":{}}),
    )
    .await;
    assert_eq!(
        mcp["result"]["structuredContent"]["models"][0]["priced_by"],
        "pricelab"
    );

    flag(&fx, Flag::Approvals).await;
    let (s, b) = send(
        fx.req(M::POST, "/v1/switches", Some(&key))
            .json(&json!({"model": id, "customers":["cus_v1_aster"]})),
    )
    .await;
    assert_eq!((s, code(&b)), (Http::CONFLICT, "mapped_shape_needs_push"));
    assert!(b["confirmation_id"].is_null());
    fx.app
        .gov
        .set_flag(
            Flag::WhatIf,
            flags::Scope::Workspace(fx.b.id.clone()),
            false,
            Actor::new("test", "t", "owner"),
        )
        .await
        .unwrap();
    let (s, b) = start().await;
    assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"));
}

#[tokio::test]
async fn engine_agent_routes_refuse_live_workspaces_even_with_the_flag_on() {
    let fx = Fx::start(Opts {
        live: true,
        ..Default::default()
    })
    .await;
    let key = fixture::mint(&fx, None, Some(&["quote:write"])).await;
    fx.app
        .gov
        .set_flag(
            Flag::AgentQuote,
            flags::Scope::Workspace(fx.a.id.clone()),
            true,
            Actor::new("test", "t", "owner"),
        )
        .await
        .unwrap();
    for path in ["/v1/quotes", "/v1/paid-requests"] {
        let (s, b) = send(
            fx.req(M::POST, path, Some(&key))
                .header("Idempotency-Key", "live-1")
                .json(&json!({})),
        )
        .await;
        assert_eq!(
            (s, code(&b)),
            (Http::FORBIDDEN, "environment_mismatch"),
            "{path}: {b}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_quote_store_and_flag_refuse_postgres_at_the_http_boundary() {
    let Some(pg) = crate::platform::pg_tests::app_pool().await else {
        return;
    };
    let mut fx = Fx::start(Opts::default()).await;
    fx.app.gov = crate::platform::Gov::postgres(pg);
    fx.base = fixture::serve(fx.app.clone()).await;
    let request = |method, path| fx.req(method, path, None).header("cookie", fx.cookie());
    let (s, b) = send(request(M::PUT, "/api/flags/agent_quote").json(&json!({"on":true}))).await;
    assert_eq!(s, Http::NOT_IMPLEMENTED);
    assert!(
        b["error"]
            .as_str()
            .unwrap()
            .contains("agent_quote keeps its data in SQLite")
    );
    for path in ["/v1/quotes", "/v1/paid-requests"] {
        let (s, b) = send(
            request(M::POST, path)
                .header("Idempotency-Key", "pg-quote")
                .json(&json!({})),
        )
        .await;
        assert_eq!((s, code(&b)), (Http::NOT_IMPLEMENTED, "unavailable"));
        assert!(
            b["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Agent quotes")
        );
    }
}

mod extended;
