//! one error shape for every /v1 answer:
//!
//! ```json
//! {"error": {"code": "missing_scope", "message": "This key cannot ..."}, "code": "missing_scope"}
//! ```
//!
//! `error.code` is the contract: a word from [`Code`], never anything else. the top
//! level `code` repeats it, so a client written for the older /api shape keeps reading it.
//! refusals made before a /v1 handler runs (the role gate, an api key check, a body
//! axum could not read) are rewritten into this shape by [`normalize`], so the shape
//! holds on every /v1 answer, whoever wrote it.

use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

/// every error code a /v1 route can answer with. new codes are added here, never invented in a handler
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// the request is malformed: a field is missing, of the wrong type, or out of range
    BadRequest,
    /// the pagination cursor is not one this server gave out
    InvalidCursor,
    /// no such object in this workspace (objects of other workspaces are also "not found")
    NotFound,
    /// the workspace has no Stripe connection right now
    NotConnected,
    /// the data this answer needs is not there yet (no sync, no drafts, no replay)
    NotReady,
    /// refused for a reason the message names (the demo is view only, for example)
    Forbidden,
    /// the caller's role in this workspace may not do this
    ForbiddenRole,
    /// api keys are not taken on this route: use a member token or the app
    KeyNotAllowed,
    /// the api key lacks the scope this route needs
    MissingScope,
    /// the api key is not known
    InvalidKey,
    /// the api key was revoked
    KeyRevoked,
    /// the member token is not known or was revoked
    InvalidMember,
    /// a test key on a live workspace, or a live key on a test one
    EnvironmentMismatch,
    /// api keys are off on this server
    KeysOff,
    /// too many requests: wait for the Retry-After header
    RateLimited,
    /// the feature flag for this route is off in this workspace
    FlagOff,
    /// the request conflicts with the workspace's state (something already running, inputs changed)
    Conflict,
    /// this Idempotency-Key was used with a different request body
    IdempotencyKeyReused,
    /// a request with this Idempotency-Key is still running
    IdempotencyInProgress,
    /// this route moves money and needs an Idempotency-Key header
    IdempotencyKeyRequired,
    /// the confirmation id does not match the proposal
    ConfirmationMismatch,
    /// the proposal's confirmation window has passed: propose again
    ConfirmationExpired,
    /// what the proposal was built on (replay, drafts) changed after it was made: propose again
    StaleProposal,
    MappedShapeNeedsPush,
    QuoteExpired,
    /// four eyes: a second owner or admin must confirm what this caller proposed
    SecondApproverNeeded,
    /// the Stripe connection is read only and this needs write access
    NeedsWrite,
    /// a live switch needs a card on pricelab's own bill first
    NeedsCard,
    /// a destination is not allowed in this stack (test destinations only)
    DestinationNotAllowed,
    /// the request body is too large
    PayloadTooLarge,
    /// this server cannot do it right now (a missing setting, a sandbox it does not have)
    Unavailable,
    /// Stripe or another upstream service failed
    UpstreamError,
    /// a bug or an outage on pricelab's side
    Internal,
}

impl Code {
    /// the code's wire word
    pub fn as_str(self) -> &'static str {
        self.wire()
    }

    fn wire(self) -> &'static str {
        match self {
            Code::BadRequest => "bad_request",
            Code::InvalidCursor => "invalid_cursor",
            Code::NotFound => "not_found",
            Code::NotConnected => "not_connected",
            Code::NotReady => "not_ready",
            Code::Forbidden => "forbidden",
            Code::ForbiddenRole => "forbidden_role",
            Code::KeyNotAllowed => "key_not_allowed",
            Code::MissingScope => "missing_scope",
            Code::InvalidKey => "invalid_key",
            Code::KeyRevoked => "key_revoked",
            Code::InvalidMember => "invalid_member",
            Code::EnvironmentMismatch => "environment_mismatch",
            Code::KeysOff => "keys_off",
            Code::RateLimited => "rate_limited",
            Code::FlagOff => "flag_off",
            Code::Conflict => "conflict",
            Code::IdempotencyKeyReused => "idempotency_key_reused",
            Code::IdempotencyInProgress => "idempotency_in_progress",
            Code::IdempotencyKeyRequired => "idempotency_key_required",
            Code::ConfirmationMismatch => "confirmation_mismatch",
            Code::ConfirmationExpired => "confirmation_expired",
            Code::StaleProposal => "stale_proposal",
            Code::MappedShapeNeedsPush => "mapped_shape_needs_push",
            Code::QuoteExpired => "quote_expired",
            Code::SecondApproverNeeded => "second_approver_needed",
            Code::NeedsWrite => "needs_write",
            Code::NeedsCard => "needs_card",
            Code::DestinationNotAllowed => "destination_not_allowed",
            Code::PayloadTooLarge => "payload_too_large",
            Code::Unavailable => "unavailable",
            Code::UpstreamError => "upstream_error",
            Code::Internal => "internal",
        }
    }

    pub const ALL: [Code; 33] = [
        Code::BadRequest,
        Code::InvalidCursor,
        Code::NotFound,
        Code::NotConnected,
        Code::NotReady,
        Code::Forbidden,
        Code::ForbiddenRole,
        Code::KeyNotAllowed,
        Code::MissingScope,
        Code::InvalidKey,
        Code::KeyRevoked,
        Code::InvalidMember,
        Code::EnvironmentMismatch,
        Code::KeysOff,
        Code::RateLimited,
        Code::FlagOff,
        Code::Conflict,
        Code::IdempotencyKeyReused,
        Code::IdempotencyInProgress,
        Code::IdempotencyKeyRequired,
        Code::ConfirmationMismatch,
        Code::ConfirmationExpired,
        Code::StaleProposal,
        Code::MappedShapeNeedsPush,
        Code::QuoteExpired,
        Code::SecondApproverNeeded,
        Code::NeedsWrite,
        Code::NeedsCard,
        Code::DestinationNotAllowed,
        Code::PayloadTooLarge,
        Code::Unavailable,
        Code::UpstreamError,
        Code::Internal,
    ];

    /// a code word from an older /api refusal, if it is one of ours
    pub fn parse(word: &str) -> Option<Code> {
        Self::ALL.into_iter().find(|c| c.wire() == word)
    }

    /// the code for an answer that named none (or named the old catch-all "error")
    pub fn for_status(status: StatusCode) -> Code {
        match status.as_u16() {
            400 | 405 | 415 | 422 => Code::BadRequest,
            401 => Code::InvalidKey,
            402 => Code::NeedsCard,
            403 => Code::Forbidden,
            404 => Code::NotFound,
            409 => Code::Conflict,
            410 => Code::ConfirmationExpired,
            413 => Code::PayloadTooLarge,
            426 => Code::NeedsWrite,
            428 => Code::NotConnected,
            429 => Code::RateLimited,
            502 | 504 => Code::UpstreamError,
            503 => Code::Unavailable,
            _ => Code::Internal,
        }
    }
}

