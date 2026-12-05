//! Server-issued sandbox quotes and single-use simulated revenue receipts.
#![forbid(unsafe_code)]

use super::{App, Ctx, V1Error, Ws, audit, error::Code};
use axum::{Json, extract::State, http::StatusCode};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

const TTL: i64 = 300;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct QuoteIn {
    /// Approved ontology feature event, or a meter event in the current ontology draft.
    feature: String,
    /// Expected cost of one ontology unit, in millionths of a USD.
    expected_cost_micros: i64,
    /// Existing customer ID in this workspace. Omit for an anonymous payer.
    customer: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct Price {
    feature: String,
    unit: String,
    price_cents: i64,
    expected_cost_micros: i64,
    /// Target rounded to whole basis points for display. Pricing uses the approved percentage.
    target_margin_bps: u32,
    customer: Option<String>,
    currency: String,
}

#[derive(Serialize, ToSchema)]
pub struct Quote {
    id: String,
    expires_at: String,
    mode: &'static str,
    price: Price,
    /// x402 v2 PaymentRequired object for protocol testing.
    #[schema(value_type = Object)]
    x402: Value,
    /// HTTP header value, standard-base64 encoded x402 v2 PaymentRequired.
    payment_required: String,
    /// HTTP Payment challenge parameters from draft-httpauth-payment-01.
    #[schema(value_type = Object)]
    mpp: Value,
    /// HTTP header value for the synthetic MPP challenge.
    www_authenticate: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PaidIn {
    quote_id: String,
    /// A unique caller-reported test receipt reference starting with test_.
    payment_reference: String,
    amount_cents: i64,
    currency: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct Paid {
    quote_id: String,
    payment_reference: String,
    recorded_at: i64,
    mode: String,
    price: Price,
}

#[derive(Serialize, ToSchema)]
pub struct AgentRevenue {
    pub paid_requests: i64,
    pub simulated_revenue_cents: i128,
    pub expected_cost_micros: i128,
    pub expected_gross_margin_pct: f64,
}

fn table(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "create table if not exists v1_agent_quotes(
            id text primary key, expires integer not null, price text not null);
         create index if not exists v1_agent_quote_expiry on v1_agent_quotes(expires);
         create table if not exists v1_agent_receipts(
            quote_id text primary key, reference text not null unique, recorded integer not null,
            amount_cents integer not null, cost_micros integer not null, receipt text not null);
         create index if not exists v1_agent_receipt_time on v1_agent_receipts(recorded);",
    )
}

pub(super) fn need_sqlite(app: &App) -> Result<(), V1Error> {
    if app.gov.pg().is_some() {
        return Err(V1Error::new(
            StatusCode::NOT_IMPLEMENTED,
            Code::Unavailable,
            "Agent quotes and test receipts are stored in SQLite only today",
        ));
    }
    Ok(())
}

pub(super) fn need_test(ws: &Ws) -> Result<(), V1Error> {
    if ws.st.key_mode() != "test" || ws.st.is_live() {
        return Err(V1Error::new(
            StatusCode::FORBIDDEN,
            Code::EnvironmentMismatch,
            "Agent pricing requires a sandbox workspace",
        ));
    }
    Ok(())
}

pub(super) fn preview(ws: &Ws, input: QuoteIn) -> Result<Price, V1Error> {
    need_test(ws)?;
    if let Some(id) = &input.customer {
        let snap: Option<crate::sync::Snapshot> = ws.db.get("snapshot")?;
        if !snap.is_some_and(|s| s.customers.iter().any(|c| c.id == *id)) {
            return Err(V1Error::not_found(
                "No customer with that id in this workspace",
            ));
        }
    }
    let (ontology, _, _) = super::super::current_ontology(ws)?;
    let ontology: crate::ontology::Ontology =
        serde_json::from_value(ontology).map_err(V1Error::internal)?;
    let feature = ontology
        .features
        .iter()
        .find(|f| f.event == input.feature)
        .ok_or_else(|| {
            V1Error::not_found("No such feature in this workspace's pricing ontology")
        })?;
    let target_pct = crate::api::target_margin(ws);
    let price_cents = pricelab_core::engine::agent_quote::price_at_margin_pct(
        input.expected_cost_micros,
        &target_pct.to_string(),
    )
    .map_err(|e| V1Error::bad(e.to_string()))?;
    Ok(Price {
        feature: input.feature,
        unit: feature.unit.clone(),
        price_cents,
        expected_cost_micros: input.expected_cost_micros,
        target_margin_bps: pricelab_core::levers::pct_to_bps(target_pct),
        customer: input.customer,
        currency: "usd".into(),
    })
}

// These templates are for clients developing the 402 transport. They deliberately identify
// an invalid public origin and inert recipients. No verifier, facilitator or wallet is used.
fn challenge(price: Price) -> Result<(Quote, i64), V1Error> {
    let id = format!("pq_{}", uuid::Uuid::new_v4().simple());
    let expiry = chrono::Utc::now().timestamp() + TTL;
    let expires_at = super::rfc3339(expiry)
        .ok_or_else(|| V1Error::internal("quote expiry outside the calendar"))?;
    let x402 = json!({
        "x402Version": 2,
        "resource": {"url": "https://sandbox.pricelab.invalid/agent-request", "mimeType": "application/json"},
        "accepts": [{
            "scheme": "exact", "network": "eip155:84532",
            // Six decimal USDC units per USD, and two decimal cents per USD.
            "amount": (i128::from(price.price_cents) * 10_000).to_string(),
            "asset": "0x036CbD53842c5426634e7929541eC2318f3dCF7e",
            "payTo": "0x0000000000000000000000000000000000000000",
            "maxTimeoutSeconds": TTL,
            "extra": {"name": "USDC", "version": "2"}
        }]
    });
    let payment_required = STANDARD.encode(serde_json::to_vec(&x402).map_err(V1Error::internal)?);
    // ASCII keys in canonical order and integers only, as required by the MPP request.
    let request = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "amount": price.price_cents.to_string(),
        "currency": "usd",
        "decimals": 2,
        "methodDetails": {"networkId": "profile_pricelab_fixture", "paymentMethodTypes": ["card"]},
    })).map_err(V1Error::internal)?);
    let mpp = json!({
        "id": id, "realm": "sandbox.pricelab.invalid", "method": "stripe", "intent": "charge",
        "request": request, "expires": expires_at, "header": "Payment-Authorization",
    });
    let www_authenticate = format!(
        "Payment id=\"{id}\", realm=\"sandbox.pricelab.invalid\", method=\"stripe\", intent=\"charge\", request=\"{request}\", expires=\"{expires_at}\", header=\"Payment-Authorization\""
    );
    Ok((
        Quote {
            id,
            expires_at,
            mode: "simulation",
            price,
            x402,
            payment_required,
            mpp,
            www_authenticate,
        },
        expiry,
    ))
}

