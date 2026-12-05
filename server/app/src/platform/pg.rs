//! postgres (Neon) for the hosted product.
//!
//! - the server connects and runs `set role pricelab_app` on every new connection:
//!   that role is not the table owner and has no bypassrls, so row level security applies
//! - every query on tenant data runs inside [`Pg::tenant`]: a transaction that first runs
//!   `set_config('app.tenant_id', $1, true)`. there is no other way to get a transaction,
//!   so a background job without a tenant cannot read or write tenant rows (T4)
//! - migrations (`server/app/src/platform/migrations`, built into the binary) run as the owner, from ci or by hand
//!   (`pricelab migrate`), never from the serving app

use super::envelope::{Envelope, WrappedDek};
use super::audit::{self, Actor, Entry, Event};
use super::flags::Row;
use super::members::Member;
use super::roles::Role;
use anyhow::{Context, Result, bail};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{Postgres, Row as _, Transaction};
use std::str::FromStr;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("src/platform/migrations");

/// the role the server acts as
pub const APP_ROLE: &str = "pricelab_app";

/// the server's postgres (as the app role). unset: SQLite files, as before
pub const DATABASE_URL_ENV: &str = "PRICELAB_DATABASE_URL";
/// the owner's url, for `pricelab migrate` only. falls back to `PRICELAB_DATABASE_URL`
pub const MIGRATE_URL_ENV: &str = "PRICELAB_MIGRATE_URL";
/// pool size per server process
pub const POOL_ENV: &str = "PRICELAB_DATABASE_POOL";

pub fn database_url() -> Option<String> {
    std::env::var(DATABASE_URL_ENV).ok().map(|u| u.trim().to_string()).filter(|u| !u.is_empty())
}

pub fn pool_size() -> u32 {
    std::env::var(POOL_ENV).ok().and_then(|v| v.trim().parse().ok()).filter(|n| (1..=200).contains(n)).unwrap_or(10)
}

/// a tenant id that is never empty: the only key to a tenant transaction
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TenantId(String);

impl TenantId {
    pub fn new(id: &str) -> Result<Self> {
        let id = id.trim();
        if id.is_empty() || id.len() > 128 {
            bail!("a tenant id is 1 to 128 characters");
        }
        // a workspace id, `default`, `_server`, or `*` (global flags): never a path or a quote
        if id != crate::platform::flags::GLOBAL_KEY && !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            bail!("a tenant id is letters, digits, - and _ only");
        }
        Ok(Self(id.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub struct Pg {
    pool: PgPool,
}

fn options(url: &str) -> Result<PgConnectOptions> {
    // never put the url in an error: it carries the password
    PgConnectOptions::from_str(url).map_err(|_| anyhow::anyhow!("the postgres url does not parse (check PRICELAB_DATABASE_URL)"))
}

impl Pg {
    /// connect as the app role. max connections stay small: Neon's pooler does the fan-out
    pub async fn connect(url: &str, max: u32) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(max)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query(sqlx::AssertSqlSafe(format!("set role {APP_ROLE}"))).execute(&mut *conn).await?;
                    Ok(())
                })
            })
            .connect_with(options(url)?)
            .await
            .context("could not connect to postgres")?;
        Ok(Self { pool })
    }

    /// the app role reaches the schema the migrations make. a clear error when they have not run
    pub async fn check_schema(&self) -> Result<()> {
        // the newest migration's view: a database that missed it is refused here, not at the first read
        sqlx::query("select 1 from pricelab.kv, pricelab.audr_operations limit 0")
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|_| anyhow::anyhow!("the pricelab tables are missing on postgres or the app role cannot read them: run `pricelab migrate` with the owner's url in {MIGRATE_URL_ENV}"))
    }

    /// run every migration that has not run, as the role in `url` (the owner)
    pub async fn migrate(url: &str) -> Result<()> {
        let pool = PgPoolOptions::new().max_connections(1).connect_with(options(url)?).await.context("could not connect to postgres")?;
        MIGRATOR.run(&pool).await.context("migrations failed")?;
        pool.close().await;
        Ok(())
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// a transaction scoped to one tenant. row level security sees only this tenant's rows
    pub async fn tenant(&self, tenant: &TenantId) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant.as_str()).execute(&mut *tx).await?;
        Ok(tx)
    }

    pub async fn ping(&self) -> Result<()> {
        sqlx::query("select 1").execute(&self.pool).await?;
        Ok(())
    }
}

