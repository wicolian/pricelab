//! Route-scoped Axum middleware for sandbox HTTP 402 exchanges.
#![forbid(unsafe_code)]

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::{OriginalUri, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, FixedOffset, Utc};
use mpp::protocol::core::PaymentChallenge;
use pricelab_sdk::{Client, PaidRequest, Quote, QuoteRequest};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;
use x402_types::{proto::v2::PaymentRequired, util::Base64Bytes};

/// The sandbox runner includes this header on the retry.
pub const TEST_KEY_HEADER: &str = "pricelab-test-key";
/// The sandbox runner echoes the quote ID in this header on the retry.
pub const QUOTE_ID_HEADER: &str = "pricelab-quote-id";
/// The simulated receipt reference, supplied after the API records it.
pub const TEST_RECEIPT_HEADER: &str = "pricelab-test-receipt";

/// Separate credential for an authorized sandbox runner. Keep it server-side or in your test runner.
#[derive(Clone)]
pub struct SimulationKey(String);

impl SimulationKey {
    /// Generate a new key for a sandbox deployment.
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::new_v4().simple().to_string())
    }

    /// Read the credential to pass to a trusted sandbox runner.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub struct Sandbox(Arc<Inner>);

/// The router must have routes before the sandbox can protect them.
#[derive(Debug, thiserror::Error)]
#[error("add routes before applying pricelab sandbox middleware")]
pub struct NoRoutes;

struct Inner {
    api: Client,
    input: QuoteRequest,
    key: SimulationKey,
    pending: Mutex<HashMap<String, Arc<Pending>>>,
    capacity: Arc<Semaphore>,
}

struct Pending {
    quote: Quote,
    expires: DateTime<FixedOffset>,
    method: Method,
    uri: Uri,
    consumed: AsyncMutex<bool>,
    _permit: OwnedSemaphorePermit,
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("a valid sandbox key is required to simulate a payment")]
    Unauthorized,
    #[error("a live payment credential cannot be used on a sandbox route")]
    ProtocolCredential,
    #[error("request a fresh quote for this route")]
    Stale,
    #[error("too many outstanding sandbox quotes")]
    Capacity,
    #[error("sandbox quote storage is unavailable")]
    Storage,
    #[error("pricelab returned an invalid sandbox quote or receipt")]
    Invalid,
    #[error("pricelab could not issue a quote or record a receipt")]
    Api(#[from] pricelab_sdk::Error),
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Unauthorized => StatusCode::FORBIDDEN,
            Self::ProtocolCredential => StatusCode::BAD_REQUEST,
            Self::Stale => StatusCode::CONFLICT,
            Self::Capacity => StatusCode::TOO_MANY_REQUESTS,
            Self::Storage => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Invalid | Self::Api(_) => StatusCode::BAD_GATEWAY,
        };
        tracing::debug!(status = status.as_u16(), "pricelab sandbox payment refused");
        (status, Json(serde_json::json!({"error": self.to_string()}))).into_response()
    }
}

impl Sandbox {
    /// Create a sandbox for a single route price input. The API controls feature access,
    /// the unit, and the price. The configured key only authorizes simulated retries.
    #[must_use]
    pub fn new(api: Client, input: QuoteRequest, key: SimulationKey) -> Self {
        Self(Arc::new(Inner {
            api,
            input,
            key,
            pending: Mutex::new(HashMap::new()),
            capacity: Arc::new(Semaphore::new(1024)),
        }))
    }

    /// Protect routes already present in this router. Apply application authentication outside
    /// this middleware. The protected handler runs after pricelab acknowledges the receipt.
    ///
    /// # Errors
    /// Returns `NoRoutes` when the router has no routes to protect.
    pub fn protect<S: Clone + Send + Sync + 'static>(
        &self,
        router: Router<S>,
    ) -> Result<Router<S>, NoRoutes> {
        if !router.has_routes() {
            return Err(NoRoutes);
        }
        Ok(router.route_layer(middleware::from_fn_with_state(self.clone(), handle)))
    }
}

async fn handle(State(sandbox): State<Sandbox>, req: Request, next: Next) -> Response {
    let mut response = match process(&sandbox.0, req, next).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn process(inner: &Inner, mut req: Request, next: Next) -> Result<Response, Failure> {
    let headers = req.headers();
    if headers.contains_key("x-payment")
        || headers.contains_key("payment-signature")
        || headers.contains_key("payment-authorization")
        || headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_ascii_whitespace().next())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("payment"))
    {
        return Err(Failure::ProtocolCredential);
    }

    let uri = req
        .extensions()
        .get::<OriginalUri>()
        .map_or(req.uri(), |original| &original.0);
    let Some(id) = headers.get(QUOTE_ID_HEADER) else {
        return inner.issue(req.method(), uri).await;
    };
    inner.authenticate(headers)?;
    let id = id.to_str().map_err(|_| Failure::Stale)?;
    let reference = inner.redeem(id, req.method(), uri).await?;
    req.headers_mut().remove(TEST_KEY_HEADER);
    req.headers_mut().remove(QUOTE_ID_HEADER);
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(TEST_RECEIPT_HEADER, reference);
    Ok(response)
}

impl Inner {
    fn authenticate(&self, headers: &HeaderMap) -> Result<(), Failure> {
        let valid = headers
            .get(TEST_KEY_HEADER)
            .is_some_and(|key| bool::from(self.key.expose().as_bytes().ct_eq(key.as_bytes())));
        if valid {
            Ok(())
        } else {
            Err(Failure::Unauthorized)
        }
    }

