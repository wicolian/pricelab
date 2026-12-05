//! thin stripe client. raw http on purpose: billing meters, credit grants,
//! invoice preview and test clocks move faster than the sdk crates.

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::time::Duration;

pub const API_VERSION: &str = "2026-10-28.endive";
/// the fx quotes api is a preview api and needs the preview version of the same date
const PREVIEW_VERSION: &str = "2026-10-28.preview";
const BASE: &str = "https://api.stripe.com";

#[derive(Clone)]
pub struct Stripe {
    http: reqwest::Client,
    #[cfg(feature = "test-support")]
    test_server: Option<std::net::SocketAddr>,
    /// shared by every clone, so a refreshed oauth token reaches them all
    key: std::sync::Arc<std::sync::RwLock<String>>,
    live: bool,
    enabled: bool,
    /// optional connected account (a platform reading a merchant account)
    account: Option<String>,
    /// why the next calls happen, shown in the under the hood panel
    purpose: std::sync::Arc<str>,
    /// workspace id, so the activity feed stays private to it
    owner: std::sync::Arc<str>,
    /// account id for dashboard links
    acct: std::sync::Arc<str>,
    /// refuse every call that is not a GET (pricelab init and source sync)
    read_only: bool,
    version: &'static str,
}

/// stripe form params: ordered key/value pairs with bracket nesting.
#[derive(Default, Clone, Debug)]
pub struct Form(pub Vec<(String, String)>);

impl Form {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(mut self, k: impl Into<String>, v: impl ToString) -> Self {
        self.0.push((k.into(), v.to_string()));
        self
    }
    pub fn push(&mut self, k: impl Into<String>, v: impl ToString) {
        self.0.push((k.into(), v.to_string()));
    }
}

#[derive(Debug)]
pub struct StripeError {
    pub status: u16,
    pub kind: String,
    #[allow(dead_code)]
    pub code: Option<String>,
    pub message: String,
}

impl std::fmt::Display for StripeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stripe {} {}: {}", self.status, self.kind, self.message)
    }
}
impl std::error::Error for StripeError {}

impl Stripe {
    pub fn new(key: String, account: Option<String>) -> Result<Self> {
        if is_live_key(&key) {
            bail!("pricelab only runs on sandbox or test keys. Got a live key, refusing to start");
        }
        Self::build(key, account, false)
    }

    /// A workspace without Stripe. Legacy Stripe-only paths fail before constructing a request.
    ///
    /// # Errors
    /// The HTTP transport could not be initialized.
    pub fn disconnected() -> Result<Self> {
        let mut client = Self::build(String::new(), None, false)?;
        client.enabled = false;
        Ok(client)
    }

    /// a client for a live account. it needs a verified licence that covers the account,
    /// so no code path can read live data without going through the licence check
    pub fn live(key: String, account: &str, licence: &crate::licence::Licence) -> Result<Self> {
        if !licence.covers(account) {
            bail!("{}", crate::licence::LicenceError::OtherAccount(account.to_string()));
        }
        Self::build(key, None, true)
    }