/// the governed tables on postgres
#[derive(Clone)]
pub struct PgGov {
    pub pg: Pg,
}

fn entry(r: &sqlx::postgres::PgRow) -> Result<Entry> {
    let detail: String = r.try_get("detail")?;
    Ok(Entry {
        id: r.try_get("id")?,
        tenant: r.try_get("tenant_id")?,
        seq: r.try_get("seq")?,
        at: r.try_get("at")?,
        actor: Actor { kind: r.try_get("actor_type")?, id: r.try_get("actor_id")?, role: r.try_get("actor_role")? },
        action: r.try_get("action")?,
        target_type: r.try_get("target_type")?,
        target_id: r.try_get("target_id")?,
        detail: serde_json::from_str(&detail).unwrap_or(serde_json::Value::Null),
        prev_hash: r.try_get("prev_hash")?,
        hash: r.try_get("hash")?,
    })
}

fn member(r: &sqlx::postgres::PgRow) -> Result<Member> {
    Ok(Member {
        id: r.try_get("id")?,
        workspace: r.try_get("tenant_id")?,
        kind: r.try_get("kind")?,
        role: Role::parse(&r.try_get::<String, _>("role")?).unwrap_or(Role::Viewer),
        name: r.try_get("name")?,
        prefix: r.try_get("token_prefix")?,
        created_at: r.try_get("created_at")?,
        created_by: r.try_get("created_by")?,
        revoked_at: r.try_get("revoked_at")?,
    })
}

/// append inside a tenant transaction. the tenant's rows are locked for the read of the last
/// hash (advisory lock per tenant), so two appends never get the same sequence number
pub async fn append_in(tx: &mut Transaction<'static, Postgres>, ev: Event, at: i64) -> Result<Entry> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('audit:' || $1, 0))").bind(&ev.tenant).execute(&mut **tx).await?;
    let prev = sqlx::query("select seq, hash from pricelab.audit_log where tenant_id = $1 order by seq desc limit 1")
        .bind(&ev.tenant)
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| -> Result<(i64, String)> { Ok((r.try_get(0)?, r.try_get(1)?)) })
        .transpose()?;
    let e = audit::next(ev, prev, at);
    sqlx::query(
        "insert into pricelab.audit_log(id, tenant_id, seq, at, actor_type, actor_id, actor_role, action, target_type, target_id, detail, prev_hash, hash)
         values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
    )
    .bind(&e.id)
    .bind(&e.tenant)
    .bind(e.seq)
    .bind(e.at)
    .bind(&e.actor.kind)
    .bind(&e.actor.id)
    .bind(&e.actor.role)
    .bind(&e.action)
    .bind(&e.target_type)
    .bind(&e.target_id)
    .bind(serde_json::to_string(&e.detail)?)
    .bind(&e.prev_hash)
    .bind(&e.hash)
    .execute(&mut **tx)
    .await?;
    Ok(e)
}

impl PgGov {
    pub async fn append(&self, ev: Event, at: i64) -> Result<Entry> {
        let mut tx = self.pg.tenant(&TenantId::new(&ev.tenant)?).await?;
        let e = append_in(&mut tx, ev, at).await?;
        tx.commit().await?;
        Ok(e)
    }

    pub async fn audit(&self, tenant: &str) -> Result<Vec<Entry>> {
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        let rows = sqlx::query("select * from pricelab.audit_log where tenant_id = $1 order by seq").bind(tenant).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.iter().map(entry).collect()
    }

