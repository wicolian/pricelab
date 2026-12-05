#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::panic)]

use pricelab_sdk::{PaidReceipt, PaidRequest, Quote, QuoteRequest};
use serde_json::{Value, json};

fn assert_schema(spec: &Value, schema: &Value, instance: &Value) {
    if let Some(reference) = schema["$ref"].as_str() {
        assert_schema(
            spec,
            spec.pointer(reference.strip_prefix('#').unwrap()).unwrap(),
            instance,
        );
        return;
    }
    let permitted = match &schema["type"] {
        Value::String(kind) => vec![kind.as_str()],
        Value::Array(kinds) => kinds.iter().map(|kind| kind.as_str().unwrap()).collect(),
        other => panic!("unsupported type in this payment schema: {other}"),
    };
    let actual = match instance {
        Value::Null => "null",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::String(_) => "string",
        Value::Object(_) => "object",
        other => panic!("unsupported payment value: {other}"),
    };
    assert!(
        permitted.contains(&actual),
        "{instance} does not match {schema}"
    );
    if let Some(required) = schema["required"].as_array() {
        for name in required {
            assert!(
                instance.get(name.as_str().unwrap()).is_some(),
                "missing {name}"
            );
        }
    }
    if let Some(properties) = schema["properties"].as_object() {
        let fields = instance.as_object().unwrap();
        assert_eq!(
            fields.keys().collect::<Vec<_>>(),
            properties.keys().collect::<Vec<_>>()
        );
        for (name, value) in fields {
            assert_schema(spec, &properties[name], value);
        }
    }
}

#[test]
fn payment_wire_models_match_the_served_openapi_operations() {
    let spec: Value = serde_json::from_str(include_str!("../../../../openapi/v1.json")).unwrap();
    let q = "/v1/quotes";
    let p = "/v1/paid-requests";
    let request = |path: &str| {
        &spec["paths"][path]["post"]["requestBody"]["content"]["application/json"]["schema"]
    };
    let response = |path: &str| {
        &spec["paths"][path]["post"]["responses"]["201"]["content"]["application/json"]["schema"]
    };
    let headers = spec["paths"][p]["post"]["parameters"].as_array().unwrap();
    assert!(
        headers
            .iter()
            .any(|p| p["name"] == "Idempotency-Key" && p["required"] == true)
    );

    let customer = "cus_fixture";
    let quote_request = QuoteRequest {
        feature: "unit".into(),
        expected_cost_micros: 10_001,
        customer: Some(customer.into()),
    };
    assert_schema(
        &spec,
        request(q),
        &serde_json::to_value(quote_request).unwrap(),
    );

    let paid_request = PaidRequest {
        quote_id: "pq_fixture".into(),
        payment_reference: "test_fixture".into(),
        amount_cents: 4,
        currency: "usd".into(),
    };
    assert_schema(
        &spec,
        request(p),
        &serde_json::to_value(paid_request).unwrap(),
    );

    let price = json!({"feature":"unit", "unit":"one call", "price_cents":4,
        "expected_cost_micros":10_001, "target_margin_bps":7000, "customer":customer, "currency":"usd"});
    let quote: Quote = serde_json::from_value(json!({"id":"pq_fixture", "expires_at":"2026-12-05T12:00:00Z",
        "mode":"simulation", "price":price, "x402":{}, "payment_required":"header", "mpp":{}, "www_authenticate":"header"})).unwrap();
    assert_schema(&spec, response(q), &serde_json::to_value(quote).unwrap());

    let receipt: PaidReceipt = serde_json::from_value(
        json!({"quote_id":"pq_fixture", "payment_reference":"test_fixture",
        "recorded_at":1_796_472_000, "mode":"simulation", "price":price}),
    )
    .unwrap();
    assert_schema(&spec, response(p), &serde_json::to_value(receipt).unwrap());
}
