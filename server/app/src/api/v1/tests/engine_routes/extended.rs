use super::*;

fn extended_fixture() -> (engine::Contract, engine::Contract, Value) {
    let mut c = engine::fixtures::volume_tiers();
    c.list.currency = "eur".into();
    c.billing.every_months = 12;
    c.commit = Some(engine::Commit {
        years: vec![1_000],
        counts: engine::Counts::Usage,
        prepaid: Some(500),
        currency: None,
    });
    let charge = &mut c.list.charges[0];
    charge.price = engine::Price::PerUnit {
        rate: engine::Rate::dollars("0.08").unwrap(),
    };
    let mut regional = charge.clone();
    regional.id = "regional".into();
    regional.currency = Some("inr".into());
    regional.price = engine::Price::PerUnit {
        rate: engine::Rate::dollars("0.20").unwrap(),
    };
    c.list.charges.push(regional);
    let mut proposed = c.clone();
    proposed.list.charges[1].price = engine::Price::PerUnit {
        rate: engine::Rate::dollars("0.25").unwrap(),
    };
    let usage = engine::fixtures::usage(engine::fixtures::day(2026, 8, 1), "calls", "", 100);
    (c, proposed, json!({"usage": [usage], "to": "2027-01-01"}))
}

#[tokio::test]
async fn extended_billing_checks_role_scope_flag_and_saved_contract_workspace() {
    let fx = Fx::start(Opts::default()).await;
    let pricing = key(&fx, &["read", "ontology:read"]).await;
    let read = key(&fx, &["read"]).await;
    let viewer = member(&fx, Role::Viewer).await;
    let (current, proposed, period) = extended_fixture();
    let id = current.id.clone();
    save_contract(&fx.b, current.clone());
    let calculate = json!({"contract": id, "period": period});
    let compare = json!({
        "current": id, "proposed": proposed, "period": period,
        "cost_by_currency": {"eur": 400, "inr": 500}
    });
    let replay = json!({"rows": [calculate, {"contract": proposed, "period": period}]});
    let routes = [
        ("/v1/contracts", &calculate),
        ("/v1/whatif", &compare),
        ("/v1/replay", &replay),
    ];
    flag(&fx, Flag::WhatIf).await;
    for (path, args) in routes {
        let (s, b) = send(fx.req(M::POST, path, Some(&pricing)).json(args)).await;
        assert_eq!((s, code(&b)), (Http::FORBIDDEN, "flag_off"), "{path}");
    }

    let (s, body) = fx.get("/v1/contracts", Some(&pricing), None).await;
    assert_eq!((s, &body["contracts"]), (Http::OK, &json!([])));

    flag(&fx, Flag::ExtendedBilling).await;
    for (path, args) in routes {
        for (credential, expected) in [(&viewer, "forbidden_role"), (&read, "missing_scope")] {
            let (s, b) = send(fx.req(M::POST, path, Some(credential)).json(args)).await;
            assert_eq!((s, code(&b)), (Http::FORBIDDEN, expected), "{path}");
        }
    }

    let elsewhere = fixture::mint(&fx, None, Some(&["ontology:read"])).await;
    for feature in [Flag::WhatIf, Flag::ExtendedBilling] {
        fx.app
            .gov
            .set_flag(
                feature,
                flags::Scope::Workspace(fx.a.id.clone()),
                true,
                Actor::new("test", "t", "owner"),
            )
            .await
            .unwrap();
    }
    let (s, b) = send(
        fx.req(M::POST, "/v1/contracts", Some(&elsewhere))
            .json(&calculate),
    )
    .await;
    assert_eq!((s, code(&b)), (Http::NOT_FOUND, "not_found"));
}

