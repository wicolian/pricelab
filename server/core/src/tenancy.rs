//! who owns what, and the rules for workspace api keys. pure: the server
//! brings the random bytes, the pepper, the clock and the storage.
//!
//! an [`OrgId`] owns one or more [`WorkspaceId`]s. a workspace is bound to one
//! Stripe account in one [`Environment`]. an api key belongs to one workspace,
//! carries its environment in its prefix, and holds a set of [`Scope`]s.
//! [`authorize`] is the one place that decides if a key may make a request.

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use std::fmt;

/// the company that pays. a single binary serves one org: [`OrgId::local`]
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OrgId(String);

impl OrgId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
    /// the one org a self-hosted or single-process server serves
    pub fn local() -> Self {
        Self("local".into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// one Stripe account in one mode, and everything pricelab keeps for it
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkspaceId(String);

impl WorkspaceId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkspaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// live money or test money. a key's prefix says which, so a test key never touches live data
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Live,
    Test,
}

impl Environment {
    pub fn as_str(self) -> &'static str {
        match self {
            Environment::Live => "live",
            Environment::Test => "test",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "live" => Some(Environment::Live),
            "test" => Some(Environment::Test),
            _ => None,
        }
    }
    pub fn key_prefix(self) -> &'static str {
        match self {
            Environment::Live => "pl_live_",
            Environment::Test => "pl_test_",
        }
    }
}

/// what a key may do
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// send cost: AUDR records and cost events
    #[serde(rename = "ingest:write")]
    IngestWrite,
    /// read the harness rule and ask allow, downgrade or cap before a call
    #[serde(rename = "policy:read")]
    PolicyRead,
    /// read the pricing ontology
    #[serde(rename = "ontology:read")]
    OntologyRead,
    /// read margin and data source coverage, for scripts
    #[serde(rename = "read")]
    Read,
    /// drafts, sync, ontology drafts and other workspace writes that move no money
    #[serde(rename = "write")]
    Write,
    /// money actions: run a replay (it makes shadow prices in Stripe) and propose a price switch
    /// (it does not run until someone confirms it). only an owner, admin or finance member makes one
    #[serde(rename = "switch:write")]
    SwitchWrite,
    /// confirm a proposed price switch. only an owner or admin can make a key with it
    #[serde(rename = "switch:approve")]
    SwitchApprove,
    /// add, remove and test outgoing webhook endpoints. only an owner or admin makes a key with it
    #[serde(rename = "webhooks:write")]
    WebhooksWrite,
    /// ask for HTTP 402 price quotes and record paid requests. only an owner, admin or finance member makes one
    #[serde(rename = "quote:write")]
    QuoteWrite,
    /// mint short-lived browser tokens for the read-only embed views. it never moves money: a key
    /// with it cannot also hold a money scope (see [`Scope::MONEY`])
    #[serde(rename = "embed")]
    Embed,
}

impl Scope {
    pub const ALL: [Scope; 10] = [
        Scope::IngestWrite,
        Scope::PolicyRead,
        Scope::OntologyRead,
        Scope::Read,
        Scope::Write,
        Scope::SwitchWrite,
        Scope::SwitchApprove,
        Scope::WebhooksWrite,
        Scope::QuoteWrite,
        Scope::Embed,
    ];
    /// the scopes that move money or approve a move. an `embed` key never holds one
    pub const MONEY: [Scope; 3] = [Scope::SwitchWrite, Scope::SwitchApprove, Scope::QuoteWrite];
    /// what a harness key gets when the caller names no scopes
    pub const HARNESS_DEFAULT: [Scope; 3] = [Scope::IngestWrite, Scope::PolicyRead, Scope::OntologyRead];

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::IngestWrite => "ingest:write",
            Scope::PolicyRead => "policy:read",
            Scope::OntologyRead => "ontology:read",
            Scope::Read => "read",
            Scope::Write => "write",
            Scope::SwitchWrite => "switch:write",
            Scope::SwitchApprove => "switch:approve",
            Scope::WebhooksWrite => "webhooks:write",
            Scope::QuoteWrite => "quote:write",
            Scope::Embed => "embed",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Scope::ALL.into_iter().find(|x| x.as_str() == s)
    }
}