    fn build(key: String, account: Option<String>, live: bool) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent("pricelab/0.1")
            .build()?;
        Ok(Self {
            http,
            #[cfg(feature = "test-support")]
            test_server: None,
            key: std::sync::Arc::new(std::sync::RwLock::new(key)),
            live,
            enabled: true,
            account,
            purpose: std::sync::Arc::from(""),
            owner: std::sync::Arc::from(""),
            acct: std::sync::Arc::from(""),
            read_only: false,
            version: API_VERSION,
        })
    }

    /// Use a loopback Stripe fixture in downstream integration tests.
    #[cfg(feature = "test-support")]
    pub fn for_test_server(mut self, address: std::net::SocketAddr) -> Result<Self> {
        anyhow::ensure!(address.ip().is_loopback() && !self.live, "Stripe fixtures require loopback and a sandbox client");
        self.http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5)).build()?;
        self.test_server = Some(address);
        Ok(self)
    }

    /// same client, calls labelled with a reason
    pub fn why(&self, purpose: impl AsRef<str>) -> Stripe {
        let mut s = self.clone();
        s.purpose = std::sync::Arc::from(purpose.as_ref());
        s
    }

    pub fn for_account(mut self, acct: &str) -> Stripe {
        self.acct = std::sync::Arc::from(acct);
        self
    }

    pub fn owned_by(mut self, ws: &str) -> Stripe {
        self.owner = std::sync::Arc::from(ws);
        self
    }

    /// a client that can only read: any post or delete fails before it leaves
    pub fn read_only(mut self) -> Stripe {
        self.read_only = true;
        self
    }

    /// swap in a refreshed oauth access token; every clone of this client uses it from now on
    pub fn set_key(&self, key: String) {
        *self.key.write().unwrap() = key;
    }

    pub fn is_live(&self) -> bool {
        self.live
    }

    pub fn key_mode(&self) -> &'static str {
        if self.live {
            "live"
        } else if self.key.read().unwrap().contains("_test_") {
            "test"
        } else {
            "unknown"
        }
    }

    pub async fn get(&self, path: &str, query: &Form) -> Result<Value> {
        self.send(reqwest::Method::GET, path, query, None).await
    }

    /// every post gets an idempotency key, so a retried timeout never creates twice
    pub async fn post(&self, path: &str, form: &Form) -> Result<Value> {
        let key = uuid::Uuid::new_v4().to_string();
        self.send(reqwest::Method::POST, path, form, Some(&key)).await
    }

    /// post with an idempotency key so retries and double clicks never create twice
    pub async fn post_idem(&self, path: &str, form: &Form, idem: &str) -> Result<Value> {
        self.send(reqwest::Method::POST, path, form, Some(idem)).await
    }

    pub async fn delete(&self, path: &str) -> Result<Value> {
        self.send(reqwest::Method::DELETE, path, &Form::new(), None).await
    }

    async fn send(&self, method: reqwest::Method, path: &str, form: &Form, idem: Option<&str>) -> Result<Value> {
        anyhow::ensure!(self.enabled, "This workspace has no Stripe connection");
        if self.read_only && method != reqwest::Method::GET {
            bail!("refused {method} {path}: this Stripe client is read only");
        }
        let url = format!("{BASE}{path}");
        #[cfg(feature = "test-support")]
        let url = self.test_server.map_or(url, |address| format!("http://{address}{path}"));
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let mut req = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(self.key.read().unwrap().as_str())
                .header("Stripe-Version", self.version);
            if let Some(acct) = &self.account {
                req = req.header("Stripe-Account", acct);
            }
            if let Some(k) = idem {
                req = req.header("Idempotency-Key", k);
            }
            req = if method == reqwest::Method::GET || method == reqwest::Method::DELETE {
                req.query(&form.0)
            } else {
                req.form(&form.0)
            };
            let started = std::time::Instant::now();
            let res = req.send().await;
            let res = match res {
                Ok(r) => r,
                Err(e) if attempt < 4 => {
                    tracing::warn!(target: "pricelab::stripe", "stripe network error on {path}, retrying: {e}");
                    tokio::time::sleep(Duration::from_millis(400 * attempt as u64)).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let status = res.status().as_u16();
            let should_retry = res
                .headers()
                .get("stripe-should-retry")
                .and_then(|v| v.to_str().ok())
                .map(|v| v == "true");
            let body: Value = res.json().await.unwrap_or(Value::Null);
            crate::activity::record(
                &self.owner,
                "stripe",
                method.as_str(),
                path,
                &self.purpose,
                status,
                started.elapsed().as_millis() as u64,
                body["id"].as_str().map(String::from),
            );
            if (200..300).contains(&status) {
                return Ok(body);
            }
            let retryable = status == 429 || status >= 500 || should_retry == Some(true);
            if retryable && attempt < 6 {
                let wait = 300 * 2u64.pow(attempt.min(5)) + (attempt as u64 * 37);
                tracing::debug!(target: "pricelab::stripe", "stripe {status} on {path}, retry in {wait}ms");
                tokio::time::sleep(Duration::from_millis(wait)).await;
                continue;
            }
            let err = &body["error"];
            return Err(StripeError {
                status,
                kind: err["type"].as_str().unwrap_or("api_error").to_string(),
                code: err["code"].as_str().map(String::from),
                message: err["message"].as_str().unwrap_or("unknown stripe error").to_string(),
            }
            .into());
        }
    }

    /// stripe's live exchange rates from each currency in `from` to `to`, with no lock.
    /// the fx quotes api only quotes a rate and changes nothing in the account, so a read
    /// only client may ask for one too
    pub async fn fx_rates(&self, to: &str, from: &[&str]) -> Result<Value> {
        let mut s = self.clone();
        s.read_only = false;
        s.version = PREVIEW_VERSION;
        let mut f = Form::new().set("to_currency", to).set("lock_duration", "none");
        for c in from {
            f.push("from_currencies[]", c);
        }
        s.post("/v1/fx_quotes", &f).await
    }

    /// walk a list endpoint with starting_after until has_more is false
    pub async fn list_all(&self, path: &str, query: &Form) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..200 {
            let mut q = query.clone().set("limit", 100);
            if let Some(a) = &after {
                q = q.set("starting_after", a);
            }
            let page = self.get(path, &q).await?;
            let data = page["data"].as_array().cloned().unwrap_or_default();
            after = data.last().and_then(|o| o["id"].as_str()).map(String::from);
            let more = page["has_more"].as_bool().unwrap_or(false);
            out.extend(data);
            if !more || after.is_none() {
                return Ok(out);
            }
        }
        Err(anyhow!("List {path} did not end after 200 pages"))
    }

    pub fn dashboard_url(&self, path: &str) -> String {
        let p = path.trim_start_matches('/');
        if self.acct.is_empty() {
            format!("https://dashboard.stripe.com/{}{p}", if self.live { "" } else { "test/" })
        } else {
            format!("https://dashboard.stripe.com/{}/{}{p}", self.acct, if self.live { "" } else { "test/" })
        }
    }
}

pub fn is_live_key(key: &str) -> bool {
    key.starts_with("sk_live") || key.starts_with("rk_live") || key.contains("_live_")
}

/// read an i64 from a json field that may be missing
pub fn i(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}
pub fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}