#[tokio::test]
async fn extended_billing_returns_currency_specific_invoices_and_comparisons() {
    let fx = Fx::start(Opts::default()).await;
    let pricing = key(&fx, &["read", "ontology:read"]).await;
    flag(&fx, Flag::WhatIf).await;
    flag(&fx, Flag::ExtendedBilling).await;
    let (current, proposed, period) = extended_fixture();
    let id = current.id.clone();
    save_contract(&fx.b, current.clone());
    let calculate = json!({"contract": id, "period": period});
    let compare = json!({
        "current": id, "proposed": proposed, "period": period,
        "cost_by_currency": {"eur": 400, "inr": 500}
    });
    let replay = json!({"rows": [calculate, {"contract": proposed, "period": period}]});
    let (s, b) = fx.get("/v1/contracts", Some(&pricing), None).await;
    assert_eq!(s, Http::OK);
    assert_eq!(b["contracts"][0]["commit"]["prepaid"], 500);
    let (s, b) = send(
        fx.req(M::POST, "/v1/contracts", Some(&pricing))
            .json(&calculate),
    )
    .await;
    assert_eq!(s, Http::OK, "{b}");
    assert_eq!(b["stripe_native"], false);
    let statement = &b["statement"];
    assert!(statement.get("total").is_none());
    assert_eq!(statement["invoices"][0]["issued_on"], "2026-01-01");
    assert_eq!(
        statement["invoices"][0]["totals_by_currency"],
        json!({"eur": 500})
    );
    assert_eq!(
        statement["invoices"][1]["totals_by_currency"],
        json!({"eur": 500, "inr": 2_000})
    );
    assert_eq!(
        statement["totals_by_currency"],
        json!({"eur": 1_000, "inr": 2_000})
    );
    assert!(b["words"].as_array().unwrap().iter().any(|word| {
        word.as_str()
            .unwrap()
            .contains("EUR 5.00 is paid once at signing")
    }));

    let (s, b) = send(fx.req(M::POST, "/v1/replay", Some(&pricing)).json(&replay)).await;
    assert_eq!(s, Http::OK, "{b}");
    assert_eq!(
        b["rows"][1]["statement"]["totals_by_currency"],
        json!({"eur": 1_000, "inr": 2_500})
    );

    let post_compare =
        |input: &Value| send(fx.req(M::POST, "/v1/whatif", Some(&pricing)).json(input));
    let (s, b) = post_compare(&compare).await;
    assert_eq!(s, Http::OK, "{b}");
    assert_eq!(b["change_by_currency"]["eur"]["change_cents"], 0);
    assert_eq!(b["change_by_currency"]["inr"]["change_cents"], 500);
    assert_eq!(
        b["change_by_currency"]["inr"]["proposed"]["profit_cents"],
        2_000
    );
    assert!(b.get("change_cents").is_none());

    let mut invalid = compare.clone();
    invalid.as_object_mut().unwrap().remove("cost_by_currency");
    invalid["cost_cents"] = 900.into();
    let (s, b) = post_compare(&invalid).await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "bad_request"));
    assert_eq!(
        b["error"]["message"],
        "Send cost_by_currency for a mixed agreement"
    );
    invalid.as_object_mut().unwrap().remove("cost_cents");
    invalid["cost_by_currency"] = json!({"eur": 400});
    let (s, b) = post_compare(&invalid).await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "bad_request"));

    let mut bad_contract = json!({"contract": current, "period": period});
    bad_contract["contract"]["commit"]["prepaid"] = (-1).into();
    let (s, b) = send(
        fx.req(M::POST, "/v1/contracts", Some(&pricing))
            .json(&bad_contract),
    )
    .await;
    assert_eq!((s, code(&b)), (Http::BAD_REQUEST, "bad_request"));
    assert_eq!(b["error"]["message"], "commit.prepaid cannot be negative");

    flag(&fx, Flag::McpToolsV2).await;
    let out = rpc(
        &fx,
        &pricing,
        "tools/call",
        json!({"name": "price_contract", "arguments": calculate}),
    )
    .await;
    assert_eq!(
        out["result"]["structuredContent"]["statement"]["totals_by_currency"],
        json!({"eur": 1_000, "inr": 2_000})
    );
}