/// scopes as stored: sorted, no repeats, space separated
pub fn scopes_text(scopes: &[Scope]) -> String {
    let mut v = scopes.to_vec();
    v.sort();
    v.dedup();
    v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")
}

/// read stored scopes back. an unknown word means the row is not ours: no scopes at all
pub fn parse_scopes(text: &str) -> Option<Vec<Scope>> {
    text.split_whitespace().map(Scope::parse).collect()
}

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// 62^43 > 2^256 > 62^42, so 32 bytes always fit in 43 characters
pub const SECRET_LEN: usize = 43;
/// what is stored and shown in clear: "pl_test_" plus the first 4 secret characters
pub const SHOWN_LEN: usize = 12;

/// 32 bytes as exactly 43 base62 characters (big-endian, zero padded)
pub fn base62(bytes: &[u8; 32]) -> String {
    let mut n = bytes.to_vec();
    let mut out = Vec::with_capacity(SECRET_LEN);
    for _ in 0..SECRET_LEN {
        let mut rem = 0u32;
        for b in n.iter_mut() {
            let cur = (rem << 8) | *b as u32;
            *b = (cur / 62) as u8;
            rem = cur % 62;
        }
        out.push(BASE62[rem as usize]);
    }
    out.reverse();
    String::from_utf8(out).expect("base62 is ascii")
}

/// a new key from 32 random bytes the caller drew from the os
pub fn new_key(env: Environment, random: &[u8; 32]) -> String {
    format!("{}{}", env.key_prefix(), base62(random))
}

/// a bearer that claims to be a pricelab api key: right prefix, 43 base62 characters
pub fn parse_key(key: &str) -> Option<Environment> {
    let env = if key.starts_with("pl_live_") {
        Environment::Live
    } else if key.starts_with("pl_test_") {
        Environment::Test
    } else {
        return None;
    };
    let secret = &key[8..];
    (secret.len() == SECRET_LEN && secret.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(env)
}

/// a bearer that starts like a pricelab key. such a bearer is never read as anything else,
/// so a typo or a revoked key is refused instead of falling back to another login
pub fn looks_like_key(bearer: &str) -> bool {
    // any letter case: "PL_LIVE_..." is a mistyped key, refused as one, never another login
    bearer.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("pl_live_") || p.eq_ignore_ascii_case("pl_test_"))
}

/// the part of a key that may be stored, shown and logged
pub fn shown_prefix(key: &str) -> &str {
    let end = key.char_indices().nth(SHOWN_LEN).map(|(i, _)| i).unwrap_or(key.len());
    &key[..end]
}

/// what is stored instead of the key: hex HMAC-SHA256(pepper, key)
pub fn key_hash(pepper: &[u8], key: &str) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(pepper).expect("hmac takes any key length");
    mac.update(key.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// does this key hash to the stored hex HMAC. the compare takes the same time for every
/// wrong answer (hmac's verify), so the stored hash cannot be guessed byte by byte
pub fn key_matches(pepper: &[u8], key: &str, stored_hex: &str) -> bool {
    let Ok(stored) = hex::decode(stored_hex) else { return false };
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(pepper).expect("hmac takes any key length");
    mac.update(key.as_bytes());
    mac.verify_slice(&stored).is_ok()
}

/// a stored key, without the key
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyRecord {
    pub id: String,
    pub org: OrgId,
    pub workspace: WorkspaceId,
    pub name: String,
    pub prefix: String,
    pub environment: Environment,
    pub scopes: Vec<Scope>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
    /// the Stripe account the workspace ran on when the key was made. with the environment this
    /// is what the key is bound to: the same workspace id on another account is another workspace
    pub account: String,
    /// made with no login on a server that had no ingest token. such a key stops working once an
    /// ingest token is set, so a key never outlives the open state it was made in
    pub minted_open: bool,
}

/// why a key may not make a request. each has one http answer, so every route answers alike
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// no such key (or the pepper changed): 401
    UnknownKey,
    /// the key was revoked: 401
    Revoked,
    /// the request names another workspace than the key's: 404, so the other workspace is never confirmed
    OtherWorkspace,
    /// a test key on a live workspace, or a live key on a test one: 403
    EnvironmentMismatch,
    /// the key does not carry the scope this route needs: 403
    MissingScope(Scope),
    /// the key's workspace now runs on another Stripe account than the one the key was made for: 401
    OtherAccount,
    /// the key was made with no login before the server had an ingest token, and now it has one: 401
    MadeBeforeToken,
}

