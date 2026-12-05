//! WebAssembly glue. `wasm-bindgen` generates unsafe ABI shims around safe Rust pricing code.

use wasm_bindgen::prelude::*;

fn js_error(error: &pricelab_offline::Error) -> JsError {
    JsError::new(&error.to_string())
}

/// Bill an inline contract.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[wasm_bindgen(js_name = priceContract)]
pub fn price_contract(input: &str) -> Result<String, JsError> {
    pricelab_offline::price_contract(input).map_err(|err| js_error(&err))
}

/// Bill one window through a standalone price book.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[wasm_bindgen(js_name = priceBook)]
pub fn price_book(input: &str) -> Result<String, JsError> {
    pricelab_offline::price_book(input).map_err(|err| js_error(&err))
}

/// Calculate a customer's contract margin.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[wasm_bindgen(js_name = customerMargin)]
pub fn customer_margin(input: &str) -> Result<String, JsError> {
    pricelab_offline::customer_margin(input).map_err(|err| js_error(&err))
}

/// Calculate the unit price for a 402 quote.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[wasm_bindgen(js_name = quotePrice)]
pub fn quote_price(input: &str) -> Result<String, JsError> {
    pricelab_offline::quote_price(input).map_err(|err| js_error(&err))
}

/// Check one AUDR record.
///
/// # Errors
/// Throws on malformed JSON or invalid input.
#[wasm_bindgen(js_name = validateAudr)]
pub fn validate_audr(input: &str) -> Result<String, JsError> {
    pricelab_offline::validate_audr(input).map_err(|err| js_error(&err))
}
