//! reset the public demo: undo what pricelab changed in the demo's stripe sandbox, drop the
//! startup cache, and build it again. only the owner can start it, with the token in
//! PRICELAB_OWNER_TOKEN. with no token set the routes answer 404, as if they did not exist.
//! the seeded customers, subscriptions, test clocks and usage are left as they are: they are
//! the clean state.

use crate::stripe::{s, Form, Stripe};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

/// the shortest owner token the server takes; a shorter one leaves reset off
pub const MIN_TOKEN: usize = 24;

/// cache keys the demo builds at start up. anything else in the store is kept
pub const CACHE: [&str; 13] = [
    "snapshot",
    "analysis",
    "alarms",
    "sources_report",
    "pricing_context",
    "finance_notes",
    "proposals",
    "replay",
    "switch_run",
    "moved",
    "fx_rates",
    "mcp_used_at",
    "mcp_used_tool",
];

/// a token from the env as its fingerprint; a short one leaves reset off
fn parse(raw: Option<String>) -> Option<[u8; 32]> {
    let t = raw?.trim().to_string();
    if t.len() < MIN_TOKEN {
        if !t.is_empty() {
            tracing::warn!("PRICELAB_OWNER_TOKEN is shorter than {MIN_TOKEN} characters, so reset demo is off");
        }
        return None;
    }
    Some(Sha256::digest(t.as_bytes()).into())
}

fn token() -> Option<&'static [u8; 32]> {
    static T: OnceLock<Option<[u8; 32]>> = OnceLock::new();
    T.get_or_init(|| parse(std::env::var("PRICELAB_OWNER_TOKEN").ok())).as_ref()
}

/// reset is on when the server has an owner token
pub fn enabled() -> bool {
    token().is_some()
}

/// compares fingerprints in constant time, so the answer time says nothing about the token
fn same(want: &[u8; 32], given: &str) -> bool {
    let got: [u8; 32] = Sha256::digest(given.trim().as_bytes()).into();
    want.iter().zip(got.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

pub fn check(given: &str) -> bool {
    token().is_some_and(|want| same(want, given))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Last {
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// "running", "done" or "error"
    pub status: String,
    /// what was undone in the sandbox, in words
    pub undone: Vec<String>,
    pub error: Option<String>,
}

/// undo what pricelab made in the sandbox after the seed: switch schedules, transition credits,
/// first-bill twins and the products and prices of a switch. each kind is found by the
/// metadata or name pricelab gave it, so nothing the seed made is touched
pub async fn undo_sandbox(st: &Stripe, meter_prefix: &str) -> Result<Vec<String>> {
    let st = st.why("Reset demo: undo pricelab changes in the sandbox");
    let mut out = vec![];

    // schedules a switch put on customers: release them, so each keeps its seeded price
    let mut released = 0;
    for sc in st.list_all("/v1/subscription_schedules", &Form::new()).await? {
        let open = matches!(sc["status"].as_str(), Some("not_started") | Some("active"));
        let ours = sc["phases"].as_array().is_some_and(|p| p.iter().any(|ph| ph["metadata"]["pricelab_run"].is_string()));
        if open && ours {
            st.post(&format!("/v1/subscription_schedules/{}/release", s(&sc["id"])), &Form::new()).await?;
            released += 1;
        }
    }
    if released > 0 {
        out.push(format!("Released {released} switch schedule{}", plural(released)));
    }

    // transition credits that capped a first bill
    let mut voided = 0;
    for g in st.list_all("/v1/billing/credit_grants", &Form::new()).await? {
        if g["metadata"]["pricelab_role"].as_str() == Some("ramp") && g["voided_at"].is_null() {
            st.post(&format!("/v1/billing/credit_grants/{}/void", s(&g["id"])), &Form::new()).await?;
            voided += 1;
        }
    }
    if voided > 0 {
        out.push(format!("Voided {voided} transition credit{}", plural(voided)));
    }

    // first-bill twins live on their own test clock: deleting the clock removes the twin
    let mut clocks = 0;
    for c in st.list_all("/v1/test_helpers/test_clocks", &Form::new()).await? {
        if c["name"].as_str().is_some_and(|n| n.starts_with("pricelab first bill")) {
            st.delete(&format!("/v1/test_helpers/test_clocks/{}", s(&c["id"]))).await?;
            clocks += 1;
        }
    }
    if clocks > 0 {
        out.push(format!("Deleted {clocks} first-bill twin{}", plural(clocks)));
    }

    // products and prices a switch created
    let mut archived = 0;
    for p in st.list_all("/v1/products", &Form::new().set("active", "true")).await? {
        if !p["metadata"]["pricelab_run"].is_string() {
            continue;
        }
        let id = s(&p["id"]);
        for pr in st.list_all("/v1/prices", &Form::new().set("product", &id).set("active", "true")).await? {
            st.post(&format!("/v1/prices/{}", s(&pr["id"])), &Form::new().set("active", "false")).await?;
        }
        st.post(&format!("/v1/products/{id}"), &Form::new().set("active", "false")).await?;
        archived += 1;
    }
    if archived > 0 {
        out.push(format!("Archived {archived} switch product{} and their prices", plural(archived)));
    }

    // the credits meter a switch adds when a model sells credits; the seed has none
    let credits = format!("{meter_prefix}credits");
    for m in st.list_all("/v1/billing/meters", &Form::new().set("status", "active")).await? {
        if m["event_name"].as_str() == Some(credits.as_str()) {
            st.post(&format!("/v1/billing/meters/{}/deactivate", s(&m["id"])), &Form::new()).await?;
            out.push(format!("Turned off meter {credits}"));
        }
    }

    if out.is_empty() {
        out.push("Nothing to undo in the sandbox".into());
    }
    Ok(out)
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_owner_token_opens_reset() {
        let t = "owner-token-for-tests-0123456789";
        let want = parse(Some(t.into())).unwrap();
        assert!(same(&want, t));
        assert!(same(&want, &format!(" {t}\n")));
        assert!(!same(&want, "owner-token-for-tests-012345678"));
        assert!(!same(&want, ""));
        // a short or missing token leaves reset off
        assert!(parse(Some("short".into())).is_none());
        assert!(parse(None).is_none());
    }
}
