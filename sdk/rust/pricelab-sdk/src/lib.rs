//! Typed HTTP calls to pricelab and re-exports of its local pricing engine.
#![forbid(unsafe_code)]

mod audr;
mod types;

pub use audr::{CallCost, Environment, Operation, Usage};
pub use pricelab_pricing as pricing;
pub use types::{
    GuardAction, GuardDecision, IgnoredRecord, IngestReceipt, PaidReceipt, PaidRequest, Quote,
    QuoteRequest, QuotedPrice, TaskCounts,
};

use std::time::Duration;

use reqwest::{StatusCode, Url, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

const QUOTES: &str = "/v1/quotes";
const PAID_REQUESTS: &str = "/v1/paid-requests";
// The API layer has yet to expose versioned equivalents of these routes.
const AUDR: &str = "/api/audr";
const GUARD: &str = "/api/harness/check";
const MAX_RESPONSE: usize = 1024 * 1024;

/// Transport errors omit the configured URL and request or response data.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Input(&'static str),
    #[error("pricelab HTTP client could not be configured")]
    Configuration,
    #[error("pricelab did not answer before the deadline")]
    Timeout,
    #[error("pricelab transport failed")]
    Transport,
    #[error("pricelab returned HTTP {status}")]
    Http {
        status: StatusCode,
        /// Stable API code when the refusal included a versioned error body.
        code: Option<String>,
    },
    #[error("pricelab returned an invalid or oversized response")]
    Response,
    #[error("pricelab capped this model call")]
    Cap { decision: GuardDecision },
}

impl Error {
    fn transport(error: &reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport
        }
    }

    fn retryable(&self) -> bool {
        match self {
            Self::Timeout | Self::Transport => true,
            Self::Http { status, code } => {
                *status == StatusCode::TOO_MANY_REQUESTS
                    || status.is_server_error()
                    || code.as_deref() == Some("idempotency_in_progress")
            }
            _ => false,
        }
    }

    fn category(&self) -> &'static str {
        match self {
            Self::Input(_) | Self::Configuration => "configuration",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::Http { .. } => "http_status",
            Self::Response => "response",
            Self::Cap { .. } => "cap",
        }
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
}

