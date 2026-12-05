//! Cloud exports use the real /v1 and MCP routers, fictional provider rows,
//! an in-process billing snapshot and the workspace's actual flag and role gate.
#![forbid(unsafe_code)]

use super::{
    Actor, DEFAULT_WS, Flag, Fx, Http, M, Opts, Role, Value, code, fixture, flags, json, key,
    member, send,
};
use crate::cloud_cost::{CloudExportFormat, allocation, import};
use crate::sync::Snapshot;
use proptest::prelude::*;

const UPLOAD: &str = "/v1/cloud-cost/sources/fern-cloud/2026-11/aws_cur_csv";
const SOURCES: &str = "/v1/cloud-cost/sources";
const RULES: &str = "/v1/cloud-cost/allocation-rules";
const ALLOCATIONS: &str = "/v1/cloud-cost/allocations?period=2026-11";
const CUSTOMER: &str = "/v1/customers/cus_north";
const AWS: &str = include_str!("fixtures/cloud_cost/aws.csv");
const AZURE_ACTUAL: &str = include_str!("fixtures/cloud_cost/azure-actual.csv");
const AZURE_AMORTIZED: &str = include_str!("fixtures/cloud_cost/azure-amortized.csv");

#[test]
fn cloud_cost_openapi_preserves_quote_receipts_and_describes_both_evidence_shapes() {
    let document: Value = serde_json::from_str(&super::super::openapi::spec_json()).unwrap();
    let schemas = &document["components"]["schemas"];
    assert!(schemas["Receipt"]["properties"]["steps"].is_object());
    assert_eq!(
        schemas["CloudExportReceipt"]["properties"]["total_cents"],
        json!({"type":"integer","format":"int64"})
    );
    assert_eq!(
        schemas["CloudAllocationEvidence"]["properties"]["rule"]["$ref"],
        "#/components/schemas/AppliedCloudRule"
    );
    assert!(schemas["CloudFindingEvidence"]["properties"]["label"].is_object());
    assert_eq!(
        schemas["FindingParts"]["properties"]["evidence"]["items"]["$ref"],
        "#/components/schemas/CloudFindingEvidence"
    );
    let upload = &document["paths"]["/v1/cloud-cost/sources/{source}/{period}/{format}"]["put"];
    assert_eq!(
        upload["requestBody"]["content"]["application/gzip"]["schema"]["format"],
        "binary"
    );
}

fn snapshot() -> Snapshot {
    let mut tables = crate::playground::Tables::default();
    for (customer, name, units, ai_cost) in [
        ("cus_north", "North Fern", 1.0, 10.0),
        ("cus_south", "South Alder", 3.0, 5.0),
    ] {
        tables.customers.push(crate::playground::CustomerRow {
            id: customer.into(),
            name: name.into(),
            plan: "pro".into(),
            seats: 1,
        });
        tables.bills.push(crate::playground::BillRow {
            customer: customer.into(),
            month: 3,
            billed_usd: 100.0,
            paid_usd: None,
        });
        tables.usage.push(crate::playground::UsageRow {
            customer: customer.into(),
            month: 3,
            meter: "app_events".into(),
            units,
            ai_cost_usd: ai_cost,
        });
    }
    crate::playground::to_snapshot(&tables, 1_795_651_200).unwrap()
}

fn seed(fx: &Fx) {
    let snapshot = snapshot();
    let analysis = crate::margin::analyse(&snapshot, &fx.b.db).unwrap();
    fx.b.db.put_margin(&snapshot, &analysis).unwrap();
    fx.b.db.put("target_margin_pct", &60.0_f64).unwrap();
}

fn rules() -> Value {
    json!({"rules":[
        {"id":"tag-customer","method":"tag","tag":"user:customer_id","mapping":{"north":"cus_north"}},
        {"id":"pool-usage","method":"usage_share","meter":"app_events","match_tag":{"key":"user:pool","value":"shared"}},
        {"id":"azure-tenant","method":"tag","tag":"tenant","mapping":{"south":"cus_south"}}
    ]})
}

fn upload(fx: &Fx, token: &str, data: impl Into<reqwest::Body>) -> reqwest::RequestBuilder {
    fx.req(M::PUT, UPLOAD, Some(token))
        .header("content-type", "text/csv")
        .body(data)
}

