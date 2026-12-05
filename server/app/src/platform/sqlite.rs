//! the governed tables on SQLite (accounts.db): audit log and feature flags.
//! this is the default store: self-hosted servers and the live demo use it.
//! the audit table refuses update and delete with triggers.

use super::audit::{self, Entry, Event};
use super::flags::Row;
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
             create table if not exists feature_flags(
               scope text not null, flag text not null, enabled integer not null,
               updated_at integer not null, updated_by text not null,
               primary key(scope, flag));",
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
            params![scope, flag, on as i64, at, format!("{}:{}", ev.actor.kind, ev.actor.id)],
        )?;
        let e = Self::append_in(&tx, ev, at).context("audit row for the flag change")?;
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
