//! workspace api keys on disk. the rules (format, hash, scopes, who may do
//! what) are pricelab_core::tenancy; this file stores and finds keys.
//!
//! a key is stored as its first 12 characters and HMAC-SHA256(pepper, key).
//! it is found by that prefix and checked with a constant-time HMAC compare.
//! each key is bound to the Stripe account and environment its workspace ran
//! on when it was made, so a workspace id reused on another account is not
//! reachable with old keys.
//! the pepper comes from PRICELAB_KEY_PEPPER and is never stored. without it,
//! keys are off: creating one says how to turn them on, and every key is
//! refused. the server still starts, so no existing setup needs a new
//! variable, and the legacy PRICELAB_INGEST_TOKEN works as before.

use crate::db::Db;
use anyhow::{Result, bail};
pub use pricelab_core::tenancy::*;
use rusqlite::params;

pub const PEPPER_ENV: &str = "PRICELAB_KEY_PEPPER";
/// a pepper shorter than this is a typo or a placeholder, not a secret
pub const MIN_PEPPER: usize = 32;
/// active keys one workspace may hold, so a visitor cannot fill the disk
pub const MAX_KEYS_PER_WORKSPACE: i64 = 50;
/// last-used time is written at most this often per key
const TOUCH_EVERY_SECS: i64 = 60;

pub struct Keyring {
    db: Db,
    pepper: Option<Vec<u8>>,
}