    pub async fn flag_rows(&self, workspace: Option<&str>) -> Result<Vec<Row>> {
        let mut tx = self.pg.tenant(&TenantId::new(workspace.unwrap_or("*"))?).await?;
        let rows = sqlx::query("select tenant_id, flag, enabled from pricelab.feature_flags").fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.iter().map(|r| Ok((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?))).collect()
    }

    pub async fn set_flag(&self, scope: &str, flag: &str, on: bool, ev: Event, at: i64) -> Result<Entry> {
        // the flag row is written as its scope ('*' for global); its audit row under the event's tenant
        let mut tx = self.pg.tenant(&TenantId::new(scope)?).await?;
        sqlx::query(
            "insert into pricelab.feature_flags(tenant_id, flag, enabled, updated_at, updated_by) values ($1,$2,$3,$4,$5)
             on conflict (tenant_id, flag) do update set enabled = excluded.enabled, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        )
        .bind(scope)
        .bind(flag)
        .bind(on)
        .bind(at)
        .bind(format!("{}:{}", ev.actor.kind, ev.actor.id))
        .execute(&mut *tx)
        .await?;
        sqlx::query("select set_config('app.tenant_id', $1, true)").bind(&ev.tenant).execute(&mut *tx).await?;
        let e = append_in(&mut tx, ev, at).await?;
        tx.commit().await?;
        Ok(e)
    }

    pub async fn session_role(&self, workspace: &str, at: i64) -> Result<Role> {
        let mut tx = self.pg.tenant(&TenantId::new(workspace)?).await?;
        let id = super::members::session_member_id(workspace);
        sqlx::query(
            "insert into pricelab.members(id, tenant_id, kind, role, name, created_at, created_by)
             values ($1, $2, 'session', 'owner', 'browser session', $3, 'first use') on conflict (id) do nothing",
        )
        .bind(&id)
        .bind(workspace)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        let role: Option<String> = sqlx::query_scalar("select role from pricelab.members where id = $1 and revoked_at is null")
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(role.and_then(|r| Role::parse(&r)).unwrap_or(Role::Viewer))
    }

    pub async fn add_member(&self, m: &Member, token_hash: &str, ev: Event, at: i64) -> Result<Entry> {
        let mut tx = self.pg.tenant(&TenantId::new(&m.workspace)?).await?;
        sqlx::query(
            "insert into pricelab.members(id, tenant_id, kind, role, name, token_prefix, created_at, created_by)
             values ($1, $2, 'member', $3, $4, $5, $6, $7)",
        )
        .bind(&m.id)
        .bind(&m.workspace)
        .bind(m.role.as_str())
        .bind(&m.name)
        .bind(&m.prefix)
        .bind(m.created_at)
        .bind(&m.created_by)
        .execute(&mut *tx)
        .await?;
        sqlx::query("insert into pricelab.member_tokens(token_hash, member_id, tenant_id) values ($1, $2, $3)")
            .bind(token_hash)
            .bind(&m.id)
            .bind(&m.workspace)
            .execute(&mut *tx)
            .await?;
        let e = append_in(&mut tx, ev, at).await?;
        tx.commit().await?;
        Ok(e)
    }

