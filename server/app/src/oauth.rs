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

/// one writer at a time for the sign-in records: a sign-in's commit, a refresh's write-back and a
/// workspace's retirement each read and then write them, so each runs whole before the next starts
static RECORDS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// hold this while a check on the sign-in records and the write that depends on it run together.
/// the lock guards no data of its own, so a poisoned lock is still safe to take
pub fn records_lock() -> std::sync::MutexGuard<'static, ()> {
    RECORDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// store a sign-in. the caller holds `records_lock`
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

/// refresh an account's access token for one workspace. the token is bound to the account, its
/// mode and the workspace its sign-in points at now: a workspace the account no longer signs in
/// to, or one of the other mode (`livemode`, when the caller knows the workspace's mode), gets
/// nothing. stripe rolls the refresh token on every use, so both are stored again, but only over
/// the record this refresh started from (see `refresh_commit`)
pub async fn refresh(db: &Db, vault: &Vault, setup: &Setup, account: &str, ws: &str, livemode: Option<bool>) -> Result<(Account, String)> {
    let a: Account = db.get(&key(account))?.ok_or_else(|| anyhow!("No Stripe connection for {account}"))?;
    if a.ws != ws {
        bail!("The Stripe sign-in of {account} now belongs to another workspace");
    }
    if livemode.is_some_and(|m| m != a.livemode) {
        bail!("The Stripe sign-in of {account} is in the other mode than this workspace");
    }
    let owner = setup.owner_key.as_deref().ok_or_else(|| anyhow!("Stripe sign-in is not set up on this server"))?;
    let rt = vault.open(&a.refresh)?;
    let tok = exchange(owner, &[("grant_type", "refresh_token"), ("refresh_token", &rt)]).await?;
    refresh_commit(db, vault, a, &tok)
}

