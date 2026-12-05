//! the licence check that gates live Stripe data.
//!
//! sandbox and test data are always free. reading a live Stripe account needs a
//! licence: a small signed statement (who, which Stripe accounts, until when),
//! signed with an Ed25519 key that only the owner holds. the public half is
//! compiled in below, so a self-hosted build checks the signature offline and a
//! made-up licence fails. the hosted service runs the same check.
//!
//! this is a licence plus a real check, not magic: anyone can edit the source and
//! build their own binary. the licence terms in LICENSE are what make that a breach.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

/// the owner's public key. the private half never leaves the owner's machine
const PUBLIC_KEY: [u8; 32] = [
    10, 255, 131, 18, 74, 36, 0, 144, 195, 236, 33, 92, 246, 158, 85, 10, 195, 208, 240, 147, 194, 30, 6, 235, 145, 142, 205, 75, 155, 26, 74, 250,
];
const PREFIX: &str = "pricelab-licence-1.";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Licence {
    pub id: String,
    pub licensee: String,
    /// Stripe account ids this licence covers, or "*" for the hosted service
    pub accounts: Vec<String>,
    pub plan: String,
    #[serde(default)]
    pub max_customers: Option<u64>,
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, PartialEq)]
pub enum LicenceError {
    Missing,
    Malformed,
    Forged,
    Expired(i64),
    OtherAccount(String),
}

impl std::fmt::Display for LicenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LicenceError::Missing => write!(f, "Live Stripe data needs a pricelab licence, and this server has none. Sandbox and test data stay free"),
            LicenceError::Malformed => write!(f, "The pricelab licence on this server cannot be read. Check that it was copied in full"),
            LicenceError::Forged => write!(f, "The pricelab licence on this server is not signed by pricelab, so live data stays off"),
            LicenceError::Expired(t) => write!(
                f,
                "The pricelab licence on this server ended on {}. Renew it to read live data again",
                chrono::DateTime::from_timestamp(*t, 0).map(|d| d.format("%-d %b %Y").to_string()).unwrap_or_default()
            ),
            LicenceError::OtherAccount(a) => write!(f, "The pricelab licence on this server does not cover the Stripe account {a}"),
        }
    }
}

impl Licence {
    pub fn covers(&self, account: &str) -> bool {
        self.accounts.iter().any(|a| a == "*" || a == account)
    }
}

/// verify a licence against a given public key. tests use their own key; the server uses the compiled-in one
pub fn verify_with(key: &VerifyingKey, token: &str, now: i64) -> Result<Licence, LicenceError> {
    let body = token.trim().strip_prefix(PREFIX).ok_or(LicenceError::Malformed)?;
    let (payload, sig) = body.split_once('.').ok_or(LicenceError::Malformed)?;
    let sig = B64.decode(sig).map_err(|_| LicenceError::Malformed)?;
    let sig = Signature::from_slice(&sig).map_err(|_| LicenceError::Malformed)?;
    // the signature covers the prefix and the encoded payload exactly as written
    key.verify(format!("{PREFIX}{payload}").as_bytes(), &sig).map_err(|_| LicenceError::Forged)?;
    let json = B64.decode(payload).map_err(|_| LicenceError::Malformed)?;
    let lic: Licence = serde_json::from_slice(&json).map_err(|_| LicenceError::Malformed)?;
    if lic.expires_at <= now {
        return Err(LicenceError::Expired(lic.expires_at));
    }
    Ok(lic)
}

pub fn verify(token: &str, now: i64) -> Result<Licence, LicenceError> {
    let key = VerifyingKey::from_bytes(&PUBLIC_KEY).map_err(|_| LicenceError::Forged)?;
    verify_with(&key, token, now)
}

/// the licence configured on this server, if any (PRICELAB_LICENCE, or the file named by PRICELAB_LICENCE_FILE)
pub fn configured() -> Option<String> {
    if let Some(v) = std::env::var("PRICELAB_LICENCE").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        return Some(v);
    }
    let path = std::env::var("PRICELAB_LICENCE_FILE").ok()?;
    std::fs::read_to_string(path).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// may this server read live data for this Stripe account? the one gate every live path goes through
pub fn check_live(token: Option<&str>, account: &str, now: i64) -> Result<Licence, LicenceError> {
    check_live_with(VerifyingKey::from_bytes(&PUBLIC_KEY).map_err(|_| LicenceError::Forged)?, token, account, now)
}

fn check_live_with(key: VerifyingKey, token: Option<&str>, account: &str, now: i64) -> Result<Licence, LicenceError> {
    let lic = verify_with(&key, token.ok_or(LicenceError::Missing)?, now)?;
    if !lic.covers(account) {
        return Err(LicenceError::OtherAccount(account.to_string()));
    }
    Ok(lic)
}

/// the live gate for this server, with its configured licence and the clock
pub fn allow_live(account: &str) -> Result<Licence, LicenceError> {
    check_live(configured().as_deref(), account, chrono::Utc::now().timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn sign(key: &SigningKey, lic: &Licence) -> String {
        let payload = B64.encode(serde_json::to_vec(lic).unwrap());
        let sig = key.sign(format!("{PREFIX}{payload}").as_bytes());
        format!("{PREFIX}{payload}.{}", B64.encode(sig.to_bytes()))
    }

    fn lic(accounts: &[&str], expires_at: i64) -> Licence {
        Licence {
            id: "lic_1".into(),
            licensee: "Example Ltd".into(),
            accounts: accounts.iter().map(|s| s.to_string()).collect(),
            plan: "enterprise".into(),
            max_customers: None,
            issued_at: 1_700_000_000,
            expires_at,
        }
    }

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn live_data_needs_a_real_licence_for_this_account() {
        let owner = SigningKey::from_bytes(&[7u8; 32]);
        let good = sign(&owner, &lic(&["acct_A"], NOW + 86_400));
        let pk = owner.verifying_key();

        // the real thing passes
        assert!(check_live_with(pk, Some(&good), "acct_A", NOW).is_ok());
        // no licence at all
        assert_eq!(check_live_with(pk, None, "acct_A", NOW), Err(LicenceError::Missing));
        // signed by someone else's key
        let forger = SigningKey::from_bytes(&[9u8; 32]);
        let forged = sign(&forger, &lic(&["acct_A"], NOW + 86_400));
        assert_eq!(check_live_with(pk, Some(&forged), "acct_A", NOW), Err(LicenceError::Forged));
        // a real licence with its account list edited after signing
        let (head, sig) = good.rsplit_once('.').unwrap();
        let edited = format!("{PREFIX}{}.{sig}", B64.encode(serde_json::to_vec(&lic(&["*"], NOW + 86_400)).unwrap()));
        assert!(head.starts_with(PREFIX));
        assert_eq!(check_live_with(pk, Some(&edited), "acct_B", NOW), Err(LicenceError::Forged));
        // expired
        let old = sign(&owner, &lic(&["acct_A"], NOW - 1));
        assert_eq!(check_live_with(pk, Some(&old), "acct_A", NOW), Err(LicenceError::Expired(NOW - 1)));
        // a licence for another account
        assert_eq!(check_live_with(pk, Some(&good), "acct_B", NOW), Err(LicenceError::OtherAccount("acct_B".into())));
        // and a licence made with any key but the owner's fails against the key compiled into the build
        assert_eq!(check_live(Some(&good), "acct_A", NOW), Err(LicenceError::Forged));
        assert_eq!(check_live(Some("not a licence"), "acct_A", NOW), Err(LicenceError::Malformed));
    }
}