    pub async fn find_member(&self, token_hash: &str) -> Result<Option<Member>> {
        let route: Option<(String, String)> = sqlx::query_as("select member_id, tenant_id from pricelab.member_tokens where token_hash = $1")
            .bind(token_hash)
            .fetch_optional(self.pg.pool())
            .await?;
        let Some((id, tenant)) = route else { return Ok(None) };
        let mut tx = self.pg.tenant(&TenantId::new(&tenant)?).await?;
        let row = sqlx::query("select * from pricelab.members where id = $1 and kind = 'member'").bind(&id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        row.as_ref().map(member).transpose()
    }

    pub async fn members(&self, workspace: &str) -> Result<Vec<Member>> {
        let mut tx = self.pg.tenant(&TenantId::new(workspace)?).await?;
        let rows = sqlx::query("select * from pricelab.members where tenant_id = $1 order by created_at, id").bind(workspace).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        rows.iter().map(member).collect()
    }

    pub async fn revoke_member(&self, workspace: &str, id: &str, ev: Event, at: i64) -> Result<bool> {
        let mut tx = self.pg.tenant(&TenantId::new(workspace)?).await?;
        let n = sqlx::query("update pricelab.members set revoked_at = $3 where id = $1 and tenant_id = $2 and kind = 'member' and revoked_at is null")
            .bind(id)
            .bind(workspace)
            .bind(at)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n > 0 {
            sqlx::query("delete from pricelab.member_tokens where member_id = $1 and tenant_id = $2").bind(id).bind(workspace).execute(&mut *tx).await?;
            append_in(&mut tx, ev, at).await?;
        }
        tx.commit().await?;
        Ok(n > 0)
    }

    /// the tenant's data key, made on first use. two servers racing make one key: the
    /// second insert does nothing and both read the stored one
    pub async fn dek(&self, env: &Envelope, tenant: &str, at: i64) -> Result<[u8; 32]> {
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        let (_, fresh) = env.new_dek(tenant)?;
        sqlx::query("insert into pricelab.tenant_keys(tenant_id, kek_id, wrapped_dek, created_at) values ($1, $2, $3, $4) on conflict (tenant_id) do nothing")
            .bind(tenant)
            .bind(&fresh.kek_id)
            .bind(&fresh.wrapped)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        let (kek_id, wrapped): (String, String) =
            sqlx::query_as("select kek_id, wrapped_dek from pricelab.tenant_keys where tenant_id = $1").bind(tenant).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        env.unwrap_dek(tenant, &WrappedDek { kek_id, wrapped })
    }

    pub async fn put_secret(&self, env: &Envelope, tenant: &str, kind: &str, plain: &str, at: i64) -> Result<()> {
        let dek = self.dek(env, tenant, at).await?;
        let sealed = Envelope::seal(&dek, tenant, kind, plain)?;
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        sqlx::query(
            "insert into pricelab.tenant_secrets(tenant_id, kind, sealed, updated_at) values ($1, $2, $3, $4)
             on conflict (tenant_id, kind) do update set sealed = excluded.sealed, updated_at = excluded.updated_at",
        )
        .bind(tenant)
        .bind(kind)
        .bind(&sealed)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// none when there is no such secret or no data key (a purged workspace)
    pub async fn get_secret(&self, env: &Envelope, tenant: &str, kind: &str) -> Result<Option<String>> {
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        let sealed: Option<String> = sqlx::query_scalar("select sealed from pricelab.tenant_secrets where tenant_id = $1 and kind = $2").bind(tenant).bind(kind).fetch_optional(&mut *tx).await?;
        let key: Option<(String, String)> = sqlx::query_as("select kek_id, wrapped_dek from pricelab.tenant_keys where tenant_id = $1").bind(tenant).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        let (Some(sealed), Some((kek_id, wrapped))) = (sealed, key) else { return Ok(None) };
        let dek = env.unwrap_dek(tenant, &WrappedDek { kek_id, wrapped })?;
        Envelope::open(&dek, tenant, kind, &sealed).map(Some)
    }

    pub async fn forget_secret(&self, tenant: &str, kind: &str) -> Result<()> {
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        sqlx::query("delete from pricelab.tenant_secrets where tenant_id = $1 and kind = $2").bind(tenant).bind(kind).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn request_delete(&self, tenant: &str, at: i64, purge_after: i64, ev: Event) -> Result<Entry> {
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        sqlx::query(
            "insert into pricelab.deletion_queue(tenant_id, requested_at, purge_after) values ($1, $2, $3)
             on conflict (tenant_id) do update set requested_at = excluded.requested_at, purge_after = excluded.purge_after, cancelled_at = null
             where pricelab.deletion_queue.purged_at is null",
        )
        .bind(tenant)
        .bind(at)
        .bind(purge_after)
        .execute(&mut *tx)
        .await?;
        let e = append_in(&mut tx, ev, at).await?;
        tx.commit().await?;
        Ok(e)
    }

    pub async fn cancel_delete(&self, tenant: &str, at: i64, ev: Event) -> Result<bool> {
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        let n = sqlx::query("update pricelab.deletion_queue set cancelled_at = $2 where tenant_id = $1 and cancelled_at is null and purged_at is null")
            .bind(tenant)
            .bind(at)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n > 0 {
            append_in(&mut tx, ev, at).await?;
        }
        tx.commit().await?;
        Ok(n > 0)
    }

    pub async fn deletion(&self, tenant: &str) -> Result<Option<super::Deletion>> {
        let r: Option<(i64, i64, Option<i64>, Option<i64>)> =
            sqlx::query_as("select requested_at, purge_after, cancelled_at, purged_at from pricelab.deletion_queue where tenant_id = $1").bind(tenant).fetch_optional(self.pg.pool()).await?;
        Ok(r.map(|(requested_at, purge_after, cancelled_at, purged_at)| super::Deletion { requested_at, purge_after, cancelled_at, purged_at }))
    }

    pub async fn due_deletions(&self, now: i64) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar("select tenant_id from pricelab.deletion_queue where purge_after <= $1 and cancelled_at is null and purged_at is null order by purge_after")
            .bind(now)
            .fetch_all(self.pg.pool())
            .await?)
    }

    /// hard delete: every row of the tenant's data, its keys, members, flags, secrets
    /// and its data key. the audit log stays (append only) and gets the purge row
    pub async fn purge(&self, tenant: &str, at: i64, ev: Event) -> Result<Entry> {
        let mut tx = self.pg.tenant(&TenantId::new(tenant)?).await?;
        // the row lock makes a second server wait, then find it done
        let claimed = sqlx::query("update pricelab.deletion_queue set purged_at = $2 where tenant_id = $1 and purged_at is null and cancelled_at is null")
            .bind(tenant)
            .bind(at)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if claimed == 0 {
            bail!("no pending delete for this workspace (cancelled, or purged by another server)");
        }
        for sql in [
            "delete from pricelab.kv where tenant_id = $1",
            "delete from pricelab.cost_events where tenant_id = $1",
            "delete from pricelab.audr_records where tenant_id = $1",
            "delete from pricelab.api_keys where tenant_id = $1",
            "delete from pricelab.api_key_routes where tenant_id = $1",
            "delete from pricelab.member_tokens where tenant_id = $1",
            "delete from pricelab.members where tenant_id = $1",
            "delete from pricelab.feature_flags where tenant_id = $1",
            "delete from pricelab.tenant_secrets where tenant_id = $1",
            "delete from pricelab.tenant_keys where tenant_id = $1",
        ] {
            sqlx::query(sql).bind(tenant).execute(&mut *tx).await?;
        }
        let e = append_in(&mut tx, ev, at).await?;
        tx.commit().await?;
        Ok(e)
    }
}

#[cfg(test)]
mod tenant_id_tests {
    use super::TenantId;

    /// a tenant id that came from a cookie or a header is never a path, a quote or a pattern
    #[test]
    fn a_tenant_id_is_a_plain_id() {
        for ok in ["default", "_server", "*", "t_0a1b", "6f1c2d3e-0000-4000-8000-123456789abc"] {
            assert!(TenantId::new(ok).is_ok(), "{ok}");
        }
        for bad in ["", "../../etc/passwd", "a/b", "a'b", "a b", "%", "**", "ws\\x", &"a".repeat(129)] {
            assert!(TenantId::new(bad).is_err(), "{bad}");
        }
    }
}
