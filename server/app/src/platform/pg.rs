//! postgres (Neon) for the hosted product.
//!
//! - the server connects and runs `set role pricelab_app` on every new connection:
//!   that role is not the table owner and has no bypassrls, so row level security applies
//! - every query on tenant data runs inside [`Pg::tenant`]: a transaction that first runs
//!   `set_config('app.tenant_id', $1, true)`. there is no other way to get a transaction,
//!   so a background job without a tenant cannot read or write tenant rows (T4)
//! - migrations (`server/migrations/postgres`) run as the owner, from ci or by hand
//!   (`pricelab migrate`), never from the serving app

use super::audit::{self, Actor, Entry, Event};
use super::flags::Row;
use super::members::Member;
use super::roles::Role;
use anyhow::{Context, Result, bail};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{Postgres, Row as _, Transaction};
use std::str::FromStr;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../migrations/postgres");

/// the role the server acts as
pub const APP_ROLE: &str = "pricelab_app";

/// a tenant id that is never empty: the only key to a tenant transaction
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TenantId(String);

impl TenantId {
    pub fn new(id: &str) -> Result<Self> {
        let id = id.trim();
        if id.is_empty() || id.len() > 128 {
            bail!("a tenant id is 1 to 128 characters");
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
                    sqlx::query("set role pricelab_app").execute(&mut *conn).await?;
                    Ok(())
                })
            })
            .connect_with(options(url)?)
            .await
            .context("could not connect to postgres")?;
        Ok(Self { pool })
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
}
