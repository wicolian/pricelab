//! members of a workspace and their tokens. an invited member signs in with a
//! member token (`plm_` + 43 random characters), shown once. pricelab stores its
//! first 12 characters and its sha-256, so the token is never on disk.

use super::roles::Role;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const TOKEN_PREFIX: &str = "plm_";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Member {
    pub id: String,
    pub workspace: String,
    /// "session" (the browser that made the workspace, its owner) or "member" (invited, with a token)
    pub kind: String,
    pub role: Role,
    pub name: String,
    /// the token's first 12 characters, to tell tokens apart
    pub prefix: Option<String>,
    pub created_at: i64,
    pub created_by: String,
    pub revoked_at: Option<i64>,
}

/// the members-table id of a workspace's browser session
pub fn session_member_id(workspace: &str) -> String {
    format!("session:{workspace}")
}

pub fn looks_like_token(s: &str) -> bool {
    s.starts_with(TOKEN_PREFIX)
}

pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn shown_prefix(token: &str) -> String {
    token.chars().take(12).collect()
}

/// a new member token: 32 random bytes in base62
pub fn new_token() -> anyhow::Result<String> {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut bytes = [0u8; 43];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    // 248 = 4 * 62: drop bytes that would skew the alphabet
    let mut out = String::from(TOKEN_PREFIX);
    let mut pool = bytes.to_vec();
    while out.len() < TOKEN_PREFIX.len() + 43 {
        if pool.is_empty() {
            let mut more = [0u8; 32];
            getrandom::fill(&mut more).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
            pool.extend_from_slice(&more);
        }
        let b = pool.remove(0);
        if b < 248 {
            out.push(ALPHABET[(b % 62) as usize] as char);
        }
    }
    Ok(out)
}
