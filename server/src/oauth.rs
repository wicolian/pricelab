//! "Continue with Stripe": sign-in and account connection through Stripe Apps OAuth.
//!
//! two apps, so people grant the least they need:
//! - the reader app asks for read permissions only. margin checks and replays run on it.
//! - the switch app adds write permissions. it is installed only when someone starts
//!   a live switch, after a consent screen that lists what pricelab will create or change.
//!
//! tokens are encrypted at rest (vault.rs) and never reach the browser. a live account
//! goes through the licence check (licence.rs) before any token is stored or used.

use crate::{db::Db, licence, vault::Vault};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TOKEN_URL: &str = "https://api.stripe.com/v1/oauth/token";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppKind {
    Reader,
    Switch,
}

impl AppKind {
    pub fn parse(s: &str) -> Option<AppKind> {
        match s {
            "reader" => Some(AppKind::Reader),
            "switch" => Some(AppKind::Switch),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            AppKind::Reader => "reader",
            AppKind::Switch => "switch",
        }
    }
}

/// how this server is set up for Stripe sign-in. the install links come from each app's
/// "External test" or "Settings" tab in the Stripe dashboard
#[derive(Clone, Debug, Default)]
pub struct Setup {
    pub reader_url: Option<String>,
    pub switch_url: Option<String>,
    /// the app owner's secret key, used only to swap a code for tokens
    pub owner_key: Option<String>,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Setup {
    pub fn from_env() -> Setup {
        Setup {
            reader_url: env("PRICELAB_STRIPE_READER_APP_URL"),
            switch_url: env("PRICELAB_STRIPE_SWITCH_APP_URL"),
            owner_key: env("PRICELAB_STRIPE_APP_OWNER_KEY").or_else(|| env("STRIPE_SECRET_KEY")),
        }
    }
    pub fn ready(&self, vault: bool) -> bool {
        vault && self.reader_url.is_some() && self.owner_key.is_some()
    }
    pub fn url(&self, app: AppKind) -> Option<&String> {
        match app {
            AppKind::Reader => self.reader_url.as_ref(),
            AppKind::Switch => self.switch_url.as_ref(),
        }
    }
}

/// the install link with our state and callback added
pub fn authorize_url(base: &str, state: &str, redirect: &str) -> Result<String> {
    let mut u = reqwest::Url::parse(base).map_err(|_| anyhow!("The Stripe app install link is not a URL"))?;
    let has_redirect = u.query_pairs().any(|(k, _)| k == "redirect_uri");
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("state", state);
        if !has_redirect {
            q.append_pair("redirect_uri", redirect);
        }
    }
    Ok(u.to_string())
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub stripe_user_id: String,
    pub livemode: bool,
    #[serde(default)]
    pub expires_in: Option<i64>,
}

/// swap a code (or a refresh token) for tokens, authenticated as the app owner
pub async fn exchange(owner_key: &str, grant: &[(&str, &str)]) -> Result<TokenResponse> {
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)).build()?;
    let res = http.post(TOKEN_URL).basic_auth(owner_key, Some("")).form(grant).send().await?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body["error_description"].as_str().or(body["error"]["message"].as_str()).unwrap_or("unknown error");
        bail!("Stripe did not accept the sign-in ({status}): {msg}");
    }
    Ok(serde_json::from_value(body)?)
}

/// the licence decision for a fresh connection. a test-mode connection is always fine;
/// a live one needs a licence that covers this exact account
pub fn admit(tok: &TokenResponse, licence_token: Option<&str>, now: i64) -> Result<Option<licence::Licence>, licence::LicenceError> {
    if !tok.livemode {
        return Ok(None);
    }
    licence::check_live(licence_token, &tok.stripe_user_id, now).map(Some)
}

/// one connected Stripe account, as stored. tokens are sealed
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub account: String,
    pub email: String,
    pub name: String,
    pub livemode: bool,
    pub app: AppKind,
    pub access: String,
    pub refresh: String,
    pub expires_at: i64,
    pub connected_at: i64,
    /// the workspace the browser session points at
    pub ws: String,
}

pub fn key(account: &str) -> String {
    format!("oauth:{account}")
}
pub fn session_key(ws: &str) -> String {
    format!("session:{ws}")
}

pub fn save(db: &Db, vault: &Vault, tok: &TokenResponse, app: AppKind, email: &str, name: &str, ws: &str) -> Result<Account> {
    let now = chrono::Utc::now().timestamp();
    let a = Account {
        account: tok.stripe_user_id.clone(),
        email: email.into(),
        name: name.into(),
        livemode: tok.livemode,
        app,
        access: vault.seal(&tok.access_token)?,
        refresh: vault.seal(&tok.refresh_token)?,
        expires_at: now + tok.expires_in.unwrap_or(3600),
        connected_at: now,
        ws: ws.into(),
    };
    db.put(&key(&a.account), &a)?;
    db.put(&session_key(ws), &a.account)?;
    Ok(a)
}

/// refresh an account's access token. stripe rolls the refresh token on every use, so both are stored again
pub async fn refresh(db: &Db, vault: &Vault, setup: &Setup, account: &str) -> Result<(Account, String)> {
    let mut a: Account = db.get(&key(account))?.ok_or_else(|| anyhow!("No Stripe connection for {account}"))?;
    let owner = setup.owner_key.as_deref().ok_or_else(|| anyhow!("Stripe sign-in is not set up on this server"))?;
    let rt = vault.open(&a.refresh)?;
    let tok = exchange(owner, &[("grant_type", "refresh_token"), ("refresh_token", &rt)]).await?;
    if tok.stripe_user_id != a.account {
        bail!("Stripe returned a token for another account");
    }
    a.access = vault.seal(&tok.access_token)?;
    a.refresh = vault.seal(&tok.refresh_token)?;
    a.expires_at = chrono::Utc::now().timestamp() + tok.expires_in.unwrap_or(3600);
    db.put(&key(account), &a)?;
    Ok((a, tok.access_token))
}

/// what the consent screen lists before the switch app is installed
pub fn switch_consent() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Products and prices", "Creates the products and prices of the pricing model you pick. Existing prices are never edited or archived."),
        ("Billing meters", "Creates a meter only when the new pricing bills a unit your account does not meter yet."),
        ("Subscription schedules", "Moves only the customers you tick. Each one finishes the month they paid for; the new price starts at renewal."),
        ("Credit grants", "Adds a credit when a customer's first new bill would rise more than the ramp cap, so the increase is gradual."),
        ("Nothing else", "No refunds, no cancellations, no payouts, no customer emails. Every object is tagged created_by=pricelab."),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_connection_needs_a_licence_and_a_test_one_does_not() {
        let tok = |livemode| TokenResponse {
            access_token: "at".into(),
            refresh_token: "rt".into(),
            stripe_user_id: "acct_123".into(),
            livemode,
            expires_in: Some(3600),
        };
        assert_eq!(admit(&tok(false), None, 1_800_000_000).unwrap(), None);
        assert_eq!(admit(&tok(true), None, 1_800_000_000), Err(licence::LicenceError::Missing));
        assert_eq!(admit(&tok(true), Some("pricelab-licence-1.e30.AAAA"), 1_800_000_000).unwrap_err(), licence::LicenceError::Malformed);
    }
}
