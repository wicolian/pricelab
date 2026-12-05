//! workspace api keys on disk. the rules (format, hash, scopes, who may do
//! what) are pricelab_core::tenancy; this file stores and finds keys.
//!
//! a key is stored as its first 12 characters and HMAC-SHA256(pepper, key).
//! the pepper comes from PRICELAB_KEY_PEPPER and is never stored. without it,
//! keys are off: creating one says how to turn them on, and every key is
//! refused. the server still starts, so no existing setup needs a new
//! variable, and the legacy PRICELAB_INGEST_TOKEN works as before.

use crate::db::Db;
use anyhow::{Result, bail};
pub use pricelab_core::tenancy::*;
use rusqlite::{OptionalExtension, params};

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
        db.conn().execute_batch(
            "create table if not exists api_keys(
               id text primary key, org_id text not null, workspace_id text not null, name text not null,
               prefix text not null, hash text not null unique, environment text not null, scopes text not null,
               created_at integer not null, last_used_at integer, revoked_at integer);
             create index if not exists api_keys_workspace on api_keys(workspace_id);",
        )?;
        Ok(Self { db, pepper: pepper.map(String::into_bytes) })
    }

    pub fn enabled(&self) -> bool {
        self.pepper.is_some()
    }

    /// a new key for a workspace. the full key is returned once and never stored
    pub fn create(&self, ws: &WorkspaceId, env: Environment, scopes: &[Scope], name: &str, now: i64) -> Result<(String, KeyRecord)> {
        let Some(pepper) = &self.pepper else { bail!("api keys are off: set {PEPPER_ENV}") };
        let active: i64 = self.db.conn().query_row(
            "select count(*) from api_keys where workspace_id = ?1 and revoked_at is null",
            params![ws.as_str()],
            |r| r.get(0),
        )?;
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
        };
        self.db.conn().execute(
            "insert into api_keys(id, org_id, workspace_id, name, prefix, hash, environment, scopes, created_at)
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                rec.id, rec.org.as_str(), rec.workspace.as_str(), rec.name, rec.prefix,
                key_hash(pepper, &key), rec.environment.as_str(), scopes_text(&rec.scopes), rec.created_at
            ],
        )?;
        Ok((key, rec))
    }

    /// the stored key this bearer is, by its hash. none when keys are off
    pub fn find(&self, key: &str) -> Result<Option<KeyRecord>> {
        let Some(pepper) = &self.pepper else { return Ok(None) };
        let hash = key_hash(pepper, key);
        let conn = self.db.conn();
        let row = conn
            .query_row(&format!("select {COLS} from api_keys where hash = ?1"), params![hash], row_to_record)
            .optional()?;
        Ok(row.flatten())
    }

    /// every key of a workspace, newest first, revoked ones included
    pub fn list(&self, ws: &WorkspaceId) -> Result<Vec<KeyRecord>> {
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
        let n = self.db.conn().execute(
            "update api_keys set revoked_at = coalesce(revoked_at, ?3) where id = ?1 and workspace_id = ?2",
            params![id, ws.as_str(), now],
        )?;
        Ok(n > 0)
    }

    /// a workspace that is gone for good takes its keys with it
    pub fn forget_workspace(&self, ws: &WorkspaceId) -> Result<usize> {
        Ok(self.db.conn().execute("delete from api_keys where workspace_id = ?1", params![ws.as_str()])?)
    }

    /// note that a key was used, at most once a minute
    pub fn touch(&self, rec: &KeyRecord, now: i64) {
        if rec.last_used_at.is_some_and(|t| now - t < TOUCH_EVERY_SECS) {
            return;
        }
        if let Err(e) = self.db.conn().execute("update api_keys set last_used_at = ?2 where id = ?1", params![rec.id, now]) {
            tracing::warn!(target: "pricelab::keys", key = %rec.prefix, "could not note key use: {e}");
        }
    }
}

const COLS: &str = "id, org_id, workspace_id, name, prefix, environment, scopes, created_at, last_used_at, revoked_at";

/// a row with an environment or scope this build does not know is skipped, never trusted
fn row_to_record(r: &rusqlite::Row) -> rusqlite::Result<Option<KeyRecord>> {
    let env: String = r.get(5)?;
    let scopes: String = r.get(6)?;
    let (Some(environment), Some(scopes)) = (Environment::parse(&env), parse_scopes(&scopes)) else {
        return Ok(None);
    };
    Ok(Some(KeyRecord {
        id: r.get(0)?,
        org: OrgId::new(r.get::<_, String>(1)?),
        workspace: WorkspaceId::new(r.get::<_, String>(2)?),
        name: r.get(3)?,
        prefix: r.get(4)?,
        environment,
        scopes,
        created_at: r.get(7)?,
        last_used_at: r.get(8)?,
        revoked_at: r.get(9)?,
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
        let (key, rec) = r.create(&WorkspaceId::new("ws_a"), Environment::Test, &Scope::HARNESS_DEFAULT, "ci", 10).unwrap();
        assert_eq!(rec.prefix, &key[..SHOWN_LEN]);
        assert_eq!(r.find(&key).unwrap().map(|k| k.id), Some(rec.id.clone()));
        drop(r);
        let mut raw = Vec::new();
        for f in std::fs::read_dir(&dir).unwrap() {
            raw.extend(std::fs::read(f.unwrap().path()).unwrap());
        }
        let raw = String::from_utf8_lossy(&raw);
        assert!(raw.contains(&rec.prefix), "the prefix is stored");
        assert!(!raw.contains(&key[..SHOWN_LEN + 1]), "nothing past the prefix is stored");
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
        assert!(off.create(&WorkspaceId::new("ws_a"), Environment::Test, &[Scope::Read], "x", 1).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn revoke_only_reaches_keys_of_the_same_workspace() {
        let dir = tmp("revoke");
        let r = ring(&dir, Some(PEPPER));
        let (key, rec) = r.create(&WorkspaceId::new("ws_a"), Environment::Test, &[Scope::Read], "x", 1).unwrap();
        assert!(!r.revoke(&WorkspaceId::new("ws_b"), &rec.id, 2).unwrap());
        assert!(r.find(&key).unwrap().unwrap().revoked_at.is_none());
        assert!(r.revoke(&WorkspaceId::new("ws_a"), &rec.id, 3).unwrap());
        assert_eq!(r.find(&key).unwrap().unwrap().revoked_at, Some(3));
        std::fs::remove_dir_all(dir).ok();
    }
}