impl Client {
    /// Configure a client for an HTTP(S) origin, with an optional bearer credential.
    ///
    /// # Errors
    /// Returns an error for a malformed base URL, invalid credential header or HTTP client setup failure.
    pub fn new(base: &str, bearer: Option<&str>) -> Result<Self, Error> {
        let base = Url::parse(base).map_err(|_| Error::Configuration)?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::Configuration);
        }
        let mut headers = header::HeaderMap::new();
        if let Some(token) = bearer {
            let mut value = header::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| Error::Configuration)?;
            value.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, value);
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("pricelab-sdk/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| Error::Configuration)?;
        Ok(Self { http, base })
    }

    /// Check the guard, with a 150 ms total budget and an explicit fail-open result.
    pub async fn check(&self, customer: &str, model: &str) -> GuardDecision {
        let body = serde_json::json!({ "customer": customer, "model": model });
        let response: Result<GuardDecision, Error> = self
            .post(GUARD, &body, None, Duration::from_millis(150), 0)
            .await;
        match response {
            Ok(answer) if !answer.model.trim().is_empty() => answer,
            answer => {
                let category = answer.err().map_or("response", |err| err.category());
                tracing::warn!(category, "pricelab guard failed open");
                GuardDecision {
                    decision: GuardAction::Allow,
                    model: model.into(),
                    losing: false,
                    reason: "pricelab guard unavailable".into(),
                    tasks: None,
                    failed_open: true,
                }
            }
        }
    }

    /// Return the model to call after applying the guard.
    ///
    /// # Errors
    /// Returns a typed cap error when the server caps the call.
    pub async fn guard(&self, customer: &str, model: &str) -> Result<String, Error> {
        let decision = self.check(customer, model).await;
        match decision.decision {
            GuardAction::Allow => Ok(model.into()),
            GuardAction::Downgrade => Ok(decision.model),
            GuardAction::Cap => Err(Error::Cap { decision }),
        }
    }

    /// Report caller-built AUDR records as one batch. Retries preserve record IDs.
    ///
    /// # Errors
    /// Returns an error for invalid input, transport failures or a server refusal.
    pub async fn report_audr(&self, records: &[Value]) -> Result<IngestReceipt, Error> {
        if records.is_empty() || records.len() > 5_000 {
            return Err(Error::Input("send 1 to 5000 AUDR records"));
        }
        self.write(AUDR, records, None).await
    }

    /// Build and report one model call with caller-supplied usage and optional observed cost.
    ///
    /// # Errors
    /// Returns an error for invalid input, transport failures or a server refusal.
    pub async fn report_cost(&self, call: CallCost<'_>) -> Result<IngestReceipt, Error> {
        self.report_audr(&[call.into_audr()?]).await
    }

    /// Issue a quote using the caller's idempotency key. Reuse that key for retries of the same quote.
    ///
    /// # Errors
    /// Returns an error for an invalid key, transport failures or a server refusal.
    pub async fn quote(&self, input: &QuoteRequest, key: &str) -> Result<Quote, Error> {
        self.write(QUOTES, input, Some(key)).await
    }

    /// Record a sandbox payment. Reuse the same key and receipt reference for retries.
    ///
    /// # Errors
    /// Returns an error for an invalid key, transport failures or a server refusal.
    pub async fn record_paid(&self, input: &PaidRequest, key: &str) -> Result<PaidReceipt, Error> {
        self.write(PAID_REQUESTS, input, Some(key)).await
    }

    async fn write<T: DeserializeOwned>(
        &self,
        route: &'static str,
        body: &(impl Serialize + ?Sized),
        key: Option<&str>,
    ) -> Result<T, Error> {
        self.post(route, body, key, Duration::from_secs(5), 2).await
    }

    async fn post<T: DeserializeOwned>(
        &self,
        route: &'static str,
        body: &(impl Serialize + ?Sized),
        key: Option<&str>,
        timeout: Duration,
        retries: u32,
    ) -> Result<T, Error> {
        let mut url = self.base.clone();
        url.set_path(&format!(
            "{}{route}",
            self.base.path().trim_end_matches('/')
        ));
        let mut request = self.http.post(url).timeout(timeout).json(body);
        if let Some(key) = key {
            if key.trim().is_empty()
                || key.len() > 255
                || !key.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
            {
                return Err(Error::Input("invalid idempotency key"));
            }
            let value = header::HeaderValue::from_str(key)
                .map_err(|_| Error::Input("invalid idempotency key"))?;
            request = request.header("idempotency-key", value);
        }
        let request = request
            .build()
            .map_err(|_| Error::Input("invalid JSON request"))?;
        for attempt in 0..=retries {
            let request = request.try_clone().ok_or(Error::Configuration)?;
            let result = self.send(request).await;
            match result {
                Err(err) if err.retryable() && attempt < retries => {
                    tracing::debug!(
                        route,
                        attempt,
                        category = err.category(),
                        "retrying pricelab request"
                    );
                    tokio::time::sleep(Duration::from_millis(100 * 4_u64.pow(attempt))).await;
                }
                result => {
                    match &result {
                        Ok(_) => tracing::debug!(route, "pricelab request completed"),
                        Err(err) => tracing::debug!(
                            route,
                            category = err.category(),
                            "pricelab request failed"
                        ),
                    }
                    return result;
                }
            }
        }
        Err(Error::Transport)
    }

    async fn send<T: DeserializeOwned>(&self, request: reqwest::Request) -> Result<T, Error> {
        let mut response = self
            .http
            .execute(request)
            .await
            .map_err(|err| Error::transport(&err))?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| Error::transport(&err))?
        {
            if chunk.len() > MAX_RESPONSE - body.len() {
                return if status.is_success() {
                    Err(Error::Response)
                } else {
                    Err(Error::Http { status, code: None })
                };
            }
            body.extend_from_slice(&chunk);
        }
        if status.is_success() {
            serde_json::from_slice(&body).map_err(|_| Error::Response)
        } else {
            #[derive(Deserialize)]
            struct Refusal {
                code: String,
            }
            let code = serde_json::from_slice::<Refusal>(&body)
                .ok()
                .map(|error| error.code)
                .filter(|code| {
                    code.len() <= 64 && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                });
            Err(Error::Http { status, code })
        }
    }
}
