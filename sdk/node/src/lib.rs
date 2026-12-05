//! Node-API glue. `napi-rs` generates unsafe native ABI shims around safe Rust pricing code.
#![allow(
    clippy::needless_pass_by_value,
    reason = "napi-rs decodes JavaScript UTF-8 strings into owned Rust strings"
)]

use napi::{Error, Result, Status};
use napi_derive::napi;

fn js_error(error: &pricelab_offline::Error) -> Error {
    Error::new(Status::InvalidArg, error.to_string())
}

/// Bill an inline contract.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[napi]
pub fn price_contract(input: String) -> Result<String> {
    pricelab_offline::price_contract(&input).map_err(|err| js_error(&err))
}

/// Bill one window through a standalone price book.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[napi]
pub fn price_book(input: String) -> Result<String> {
    pricelab_offline::price_book(&input).map_err(|err| js_error(&err))
}

/// Calculate a customer's contract margin.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[napi]
pub fn customer_margin(input: String) -> Result<String> {
    pricelab_offline::customer_margin(&input).map_err(|err| js_error(&err))
}

/// Calculate the unit price for a 402 quote.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[napi]
pub fn quote_price(input: String) -> Result<String> {
    pricelab_offline::quote_price(&input).map_err(|err| js_error(&err))
}

/// Check one AUDR record.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[napi]
pub fn validate_audr(input: String) -> Result<String> {
    pricelab_offline::validate_audr(&input).map_err(|err| js_error(&err))
}