async fn switch(fx: &Fx, workspace: &str, on: bool) {
    fx.app
        .gov
        .set_flag(
            Flag::CloudCost,
            flags::Scope::Workspace(workspace.into()),
            on,
            Actor::system("test"),
        )
        .await
        .unwrap();
}

async fn tool(fx: &Fx, token: &str, method: &str, params: Value) -> Value {
    let (status, body) = send(
        fx.req(M::POST, "/mcp", Some(token))
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})),
    )
    .await;
    assert_eq!(status, Http::OK, "{body}");
    body
}

fn assert_monthly_allocation(by_month: &Value, receipt: &Value) {
    assert_eq!(by_month["file_total_cents"], 7_800);
    assert_eq!(by_month["allocated_cents"], 7_500);
    assert_eq!(by_month["unallocated_cents"], 300);
    assert_eq!(
        by_month["data"],
        json!([
            {"customer":null,"amount_cents":300},
            {"customer":"cus_north","amount_cents":6000},
            {"customer":"cus_south","amount_cents":1500}
        ])
    );
    let evidence = by_month["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 5);
    assert_eq!(
        evidence[0]["rule"]["id"], "tag-customer",
        "the tagged and shared line uses its first rule"
    );
    assert_eq!(evidence[0]["amount_cents"], 5_501);
    assert_eq!(evidence[1]["rule"]["id"], "pool-usage");
    assert_eq!(evidence[1]["rule"]["customer_millionths"], 1_000_000);
    assert_eq!(evidence[1]["rule"]["total_millionths"], "4000000");
    assert_eq!(evidence[1]["amount_cents"], 500);
    assert_eq!(evidence[2]["amount_cents"], 1_500);
    assert_eq!(evidence[3]["rule"]["method"], "unallocated");
    assert_eq!(evidence[4]["amount_cents"], -1);
    assert!(
        evidence
            .iter()
            .all(|row| row["file_sha256"] == receipt["file_sha256"])
    );
}

fn assert_customer_shortfall(after: &Value) {
    assert_eq!(after["customer"]["ai_cost_cents"], 1_000);
    assert_eq!(after["customer"]["cloud_cost_cents"], 6_000);
    assert_eq!(after["customer"]["margin_cents"], 3_000);
    let findings = after["cloud_cost_findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["kind"], "margin");
    assert_eq!(findings[0]["monthly_cents"], 3_000);
    assert_eq!(findings[0]["confidence"], "med");
    let finding_evidence = findings[0]["evidence"].as_array().unwrap();
    assert_eq!(finding_evidence.len(), 2);
    assert!(
        finding_evidence
            .iter()
            .all(|line| line["kind"] == "cost_line")
    );
    assert_eq!(
        finding_evidence
            .iter()
            .map(|line| line["amount_cents"].as_i64().unwrap())
            .sum::<i64>(),
        6_000
    );
    assert!(
        finding_evidence
            .iter()
            .any(|line| line["label"] == "Allocation rule tag-customer (tag)"
                && line["amount_cents"] == 5500)
    );
    assert!(finding_evidence.iter().any(|line| line["label"]
        == "Allocation rule pool-usage (usage share)"
        && line["amount_cents"] == 500));
}

async fn assert_mcp_matches_allocations(fx: &Fx, reader: &str, by_month: &Value) {
    let listed = tool(fx, reader, "tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let cloud = tools
        .iter()
        .find(|tool| tool["name"] == "cloud_cost_by_customer")
        .unwrap();
    assert_eq!(cloud["annotations"]["readOnlyHint"], true);
    let answer = tool(
        fx,
        reader,
        "tools/call",
        json!({"name":"cloud_cost_by_customer","arguments":{"period":"2026-11"}}),
    )
    .await;
    let payload: Value =
        serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&payload, by_month);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_cost_reconciles_through_http_mcp_and_margin_until_disabled_again() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx);
    let reader = key(&fx, &["read"]).await;
    let finance = member(&fx, Role::Finance).await;

    let (status, baseline_customer) = fx.get(CUSTOMER, Some(&reader), None).await;
    assert_eq!(status, Http::OK);
    assert_eq!(baseline_customer["customer"]["margin_cents"], 9_000);
    let (status, baseline_margin) = fx.get("/v1/margin", Some(&reader), None).await;
    assert_eq!(status, Http::OK);
    assert_eq!(baseline_margin["gross_margin_pct"], 92.5);
    let (status, off) = fx.get(SOURCES, Some(&reader), None).await;
    assert_eq!((status, code(&off)), (Http::FORBIDDEN, "flag_off"));
    let (status, off) = send(upload(&fx, &finance, AWS)).await;
    assert_eq!((status, code(&off)), (Http::FORBIDDEN, "flag_off"));
    assert!(
        tool(
            &fx,
            &reader,
            "tools/call",
            json!({"name":"cloud_cost_by_customer","arguments":{"period":"2026-11"}})
        )
        .await
        .get("error")
        .is_some()
    );

    switch(&fx, &fx.b.id, true).await;
    let (status, answer) = fx.get(CUSTOMER, Some(&reader), None).await;
    assert_eq!(
        (status, answer),
        (Http::OK, baseline_customer.clone()),
        "flag on with no file"
    );
    assert_eq!(
        send(fx.req(M::PUT, RULES, Some(&finance)).json(&rules())).await,
        (Http::OK, rules())
    );
    let (status, receipt) = send(upload(&fx, &finance, AWS)).await;
    assert_eq!(status, Http::OK, "{receipt}");
    assert_eq!(receipt["total_cents"], 7_800);
    assert_eq!(receipt["rows"], 4);

    let (status, by_month) = fx.get(ALLOCATIONS, Some(&reader), None).await;
    assert_eq!(status, Http::OK, "{by_month}");
    assert_monthly_allocation(&by_month, &receipt);
    println!(
        "GET {ALLOCATIONS} {status} {}",
        json!({"file_total_cents":by_month["file_total_cents"],"allocated_cents":by_month["allocated_cents"],"unallocated_cents":by_month["unallocated_cents"],"data":by_month["data"]})
    );
    let (status, sources) = fx.get(SOURCES, Some(&reader), None).await;
    assert_eq!((status, &sources["data"][0]), (Http::OK, &receipt));
    println!(
        "GET {SOURCES} {status} {}",
        json!({"source":sources["data"][0]["source"],"total_cents":sources["data"][0]["total_cents"],"rows":sources["data"][0]["rows"]})
    );

    let (status, after) = fx.get(CUSTOMER, Some(&reader), None).await;
    assert_eq!(status, Http::OK, "{after}");
    assert_customer_shortfall(&after);
    println!("GET {CUSTOMER} {status} {}", after["customer"]);
    let (status, margin) = fx.get("/v1/margin", Some(&reader), None).await;
    assert_eq!(status, Http::OK, "{margin}");
    assert_eq!(margin["gross_margin_pct"], 55.0);
    assert_eq!(margin["ai_cost_cents"], 1_500);
    assert_eq!(margin["cloud_cost_cents"], 7_500);
    println!(
        "GET /v1/margin {status} {}",
        json!({"billed_cents":margin["billed_cents"],"ai_cost_cents":margin["ai_cost_cents"],"cloud_cost_cents":margin["cloud_cost_cents"],"gross_margin_pct":margin["gross_margin_pct"]})
    );

    assert_mcp_matches_allocations(&fx, &reader, &by_month).await;

    switch(&fx, &fx.b.id, false).await;
    assert_eq!(
        fx.get(CUSTOMER, Some(&reader), None).await,
        (Http::OK, baseline_customer)
    );
    assert_eq!(
        fx.get("/v1/margin", Some(&reader), None).await,
        (Http::OK, baseline_margin)
    );
    let listed = tool(&fx, &reader, "tools/list", json!({})).await;
    assert!(
        !listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "cloud_cost_by_customer")
    );
    assert!(
        tool(
            &fx,
            &reader,
            "tools/call",
            json!({"name":"cloud_cost_by_customer","arguments":{"period":"2026-11"}})
        )
        .await
        .get("error")
        .is_some()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_cost_scopes_roles_and_workspace_fail_closed() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx);
    switch(&fx, &fx.b.id, true).await;
    switch(&fx, DEFAULT_WS, true).await;
    let finance = member(&fx, Role::Finance).await;
    let viewer = member(&fx, Role::Viewer).await;
    let read_only = key(&fx, &["read"]).await;
    let outsider = fixture::mint(&fx, None, Some(&["read"])).await;
    let developer = member(&fx, Role::Developer).await;
    for token in [&viewer, &developer] {
        let (status, refused) = send(upload(&fx, token, AWS)).await;
        assert_eq!(
            (status, code(&refused)),
            (Http::FORBIDDEN, "forbidden_role")
        );
        let (status, refused) = send(fx.req(M::PUT, RULES, Some(token)).json(&rules())).await;
        assert_eq!(
            (status, code(&refused)),
            (Http::FORBIDDEN, "forbidden_role")
        );
    }
    let (status, refused) = send(upload(&fx, &read_only, AWS)).await;
    assert_eq!((status, code(&refused)), (Http::FORBIDDEN, "missing_scope"));
    let (status, unmodified) = fx.get(SOURCES, Some(&viewer), None).await;
    assert_eq!((status, unmodified["data"].clone()), (Http::OK, json!([])));

    assert_eq!(send(upload(&fx, &finance, AWS)).await.0, Http::OK);
    assert_eq!(
        send(fx.req(M::PUT, RULES, Some(&finance)).json(&rules()))
            .await
            .0,
        Http::OK
    );
    let (status, state) = fx.get(RULES, Some(&viewer), None).await;
    assert_eq!((status, state), (Http::OK, rules()));
    assert_eq!(fx.get(ALLOCATIONS, Some(&viewer), None).await.0, Http::OK);
    let (status, refused) = send(
        fx.req(M::GET, ALLOCATIONS, Some(&outsider))
            .header("x-pricelab-workspace", &fx.b.id),
    )
    .await;
    assert_eq!((status, code(&refused)), (Http::NOT_FOUND, "not_found"));
    let (status, own) = fx.get(ALLOCATIONS, Some(&outsider), None).await;
    assert_eq!(status, Http::OK);
    assert_eq!(own["file_total_cents"], 0);
    assert_eq!(own["evidence"], json!([]));
    let (status, refused) = fx
        .get(
            &format!("{ALLOCATIONS}&customer=cus_north"),
            Some(&outsider),
            None,
        )
        .await;
    assert_eq!((status, code(&refused)), (Http::NOT_FOUND, "not_found"));
    let answer = tool(
        &fx,
        &outsider,
        "tools/call",
        json!({"name":"cloud_cost_by_customer","arguments":{"period":"2026-11"}}),
    )
    .await;
    let payload: Value =
        serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload, own);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_cost_imports_azure_bases_and_bad_files_keep_the_last_good_import() {
    let fx = Fx::start(Opts::default()).await;
    seed(&fx);
    switch(&fx, &fx.b.id, true).await;
    let finance = member(&fx, Role::Finance).await;
    assert_eq!(
        send(fx.req(M::PUT, RULES, Some(&finance)).json(&rules()))
            .await
            .0,
        Http::OK
    );
    let path = "/v1/cloud-cost/sources/alder-cloud/2026-11";
    let (status, actual) = send(
        fx.req(M::PUT, &format!("{path}/azure_actual_csv"), Some(&finance))
            .body(AZURE_ACTUAL),
    )
    .await;
    assert_eq!(status, Http::OK, "{actual}");
    assert_eq!(actual["total_cents"], 325);
    assert_eq!(actual["format"], "azure_actual_csv");

    let amort_path = format!("{path}/azure_amortized_csv");
    let (status, amortized) = send(
        fx.req(M::PUT, &amort_path, Some(&finance))
            .body(AZURE_AMORTIZED),
    )
    .await;
    assert_eq!(status, Http::OK, "{amortized}");
    assert_eq!(amortized["total_cents"], 275);
    assert_eq!(amortized["format"], "azure_amortized_csv");

    for (field, value, reason, column) in [
        ("USD", "EUR", "unsupported_currency", "BillingCurrencyCode"),
        ("2.75", "NaN", "invalid_amount", "CostInBillingCurrency"),
        ("2026-11-10", "2026-12-10", "outside_period", "Date"),
    ] {
        let data = AZURE_AMORTIZED.replace(field, value);
        let (status, refused) = send(fx.req(M::PUT, &amort_path, Some(&finance)).body(data)).await;
        assert_eq!(
            (status, code(&refused)),
            (Http::UNPROCESSABLE_ENTITY, "bad_request")
        );
        assert_eq!(
            refused["row_error"],
            json!({"row":2,"column":column,"reason":reason})
        );
    }
    let (status, refused) = send(
        fx.req(M::PUT, &amort_path, Some(&finance))
            .body(AZURE_AMORTIZED.trim_end().trim_end_matches('"').to_string()),
    )
    .await;
    assert_eq!(status, Http::UNPROCESSABLE_ENTITY);
    assert_eq!(refused["row_error"]["reason"], "invalid_quote");

    let (status, refused) =
        send(
            fx.req(M::PUT, &amort_path, Some(&finance))
                .body(vec![b'x'; import::MAX_UPLOAD_BYTES + 1]),
        )
        .await;
    assert_eq!(
        (status, code(&refused)),
        (Http::PAYLOAD_TOO_LARGE, "payload_too_large")
    );

    let (status, saved) = fx.get(SOURCES, Some(&finance), None).await;
    assert_eq!(status, Http::OK);
    assert_eq!(saved["data"], json!([amortized]));
    let (status, costs) = fx
        .get(
            &format!("{ALLOCATIONS}&customer=cus_south"),
            Some(&finance),
            None,
        )
        .await;
    assert_eq!(status, Http::OK);
    assert_eq!(costs["file_total_cents"], 275);
    assert_eq!(
        costs["data"],
        json!([{"customer":"cus_south","amount_cents":275}])
    );
    assert_eq!(costs["evidence"][0]["rule"]["id"], "azure-tenant");
}

