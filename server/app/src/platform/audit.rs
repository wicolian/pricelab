//! the audit log: one append-only row per write that matters (a flag change,
//! a price switch, a key, an export, a delete). each row stores the hash of the
//! row before it for the same tenant, so a removed or edited row breaks the chain
//! and [`verify`] finds where.
//!
//! this file is the pure part: the row, the actor, the hash and the check.
//! the stores (SQLite, Postgres) append rows and refuse update and delete.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// the tenant for server-wide events (a global flag), which belong to no workspace
pub const PLATFORM_TENANT: &str = "_platform";
/// the hash the first row of every tenant points back to
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// who did it
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    /// "session" (the browser's own workspace), "member", "key", "operator" (the server owner token), "system"
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    pub role: String,
}

impl Actor {
    pub fn new(kind: &str, id: &str, role: &str) -> Self {
        Self { kind: kind.into(), id: id.into(), role: role.into() }
    }
    /// the server owner, proved with PRICELAB_OWNER_TOKEN
    pub fn operator() -> Self {
        Self::new("operator", "owner_token", "owner")
    }
    /// a background job acting for one tenant
    pub fn system(job: &str) -> Self {
        Self::new("system", job, "system")
    }
}

/// what is written. the store adds the sequence, the previous hash and the hash
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub tenant: String,
    pub actor: Actor,
    /// dotted, past tense: "flag.changed", "switch.started", "key.created"
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    /// no secrets, no customer emails: ids, counts and before/after values only
    pub detail: Value,
}

/// a stored row
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub tenant: String,
    /// 1, 2, 3 ... per tenant
    pub seq: i64,
    pub at: i64,
    pub actor: Actor,
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    pub detail: Value,
    pub prev_hash: String,
    pub hash: String,
}

/// the bytes that are hashed: every field but the hash itself, in a fixed order.
/// serde_json writes struct fields in declaration order and object keys sorted
#[derive(Serialize)]
struct Hashed<'a> {
    id: &'a str,
    tenant: &'a str,
    seq: i64,
    at: i64,
    actor: &'a Actor,
    action: &'a str,
    target_type: &'a str,
    target_id: &'a str,
    detail: &'a Value,
    prev_hash: &'a str,
}

/// sha-256 over the previous hash and the row, hex
pub fn row_hash(e: &Entry) -> String {
    let body = Hashed {
        id: &e.id,
        tenant: &e.tenant,
        seq: e.seq,
        at: e.at,
        actor: &e.actor,
        action: &e.action,
        target_type: &e.target_type,
        target_id: &e.target_id,
        detail: &e.detail,
        prev_hash: &e.prev_hash,
    };
    // a struct of strings, numbers and a Value always serializes
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

/// the next row after `prev` (None for the tenant's first row)
pub fn next(ev: Event, prev: Option<(i64, String)>, at: i64) -> Entry {
    let (seq, prev_hash) = match prev {
        Some((seq, hash)) => (seq + 1, hash),
        None => (1, GENESIS.to_string()),
    };
    let mut e = Entry {
        id: format!("aud_{}", uuid::Uuid::new_v4().simple()),
        tenant: ev.tenant,
        seq,
        at,
        actor: ev.actor,
        action: ev.action,
        target_type: ev.target_type,
        target_id: ev.target_id,
        detail: ev.detail,
        prev_hash,
        hash: String::new(),
    };
    e.hash = row_hash(&e);
    e
}

/// where a tenant's chain is broken
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Break {
    pub seq: i64,
    pub reason: &'static str,
}

/// check rows of one tenant, in sequence order: no gap, each links to the one before, each hash is right
pub fn verify(rows: &[Entry]) -> Result<(), Break> {
    let mut prev = GENESIS.to_string();
    for (i, e) in rows.iter().enumerate() {
        let want = i as i64 + 1;
        if e.seq != want {
            return Err(Break { seq: want, reason: "a row is missing" });
        }
        if e.prev_hash != prev {
            return Err(Break { seq: e.seq, reason: "the row does not point to the row before it" });
        }
        if row_hash(e) != e.hash {
            return Err(Break { seq: e.seq, reason: "the row was changed after it was written" });
        }
        prev = e.hash.clone();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(n: i64) -> Event {
        Event {
            tenant: "ws_a".into(),
            actor: Actor::operator(),
            action: "flag.changed".into(),
            target_type: "flag".into(),
            target_id: "embed".into(),
            detail: json!({"n": n}),
        }
    }

    fn chain(n: i64) -> Vec<Entry> {
        let mut out: Vec<Entry> = vec![];
        for i in 0..n {
            let prev = out.last().map(|e| (e.seq, e.hash.clone()));
            out.push(next(ev(i), prev, 100 + i));
        }
        out
    }

    #[test]
    fn a_removed_or_edited_row_breaks_the_chain_where_it_happened() {
        let rows = chain(4);
        assert_eq!(verify(&rows), Ok(()));

        let mut gap = rows.clone();
        gap.remove(1);
        assert_eq!(verify(&gap).unwrap_err().seq, 2);

        let mut edited = rows.clone();
        edited[2].detail = json!({"n": 99});
        assert_eq!(verify(&edited).unwrap_err(), Break { seq: 3, reason: "the row was changed after it was written" });

        // rewriting a row and its hash still breaks the next row's link
        let mut forged = rows.clone();
        forged[1].detail = json!({"n": 7});
        forged[1].hash = row_hash(&forged[1]);
        assert_eq!(verify(&forged).unwrap_err().seq, 3);
    }
}
