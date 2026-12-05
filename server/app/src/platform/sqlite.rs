//! the governed tables on SQLite (accounts.db): audit log and feature flags.
//! this is the default store: self-hosted servers and the live demo use it.
//! the audit table refuses update and delete with triggers.

use super::audit::{self, Entry, Event};
use super::flags::Row;
use super::members::{Member, session_member_id};
use super::roles::Role;
use crate::db::Db;
use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, Transaction, params};

#[derive(Clone)]
pub struct SqliteGov {
    db: Db,
}

const AUDIT_COLS: &str = "id, tenant_id, seq, at, actor_type, actor_id, actor_role, action, target_type, target_id, detail, prev_hash, hash";

impl SqliteGov {
    pub fn open(db: Db) -> Result<Self> {
        db.conn().execute_batch(
            "create table if not exists audit_log(
               id text primary key, tenant_id text not null, seq integer not null, at integer not null,
               actor_type text not null, actor_id text not null, actor_role text not null,
               action text not null, target_type text not null, target_id text not null,
               detail text not null, prev_hash text not null, hash text not null,
               unique(tenant_id, seq));
             create trigger if not exists audit_log_no_update before update on audit_log
               begin select raise(abort, 'audit log is append only'); end;
             create trigger if not exists audit_log_no_delete before delete on audit_log
               begin select raise(abort, 'audit log is append only'); end;
             create table if not exists members(
               id text primary key, tenant_id text not null, kind text not null, role text not null,
               name text not null, token_prefix text, token_hash text unique,
               created_at integer not null, created_by text not null, revoked_at integer);
             create index if not exists members_tenant on members(tenant_id);
             create table if not exists feature_flags(
               scope text not null, flag text not null, enabled integer not null,
               updated_at integer not null, updated_by text not null,
               primary key(scope, flag));
             create table if not exists deletion_queue(
               tenant_id text primary key, requested_at integer not null, purge_after integer not null,
               cancelled_at integer, purged_at integer);",
        )?;
        Ok(Self { db })
    }

    fn append_in(tx: &Transaction, ev: Event, at: i64) -> Result<Entry> {
        let prev: Option<(i64, String)> = tx
            .query_row(
                "select seq, hash from audit_log where tenant_id = ?1 order by seq desc limit 1",
                params![ev.tenant],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let e = audit::next(ev, prev, at);
        tx.execute(
            &format!("insert into audit_log({AUDIT_COLS}) values (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)"),
            params![
                e.id, e.tenant, e.seq, e.at, e.actor.kind, e.actor.id, e.actor.role, e.action, e.target_type, e.target_id,
                serde_json::to_string(&e.detail)?, e.prev_hash, e.hash
            ],
        )?;
        Ok(e)
    }

    pub fn append(&self, ev: Event, at: i64) -> Result<Entry> {
        let mut conn = self.db.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let e = Self::append_in(&tx, ev, at)?;
        tx.commit()?;
        Ok(e)
    }

    /// a tenant's rows, oldest first
    pub fn audit(&self, tenant: &str) -> Result<Vec<Entry>> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(&format!("select {AUDIT_COLS} from audit_log where tenant_id = ?1 order by seq"))?;
        let rows = stmt.query_map(params![tenant], |r| {
            let detail: String = r.get(10)?;
            Ok(Entry {
                id: r.get(0)?,
                tenant: r.get(1)?,
                seq: r.get(2)?,
                at: r.get(3)?,
                actor: audit::Actor { kind: r.get(4)?, id: r.get(5)?, role: r.get(6)? },
                action: r.get(7)?,
                target_type: r.get(8)?,
                target_id: r.get(9)?,
                detail: serde_json::from_str(&detail).unwrap_or(serde_json::Value::Null),
                prev_hash: r.get(11)?,
                hash: r.get(12)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// the values set for this workspace and globally
    pub fn flag_rows(&self, workspace: Option<&str>) -> Result<Vec<Row>> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare("select scope, flag, enabled from feature_flags where scope = '*' or scope = ?1")?;
        let rows = stmt.query_map(params![workspace.unwrap_or("*")], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// set a value and write its audit row in one transaction: both or neither
    pub fn set_flag(&self, scope: &str, flag: &str, on: bool, ev: Event, at: i64) -> Result<Entry> {
        let mut conn = self.db.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "insert into feature_flags(scope, flag, enabled, updated_at, updated_by) values (?1, ?2, ?3, ?4, ?5)
             on conflict(scope, flag) do update set enabled = excluded.enabled, updated_at = excluded.updated_at,
               updated_by = excluded.updated_by",
            params![scope, flag, i64::from(on), at, format!("{}:{}", ev.actor.kind, ev.actor.id)],
        )?;
        let e = Self::append_in(&tx, ev, at).context("audit row for the flag change")?;
        tx.commit()?;
        Ok(e)
    }
}

fn member_row(r: &rusqlite::Row) -> rusqlite::Result<Member> {
    Ok(Member {
        id: r.get(0)?,
        workspace: r.get(1)?,
        kind: r.get(2)?,
        role: Role::parse(&r.get::<_, String>(3)?).unwrap_or(Role::Viewer),
        name: r.get(4)?,
        prefix: r.get(5)?,
        created_at: r.get(6)?,
        created_by: r.get(7)?,
        revoked_at: r.get(8)?,
    })
}

const MEMBER_COLS: &str = "id, tenant_id, kind, role, name, token_prefix, created_at, created_by, revoked_at";

impl SqliteGov {
    /// the session that uses a workspace is its owner: recorded once, then read like any member
    pub fn session_role(&self, workspace: &str, at: i64) -> Result<Role> {
        let conn = self.db.conn();
        conn.execute(
            "insert or ignore into members(id, tenant_id, kind, role, name, created_at, created_by)
             values (?1, ?2, 'session', 'owner', 'browser session', ?3, 'first use')",
            params![session_member_id(workspace), workspace, at],
        )?;
        let role: String = conn.query_row(
            "select role from members where id = ?1 and revoked_at is null",
            params![session_member_id(workspace)],
            |r| r.get(0),
        ).optional()?.unwrap_or_else(|| "viewer".into());
        Ok(Role::parse(&role).unwrap_or(Role::Viewer))
    }

    /// add an invited member and its audit row in one transaction
    pub fn add_member(&self, m: &Member, token_hash: &str, ev: Event, at: i64) -> Result<Entry> {
        let mut conn = self.db.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "insert into members(id, tenant_id, kind, role, name, token_prefix, token_hash, created_at, created_by)
             values (?1, ?2, 'member', ?3, ?4, ?5, ?6, ?7, ?8)",
            params![m.id, m.workspace, m.role.as_str(), m.name, m.prefix, token_hash, m.created_at, m.created_by],
        )?;
        let e = Self::append_in(&tx, ev, at)?;
        tx.commit()?;
        Ok(e)
    }

    pub fn find_member(&self, token_hash: &str) -> Result<Option<Member>> {
        let conn = self.db.conn();
        Ok(conn
            .query_row(&format!("select {MEMBER_COLS} from members where token_hash = ?1 and kind = 'member'"), params![token_hash], member_row)
            .optional()?)
    }

    pub fn members(&self, workspace: &str) -> Result<Vec<Member>> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(&format!("select {MEMBER_COLS} from members where tenant_id = ?1 order by created_at, id"))?;
        let rows = stmt.query_map(params![workspace], member_row)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// revoke a member of this workspace (never another workspace's), with its audit row
    pub fn revoke_member(&self, workspace: &str, id: &str, ev: Event, at: i64) -> Result<bool> {
        let mut conn = self.db.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "update members set revoked_at = ?3 where id = ?1 and tenant_id = ?2 and kind = 'member' and revoked_at is null",
            params![id, workspace, at],
        )?;
        if n > 0 {
            Self::append_in(&tx, ev, at)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn request_delete(&self, tenant: &str, at: i64, purge_after: i64, ev: Event) -> Result<Entry> {
        let mut conn = self.db.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "insert into deletion_queue(tenant_id, requested_at, purge_after) values (?1, ?2, ?3)
             on conflict(tenant_id) do update set requested_at = excluded.requested_at, purge_after = excluded.purge_after, cancelled_at = null
             where purged_at is null",
            params![tenant, at, purge_after],
        )?;
        let e = Self::append_in(&tx, ev, at)?;
        tx.commit()?;
        Ok(e)
    }

    pub fn cancel_delete(&self, tenant: &str, at: i64, ev: Event) -> Result<bool> {
        let mut conn = self.db.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "update deletion_queue set cancelled_at = ?2 where tenant_id = ?1 and cancelled_at is null and purged_at is null",
            params![tenant, at],
        )?;
        if n > 0 {
            Self::append_in(&tx, ev, at)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn deletion(&self, tenant: &str) -> Result<Option<super::Deletion>> {
        Ok(self
            .db
            .conn()
            .query_row(
                "select requested_at, purge_after, cancelled_at, purged_at from deletion_queue where tenant_id = ?1",
                params![tenant],
                |r| Ok(super::Deletion { requested_at: r.get(0)?, purge_after: r.get(1)?, cancelled_at: r.get(2)?, purged_at: r.get(3)? }),
            )
            .optional()?)
    }

    pub fn due_deletions(&self, now: i64) -> Result<Vec<String>> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare("select tenant_id from deletion_queue where purge_after <= ?1 and cancelled_at is null and purged_at is null order by purge_after")?;
        let rows = stmt.query_map(params![now], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }

    /// the governed rows of a tenant: members and its flags. the audit log stays
    pub fn purge(&self, tenant: &str, at: i64, ev: Event) -> Result<Entry> {
        let mut conn = self.db.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let claimed = tx.execute("update deletion_queue set purged_at = ?2 where tenant_id = ?1 and purged_at is null and cancelled_at is null", params![tenant, at])?;
        if claimed == 0 {
            anyhow::bail!("no pending delete for this workspace (cancelled or already purged)");
        }
        tx.execute("delete from members where tenant_id = ?1", params![tenant])?;
        tx.execute("delete from feature_flags where scope = ?1", params![tenant])?;
        let e = Self::append_in(&tx, ev, at)?;
        tx.commit()?;
        Ok(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::audit::Actor;

    #[test]
    fn an_audit_row_cannot_be_updated_or_deleted_and_the_chain_still_verifies() {
        let gov = SqliteGov::open(Db::open(":memory:").unwrap()).unwrap();
        let ev = |n: i64| Event {
            tenant: "ws_a".into(),
            actor: Actor::operator(),
            action: "test.done".into(),
            target_type: "test".into(),
            target_id: n.to_string(),
            detail: serde_json::json!({"n": n}),
        };
        gov.append(ev(1), 10).unwrap();
        gov.append(ev(2), 11).unwrap();
        let conn = gov.db.conn();
        let upd = conn.execute("update audit_log set detail = '{}' where seq = 1", []);
        assert!(upd.unwrap_err().to_string().contains("append only"));
        let del = conn.execute("delete from audit_log where seq = 2", []);
        assert!(del.unwrap_err().to_string().contains("append only"));
        drop(conn);
        let rows = gov.audit("ws_a").unwrap();
        assert_eq!(rows.len(), 2);
        assert!(crate::platform::audit::verify(&rows).is_ok());
    }
}
