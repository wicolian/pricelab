//! the enterprise plan: from $499 a month, or annual. people pay through a stripe
//! payment link (or an invoice); the contract terms are modelled in metronome as a
//! rate card and a contract, so custom deals stay out of code.

use crate::{
    db::Db,
    metronome::Metronome,
    stripe::{s, Form, Stripe},
};
use anyhow::Result;
use serde_json::{json, Value};

pub const MONTHLY_CENTS: i64 = 49_900;
pub const ANNUAL_CENTS: i64 = 499_000;
/// metronome's id for US dollars (cents)
const USD_CENTS: &str = "2714e483-4ff1-48e4-9e25-ac732e8f24f2";

async fn price(st: &Stripe, product: &mut Option<String>, key: &str, cents: i64, interval: &str) -> Result<String> {
    let found = st.get("/v1/prices", &Form::new().set("lookup_keys[0]", key)).await?;
    if let Some(id) = found["data"][0]["id"].as_str() {
        return Ok(id.to_string());
    }
    let pid = match product {
        Some(p) => p.clone(),
        None => {
            let p = s(&st
                .post_idem(
                    "/v1/products",
                    &Form::new()
                        .set("name", "pricelab Enterprise")
                        .set("description", "Slack finance context, several Stripe accounts, Metronome contracts, priority support. Outcome fee included up to the contract terms.")
                        .set("metadata[pricelab_role]", "enterprise"),
                    "pricelab-enterprise-product-v1",
                )
                .await?["id"]);
            *product = Some(p.clone());
            p
        }
    };
    Ok(s(&st
        .post_idem(
            "/v1/prices",
            &Form::new()
                .set("product", pid)
                .set("currency", "usd")
                .set("unit_amount", cents)
                .set("recurring[interval]", interval)
                .set("lookup_key", key)
                .set("metadata[pricelab_role]", "enterprise"),
            &format!("{key}-v1"),
        )
        .await?["id"]))
}

/// the enterprise payment links, made once in pricelab's own stripe account
pub async fn links(st: &Stripe, db: &Db) -> Result<Value> {
    if let Some(v) = db.get::<Value>("enterprise_links")? {
        return Ok(v);
    }
    let st = &st.why("Pricing page: enterprise prices and payment links");
    let mut product = None;
    let monthly = price(st, &mut product, "pricelab_enterprise_monthly", MONTHLY_CENTS, "month").await?;
    let annual = price(st, &mut product, "pricelab_enterprise_annual", ANNUAL_CENTS, "year").await?;
    let mut out = json!({"monthly_cents": MONTHLY_CENTS, "annual_cents": ANNUAL_CENTS});
    for (name, price) in [("monthly", &monthly), ("annual", &annual)] {
        let link = st
            .post_idem(
                "/v1/payment_links",
                &Form::new()
                    .set("line_items[0][price]", price)
                    .set("line_items[0][quantity]", 1)
                    .set("billing_address_collection", "required")
                    .set("tax_id_collection[enabled]", "true")
                    .set("metadata[pricelab_role]", "enterprise")
                    .set("metadata[term]", name),
                &format!("pricelab-enterprise-link-{name}-v1"),
            )
            .await?;
        out[name] = json!(s(&link["url"]));
    }
    db.put("enterprise_links", &out)?;
    Ok(out)
}

/// contract terms in metronome: a rate card for the outcome fee and a contract for an
/// example enterprise customer with a monthly platform commit
pub async fn metronome_setup(m: &Metronome) -> Result<Value> {
    let m = m.why("Enterprise: rate card and contract terms");
    let card = m
        .create_outcome_rate_card(
            "pricelab Enterprise",
            &[("Recovered revenue (US cents)".to_string(), crate::outcome::METER_EVENT.to_string(), crate::outcome::FEE_PCT / 100.0)],
        )
        .await?;
    let customer = m
        .post(
            "/v1/customers",
            json!({"name": "Example Enterprise (fictional)", "ingest_aliases": [format!("pricelab-enterprise-example-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])]}),
        )
        .await?;
    let customer_id = customer["data"]["id"].as_str().unwrap_or_default().to_string();
    let platform = m
        .post("/v1/contract-pricing/products/create", json!({"name": "pricelab Enterprise platform", "type": "FIXED"}))
        .await?;
    let platform_id = platform["data"]["id"].as_str().unwrap_or_default().to_string();
    let start = chrono::Utc::now().format("%Y-%m-01T00:00:00Z").to_string();
    let contract = m
        .post(
            "/v1/contracts/create",
            json!({
                "customer_id": customer_id,
                "rate_card_id": card["rate_card_id"],
                "starting_at": start,
                "name": "pricelab Enterprise, annual",
                "recurring_commits": [{
                    "name": "Monthly platform commit",
                    "description": "Applied to the outcome fee first",
                    "product_id": platform_id,
                    "starting_at": start,
                    "priority": 1,
                    "access_amount": {"unit_price": MONTHLY_CENTS, "quantity": 1, "credit_type_id": USD_CENTS},
                    "invoice_amount": {"unit_price": MONTHLY_CENTS, "quantity": 1, "credit_type_id": USD_CENTS},
                    "commit_duration": {"value": 1, "unit": "periods"}
                }],
                "usage_statement_schedule": {"frequency": "MONTHLY", "day": "FIRST_OF_MONTH"}
            }),
        )
        .await?;
    Ok(json!({"rate_card": card, "customer_id": customer_id, "contract_id": contract["data"]["id"]}))
}

/// does this email have a running enterprise subscription in pricelab's account?
pub async fn active(st: &Stripe, email: &str) -> bool {
    if email.is_empty() {
        return false;
    }
    let st = st.why("Enterprise: check the plan for Slack finance context");
    let Ok(custs) = st.get("/v1/customers", &Form::new().set("email", email).set("limit", 10)).await else { return false };
    for c in custs["data"].as_array().cloned().unwrap_or_default() {
        let q = Form::new().set("customer", s(&c["id"])).set("status", "active").set("expand[0]", "data.items.data.price");
        if let Ok(subs) = st.get("/v1/subscriptions", &q).await {
            let hit = subs["data"].as_array().into_iter().flatten().flat_map(|sub| sub["items"]["data"].as_array().cloned().unwrap_or_default()).any(|it| {
                it["price"]["lookup_key"].as_str().is_some_and(|k| k.starts_with("pricelab_enterprise"))
            });
            if hit {
                return true;
            }
        }
    }
    false
}