impl Refusal {
    /// the machine code in the json error
    pub fn code(self) -> &'static str {
        match self {
            Refusal::UnknownKey | Refusal::OtherAccount | Refusal::MadeBeforeToken => "invalid_key",
            Refusal::Revoked => "key_revoked",
            Refusal::OtherWorkspace => "not_found",
            Refusal::EnvironmentMismatch => "environment_mismatch",
            Refusal::MissingScope(_) => "missing_scope",
        }
    }
    pub fn status(self) -> u16 {
        match self {
            Refusal::UnknownKey | Refusal::Revoked | Refusal::OtherAccount | Refusal::MadeBeforeToken => 401,
            Refusal::OtherWorkspace => 404,
            Refusal::EnvironmentMismatch | Refusal::MissingScope(_) => 403,
        }
    }
    pub fn message(self) -> String {
        match self {
            Refusal::UnknownKey => "Unknown api key".into(),
            Refusal::Revoked => "This api key was revoked".into(),
            Refusal::OtherWorkspace => "No such workspace".into(),
            Refusal::EnvironmentMismatch => "This key's environment does not match the workspace (a pl_test_ key cannot reach a live workspace, nor a pl_live_ key a test one)".into(),
            Refusal::MissingScope(s) => format!("This api key does not have the {} scope", s.as_str()),
            Refusal::OtherAccount => "This key was made for another Stripe account than the one its workspace runs on now. Make a new key".into(),
            Refusal::MadeBeforeToken => "This key was made before an ingest token was set; make a new one with the token".into(),
        }
    }
}

/// what a request asks of a key
pub struct Ask<'a> {
    /// the scope the route needs
    pub scope: Scope,
    /// the environment of the key's workspace as it runs now
    pub workspace_env: Environment,
    /// a workspace the request itself names (a cookie or a header), if any
    pub named: Option<&'a str>,
}

/// may this key make this request. the workspace always comes from the key;
/// a request that names another workspace is refused as if that workspace did not exist
pub fn authorize<'k>(key: Option<&'k KeyRecord>, ask: &Ask) -> Result<&'k WorkspaceId, Refusal> {
    let key = identify(key, ask.named)?;
    permit(key, ask.scope, ask.workspace_env)?;
    Ok(&key.workspace)
}

/// the first half of [`authorize`], before the workspace is loaded: a known, live key,
/// and no other workspace named
pub fn identify<'k>(key: Option<&'k KeyRecord>, named: Option<&str>) -> Result<&'k KeyRecord, Refusal> {
    let key = key.ok_or(Refusal::UnknownKey)?;
    if key.revoked_at.is_some() {
        return Err(Refusal::Revoked);
    }
    if named.is_some_and(|n| n != key.workspace.as_str()) {
        return Err(Refusal::OtherWorkspace);
    }
    Ok(key)
}

/// the key is still bound to what its workspace is now: the same Stripe account, and not made in
/// the open state of a server that has an ingest token now. checked before [`permit`]
pub fn bound(key: &KeyRecord, workspace_account: &str, ingest_token_set: bool) -> Result<(), Refusal> {
    if key.account.is_empty() || key.account != workspace_account {
        return Err(Refusal::OtherAccount);
    }
    if key.minted_open && ingest_token_set {
        return Err(Refusal::MadeBeforeToken);
    }
    Ok(())
}