#[test]
fn cloud_cost_accepts_gzip_csv_and_rejects_gzip_over_the_decoded_limit() {
    use std::io::Write;
    let gzip = |bytes: &[u8]| {
        let mut stream = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        stream.write_all(bytes).unwrap();
        stream.finish().unwrap()
    };
    let period = import::period("2026-11").unwrap();
    let accepted = import::read(
        &gzip(AWS.as_bytes()),
        "fern".into(),
        period,
        CloudExportFormat::AwsCur,
    )
    .unwrap();
    assert_eq!(accepted.receipt.total_cents, 7_800);
    let big = gzip(&vec![b' '; 4 * import::MAX_UPLOAD_BYTES + 1]);
    assert!(big.len() < import::MAX_UPLOAD_BYTES);
    assert!(matches!(
        import::read(&big, "fern".into(), period, CloudExportFormat::AwsCur),
        Err(import::ImportError::Limit)
    ));
}

proptest! {
    #[test]
    fn cloud_cost_file_and_allocations_reconcile_to_the_cent(
        rows in prop::collection::vec((-500_000_i64..500_000, 0_u8..3), 1..64)
    ) {
        use std::fmt::Write;
        let mut csv = String::from("line_item_usage_start_date,line_item_unblended_cost,line_item_currency_code,resource_tags_user_customer_id,resource_tags_user_pool\n");
        for &(mills, path) in &rows {
            let sign = if mills < 0 { "-" } else { "" };
            let mills = mills.abs();
            let (customer, pool) = match path {
                0 => ("north", ""),
                1 => ("", "shared"),
                _ => ("", ""),
            };
            writeln!(csv, "2026-11-10T00:00:00Z,{sign}{}.{:03},USD,{customer},{pool}", mills / 1000, mills % 1000).unwrap();
        }
        let file = import::read(csv.as_bytes(), "fern".into(), import::period("2026-11").unwrap(), CloudExportFormat::AwsCur).unwrap();
        let rules = serde_json::from_value(rules()).unwrap();
        let snapshot = snapshot();
        let allocations = allocation::allocate([&file], &rules, Some(&snapshot)).unwrap();
        let signed_mills: i64 = rows.iter().map(|(mills, _)| mills).sum();
        let rounded = if signed_mills < 0 { (signed_mills - 5) / 10 } else { (signed_mills + 5) / 10 };
        let cents = |allocated| allocations.iter().filter(|r| r.customer.is_some() == allocated).map(|r| r.evidence.amount_cents).sum::<i64>();
        prop_assert_eq!(file.receipt.total_cents, rounded);
        prop_assert_eq!(cents(true) + cents(false), rounded);
    }
}
