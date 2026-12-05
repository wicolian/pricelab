#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::{fs, path::Path};

use pricelab_offline as offline;
use serde_json::{Value, json};

#[test]
fn the_json_boundary_matches_the_shared_golden_contracts() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/pricing/tests/golden");
    let cases: Value = serde_json::from_str(include_str!("cases.json")).unwrap();
    let check = |call: fn(&str) -> Result<String, offline::Error>, input: &Value| -> Value {
        serde_json::from_str(&call(&input.to_string()).unwrap()).unwrap()
    };

    for entry in fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let golden: Value = serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
        let input = json!({
            "contract": golden["contract"],
            "period": {"usage": golden["usage"], "to": golden["billed_through"]},
        });
        assert_eq!(
            check(offline::price_contract, &input),
            golden["statement"],
            "{}",
            entry.path().display()
        );
    }

    let contract = cases["contract"].as_str().unwrap();
    let golden: Value =
        serde_json::from_slice(&fs::read(dir.join(format!("{contract}.json"))).unwrap()).unwrap();
    let book = &cases["book"];
    let priced = check(
        offline::price_book,
        &json!({
            "plan": golden["contract"]["list"], "usage": golden["usage"],
            "from": book["from"], "to": book["to"], "rounding": book["rounding"],
        }),
    );
    assert_eq!(priced["total"], book["total"]);

    let margin = &cases["margin"];
    let measured = check(
        offline::customer_margin,
        &json!({
            "contract": golden["contract"], "cost_cents": margin["cost_cents"],
            "period": {"usage": golden["usage"], "to": margin["to"]},
        }),
    );
    assert_eq!(measured["revenue_cents"], margin["revenue_cents"]);
    assert_eq!(measured["cost_cents"], margin["cost_cents"]);
    assert_eq!(measured["margin_pct"], margin["margin_pct"]);
    assert_eq!(
        measured["statement"]["invoices"][0],
        golden["statement"]["invoices"][0]
    );

    assert_eq!(
        check(offline::quote_price, &cases["quote"]["input"]),
        cases["quote"]["output"]
    );
    let wide = &cases["wide_quote"];
    assert_eq!(
        offline::quote_price(wide["input"].as_str().unwrap()).unwrap(),
        wide["output"].as_str().unwrap()
    );
    let audr = &cases["audr"];
    let mut input = json!({"record": audr["record"], "now": audr["now"]});
    assert_eq!(check(offline::validate_audr, &input), audr["keep"]);
    input["record"]["attribution"]
        .as_object_mut()
        .unwrap()
        .remove("environment");
    assert_eq!(check(offline::validate_audr, &input), audr["ignore"]);
    input["record"]["usage"]["llm"]["input_tokens"] = json!(i64::MAX);
    input["record"]["usage"]["llm"]["cache_read_tokens"] = json!(1);
    assert!(matches!(
        offline::validate_audr(&input.to_string()),
        Err(offline::Error::Audr(_))
    ));
    assert!(matches!(
        offline::price_contract("{"),
        Err(offline::Error::Request(_))
    ));
}