/// the second half of [`authorize`], once the key's workspace is loaded: same environment, right scope
pub fn permit(key: &KeyRecord, scope: Scope, workspace_env: Environment) -> Result<(), Refusal> {
    if key.environment != workspace_env {
        return Err(Refusal::EnvironmentMismatch);
    }
    if !key.scopes.contains(&scope) {
        return Err(Refusal::MissingScope(scope));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(env: Environment, scopes: &[Scope]) -> KeyRecord {
        KeyRecord {
            id: "key_1".into(),
            org: OrgId::local(),
            workspace: WorkspaceId::new("ws_a"),
            name: "harness".into(),
            prefix: "pl_test_abcd".into(),
            environment: env,
            scopes: scopes.to_vec(),
            created_at: 1,
            last_used_at: None,
            revoked_at: None,
            account: "acct_a".into(),
            minted_open: false,
        }
    }

    #[test]
    fn key_format_round_trips_and_fills_43_characters() {
        for bytes in [[0u8; 32], [255u8; 32], [7u8; 32]] {
            let k = new_key(Environment::Test, &bytes);
            assert_eq!(k.len(), 8 + SECRET_LEN);
            assert_eq!(parse_key(&k), Some(Environment::Test));
            assert_eq!(shown_prefix(&k).len(), SHOWN_LEN);
        }
        // the largest 32-byte number still fits: 62^43 > 2^256
        assert!(!base62(&[255u8; 32]).starts_with('0'));
        assert_eq!(base62(&[0u8; 32]), "0".repeat(SECRET_LEN));
        assert_eq!(parse_key("pl_live_short"), None);
        assert_eq!(parse_key(&format!("pl_test_{}!", "a".repeat(42))), None);
        assert_eq!(parse_key(&format!("sk_test_{}", "a".repeat(43))), None);
    }

    #[test]
    fn hash_depends_on_pepper_and_key() {
        let k = new_key(Environment::Live, &[1u8; 32]);
        assert_eq!(key_hash(b"pepper-one", &k), key_hash(b"pepper-one", &k));
        assert_ne!(key_hash(b"pepper-one", &k), key_hash(b"pepper-two", &k));
        assert_ne!(key_hash(b"pepper-one", &k), key_hash(b"pepper-one", &new_key(Environment::Live, &[2u8; 32])));
        // rfc 4231 case 2, so this is real HMAC-SHA256 and not a plain hash
        assert_eq!(key_hash(b"Jefe", "what do ya want for nothing?"), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn authorize_refuses_in_a_fixed_order() {
        let ask = |scope, env, named| Ask { scope, workspace_env: env, named };
        let ok = key(Environment::Test, &Scope::HARNESS_DEFAULT);
        assert_eq!(authorize(Some(&ok), &ask(Scope::IngestWrite, Environment::Test, None)).unwrap().as_str(), "ws_a");
        assert_eq!(authorize(Some(&ok), &ask(Scope::IngestWrite, Environment::Test, Some("ws_a"))).unwrap().as_str(), "ws_a");
        assert_eq!(authorize(None, &ask(Scope::IngestWrite, Environment::Test, None)), Err(Refusal::UnknownKey));
        assert_eq!(authorize(Some(&ok), &ask(Scope::IngestWrite, Environment::Test, Some("ws_b"))), Err(Refusal::OtherWorkspace));
        assert_eq!(authorize(Some(&ok), &ask(Scope::IngestWrite, Environment::Live, None)), Err(Refusal::EnvironmentMismatch));
        assert_eq!(authorize(Some(&ok), &ask(Scope::Read, Environment::Test, None)), Err(Refusal::MissingScope(Scope::Read)));
        let revoked = KeyRecord { revoked_at: Some(2), ..ok.clone() };
        // revoked wins over everything else, a wrong workspace wins over environment and scope
        assert_eq!(authorize(Some(&revoked), &ask(Scope::Read, Environment::Live, Some("ws_b"))), Err(Refusal::Revoked));
        assert_eq!(authorize(Some(&ok), &ask(Scope::Read, Environment::Live, Some("ws_b"))), Err(Refusal::OtherWorkspace));
    }

    #[test]
    fn scopes_store_sorted_and_reject_unknown_words() {
        let t = scopes_text(&[Scope::Read, Scope::IngestWrite, Scope::Read]);
        assert_eq!(t, "ingest:write read");
        assert_eq!(parse_scopes(&t), Some(vec![Scope::IngestWrite, Scope::Read]));
        assert_eq!(parse_scopes("ingest:write admin"), None);
    }
}
