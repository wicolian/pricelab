//! Exercise the same workspace snapshot through HTTP and MCP with real credentials.

use super::*;

const ID: &str = "cus_forecast_amber";
const OTHER: &str = "cus_forecast_birch";
const PATH: &str = "/v1/forecasts/cus_forecast_amber";

fn store_fixture(ws: &Ws, ids: &[&str]) {
    use crate::playground::{BillRow, CustomerRow, Tables, UsageRow};
    let mut t = Tables::default();
    for &id in ids {
        t.customers.push(CustomerRow {
            id: id.into(),
            name: "Amber Kite".into(),
            plan: "pro".into(),
            seats: 1,
        });
        for month in 1..=3 {
            t.bills.push(BillRow {
                customer: id.into(),
                month,
                billed_usd: 40.0,
                paid_usd: None,
            });
            t.usage.push(UsageRow {
                customer: id.into(),
                month,
                meter: "jobs".into(),
                units: 200.0,
                ai_cost_usd: 50.0,
            });
        }
    }
    let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp();
    let snapshot = crate::playground::to_snapshot(&t, now).unwrap();
    let mut ontology = crate::ontology::draft_from(Some(&snapshot), &[], (0, 0), 50.0, now);
    ontology.status = "approved".into();
    ontology.margin_target.by_plan.insert("pro".into(), 60.0);
    ontology.pricing.contracts.push(serde_json::from_value(json!({
        "id": "forecast_amber_contract", "customer": "Amber Kite", "start": "2026-08-01",
        "account":{"id": ID, "name": "Amber Kite"},
        "list": {
            "id": "amber_plan", "name": "Amber plan",
            "units": [{"id":"jobs", "name":"job", "source":{"kind":"meter", "meter":"jobs"}}],
            "charges": [
                {"id":"base", "label":"Base", "price":{"kind":"flat","amount":4000}},
                {"id":"jobs", "label":"Jobs", "unit":"jobs", "included":{"units":100}, "price":{"kind":"per_unit","rate":"0.05"}}
            ]
        },
        "billing":{}
    })).unwrap());
    ws.db.put("snapshot", &snapshot).unwrap();
    ws.db.put("ontology", &ontology).unwrap();
}