/// the write-back of a refresh, after Stripe answered. it lands only if the account's record is
/// still the one the refresh read: a sign-in (either mode) or another refresh that finished while
/// this one waited wins, and this refresh's token is dropped, never handed to a workspace. every
/// write of the record seals a new refresh token, so an unchanged sealed value means no write since
fn refresh_commit(db: &Db, vault: &Vault, read: Account, tok: &TokenResponse) -> Result<(Account, String)> {
    if tok.stripe_user_id != read.account {
        bail!("Stripe returned a token for another account");
    }
    if tok.livemode != read.livemode {
        bail!("Stripe returned a token in the other mode");
    }
    let _records = records_lock();
    let (refresh, ws, livemode) = (read.refresh.clone(), read.ws.clone(), read.livemode);
    let mut a = read;
    a.access = vault.seal(&tok.access_token)?;
    a.refresh = vault.seal(&tok.refresh_token)?;
    a.expires_at = chrono::Utc::now().timestamp() + tok.expires_in.unwrap_or(3600);
    // a compare-and-set in the store, so it also holds between servers sharing postgres
    let still = |now: Option<Account>| now.is_some_and(|n| n.refresh == refresh && n.ws == ws && n.livemode == livemode);
    if !db.put_if(&key(&a.account), still, &a)? {
        bail!("The Stripe sign-in of {} changed while its token was refreshed; this refresh is dropped", a.account);
    }
    Ok((a, tok.access_token.clone()))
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

    /// T4: a refresh is bound to the account, its mode and the workspace its sign-in points at.
    /// after a sign-in in the other mode, the older workspace gets no token at all (before any
    /// call to Stripe), so it never runs on the other mode's token
    #[tokio::test]
    async fn a_refresh_never_feeds_a_workspace_the_sign_in_left() {
        let path = std::env::temp_dir().join(format!("pricelab-oauth-test-{}.db", uuid::Uuid::new_v4().simple()));
        let db = Db::open(&path.display().to_string()).unwrap();
        let vault = Vault::from_b64("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        let tok = TokenResponse {
            access_token: "at".into(),
            refresh_token: "rt".into(),
            stripe_user_id: "acct_fixture".into(),
            livemode: true,
            expires_in: Some(3600),
        };
        // the account first signed in to "ws-test" in test mode, then to "ws-live" in live mode
        save(&db, &vault, &TokenResponse { livemode: false, ..tok.clone() }, AppKind::Reader, "", "", "ws-test").unwrap();
        save(&db, &vault, &tok, AppKind::Reader, "", "", "ws-live").unwrap();
        // no owner key: a refresh that passes the binding stops at "not set up", with no network call
        let setup = Setup::default();
        let err = |ws: &'static str, mode: Option<bool>| {
            let (db, vault, setup) = (&db, &vault, &setup);
            async move { format!("{:#}", refresh(db, vault, setup, "acct_fixture", ws, mode).await.unwrap_err()) }
        };
        assert!(err("ws-test", Some(false)).await.contains("another workspace"), "the test-mode workspace the sign-in left");
        assert!(err("ws-test", None).await.contains("another workspace"), "a restore of it");
        assert!(err("ws-live", Some(false)).await.contains("other mode"), "the live workspace's id with a test-mode client");
        // the workspace the sign-in points at, in its mode, passes the binding
        assert!(err("ws-live", Some(true)).await.contains("not set up"));
        assert!(err("ws-live", None).await.contains("not set up"));
        for suffix in ["", "-wal", "-shm"] {
            std::fs::remove_file(format!("{}{suffix}", path.display())).ok();
        }
    }

    /// T4: a refresh that waited on Stripe while a sign-in finished never writes its old record
    /// back over that sign-in. the steps run in the racing order: the refresh reads the record, a
    /// sign-in in the other mode (then one in the same mode) lands, then Stripe answers the refresh
    #[test]
    fn a_refresh_never_writes_over_a_sign_in_that_finished_while_it_waited() {
        let path = std::env::temp_dir().join(format!("pricelab-oauth-test-{}.db", uuid::Uuid::new_v4().simple()));
        let db = Db::open(&path.display().to_string()).unwrap();
        let vault = Vault::from_b64("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        let tok = |livemode: bool, n: &str| TokenResponse {
            access_token: format!("at_{n}"),
            refresh_token: format!("rt_{n}"),
            stripe_user_id: "acct_fixture".into(),
            livemode,
            expires_in: Some(3600),
        };
        let stored = || db.get::<Account>(&key("acct_fixture")).unwrap().unwrap();
        for (later_mode, later_ws) in [(true, "ws-live"), (false, "ws-test-2")] {
            save(&db, &vault, &tok(false, "first"), AppKind::Reader, "", "", "ws-test").unwrap();
            // the refresh of ws-test read its record and is waiting on Stripe
            let read = stored();
            // a sign-in finished meanwhile
            save(&db, &vault, &tok(later_mode, "signed"), AppKind::Reader, "", "", later_ws).unwrap();
            // Stripe answers the old refresh
            let err = refresh_commit(&db, &vault, read, &tok(false, "refreshed")).unwrap_err();
            assert!(format!("{err:#}").contains("changed while"), "{err:#}");
            let now = stored();
            assert_eq!((now.ws.as_str(), now.livemode), (later_ws, later_mode), "the sign-in's record stays");
            assert_eq!(vault.open(&now.refresh).unwrap(), "rt_signed", "with its own refresh token");
        }
        // nothing landed in between: the refresh is stored as before
        save(&db, &vault, &tok(false, "first"), AppKind::Reader, "", "", "ws-test").unwrap();
        let (a, access) = refresh_commit(&db, &vault, stored(), &tok(false, "refreshed")).unwrap();
        assert_eq!((access.as_str(), a.ws.as_str()), ("at_refreshed", "ws-test"));
        assert_eq!(vault.open(&stored().refresh).unwrap(), "rt_refreshed");
        for suffix in ["", "-wal", "-shm"] {
            std::fs::remove_file(format!("{}{suffix}", path.display())).ok();
        }
    }
}