impl Keyring {
    /// keys live in the server-level database (accounts.db), next to sessions
    pub fn open(db: Db, pepper: Option<String>) -> Result<Self> {
        let pepper = pepper.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        if let Some(p) = &pepper {
            if p.len() < MIN_PEPPER {
                bail!("{PEPPER_ENV} must be at least {MIN_PEPPER} characters (for example: openssl rand -base64 48)");
            }
        }
        if db.postgres().is_some() {
            // the tables come from the postgres migrations
            return Ok(Self { db, pepper: pepper.map(String::into_bytes) });
        }
        db.conn().execute_batch(
            "create table if not exists api_keys(
               id text primary key, org_id text not null, workspace_id text not null, name text not null,
               prefix text not null, hash text not null unique, environment text not null, scopes text not null,
               created_at integer not null, last_used_at integer, revoked_at integer,
               account text not null default '', minted_open integer not null default 0);
             create index if not exists api_keys_workspace on api_keys(workspace_id);
             create index if not exists api_keys_prefix on api_keys(prefix);",
        )?;
        // a table made before keys were bound to an account gets the columns. its rows have no
        // account, so they are refused (fail closed) and their owners make new keys
        {
            let conn = db.conn();
            let mut stmt = conn.prepare("select name from pragma_table_info('api_keys')")?;
            let cols: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            drop(stmt);
            if !cols.iter().any(|c| c == "account") {
                conn.execute_batch("alter table api_keys add column account text not null default ''")?;
            }
            if !cols.iter().any(|c| c == "minted_open") {
                conn.execute_batch("alter table api_keys add column minted_open integer not null default 0")?;
            }
        }
        Ok(Self { db, pepper: pepper.map(String::into_bytes) })
    }

    pub fn enabled(&self) -> bool {
        self.pepper.is_some()
    }

    /// a new key for a workspace, bound to the Stripe account and environment it runs on now.
    /// `open`: made with no login on a server with no ingest token. the full key is returned once
    /// and never stored
    #[allow(clippy::too_many_arguments)]
    pub fn create(&self, ws: &WorkspaceId, env: Environment, account: &str, open: bool, scopes: &[Scope], name: &str, now: i64) -> Result<(String, KeyRecord)> {
        let Some(pepper) = &self.pepper else { bail!("api keys are off: set {PEPPER_ENV}") };
        if account.is_empty() {
            bail!("this workspace has no Stripe account id, so a key cannot be bound to it");
        }
        let active: i64 = match self.db.postgres() {
            Some(p) => crate::keys_pg::active_count(&p.pg, ws)?,
            None => self.db.conn().query_row(
                "select count(*) from api_keys where workspace_id = ?1 and revoked_at is null",
                params![ws.as_str()],
                |r| r.get(0),
            )?,
        };
        if active >= MAX_KEYS_PER_WORKSPACE {
            bail!("this workspace already has {MAX_KEYS_PER_WORKSPACE} active keys: revoke one first");
        }
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("no randomness from the os: {e}"))?;
        let key = new_key(env, &random);
        let rec = KeyRecord {
            id: format!("key_{}", uuid::Uuid::new_v4().simple()),
            org: OrgId::local(),
            workspace: ws.clone(),
            name: name.to_string(),
            prefix: shown_prefix(&key).to_string(),
            environment: env,
            scopes: parse_scopes(&scopes_text(scopes)).unwrap_or_default(),
            created_at: now,
            last_used_at: None,
            revoked_at: None,
            account: account.to_string(),
            minted_open: open,
        };
        if let Some(p) = self.db.postgres() {
            crate::keys_pg::insert(&p.pg, &rec, &key_hash(pepper, &key), &scopes_text(&rec.scopes))?;
            return Ok((key, rec));
        }
        self.db.conn().execute(
            "insert into api_keys(id, org_id, workspace_id, name, prefix, hash, environment, scopes, created_at, account, minted_open)
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                rec.id, rec.org.as_str(), rec.workspace.as_str(), rec.name, rec.prefix,
                key_hash(pepper, &key), rec.environment.as_str(), scopes_text(&rec.scopes), rec.created_at,
                rec.account, rec.minted_open
            ],
        )?;
        Ok((key, rec))
    }

    /// the stored key this bearer is: rows with its public prefix, each checked with a
    /// constant-time HMAC compare. none when keys are off
    pub fn find(&self, key: &str) -> Result<Option<KeyRecord>> {
        let Some(pepper) = &self.pepper else { return Ok(None) };
        if let Some(p) = self.db.postgres() {
            return crate::keys_pg::find(&p.pg, pepper, key);
        }
        let conn = self.db.conn();
        let mut stmt = conn.prepare(&format!("select hash, {COLS} from api_keys where prefix = ?1"))?;
        let rows = stmt.query_map(params![shown_prefix(key)], |r| Ok((r.get::<_, String>(0)?, row_to_record_at(r, 1)?)))?;
        let mut hit = None;
        // every candidate is checked, so the time taken does not say which one matched
        for row in rows {
            let (hash, rec) = row?;
            if key_matches(pepper, key, &hash) && hit.is_none() {
                hit = rec;
            }
        }
        Ok(hit)
    }

    /// every key of a workspace, newest first, revoked ones included
    pub fn list(&self, ws: &WorkspaceId) -> Result<Vec<KeyRecord>> {
        if let Some(p) = self.db.postgres() {
            return crate::keys_pg::list(&p.pg, ws);
        }
        let conn = self.db.conn();
        let mut stmt = conn.prepare(&format!("select {COLS} from api_keys where workspace_id = ?1 order by created_at desc, id"))?;
        let rows = stmt.query_map(params![ws.as_str()], row_to_record)?;
        let mut out = vec![];
        for r in rows {
            if let Some(r) = r? {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// revoke a key of this workspace. false when the workspace has no such key
    pub fn revoke(&self, ws: &WorkspaceId, id: &str, now: i64) -> Result<bool> {
        if let Some(p) = self.db.postgres() {
            return crate::keys_pg::revoke(&p.pg, ws, id, now);
        }
        let n = self.db.conn().execute(
            "update api_keys set revoked_at = coalesce(revoked_at, ?3) where id = ?1 and workspace_id = ?2",
            params![id, ws.as_str(), now],
        )?;
        Ok(n > 0)
    }

    /// a workspace that is gone for good takes its keys with it
    pub fn forget_workspace(&self, ws: &WorkspaceId) -> Result<usize> {
        if let Some(p) = self.db.postgres() {
            return crate::keys_pg::forget_workspace(&p.pg, ws);
        }
        Ok(self.db.conn().execute("delete from api_keys where workspace_id = ?1", params![ws.as_str()])?)
    }

    /// note that a key was used, at most once a minute
    pub fn touch(&self, rec: &KeyRecord, now: i64) {
        if rec.last_used_at.is_some_and(|t| now - t < TOUCH_EVERY_SECS) {
            return;
        }
        let done = match self.db.postgres() {
            Some(p) => crate::keys_pg::touch(&p.pg, rec, now),
            None => self.db.conn().execute("update api_keys set last_used_at = ?2 where id = ?1", params![rec.id, now]).map(|_| ()).map_err(Into::into),
        };
        if let Err(e) = done {
            tracing::warn!(target: "pricelab::keys", key = %rec.prefix, "could not note key use: {e}");
        }
    }
}

const COLS: &str = "id, org_id, workspace_id, name, prefix, environment, scopes, created_at, last_used_at, revoked_at, account, minted_open";

fn row_to_record(r: &rusqlite::Row) -> rusqlite::Result<Option<KeyRecord>> {
    row_to_record_at(r, 0)
}

/// a row with an environment or scope this build does not know is skipped, never trusted.
/// `at`: the column COLS starts at
fn row_to_record_at(r: &rusqlite::Row, at: usize) -> rusqlite::Result<Option<KeyRecord>> {
    let env: String = r.get(at + 5)?;
    let scopes: String = r.get(at + 6)?;
    let (Some(environment), Some(scopes)) = (Environment::parse(&env), parse_scopes(&scopes)) else {
        return Ok(None);
    };
    Ok(Some(KeyRecord {
        id: r.get(at)?,
        org: OrgId::new(r.get::<_, String>(at + 1)?),
        workspace: WorkspaceId::new(r.get::<_, String>(at + 2)?),
        name: r.get(at + 3)?,
        prefix: r.get(at + 4)?,
        environment,
        scopes,
        created_at: r.get(at + 7)?,
        last_used_at: r.get(at + 8)?,
        revoked_at: r.get(at + 9)?,
        account: r.get(at + 10)?,
        minted_open: r.get(at + 11)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEPPER: &str = "a-test-pepper-that-is-long-enough-123";

    fn ring(dir: &std::path::Path, pepper: Option<&str>) -> Keyring {
        let db = Db::open(&dir.join("accounts.db").display().to_string()).unwrap();
        Keyring::open(db, pepper.map(str::to_string)).unwrap()
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("pricelab-keys-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_database_holds_the_prefix_and_hash_never_the_key() {
        let dir = tmp("disk");
        let r = ring(&dir, Some(PEPPER));
        let (key, rec) = r.create(&WorkspaceId::new("ws_a"), Environment::Test, "acct_a", false, &Scope::HARNESS_DEFAULT, "ci", 10).unwrap();
        assert_eq!(rec.prefix, &key[..SHOWN_LEN]);
        assert_eq!(r.find(&key).unwrap().map(|k| k.id), Some(rec.id.clone()));
        drop(r);
        let mut raw = Vec::new();
        for f in std::fs::read_dir(&dir).unwrap() {
            raw.extend(std::fs::read(f.unwrap().path()).unwrap());
        }
        let raw = String::from_utf8_lossy(&raw);
        assert!(raw.contains(&rec.prefix), "the prefix is stored");
        // what the row holds is the prefix and the HMAC, read back directly
        let db = Db::open(&dir.join("accounts.db").display().to_string()).unwrap();
        let (prefix, hash): (String, String) =
            db.conn().query_row("select prefix, hash from api_keys where id = ?1", params![rec.id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(prefix, &key[..SHOWN_LEN]);
        assert_eq!(hash, key_hash(PEPPER.as_bytes(), &key));
        // the key, and its secret part past the prefix, are in no file. (a check on the prefix plus
        // one character could match by chance when the stored hash starts with that character)
        assert!(!raw.contains(&key), "the full key is not stored");
        assert!(!raw.contains(&key[SHOWN_LEN..]), "the secret part of the key is not stored");
        drop(db);
        // the same database without the pepper cannot match any key
        let again = ring(&dir, None);
        assert!(again.find(&key).unwrap().is_none());
        let other = ring(&dir, Some("another-pepper-that-is-long-enough-456"));
        assert!(other.find(&key).unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_short_pepper_refuses_to_start_and_no_pepper_turns_keys_off() {
        let dir = tmp("pepper");
        let db = Db::open(&dir.join("accounts.db").display().to_string()).unwrap();
        assert!(Keyring::open(db.clone(), Some("short".into())).is_err());
        let off = Keyring::open(db, None).unwrap();
        assert!(!off.enabled());
        assert!(off.create(&WorkspaceId::new("ws_a"), Environment::Test, "acct_a", false, &[Scope::Read], "x", 1).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    /// T9: keys are found by their public prefix and told apart by the HMAC, so keys that share
    /// a prefix each find their own record and a stranger with the same prefix finds none
    #[test]
    fn keys_that_share_a_prefix_each_find_their_own_record() {
        let dir = tmp("prefix");
        let r = ring(&dir, Some(PEPPER));
        let (key, rec) = r.create(&WorkspaceId::new("ws_a"), Environment::Test, "acct_a", false, &[Scope::Read], "x", 1).unwrap();
        // a second key with the same 12 shown characters, stored as create stores it
        let twin = format!("{}{}", &key[..SHOWN_LEN], "Q".repeat(key.len() - SHOWN_LEN));
        r.db.conn()
            .execute(
                "insert into api_keys(id, org_id, workspace_id, name, prefix, hash, environment, scopes, created_at, account)
                 values ('key_twin', 'local', 'ws_b', 'twin', ?1, ?2, 'test', 'read', 0, 'acct_b')",
                params![rec.prefix, key_hash(PEPPER.as_bytes(), &twin)],
            )
            .unwrap();
        assert_eq!(r.find(&key).unwrap().map(|k| (k.id, k.workspace)), Some((rec.id.clone(), WorkspaceId::new("ws_a"))));
        assert_eq!(r.find(&twin).unwrap().map(|k| (k.id, k.workspace)), Some(("key_twin".to_string(), WorkspaceId::new("ws_b"))));
        let stranger = format!("{}{}", &key[..SHOWN_LEN], "R".repeat(key.len() - SHOWN_LEN));
        assert!(r.find(&stranger).unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn revoke_only_reaches_keys_of_the_same_workspace() {
        let dir = tmp("revoke");
        let r = ring(&dir, Some(PEPPER));
        let (key, rec) = r.create(&WorkspaceId::new("ws_a"), Environment::Test, "acct_a", false, &[Scope::Read], "x", 1).unwrap();
        assert!(!r.revoke(&WorkspaceId::new("ws_b"), &rec.id, 2).unwrap());
        assert!(r.find(&key).unwrap().unwrap().revoked_at.is_none());
        assert!(r.revoke(&WorkspaceId::new("ws_a"), &rec.id, 3).unwrap());
        assert_eq!(r.find(&key).unwrap().unwrap().revoked_at, Some(3));
        std::fs::remove_dir_all(dir).ok();
    }
}
