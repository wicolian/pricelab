//! pricelab bills itself the way it tells others to: by usage, on stripe.
//! one credit = one customer checked (sync, replay, switch). credits are
//! stripe billing credit grants on a metered price; top-ups go through
//! checkout; auto top-up charges the saved card when the balance runs low.

use crate::{
    config::Config,
    db::Db,
    stripe::{i, s, Form, Stripe},
};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const METER_EVENT: &str = "pricelab_customer_checks";
const PRICE_KEY: &str = "pricelab_check_v1";
const TOPUP_KEY: &str = "pricelab_topup_1000";
const WELCOME_CREDITS: i64 = 1_500;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Auto {
    pub enabled: bool,
    pub threshold: i64,
    pub pack: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct State {
    pub customer: String,
    pub subscription: String,
    pub meter: String,
    pub price: String,
    pub topup_price: String,
    pub alert: Option<String>,
    pub auto: Auto,
    pub granted_sessions: Vec<String>,
    pub usage_log: Vec<(i64, i64, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Ledger {
    pub at: i64,
    pub kind: String,
    pub credits: i64,
    pub label: String,
    pub object: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Billing {
    pub enabled: bool,
    pub customer: String,
    pub granted: i64,
    pub used_this_period: i64,
    pub available: i64,
    pub period_start: i64,
    pub period_end: i64,
    pub auto: Auto,
    pub has_card: bool,
    pub alert: Option<String>,
    pub ledger: Vec<Ledger>,
    pub recent_usage: Vec<(i64, i64, String)>,
    pub price_per_credit_cents: f64,
}

async fn find_price(st: &Stripe, key: &str) -> Result<Option<String>> {
    let v = st.get("/v1/prices", &Form::new().set("lookup_keys[0]", key)).await?;
    Ok(v["data"][0]["id"].as_str().map(String::from))
}

fn key(ws: &str) -> String {
    format!("selfbill:{ws}")
}

pub async fn ensure(st: &Stripe, cfg: &Config, db: &Db, ws: &str, label: &str) -> Result<State> {
    let st = &st.why("pricelab billing: set up the workspace meter, price and welcome credits");
    if let Some(s) = db.get::<State>(&key(ws))? {
        if !s.customer.is_empty() {
            match st.get(&format!("/v1/customers/{}", s.customer), &Form::new()).await {
                Ok(c) if !c["deleted"].as_bool().unwrap_or(false) => return Ok(s),
                Ok(_) => {}
                Err(e) if e.to_string().contains("stripe 404") => {}
                Err(e) => return Err(e),
            }
        }
    }
    let meters = st.list_all("/v1/billing/meters", &Form::new()).await?;
    let meter = match meters.iter().find(|m| m["event_name"].as_str() == Some(METER_EVENT)) {
        Some(m) => s(&m["id"]),
        None => s(&st
            .post(
                "/v1/billing/meters",
                &Form::new()
                    .set("display_name", "pricelab customer checks")
                    .set("event_name", METER_EVENT)
                    .set("default_aggregation[formula]", "sum")
                    .set("customer_mapping[type]", "by_id")
                    .set("customer_mapping[event_payload_key]", "stripe_customer_id")
                    .set("value_settings[event_payload_key]", "value"),
            )
            .await?["id"]),
    };
    let price = match find_price(st, PRICE_KEY).await? {
        Some(p) => p,
        None => {
            let prod = st
                .post(
                    "/v1/products",
                    &Form::new()
                        .set("name", "pricelab")
                        .set("description", "pricing guard for ai products. 1 credit = 1 customer checked")
                        .set("metadata[pricelab_role]", "self"),
                )
                .await?;
            s(&st
                .post(
                    "/v1/prices",
                    &Form::new()
                        .set("product", s(&prod["id"]))
                        .set("currency", "usd")
                        .set("unit_amount_decimal", "1")
                        .set("recurring[interval]", "month")
                        .set("recurring[usage_type]", "metered")
                        .set("recurring[meter]", &meter)
                        .set("lookup_key", PRICE_KEY)
                        .set("nickname", "per customer checked")
                        .set("metadata[pricelab_role]", "self"),
                )
                .await?["id"])
        }
    };
    let topup_price = match find_price(st, TOPUP_KEY).await? {
        Some(p) => p,
        None => {
            let prod = st
                .post(
                    "/v1/products",
                    &Form::new().set("name", "pricelab credits, 1,000 pack").set("metadata[pricelab_role]", "self"),
                )
                .await?;
            s(&st
                .post(
                    "/v1/prices",
                    &Form::new()
                        .set("product", s(&prod["id"]))
                        .set("currency", "usd")
                        .set("unit_amount", 1000)
                        .set("lookup_key", TOPUP_KEY)
                        .set("metadata[pricelab_role]", "self"),
                )
                .await?["id"])
        }
    };
    let customer = s(&st
        .post(
            "/v1/customers",
            &Form::new()
                .set("name", format!("pricelab workspace: {label}"))
                .set("description", "the account pricelab bills for its own usage")
                .set("metadata[pricelab_role]", "workspace")
                .set("metadata[pricelab_workspace]", ws),
        )
        .await?["id"]);
    let sub = st
        .post("/v1/subscriptions", &Form::new().set("customer", &customer).set("items[0][price]", &price))
        .await?;
    st.post(
        "/v1/billing/credit_grants",
        &Form::new()
            .set("customer", &customer)
            .set("name", "Welcome credits")
            .set("category", "promotional")
            .set("amount[type]", "monetary")
            .set("amount[monetary][value]", WELCOME_CREDITS)
            .set("amount[monetary][currency]", "usd")
            .set("applicability_config[scope][prices][0][id]", &price)
            .set("metadata[pricelab_role]", "self"),
    )
    .await?;
    // stripe usage alert on the pricelab meter: fires when the welcome credits are nearly spent
    let alert = st
        .post(
            "/v1/billing/alerts",
            &Form::new()
                .set("alert_type", "usage_threshold")
                .set("title", "pricelab credits running low")
                .set("usage_threshold[gte]", WELCOME_CREDITS - 300)
                .set("usage_threshold[meter]", &meter)
                .set("usage_threshold[recurrence]", "one_time")
                .set("usage_threshold[filters][0][type]", "customer")
                .set("usage_threshold[filters][0][customer]", &customer),
        )
        .await
        .map(|a| s(&a["id"]))
        .map_err(|e| tracing::warn!("billing alert not created: {e:#}"))
        .ok();
    let state = State {
        customer,
        subscription: s(&sub["id"]),
        meter,
        price,
        topup_price,
        alert,
        auto: Auto { enabled: false, threshold: 300, pack: 2000 },
        granted_sessions: vec![],
        usage_log: vec![],
    };
    db.put(&key(ws), &state)?;
    let _ = cfg;
    Ok(state)
}

pub async fn status(st: &Stripe, db: &Db, ws: &str) -> Result<Billing> {
    let st = &st.why("pricelab billing: read your credit balance");
    let state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Self billing not set up"))?;
    let summary = st
        .get(
            "/v1/billing/credit_balance_summary",
            &Form::new()
                .set("customer", &state.customer)
                .set("filter[type]", "applicability_scope")
                .set("filter[applicability_scope][prices][0][id]", &state.price),
        )
        .await?;
    let granted = summary["balances"][0]["available_balance"]["monetary"]["value"].as_i64().unwrap_or(0);
    let sub = st.get(&format!("/v1/subscriptions/{}", state.subscription), &Form::new()).await?;
    let item = &sub["items"]["data"][0];
    let (ps, pe) = (i(&item["current_period_start"]), i(&item["current_period_end"]));
    let now = chrono::Utc::now().timestamp();
    let used: i64 = st
        .list_all(
            &format!("/v1/billing/meters/{}/event_summaries", state.meter),
            &Form::new().set("customer", &state.customer).set("start_time", ps / 60 * 60).set("end_time", (now / 60 + 1) * 60),
        )
        .await?
        .iter()
        .map(|r| r["aggregated_value"].as_f64().unwrap_or(0.0) as i64)
        .sum();
    // stripe aggregates meter events a little after they land, so trust our own log for the last minutes
    let logged: i64 = state.usage_log.iter().filter(|(t, ..)| *t >= ps).map(|(_, n, _)| *n).sum();
    let used = used.max(logged);
    let txs = st
        .list_all("/v1/billing/credit_balance_transactions", &Form::new().set("customer", &state.customer))
        .await
        .unwrap_or_default();
    let grants = st
        .list_all("/v1/billing/credit_grants", &Form::new().set("customer", &state.customer))
        .await
        .unwrap_or_default();
    let mut ledger: Vec<Ledger> = grants
        .iter()
        .map(|g| Ledger {
            at: i(&g["created"]),
            kind: s(&g["category"]),
            credits: g["amount"]["monetary"]["value"].as_i64().unwrap_or(0),
            label: s(&g["name"]),
            object: s(&g["id"]),
        })
        .collect();
    for t in txs.iter().filter(|t| t["type"].as_str() == Some("debit")) {
        ledger.push(Ledger {
            at: i(&t["created"]),
            kind: "applied".into(),
            credits: -t["debit"]["amount"]["monetary"]["value"].as_i64().unwrap_or(0),
            label: "applied to invoice".into(),
            object: s(&t["id"]),
        });
    }
    ledger.sort_by(|a, b| b.at.cmp(&a.at));
    let cust = st.get(&format!("/v1/customers/{}", state.customer), &Form::new()).await?;
    let mut recent = state.usage_log.clone();
    recent.reverse();
    recent.truncate(12);
    Ok(Billing {
        enabled: true,
        customer: state.customer.clone(),
        granted,
        used_this_period: used,
        available: granted - used,
        period_start: ps,
        period_end: pe,
        auto: state.auto.clone(),
        has_card: cust["invoice_settings"]["default_payment_method"].is_string(),
        alert: state.alert.clone(),
        ledger,
        recent_usage: recent,
        price_per_credit_cents: 1.0,
    })
}

/// report usage to the meter. returns the remaining balance after auto top-up
pub async fn charge(st: &Stripe, db: &Db, ws: &str, checks: i64, reason: &str) -> Result<()> {
    let st = &st.why(format!("pricelab billing: {checks} credits for the {reason}"));
    let Some(mut state) = db.get::<State>(&key(ws))? else { return Ok(()) };
    if checks <= 0 {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp();
    st.post(
        "/v1/billing/meter_events",
        &Form::new()
            .set("event_name", METER_EVENT)
            .set("timestamp", now)
            .set("identifier", uuid::Uuid::new_v4().to_string())
            .set("payload[stripe_customer_id]", &state.customer)
            .set("payload[value]", checks),
    )
    .await?;
    state.usage_log.push((now, checks, reason.to_string()));
    if state.usage_log.len() > 200 {
        state.usage_log.drain(0..50);
    }
    db.put(&key(ws), &state)?;
    if state.auto.enabled {
        if let Ok(b) = status(st, db, ws).await {
            if b.available < state.auto.threshold {
                if let Err(e) = auto_topup(st, db, ws).await {
                    tracing::warn!("auto top-up failed: {e:#}");
                }
            }
        }
    }
    Ok(())
}

pub async fn checkout(st: &Stripe, cfg: &Config, db: &Db, ws: &str, packs: i64) -> Result<String> {
    let st = &st.why("pricelab billing: checkout for a credit top-up");
    let state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Self billing not set up"))?;
    let packs = packs.clamp(1, 50);
    let base = cfg.public_url.trim_end_matches('/');
    let sess = st
        .post(
            "/v1/checkout/sessions",
            &Form::new()
                .set("mode", "payment")
                .set("allowed_payment_method_types[0]", "card")
                .set("customer", &state.customer)
                .set("line_items[0][price]", &state.topup_price)
                .set("line_items[0][quantity]", packs)
                .set("payment_intent_data[setup_future_usage]", "off_session")
                .set("adaptive_pricing[enabled]", "true")
                .set("success_url", format!("{base}/billing?session_id={{CHECKOUT_SESSION_ID}}"))
                .set("cancel_url", format!("{base}/billing"))
                .set("metadata[pricelab_credits]", packs * 1000)
                .set("metadata[pricelab_role]", "topup")
                .set("metadata[pricelab_workspace]", ws),
        )
        .await?;
    Ok(s(&sess["url"]))
}

async fn grant(st: &Stripe, state: &State, credits: i64, name: &str, source: &str) -> Result<Value> {
    st.post_idem(
        "/v1/billing/credit_grants",
        &Form::new()
            .set("customer", &state.customer)
            .set("name", name)
            .set("category", "paid")
            .set("amount[type]", "monetary")
            .set("amount[monetary][value]", credits)
            .set("amount[monetary][currency]", "usd")
            .set("applicability_config[scope][prices][0][id]", &state.price)
            .set("metadata[source]", source),
        &format!("grant-{source}"),
    )
    .await
}

/// after checkout returns (or the webhook fires): turn the payment into credits once
pub async fn confirm(st: &Stripe, db: &Db, ws: &str, session_id: &str) -> Result<i64> {
    // the return page and the webhook can arrive together: one at a time, so a payment grants once
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = ONE_AT_A_TIME.lock().await;
    let st = &st.why("pricelab billing: turn a paid checkout into credits");
    let mut state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Self billing not set up"))?;
    if state.granted_sessions.iter().any(|s| s == session_id) {
        return Ok(0);
    }
    let sess = st
        .get(&format!("/v1/checkout/sessions/{session_id}"), &Form::new().set("expand[0]", "payment_intent"))
        .await?;
    if sess["customer"].as_str() != Some(state.customer.as_str()) {
        return Err(anyhow!("That checkout session is not for this workspace"));
    }
    if sess["payment_status"].as_str() != Some("paid") {
        return Err(anyhow!("Checkout is not paid yet"));
    }
    let credits = sess["metadata"]["pricelab_credits"].as_str().and_then(|v| v.parse().ok()).unwrap_or(0);
    grant(st, &state, credits, "Top-up (Checkout)", session_id).await?;
    if let Some(pm) = sess["payment_intent"]["payment_method"].as_str() {
        st.post(
            &format!("/v1/customers/{}", state.customer),
            &Form::new().set("invoice_settings[default_payment_method]", pm),
        )
        .await?;
    }
    state.granted_sessions.push(session_id.to_string());
    db.put(&key(ws), &state)?;
    Ok(credits)
}

pub async fn auto_topup(st: &Stripe, db: &Db, ws: &str) -> Result<i64> {
    let st = &st.why("pricelab billing: auto top-up on the saved card");
    let state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Self billing not set up"))?;
    let cust = st.get(&format!("/v1/customers/{}", state.customer), &Form::new()).await?;
    let pm = cust["invoice_settings"]["default_payment_method"]
        .as_str()
        .ok_or_else(|| anyhow!("No saved card yet. Do one checkout top-up first"))?;
    let key = format!("auto-{}-{}", state.customer, chrono::Utc::now().timestamp() / 60);
    let pi = st
        .post_idem(
            "/v1/payment_intents",
            &Form::new()
                .set("amount", state.auto.pack) // 1 credit = 1 cent
                .set("currency", "usd")
                .set("customer", &state.customer)
                .set("payment_method", pm)
                .set("off_session", "true")
                .set("confirm", "true")
                .set("description", "pricelab auto top-up")
                .set("metadata[pricelab_role]", "auto_topup"),
            &key,
        )
        .await?;
    if pi["status"].as_str() != Some("succeeded") {
        return Err(anyhow!("Auto top-up payment is {}", s(&pi["status"])));
    }
    grant(st, &state, state.auto.pack, "Auto top-up", &s(&pi["id"])).await?;
    Ok(state.auto.pack)
}

pub fn set_auto(db: &Db, ws: &str, auto: Auto) -> Result<()> {
    let mut state: State = db.get(&key(ws))?.ok_or_else(|| anyhow!("Self billing not set up"))?;
    state.auto = Auto { enabled: auto.enabled, threshold: auto.threshold.clamp(50, 100_000), pack: auto.pack.clamp(500, 100_000) };
    db.put(&key(ws), &state)?;
    Ok(())
}

/// verify a stripe webhook signature (t=...,v1=...) with the endpoint secret
pub fn verify_webhook(secret: &str, header: &str, body: &[u8]) -> bool {
    use hmac::{Hmac, KeyInit, Mac};
    let mut t = None;
    let mut sigs = vec![];
    for part in header.split(',') {
        match part.split_once('=') {
            Some(("t", v)) => t = Some(v.to_string()),
            Some(("v1", v)) => sigs.push(v.to_string()),
            _ => {}
        }
    }
    let Some(t) = t else { return false };
    if let Ok(ts) = t.parse::<i64>() {
        if (chrono::Utc::now().timestamp() - ts).abs() > 300 {
            return false;
        }
    }
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()) else { return false };
    mac.update(t.as_bytes());
    mac.update(b".");
    mac.update(body);
    let expected = hex::encode(mac.finalize().into_bytes());
    sigs.iter().any(|s| constant_eq(s.as_bytes(), expected.as_bytes()))
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::verify_webhook;
    use hmac::{Hmac, KeyInit, Mac};

    /// stripe's scheme: v1 = hex(hmac_sha256(secret, "{t}.{body}"))
    fn header(secret: &str, t: i64, body: &[u8]) -> String {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{t}.").as_bytes());
        mac.update(body);
        format!("t={t},v1={}", hex::encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn webhook_signature_gates_credit_grants() {
        let body = br#"{"type":"checkout.session.completed"}"#;
        let now = chrono::Utc::now().timestamp();
        assert!(verify_webhook("whsec_a", &header("whsec_a", now, body), body));
        // forged: other secret, edited body, replayed old event, no signature
        assert!(!verify_webhook("whsec_a", &header("whsec_b", now, body), body));
        assert!(!verify_webhook("whsec_a", &header("whsec_a", now, body), br#"{"type":"x"}"#));
        assert!(!verify_webhook("whsec_a", &header("whsec_a", now - 3600, body), body));
        assert!(!verify_webhook("whsec_a", &format!("t={now}"), body));
    }
}