    async fn issue(&self, method: &Method, uri: &Uri) -> Result<Response, Failure> {
        self.pending
            .lock()
            .map_err(|_| Failure::Storage)?
            .retain(|_, pending| pending.expires > Utc::now());
        let permit = self
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::Capacity)?;
        let quote = self
            .api
            .quote(&self.input, &Uuid::new_v4().to_string())
            .await?;
        let expires =
            DateTime::parse_from_rfc3339(&quote.expires_at).map_err(|_| Failure::Invalid)?;
        if expires <= Utc::now()
            || quote.mode != "simulation"
            || quote.price.currency != "usd"
            || quote.price.price_cents <= 0
            || quote.price.feature != self.input.feature
            || quote.price.customer != self.input.customer
            || quote.price.expected_cost_micros != self.input.expected_cost_micros
            || !quote
                .id
                .strip_prefix("pq_")
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(Failure::Invalid);
        }

        let headers = challenge_headers(&quote)?;
        let response = (StatusCode::PAYMENT_REQUIRED, headers, Json(&quote)).into_response();
        let pending = Pending {
            quote,
            expires,
            method: method.clone(),
            uri: uri.clone(),
            consumed: AsyncMutex::new(false),
            _permit: permit,
        };
        let mut quotes = self.pending.lock().map_err(|_| Failure::Storage)?;
        match quotes.entry(pending.quote.id.clone()) {
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(Arc::new(pending)),
            std::collections::hash_map::Entry::Occupied(_) => return Err(Failure::Invalid),
        };
        tracing::debug!("issued a pricelab sandbox challenge");
        Ok(response)
    }

    async fn redeem(&self, id: &str, method: &Method, uri: &Uri) -> Result<HeaderValue, Failure> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| Failure::Storage)?
            .get(id)
            .cloned()
            .ok_or(Failure::Stale)?;
        if pending.method != *method || pending.uri != *uri {
            return Err(Failure::Stale);
        }
        let mut consumed = pending.consumed.lock().await;
        if *consumed || pending.expires <= Utc::now() {
            return Err(Failure::Stale);
        }
        let reference = format!("test_{id}");
        let paid = PaidRequest {
            quote_id: id.into(),
            payment_reference: reference.clone(),
            amount_cents: pending.quote.price.price_cents,
            currency: pending.quote.price.currency.clone(),
        };
        let receipt = self.api.record_paid(&paid, &reference).await?;
        if receipt.mode != "simulation"
            || receipt.quote_id != id
            || receipt.payment_reference != reference
            || receipt.price != pending.quote.price
        {
            return Err(Failure::Invalid);
        }
        *consumed = true;
        self.pending
            .lock()
            .map_err(|_| Failure::Storage)?
            .remove(id);
        tracing::debug!("pricelab acknowledged a simulated paid request");
        header_value(&reference)
    }
}

fn header_value(value: &str) -> Result<HeaderValue, Failure> {
    HeaderValue::from_str(value).map_err(|_| Failure::Invalid)
}

fn challenge_headers(quote: &Quote) -> Result<HeaderMap, Failure> {
    // Reuse the two protocol parsers and preserve the upstream bytes on the wire.
    // Only the fixture identities are allowed through this sandbox middleware.
    let encoded = Base64Bytes::from(quote.payment_required.as_bytes());
    let decoded = encoded.decode().map_err(|_| Failure::Invalid)?;
    let payload: serde_json::Value =
        serde_json::from_slice(&decoded).map_err(|_| Failure::Invalid)?;
    if payload != quote.x402 {
        return Err(Failure::Invalid);
    }
    let x402: PaymentRequired = serde_json::from_value(payload).map_err(|_| Failure::Invalid)?;
    let mpp =
        PaymentChallenge::from_header(&quote.www_authenticate).map_err(|_| Failure::Invalid)?;
    let stripe = mpp.request.decode_value().map_err(|_| Failure::Invalid)?;
    let [accepts] = x402.accepts.as_slice() else {
        return Err(Failure::Invalid);
    };
    let cents = quote.price.price_cents.to_string();
    if x402
        .resource
        .as_ref()
        .is_none_or(|resource| resource.url != "https://sandbox.pricelab.invalid/agent-request")
        || accepts.network.to_string() != "eip155:84532"
        || accepts.scheme != "exact"
        || accepts.asset != "0x036CbD53842c5426634e7929541eC2318f3dCF7e"
        || accepts.amount.strip_suffix("0000") != Some(cents.as_str())
        || accepts.pay_to != "0x0000000000000000000000000000000000000000"
        || mpp.realm != "sandbox.pricelab.invalid"
        || mpp.method.as_str() != "stripe"
        || mpp.intent.as_str() != "charge"
        || mpp.id != quote.id
        || mpp.expires.as_deref() != Some(quote.expires_at.as_str())
        || stripe["amount"].as_str() != Some(cents.as_str())
        || stripe["currency"].as_str() != Some(quote.price.currency.as_str())
        || stripe["decimals"].as_u64() != Some(2)
        || stripe["methodDetails"]["networkId"].as_str() != Some("profile_pricelab_fixture")
    {
        return Err(Failure::Invalid);
    }
    let mut headers = HeaderMap::new();
    headers.insert("payment-required", header_value(&quote.payment_required)?);
    headers.insert(
        header::WWW_AUTHENTICATE,
        header_value(&quote.www_authenticate)?,
    );
    headers.insert(QUOTE_ID_HEADER, header_value(&quote.id)?);
    Ok(headers)
}
