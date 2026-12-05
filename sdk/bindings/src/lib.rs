//! One JSON contract for the Node, WebAssembly and Python bindings.
#![forbid(unsafe_code)]

use chrono::{DateTime, NaiveDate};
use pricelab_core::{audr, contracts, engine};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid request JSON: {0}")]
    Request(serde_json::Error),
    #[error(transparent)]
    Pricing(#[from] engine::Error),
    #[error("invalid AUDR record: {0}")]
    Audr(String),
    #[error("could not encode result JSON: {0}")]
    Response(serde_json::Error),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Period {
    usage: Vec<engine::Usage>,
    to: NaiveDate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractIn {
    contract: engine::Contract,
    period: Period,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PriceBookIn {
    plan: engine::Plan,
    usage: Vec<engine::Usage>,
    from: NaiveDate,
    to: NaiveDate,
    rounding: engine::Rounding,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarginIn {
    contract: engine::Contract,
    period: Period,
    cost_cents: engine::Cents,
}

#[derive(Serialize)]
struct MarginOut {
    revenue_cents: engine::Cents,
    cost_cents: engine::Cents,
    margin_pct: f64,
    statement: engine::Statement,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuoteIn {
    expected_cost_micros: i64,
    target_margin_pct: String,
}

#[derive(Serialize)]
struct QuotePrice {
    price_cents: engine::Cents,
    currency: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AudrIn {
    record: Value,
    now: i64,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Validation {
    Keep { record_id: String },
    Ignore { record_id: String, reason: String },
}

fn call<I: DeserializeOwned, O: Serialize>(
    input: &str,
    run: impl FnOnce(I) -> Result<O, Error>,
) -> Result<String, Error> {
    let request = serde_json::from_str(input).map_err(Error::Request)?;
    serde_json::to_string(&run(request)?).map_err(Error::Response)
}

/// Bill an inline contract through a cutoff date.
///
/// # Errors
/// Returns an error for invalid JSON, dates, contract terms, usage or amount overflow.
#[tracing::instrument(level = "debug", skip_all)]
pub fn price_contract(input: &str) -> Result<String, Error> {
    call(input, |r: ContractIn| {
        Ok(engine::statement(
            &r.contract,
            &r.period.usage,
            r.period.to,
        )?)
    })
}

/// Bill usage through a standalone price book over one window.
///
/// # Errors
/// Returns an error for invalid JSON, dates, price book terms, usage or amount overflow.
#[tracing::instrument(level = "debug", skip_all)]
pub fn price_book(input: &str) -> Result<String, Error> {
    call(input, |r: PriceBookIn| {
        Ok(engine::price_window(
            &r.plan, &r.usage, r.from, r.to, r.rounding,
        )?)
    })
}

/// Calculate a customer's contract margin using costs in the price book's currency.
///
/// # Errors
/// Returns an error for invalid pricing inputs, a negative cost or amount overflow.
#[tracing::instrument(level = "debug", skip_all)]
pub fn customer_margin(input: &str) -> Result<String, Error> {
    call(input, |r: MarginIn| {
        if r.cost_cents < 0 {
            return Err(engine::Error::Invalid("cost_cents must be nonnegative".into()).into());
        }
        let margin = contracts::margin(&r.contract, &r.period.usage, r.cost_cents, r.period.to)?;
        Ok(MarginOut {
            revenue_cents: margin.revenue_cents,
            cost_cents: margin.cost_cents,
            margin_pct: margin.margin_pct,
            statement: margin.statement,
        })
    })
}

/// Calculate the unit price for a 402 quote from a cost and explicit decimal margin target.
///
/// # Errors
/// Returns an error for invalid JSON, cost, target or amount overflow.
#[tracing::instrument(level = "debug", skip_all)]
pub fn quote_price(input: &str) -> Result<String, Error> {
    call(input, |r: QuoteIn| {
        Ok(QuotePrice {
            price_cents: engine::agent_quote::price_at_margin_pct(
                r.expected_cost_micros,
                &r.target_margin_pct,
            )?,
            currency: "usd",
        })
    })
}

/// Check the server's supported AUDR record fields at a caller-supplied Unix timestamp.
///
/// # Errors
/// Returns an error for invalid JSON, unsupported records or values outside the supported range.
#[tracing::instrument(level = "debug", skip_all)]
pub fn validate_audr(input: &str) -> Result<String, Error> {
    call(input, |r: AudrIn| {
        // Constrain the caller's clock before the parser offsets it by days.
        if DateTime::from_timestamp(r.now, 0).is_none() {
            return Err(Error::Audr(
                "now is outside the supported timestamp range".into(),
            ));
        }
        check_token_ranges(&r.record)?;
        Ok(match audr::parse(&r.record, r.now).map_err(Error::Audr)? {
            audr::Parsed::Keep(rec) => Validation::Keep {
                record_id: rec.record_id,
            },
            audr::Parsed::Ignore { record_id, reason } => Validation::Ignore { record_id, reason },
        })
    })
}

fn check_token_ranges(record: &Value) -> Result<(), Error> {
    let Some(llm) = record.pointer("/usage/llm") else {
        return Ok(());
    };
    // The ingest parser adds validated counters in i64. Protect that boundary from overflow
    // while leaving individual fields, required values and disposition to the ingest parser.
    for group in [
        &["input_tokens", "cache_read_tokens", "cache_write_tokens"][..],
        &["output_tokens", "reasoning_tokens"][..],
    ] {
        group
            .iter()
            .filter_map(|key| llm.get(key).and_then(Value::as_i64))
            .filter(|count| *count >= 0)
            .try_fold(0_i64, i64::checked_add)
            .ok_or_else(|| {
                Error::Audr("combined token count exceeds the supported range".into())
            })?;
    }
    Ok(())
}