fn create(ws: &Ws, input: QuoteIn) -> Result<Quote, V1Error> {
    let (out, expiry) = challenge(preview(ws, input)?)?;
    let conn = ws.db.conn();
    table(&conn).map_err(V1Error::internal)?;
    conn.execute(
        "delete from v1_agent_quotes where expires < ?1",
        [expiry - TTL],
    )
    .map_err(V1Error::internal)?;
    conn.execute(
        "insert into v1_agent_quotes (id,expires,price) values (?1,?2,?3)",
        params![
            out.id,
            expiry,
            serde_json::to_string(&out.price).map_err(V1Error::internal)?
        ],
    )
    .map_err(V1Error::internal)?;
    Ok(out)
}

fn quote_expired() -> V1Error {
    V1Error::new(
        StatusCode::GONE,
        Code::QuoteExpired,
        "The quote expired. Request a new quote",
    )
}

pub(super) fn check_cached_expiry(ws: &Ws, body: &[u8]) -> Result<(), V1Error> {
    #[derive(Deserialize)]
    struct IssuedQuote {
        id: String,
    }
    let quote: IssuedQuote = serde_json::from_slice(body).map_err(V1Error::internal)?;
    let expires: Option<i64> = ws
        .db
        .conn()
        .query_row(
            "select expires from v1_agent_quotes where id = ?1",
            [&quote.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(V1Error::internal)?;
    // Issuance prunes expired quotes. A cached issuance whose quote was pruned is expired too.
    if expires.is_some_and(|expires| expires > chrono::Utc::now().timestamp()) {
        Ok(())
    } else {
        Err(quote_expired())
    }
}

fn record(ws: &Ws, input: PaidIn) -> Result<(Paid, bool), V1Error> {
    let reference = &input.payment_reference;
    if !reference.starts_with("test_")
        || !(6..=128).contains(&reference.len())
        || !reference
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err(V1Error::bad(
            "Send a unique test_ payment reference of 6 to 128 characters",
        ));
    }
    let mut conn = ws.db.conn();
    table(&conn).map_err(V1Error::internal)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(V1Error::internal)?;
    let prior: Option<String> = tx
        .query_row(
            "select receipt from v1_agent_receipts where quote_id = ?1",
            [&input.quote_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(V1Error::internal)?;
    if let Some(prior) = prior {
        let receipt: Paid = serde_json::from_str(&prior).map_err(V1Error::internal)?;
        if receipt.payment_reference == *reference
            && receipt.price.price_cents == input.amount_cents
            && receipt.price.currency == input.currency
        {
            return Ok((receipt, false));
        }
        return Err(V1Error::conflict(
            "That quote already has a simulated receipt",
        ));
    }
    let quoted: Option<(i64, String)> = tx
        .query_row(
            "select expires, price from v1_agent_quotes where id = ?1",
            [&input.quote_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(V1Error::internal)?;
    let (expiry, price) = quoted
        .ok_or_else(|| V1Error::not_found("No active quote with that id in this workspace"))?;
    let now = chrono::Utc::now().timestamp();
    if expiry <= now {
        return Err(quote_expired());
    }
    let price: Price = serde_json::from_str(&price).map_err(V1Error::internal)?;
    if price.price_cents != input.amount_cents || price.currency != input.currency {
        return Err(V1Error::bad(
            "The test receipt must match the quoted amount and currency",
        ));
    }
    let out = Paid {
        quote_id: input.quote_id,
        payment_reference: input.payment_reference,
        recorded_at: now,
        mode: "simulation".into(),
        price,
    };
    let added = tx.execute(
        "insert into v1_agent_receipts(quote_id,reference,recorded,amount_cents,cost_micros,receipt)
         values (?1,?2,?3,?4,?5,?6) on conflict(reference) do nothing",
        params![out.quote_id, out.payment_reference, now, out.price.price_cents, out.price.expected_cost_micros, serde_json::to_string(&out).map_err(V1Error::internal)?],
    ).map_err(V1Error::internal)?;
    if added == 0 {
        return Err(V1Error::conflict(
            "That test payment reference is already recorded",
        ));
    }
    tx.commit().map_err(V1Error::internal)?;
    Ok((out, true))
}

pub(super) fn revenue(ws: &Ws) -> Result<AgentRevenue, V1Error> {
    let conn = ws.db.conn();
    table(&conn).map_err(V1Error::internal)?;
    let mut query = conn
        .prepare("select amount_cents, cost_micros from v1_agent_receipts where recorded >= ?1")
        .map_err(V1Error::internal)?;
    let mut rows = query
        .query_map([chrono::Utc::now().timestamp() - 90 * 86_400], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(V1Error::internal)?;
    // Individual quotes fit in SQLite integers. A workspace's trailing totals can exceed one.
    let (count, revenue, cost) = rows
        .try_fold((0, 0, 0), |(count, revenue, cost), row| {
            let (amount_cents, cost_micros) = row?;
            Ok::<_, rusqlite::Error>((
                count + 1,
                revenue + i128::from(amount_cents),
                cost + i128::from(cost_micros),
            ))
        })
        .map_err(V1Error::internal)?;
    Ok(AgentRevenue {
        paid_requests: count,
        simulated_revenue_cents: revenue,
        expected_cost_micros: cost,
        expected_gross_margin_pct: pricelab_core::engine::agent_quote::expected_margin_pct(
            revenue, cost,
        ),
    })
}

/// Issue a five-minute sandbox quote and simulated 402 challenge values. Requires `agent_quote`.
#[utoipa::path(post, path = "/v1/quotes", tag = "decide", request_body = QuoteIn,
    params(("Idempotency-Key" = Option<String>, Header, description = "Same key and body return the original quote until it expires. Use a new key for a new quote.")),
    responses((status = 201, body = Quote), (status = 400, body = super::error::ErrorBody), (status = 403, body = super::error::ErrorBody),
        (status = 404, body = super::error::ErrorBody), (status = 409, body = super::error::ErrorBody),
        (status = 410, description = "The original quote expired", body = super::error::ErrorBody),
        (status = 501, body = super::error::ErrorBody)),
    security(("api_key" = ["quote:write"])))]
pub async fn quote(
    State(app): State<App>,
    c: Ctx<super::QuoteScope>,
    Json(input): Json<QuoteIn>,
) -> Result<(StatusCode, Json<Quote>), V1Error> {
    let out = create(&c.ws, input)?;
    audit(
        &app,
        &c.ws,
        &c.who,
        "quote.issued",
        "quote",
        &out.id,
        json!({"mode": "simulation"}),
    )
    .await;
    Ok((StatusCode::CREATED, Json(out)))
}

/// Record one simulated receipt for a quote. Requires `agent_quote` and sandbox mode.
#[utoipa::path(post, path = "/v1/paid-requests", tag = "act", request_body = PaidIn,
    params(("Idempotency-Key" = String, Header, description = "Required. Same key and body return the same receipt")),
    responses((status = 201, body = Paid), (status = 400, body = super::error::ErrorBody), (status = 403, body = super::error::ErrorBody),
        (status = 404, body = super::error::ErrorBody), (status = 409, body = super::error::ErrorBody),
        (status = 410, body = super::error::ErrorBody), (status = 501, body = super::error::ErrorBody)),
    security(("api_key" = ["quote:write"])))]
pub async fn paid(
    State(app): State<App>,
    c: Ctx<super::QuoteScope>,
    Json(input): Json<PaidIn>,
) -> Result<(StatusCode, Json<Paid>), V1Error> {
    let (out, fresh) = record(&c.ws, input)?;
    if fresh {
        audit(
            &app,
            &c.ws,
            &c.who,
            "quote.test_receipt_recorded",
            "quote",
            &out.quote_id,
            json!({"mode": out.mode}),
        )
        .await;
    }
    Ok((StatusCode::CREATED, Json(out)))
}