#[tokio::test]
async fn forecast_http_requires_read_access_and_the_workspace_flag_and_pages_known_customers() {
    let fx = Fx::start(Opts::default()).await;
    store_fixture(&fx.a, &["cus_forecast_private"]);
    store_fixture(&fx.b, &[OTHER, ID]);
    let owner = Actor::new("test", "t", "owner");
    let (viewer, record) = fx
        .app
        .gov
        .add_member(&fx.b.id, Role::Viewer, "Amber", owner.clone())
        .await
        .unwrap();
    let (status, body) = fx.get(PATH, Some(&viewer), None).await;
    assert_eq!((status, code(&body)), (Http::FORBIDDEN, "flag_off"));
    let (status, body) = fx.get("/v1/forecasts", Some(&viewer), None).await;
    assert_eq!((status, code(&body)), (Http::FORBIDDEN, "flag_off"));

    flag(&fx, Flag::Forecast).await;
    let (status, body) = fx.get(PATH, None, None).await;
    assert_eq!(status, Http::UNAUTHORIZED, "{body}");
    let ingest = key(&fx, &["ingest:write"]).await;
    let (status, body) = fx.get(PATH, Some(&ingest), None).await;
    assert_eq!((status, code(&body)), (Http::FORBIDDEN, "missing_scope"));
    let (status, body) = fx
        .get("/v1/forecasts/cus_forecast_private", Some(&viewer), None)
        .await;
    assert_eq!((status, code(&body)), (Http::NOT_FOUND, "not_found"));
    for invalid in [
        "/v1/forecasts/%20",
        "/v1/forecasts?limit=0",
        "/v1/forecasts?cursor=bad",
    ] {
        let (status, body) = fx.get(invalid, Some(&viewer), None).await;
        assert_eq!(status, Http::BAD_REQUEST, "{body}");
    }

    let (status, body) = fx.get(PATH, Some(&viewer), None).await;
    assert_eq!(status, Http::OK, "{body}");
    assert_eq!(body["status"], "ready");
    assert_eq!(
        body["forecast"]["bill_cents"],
        json!({"low":4500,"mid":4500,"high":4500})
    );
    assert_eq!(
        body["forecast"]["cost_cents"],
        json!({"low":5000,"mid":5000,"high":5000})
    );
    assert_eq!(body["forecast"]["finding"]["monthly_cents"], -3200);
    assert_eq!(body["forecast"]["from"], "2027-01-01");
    assert_eq!(body["forecast"]["margin_target_bps"], 6000);
    println!(
        "GET {PATH} HTTP {status} {}",
        json!({
            "customer_id": body["customer_id"], "status": body["status"], "from":body["forecast"]["from"],
            "bill_cents":body["forecast"]["bill_cents"],"cost_cents":body["forecast"]["cost_cents"],
            "monthly_cents":body["forecast"]["finding"]["monthly_cents"],
        })
    );

    let (status, first) = fx.get("/v1/forecasts?limit=1", Some(&viewer), None).await;
    assert_eq!(status, Http::OK, "{first}");
    assert_eq!(first["data"], json!([body]));
    assert_eq!(first["has_more"], true);
    let cursor = first["next_cursor"].as_str().unwrap();
    let (status, last) = fx
        .get(
            &format!("/v1/forecasts?limit=1&cursor={cursor}"),
            Some(&viewer),
            None,
        )
        .await;
    assert_eq!(status, Http::OK, "{last}");
    assert_eq!(last["data"][0]["customer_id"], OTHER);
    assert_eq!(last["data"][0]["status"], "needs_approved_contract");
    assert_eq!(last["has_more"], false);
    assert!(last["next_cursor"].is_null());

    assert!(
        fx.app
            .gov
            .revoke_member(&fx.b.id, &record.id, owner)
            .await
            .unwrap()
    );
    let (status, body) = fx.get(PATH, Some(&viewer), None).await;
    assert_eq!(
        (status, code(&body)),
        (Http::UNAUTHORIZED, "invalid_member")
    );
}

#[tokio::test]
async fn forecast_mcp_visibility_and_dispatch_share_the_http_forecast() {
    let fx = Fx::start(Opts::default()).await;
    store_fixture(&fx.b, &[ID]);
    let read = key(&fx, &["read"]).await;
    let args = json!({"name":"forecast_customer","arguments":{"customer": ID}});
    flag(&fx, Flag::McpToolsV2).await;

    let list = rpc(&fx, &read, "tools/list", json!({})).await;
    assert!(!tool_names(&list).contains(&"forecast_customer".into()));
    let rejected = rpc(&fx, &read, "tools/call", args.clone()).await;
    assert_eq!(rejected["error"]["code"], -32602);

    flag(&fx, Flag::Forecast).await;
    let list = rpc(&fx, &read, "tools/list", json!({})).await;
    let tool = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "forecast_customer")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    let (status, http) = fx.get(PATH, Some(&read), None).await;
    assert_eq!(status, Http::OK, "{http}");
    let answer = rpc(&fx, &read, "tools/call", args).await;
    assert_eq!(answer["result"]["structuredContent"], http, "{answer}");
    let bad = rpc(
        &fx,
        &read,
        "tools/call",
        json!({"name":"forecast_customer","arguments":{"customer":ID,"workspace":"elsewhere"}}),
    )
    .await;
    assert_eq!(bad["result"]["isError"], true);
    assert!(
        bad["result"]["structuredContent"]["refused"]
            .as_str()
            .unwrap()
            .contains("bad_request")
    );
}
