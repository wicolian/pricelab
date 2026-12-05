//! workspace api keys on postgres: the same answers as the SQLite table in keys.rs.
//! a key row lives under its workspace's tenant id (row level security). a bearer is found
//! through `pricelab.api_key_routes` by its public prefix; every candidate hash is checked
//! with a constant-time HMAC compare, as in keys.rs.

use crate::db_pg::block;
use crate::keys::{Environment, KeyRecord, OrgId, WorkspaceId, key_matches, parse_scopes, shown_prefix};
use crate::platform::pg::{Pg, TenantId};
use anyhow::Result;
use sqlx::Row;

const COLS: &str = "id, org_id, tenant_id, name, prefix, environment, scopes, created_at, last_used_at, revoked_at, account, minted_open";

fn record(r: &sqlx::postgres::PgRow) -> Result<Option<KeyRecord>> {
    let env: String = r.try_get(5)?;
    let scopes: String = r.try_get(6)?;
    let (Some(environment), Some(scopes)) = (Environment::parse(&env), parse_scopes(&scopes)) else {
        return Ok(None);
    };
    Ok(Some(KeyRecord {
        id: r.try_get(0)?,
        org: OrgId::new(r.try_get::<String, _>(1)?),
        workspace: WorkspaceId::new(r.try_get::<String, _>(2)?),
        name: r.try_get(3)?,
        prefix: r.try_get(4)?,
        environment,
        scopes,
        created_at: r.try_get(7)?,
        last_used_at: r.try_get(8)?,
        revoked_at: r.try_get(9)?,
        account: r.try_get(10)?,
        minted_open: r.try_get(11)?,
    }))
}

pub fn active_count(pg: &Pg, ws: &WorkspaceId) -> Result<i64> {
    block(async {
        let mut tx = pg.tenant(&TenantId::new(ws.as_str())?).await?;
        let n = sqlx::query_scalar("select count(*) from pricelab.api_keys where tenant_id = $1 and revoked_at is null").bind(ws.as_str()).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(n)
    })
}

pub fn insert(pg: &Pg, rec: &KeyRecord, hash: &str, scopes: &str) -> Result<()> {
    block(async {
        let t = rec.workspace.as_str();
        let mut tx = pg.tenant(&TenantId::new(t)?).await?;
        sqlx::query("insert into pricelab.api_key_routes(hash, tenant_id, prefix) values ($1, $2, $3)").bind(hash).bind(t).bind(&rec.prefix).execute(&mut *tx).await?;
        sqlx::query(
            "insert into pricelab.api_keys(tenant_id, id, org_id, name, prefix, hash, environment, scopes, created_at, account, minted_open)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(t)
        .bind(&rec.id)
        .bind(rec.org.as_str())
        .bind(&rec.name)
        .bind(&rec.prefix)
        .bind(hash)
        .bind(rec.environment.as_str())
        .bind(scopes)
        .bind(rec.created_at)
        .bind(&rec.account)
        .bind(rec.minted_open)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    })
}

/// the stored key this bearer is: the routes with its public prefix, each hash checked with a
/// constant-time compare (all of them, so the time taken does not say which matched), then the
/// row read inside its own tenant
pub fn find(pg: &Pg, pepper: &[u8], key: &str) -> Result<Option<KeyRecord>> {
    block(async {
        let routes: Vec<(String, String)> = sqlx::query_as("select hash, tenant_id from pricelab.api_key_routes where prefix = $1")
            .bind(shown_prefix(key))
            .fetch_all(pg.pool())
            .await?;
        let mut hit = None;
        for (hash, tenant) in routes {
            if key_matches(pepper, key, &hash) && hit.is_none() {
                hit = Some((hash, tenant));
            }
        }
        let Some((hash, tenant)) = hit else { return Ok(None) };
        let mut tx = pg.tenant(&TenantId::new(&tenant)?).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("select {COLS} from pricelab.api_keys where tenant_id = $1 and hash = $2")))
            .bind(&tenant)
            .bind(&hash)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(match row {
            Some(r) => record(&r)?,
            None => None,
        })
    })
}

pub fn list(pg: &Pg, ws: &WorkspaceId) -> Result<Vec<KeyRecord>> {
    block(async {
        let mut tx = pg.tenant(&TenantId::new(ws.as_str())?).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!("select {COLS} from pricelab.api_keys where tenant_id = $1 order by created_at desc, id")))
            .bind(ws.as_str())
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut out = vec![];
        for r in &rows {
            if let Some(k) = record(r)? {
                out.push(k);
            }
        }
        Ok(out)
    })
}

pub fn revoke(pg: &Pg, ws: &WorkspaceId, id: &str, now: i64) -> Result<bool> {
    block(async {
        let mut tx = pg.tenant(&TenantId::new(ws.as_str())?).await?;
        let n = sqlx::query("update pricelab.api_keys set revoked_at = coalesce(revoked_at, $3) where tenant_id = $2 and id = $1")
            .bind(id)
            .bind(ws.as_str())
            .bind(now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(n > 0)
    })
}

pub fn forget_workspace(pg: &Pg, ws: &WorkspaceId) -> Result<usize> {
    block(async {
        let mut tx = pg.tenant(&TenantId::new(ws.as_str())?).await?;
        sqlx::query("delete from pricelab.api_key_routes where tenant_id = $1").bind(ws.as_str()).execute(&mut *tx).await?;
        let n = sqlx::query("delete from pricelab.api_keys where tenant_id = $1").bind(ws.as_str()).execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        Ok(usize::try_from(n)?)
    })
}

pub fn touch(pg: &Pg, rec: &KeyRecord, now: i64) -> Result<()> {
    block(async {
        let mut tx = pg.tenant(&TenantId::new(rec.workspace.as_str())?).await?;
        sqlx::query("update pricelab.api_keys set last_used_at = $3 where tenant_id = $2 and id = $1")
            .bind(&rec.id)
            .bind(rec.workspace.as_str())
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    })
}