/// the error body, for the OpenAPI document
#[derive(Serialize, Deserialize, ToSchema)]
pub struct ErrorBody {
    pub error: ErrorDetail,
    /// the same word as `error.code`
    pub code: Code,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct ErrorDetail {
    pub code: Code,
    /// plain words: what went wrong and what to do next
    pub message: String,
}

/// a /v1 refusal
#[derive(Debug)]
pub struct V1Error {
    pub status: StatusCode,
    pub code: Code,
    pub message: String,
}

impl V1Error {
    pub fn new(status: StatusCode, code: Code, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, Code::BadRequest, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, Code::NotFound, message)
    }
    pub fn not_ready(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, Code::NotReady, message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, Code::Conflict, message)
    }
    pub fn internal(e: impl std::fmt::Display) -> Self {
        tracing::error!(target: "pricelab::v1", "internal error: {e:#}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, Code::Internal, "Something went wrong on pricelab's side. Try again")
    }
}

pub fn body(code: Code, message: &str) -> Value {
    json!({"error": {"code": code, "message": message}, "code": code})
}

impl IntoResponse for V1Error {
    fn into_response(self) -> Response {
        (self.status, axum::Json(body(self.code, &self.message))).into_response()
    }
}

impl From<anyhow::Error> for V1Error {
    fn from(e: anyhow::Error) -> Self {
        V1Error::internal(e)
    }
}

/// an older handler's refusal, reused on a /v1 route: the shape is fixed later by [`normalize`]
impl From<super::super::ApiError> for V1Error {
    fn from(e: super::super::ApiError) -> Self {
        let code = match e.0 {
            StatusCode::PRECONDITION_REQUIRED => Code::NotConnected,
            StatusCode::UPGRADE_REQUIRED => Code::NeedsWrite,
            StatusCode::PAYMENT_REQUIRED => Code::NeedsCard,
            s => Code::for_status(s),
        };
        V1Error::new(e.0, code, e.1)
    }
}

/// any refusal on a /v1 path leaves in the /v1 shape, with a known code
pub async fn normalize(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if !path.starts_with("/v1/") {
        return next.run(req).await;
    }
    let billing_import = matches!(path, super::billing::UPLOAD | super::billing::PUSH);
    let res = next.run(req).await;
    let status = res.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return res;
    }
    let (mut parts, raw) = res.into_parts();
    let Ok(bytes) = to_bytes(raw, 256 * 1024).await else {
        return V1Error::internal("an error body over 256 KiB").into_response();
    };
    let parsed: Option<Value> = serde_json::from_slice(&bytes).ok();
    let (code, message) = match &parsed {
        // already the /v1 shape: keep it, but only with a known code
        Some(v) if v["error"].is_object() => {
            let code = v["error"]["code"].as_str().and_then(Code::parse).unwrap_or_else(|| Code::for_status(status));
            (code, v["error"]["message"].as_str().unwrap_or("").to_string())
        }
        // the older /api shape: {"error": "words", "code": "word"}
        Some(v) if v["error"].is_string() => {
            let code = v["code"].as_str().and_then(Code::parse).unwrap_or_else(|| Code::for_status(status));
            (code, v["error"].as_str().unwrap_or("").to_string())
        }
        // plain text (an axum body rejection, a 405 from the router)
        _ => {
            let text = String::from_utf8_lossy(&bytes).trim().to_string();
            let text = if text.is_empty() { status.canonical_reason().unwrap_or("Request refused").to_string() } else { text };
            (Code::for_status(status), text)
        }
    };
    let mut normalized = body(code, &message);
    if billing_import
        && let Some(issues) = parsed.as_ref().and_then(|v| v["error"]["issues"].as_array())
    {
        normalized["error"]["issues"] = json!(issues);
    }
    let out = serde_json::to_vec(&normalized).unwrap_or_default();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Response::from_parts(parts, Body::from(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_has_one_wire_word_and_reads_back() {
        let mut seen = std::collections::HashSet::new();
        for c in Code::ALL {
            let w = serde_json::to_value(c).unwrap();
            assert_eq!(w, json!(c.as_str()), "{c:?} serializes as its word");
            assert!(seen.insert(c.as_str()), "{} is used twice", c.as_str());
            assert_eq!(Code::parse(c.as_str()), Some(c));
        }
        assert_eq!(Code::parse("error"), None, "the old catch-all is not a /v1 code");
    }
}
