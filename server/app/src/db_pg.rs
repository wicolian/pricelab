//! the workspace store on postgres: the same methods and the same answers as the
//! SQLite file in `db.rs`, one tenant per `Db`. every call runs in a tenant
//! transaction (row level security) and also filters by `tenant_id` in the query.
//!
//! `Db` is called from sync code all over the server, so these calls block the
//! calling worker thread (tokio `block_in_place`) while the query runs. that needs
//! the multi-thread runtime, which `main` uses. moving the call sites to async is a
//! follow-up; the answers do not change.

use crate::platform::pg::{Pg, TenantId};
use anyhow::{Result, bail};
use pricelab_core::cost::{AudrStored, CostEvent, CostRow};
use sqlx::Row;

/// a workspace's rows for an export: (kv, cost events, audr records)
pub type ExportRows = (Vec<(String, String)>, Vec<CostEvent>, Vec<serde_json::Value>);

#[derive(Clone)]
pub struct PgDb {
    pub pg: Pg,
    pub tenant: TenantId,
}

/// run a postgres future from sync code
pub fn block<T>(f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| h.block_on(f)),
        Ok(_) => bail!("the postgres store needs tokio's multi-thread runtime"),
        Err(_) => bail!("the postgres store needs a tokio runtime"),
    }
}

/// the same query as `Db::costs_with_policy`, in postgres words (strpos, jsonb, bigint sums).
/// $4 is the json list of the cost collectors whose provider totals count
const COSTS_WITH_POLICY: &str = "with collectors as (select jsonb_array_elements_text($4::text::jsonb) as id),
 audr as (
   select * from pricelab.audr_operations where tenant_id = $3 and ts >= $1 and ts < $2
 ), existing as (
   select e.*, substr(e.id, 1, 4) = 'src:' as source,
          substr(substr(e.id, 5), 1, greatest(strpos(substr(e.id, 5), ':') - 1, 0)) as billing_source
   from pricelab.cost_events e where e.tenant_id = $3 and e.ts >= $1 and e.ts < $2
     and (substr(e.id, 1, 4) <> 'src:' or not exists (
       select 1 from pricelab.cost_events a where a.tenant_id = $3 and a.customer = e.customer and substr(a.id, 1, 4) <> 'src:'
         and a.ts >= $1 and a.ts < $2 and a.ts / 86400 = e.ts / 86400))
 ), costs as (
   select e.customer, e.feature, e.model,
          case when not e.source or e.billing_source in (select id from collectors)
               then e.cost_micros else 0 end as cost_micros,
          case when not e.source or not exists (
            select 1 from audr a where a.customer = e.customer and a.billing_source = e.billing_source
              and a.ts / 86400 = e.ts / 86400 and a.model = e.model and a.tokens is not null)
          then e.input_tokens + e.output_tokens else 0 end as tokens,
          case when not e.source or not exists (
            select 1 from audr a where a.customer = e.customer and a.billing_source = e.billing_source
              and a.ts / 86400 = e.ts / 86400)
          then 1 else 0 end as events
     from existing e
   union all
   select customer, feature, model,
          case when billing_source in (select id from collectors)
               then 0 else coalesce(cost_micros, 0) end,
          coalesce(tokens, 0), 1
     from audr
 )
 select customer, feature, model, sum(cost_micros)::bigint, sum(tokens)::bigint, sum(events)::bigint
 from costs group by customer, feature, model
 having sum(cost_micros) <> 0 or sum(tokens) <> 0 or sum(events) <> 0";

fn event(r: &sqlx::postgres::PgRow) -> std::result::Result<CostEvent, sqlx::Error> {
    Ok(CostEvent {
        id: r.try_get(0)?,
        customer: r.try_get(1)?,
        feature: r.try_get(2)?,
        model: r.try_get(3)?,
        input_tokens: r.try_get(4)?,
        output_tokens: r.try_get(5)?,
        cost_micros: r.try_get(6)?,
        ts: r.try_get(7)?,
    })
}

async fn insert_event(tx: &mut sqlx::Transaction<'static, sqlx::Postgres>, t: &str, e: &CostEvent, replace: bool) -> Result<u64> {
    let sql = if replace {
        "insert into pricelab.cost_events(tenant_id,id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts)
         values ($1,$2,$3,$4,$5,$6,$7,$8,$9)
         on conflict (tenant_id, id) do update set customer = excluded.customer, feature = excluded.feature, model = excluded.model,
           input_tokens = excluded.input_tokens, output_tokens = excluded.output_tokens, cost_micros = excluded.cost_micros, ts = excluded.ts"
    } else {
        "insert into pricelab.cost_events(tenant_id,id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts)
         values ($1,$2,$3,$4,$5,$6,$7,$8,$9) on conflict do nothing"
    };
    Ok(sqlx::query(sql)
        .bind(t)
        .bind(&e.id)
        .bind(&e.customer)
        .bind(&e.feature)
        .bind(&e.model)
        .bind(e.input_tokens)
        .bind(e.output_tokens)
        .bind(e.cost_micros)
        .bind(e.ts)
        .execute(&mut **tx)
        .await?
        .rows_affected())
}

impl PgDb {
    fn t(&self) -> &str {
        self.tenant.as_str()
    }

    pub fn insert_costs(&self, events: &[CostEvent]) -> Result<usize> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let mut n = 0;
            for e in events {
                n += usize::try_from(insert_event(&mut tx, self.t(), e, false).await?)?;
            }
            tx.commit().await?;
            Ok(n)
        })
    }

    /// `collectors`: the json list of cost collectors whose provider totals count
    pub fn costs_with_policy(&self, from: i64, to: i64, collectors: &str) -> Result<Vec<CostRow>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let rows = sqlx::query(COSTS_WITH_POLICY).bind(from).bind(to).bind(self.t()).bind(collectors).fetch_all(&mut *tx).await?;
            tx.commit().await?;
            Ok(rows
                .iter()
                .map(|r| -> std::result::Result<CostRow, sqlx::Error> {
                    Ok(CostRow {
                        customer: r.try_get(0)?,
                        feature: r.try_get(1)?,
                        model: r.try_get(2)?,
                        cost_micros: r.try_get(3)?,
                        tokens: r.try_get(4)?,
                        events: r.try_get(5)?,
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    pub fn costs_raw(&self, from: i64) -> Result<Vec<CostEvent>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let rows = sqlx::query(
                "select id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts from pricelab.cost_events where tenant_id = $2 and ts >= $1
                 union all
                 select id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts from pricelab.audr_cost_events where tenant_id = $2 and ts >= $1",
            )
            .bind(from)
            .bind(self.t())
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(rows.iter().map(event).collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    pub fn replace_source_costs(&self, provider: &str, from: i64, to: i64, events: &[CostEvent]) -> Result<usize> {
        let prefix = format!("src:{provider}:");
        if let Some(bad) = events.iter().find(|e| !e.id.starts_with(&prefix)) {
            bail!("source event {} does not belong to {provider}", bad.id);
        }
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            sqlx::query("delete from pricelab.cost_events where tenant_id = $5 and substr(id, 1, $1) = $2 and ts >= $3 and ts < $4")
                .bind(i32::try_from(prefix.len())?)
                .bind(&prefix)
                .bind(from)
                .bind(to)
                .bind(self.t())
                .execute(&mut *tx)
                .await?;
            let mut n = 0;
            for e in events {
                n += usize::try_from(insert_event(&mut tx, self.t(), e, true).await?)?;
            }
            tx.commit().await?;
            Ok(n)
        })
    }

    fn scalar(&self, sql: &'static str) -> Result<i64> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let n: i64 = sqlx::query_scalar(sql).bind(self.t()).fetch_one(&mut *tx).await?;
            tx.commit().await?;
            Ok(n)
        })
    }

    pub fn app_cost_count(&self) -> Result<i64> {
        self.scalar(
            "select (select count(*) from pricelab.cost_events where tenant_id = $1 and substr(id, 1, 4) <> 'src:') +
                    (select count(*) from pricelab.audr_cost_events where tenant_id = $1)",
        )
    }

    pub fn cost_count(&self) -> Result<i64> {
        self.scalar("select (select count(*) from pricelab.cost_events where tenant_id = $1) + (select count(*) from pricelab.audr_cost_events where tenant_id = $1)")
    }

    pub fn audr_task_rows(&self, customer: Option<&str>, runs: &[(&str, &str)], from: i64, to: i64) -> Result<Vec<crate::ontology::TaskRow>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let mut out = vec![];
            let take = |rows: Vec<sqlx::postgres::PgRow>, out: &mut Vec<_>| -> Result<()> {
                for r in rows {
                    out.push((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?, r.try_get(3)?));
                }
                Ok(())
            };
            if runs.is_empty() {
                let rows = sqlx::query("select customer, run_id, outcome, model from pricelab.audr_live_records where tenant_id = $4 and customer = $1 and ts >= $2 and ts < $3")
                    .bind(customer.unwrap_or(""))
                    .bind(from)
                    .bind(to)
                    .bind(self.t())
                    .fetch_all(&mut *tx)
                    .await?;
                take(rows, &mut out)?;
            } else {
                for (c, run) in runs {
                    let rows = sqlx::query("select customer, run_id, outcome, model from pricelab.audr_live_records where tenant_id = $3 and customer = $1 and run_id = $2")
                        .bind(c)
                        .bind(run)
                        .bind(self.t())
                        .fetch_all(&mut *tx)
                        .await?;
                    take(rows, &mut out)?;
                }
            }
            tx.commit().await?;
            Ok(out)
        })
    }

    pub fn audr_run_outcomes(&self) -> Result<(i64, i64)> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let r = sqlx::query(
                "select count(*), coalesce(sum(has_outcome), 0)::bigint from (
                   select max(case when outcome is not null then 1 else 0 end) as has_outcome
                   from pricelab.audr_live_records where tenant_id = $1 group by customer, run_id
                 ) x",
            )
            .bind(self.t())
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok((r.try_get(0)?, r.try_get(1)?))
        })
    }

    pub fn clear_costs(&self) -> Result<()> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            sqlx::query("delete from pricelab.cost_events where tenant_id = $1").bind(self.t()).execute(&mut *tx).await?;
            sqlx::query("delete from pricelab.audr_records where tenant_id = $1").bind(self.t()).execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(())
        })
    }

    pub fn ingest_audr(&self, recs: &[crate::audr::AudrRec]) -> Result<std::result::Result<AudrStored, String>> {
        block(async {
            let t = self.t();
            let mut tx = self.pg.tenant(&self.tenant).await?;
            // one writer per tenant at a time, like the sqlite file's single writer
            sqlx::query("select pg_advisory_xact_lock(hashtextextended('audr:' || $1, 0))").bind(t).execute(&mut *tx).await?;
            let mut out = AudrStored::default();
            for r in recs {
                let seen: bool = sqlx::query_scalar("select exists (select 1 from pricelab.audr_records where tenant_id = $2 and record_id = $1)")
                    .bind(&r.record_id)
                    .bind(t)
                    .fetch_one(&mut *tx)
                    .await?;
                if seen {
                    out.duplicates += 1;
                    continue;
                }
                let confirmed = if let Some(old) = &r.corrects {
                    let parent = sqlx::query("select component, customer, confirmed from pricelab.audr_records where tenant_id = $2 and record_id = $1")
                        .bind(old)
                        .bind(t)
                        .fetch_optional(&mut *tx)
                        .await?;
                    match parent {
                        Some(p) => {
                            let (component, customer, confirmed): (String, String, bool) = (p.try_get(0)?, p.try_get(1)?, p.try_get(2)?);
                            if component != r.component || customer != r.customer {
                                return Ok(Err("corrects must refer to a record from the same customer and emitter component".into()));
                            }
                            confirmed
                        }
                        None => false,
                    }
                } else {
                    true
                };
                sqlx::query(
                    "insert into pricelab.audr_records(tenant_id,record_id,corrects,component,merge_key,run_id,outcome,customer,feature,model,provider,input_tokens,output_tokens,cost_micros,ts,confirmed,token_counts_reported)
                     values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)",
                )
                .bind(t)
                .bind(&r.record_id)
                .bind(&r.corrects)
                .bind(&r.component)
                .bind(&r.merge_key)
                .bind(&r.run_id)
                .bind(&r.outcome)
                .bind(&r.customer)
                .bind(&r.feature)
                .bind(&r.model)
                .bind(&r.billing_source)
                .bind(r.input_tokens)
                .bind(r.output_tokens)
                .bind(r.cost_micros)
                .bind(r.ts)
                .bind(confirmed)
                .bind(r.token_counts_reported)
                .execute(&mut *tx)
                .await?;
                if confirmed {
                    sqlx::query(
                        "with recursive ready(id) as (
                           select $1::text union all
                           select c.record_id from ready join pricelab.audr_records c on c.corrects = ready.id
                           where c.tenant_id = $4 and not c.confirmed and c.customer = $2 and c.component = $3
                         )
                         update pricelab.audr_records set confirmed = true
                         where tenant_id = $4 and record_id in (select id from ready where id <> $1)",
                    )
                    .bind(&r.record_id)
                    .bind(&r.customer)
                    .bind(&r.component)
                    .bind(t)
                    .execute(&mut *tx)
                    .await?;
                }
                out.stored += 1;
                if r.cost_micros.is_none() {
                    out.unpriced.push(r.record_id.clone());
                }
            }
            tx.commit().await?;
            Ok(Ok(out))
        })
    }

    /// (value json of `published`, value json of `draft`), read and then written in one transaction
    pub fn promote_raw<E>(
        &self,
        published: &str,
        draft: &str,
        update: impl FnOnce(Option<String>, Option<String>) -> Result<std::result::Result<String, E>>,
    ) -> Result<std::result::Result<String, E>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let read = async |tx: &mut sqlx::Transaction<'static, sqlx::Postgres>, key: &str| -> Result<Option<String>> {
                Ok(sqlx::query_scalar("select value from pricelab.kv where tenant_id = $2 and key = $1 for update")
                    .bind(key)
                    .bind(self.t())
                    .fetch_optional(&mut **tx)
                    .await?)
            };
            let p = read(&mut tx, published).await?;
            let d = read(&mut tx, draft).await?;
            let value = match update(p, d)? {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            };
            put_in(&mut tx, self.t(), published, &value).await?;
            sqlx::query("delete from pricelab.kv where tenant_id = $2 and key = $1").bind(draft).bind(self.t()).execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(Ok(value))
        })
    }

    pub fn put_raw(&self, key: &str, json: &str) -> Result<()> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            put_in(&mut tx, self.t(), key, json).await?;
            tx.commit().await?;
            Ok(())
        })
    }

    /// write one key and delete another in one transaction: both land or neither does
    pub fn put_and_del_raw(&self, put_key: &str, json: &str, del_key: &str) -> Result<()> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            put_in(&mut tx, self.t(), put_key, json).await?;
            sqlx::query("delete from pricelab.kv where tenant_id = $2 and key = $1").bind(del_key).bind(self.t()).execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(())
        })
    }

    /// a compare-and-set across servers: the row is read locked (`for update`), and `json` is
    /// written only when `still` accepts what is stored, in the same transaction
    pub fn put_if_raw(&self, key: &str, still: impl FnOnce(Option<&str>) -> bool, json: &str) -> Result<bool> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let now: Option<String> = sqlx::query_scalar("select value from pricelab.kv where tenant_id = $2 and key = $1 for update").bind(key).bind(self.t()).fetch_optional(&mut *tx).await?;
            if !still(now.as_deref()) {
                tx.rollback().await?;
                return Ok(false);
            }
            put_in(&mut tx, self.t(), key, json).await?;
            tx.commit().await?;
            Ok(true)
        })
    }

    /// the stored values of `keys` (missing keys are left out), in one read
    pub fn get_many_raw(&self, keys: &[&str]) -> Result<Vec<(String, String)>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let rows = sqlx::query("select key, value from pricelab.kv where tenant_id = $2 and key = any($1)")
                .bind(keys)
                .bind(self.t())
                .fetch_all(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(rows.iter().map(|r| Ok((r.try_get(0)?, r.try_get(1)?))).collect::<std::result::Result<Vec<_>, sqlx::Error>>()?)
        })
    }

    /// write `puts` and delete `dels` in one transaction: all land or none do
    pub fn write_many_raw(&self, puts: &[(&str, String)], dels: &[&str]) -> Result<()> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            for (key, json) in puts {
                put_in(&mut tx, self.t(), key, json).await?;
            }
            if !dels.is_empty() {
                sqlx::query("delete from pricelab.kv where tenant_id = $2 and key = any($1)").bind(dels).bind(self.t()).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    }

    pub fn write_csv_margin(&self, puts: &[(&str, String)], expected: Option<&str>) -> Result<bool> {
        if let Some(expected) = expected {
            return block(async {
                let mut tx = self.pg.tenant(&self.tenant).await?;
                let data: Option<String> = sqlx::query_scalar(
                    "select value from pricelab.kv where tenant_id = $1 and key = $2 for update",
                ).bind(self.t()).bind(crate::csv_billing::STORE).fetch_optional(&mut *tx).await?;
                if !crate::csv_billing::matches_revision(data.as_deref(), expected)? {
                    tx.rollback().await?;
                    return Ok(false);
                }
                for (key, value) in puts {
                    put_in(&mut tx, self.t(), key, value).await?;
                }
                tx.commit().await?;
                Ok(true)
            });
        }
        self.write_many_raw(puts, &[])?;
        Ok(true)
    }

    /// every billing source seen: in per operation records, and in provider totals split onto
    /// customers (`src:<source>:...` ids). same query as `Db::cost_sources`
    pub fn cost_source_names(&self) -> Result<Vec<String>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let names: Vec<String> = sqlx::query_scalar(
                "select distinct billing_source from pricelab.audr_operations where tenant_id = $1
                 union
                 select substr(substr(id, 5), 1, greatest(strpos(substr(id, 5), ':') - 1, 0))
                   from pricelab.cost_events where tenant_id = $1 and substr(id, 1, 4) = 'src:'",
            )
            .bind(self.t())
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(names)
        })
    }

    /// per operation records added up per customer, feature, model and utc day (the levers).
    /// same query as the sqlite `RunStore`, ordered byte wise like sqlite
    pub fn runs_between(&self, from: i64, to: i64) -> Result<Vec<pricelab_core::levers::RunRow>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let rows = sqlx::query(
                "select customer, feature, model, ts / 86400 * 86400 as day, count(*), sum(cost_micros)::bigint
                 from pricelab.audr_cost_events where tenant_id = $3 and ts >= $1 and ts < $2
                 group by customer, feature, model, ts / 86400 * 86400
                 order by customer collate \"C\", feature collate \"C\", model collate \"C\", day",
            )
            .bind(from)
            .bind(to)
            .bind(self.t())
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(rows
                .iter()
                .map(|r| -> std::result::Result<_, sqlx::Error> {
                    Ok(pricelab_core::levers::RunRow {
                        customer: r.try_get(0)?,
                        feature: r.try_get(1)?,
                        model: r.try_get(2)?,
                        day: r.try_get(3)?,
                        runs: r.try_get(4)?,
                        cost_micros: r.try_get(5)?,
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    /// cost rows in [from, to) that a provider total was split onto customers by usage
    pub fn split_cost_count(&self, from: i64, to: i64) -> Result<i64> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let n: i64 = sqlx::query_scalar(
                "select count(*) from pricelab.cost_events where tenant_id = $3 and substr(id, 1, 4) = 'src:' and ts >= $1 and ts < $2",
            )
            .bind(from)
            .bind(to)
            .bind(self.t())
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(n)
        })
    }

    pub fn get_raw(&self, key: &str) -> Result<Option<String>> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let v = sqlx::query_scalar("select value from pricelab.kv where tenant_id = $2 and key = $1").bind(key).bind(self.t()).fetch_optional(&mut *tx).await?;
            tx.commit().await?;
            Ok(v)
        })
    }

    pub fn del(&self, key: &str) -> Result<()> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            sqlx::query("delete from pricelab.kv where tenant_id = $2 and key = $1").bind(key).bind(self.t()).execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(())
        })
    }

    /// every row this workspace holds, for an export: (kv, cost events, audr records)
    pub fn export_rows(&self) -> Result<ExportRows> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            let kv: Vec<(String, String)> = sqlx::query_as("select key, value from pricelab.kv where tenant_id = $1 order by key").bind(self.t()).fetch_all(&mut *tx).await?;
            let costs = sqlx::query("select id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts from pricelab.cost_events where tenant_id = $1 order by ts, id")
                .bind(self.t())
                .fetch_all(&mut *tx)
                .await?;
            let audr = sqlx::query(
                "select json_build_object('record_id', record_id, 'corrects', corrects, 'component', component, 'run_id', run_id, 'outcome', outcome,
                   'customer', customer, 'feature', feature, 'model', model, 'provider', provider, 'input_tokens', input_tokens,
                   'output_tokens', output_tokens, 'cost_micros', cost_micros, 'ts', ts, 'confirmed', confirmed)::text
                 from pricelab.audr_records where tenant_id = $1 order by ts, record_id",
            )
            .bind(self.t())
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            let costs = costs.iter().map(event).collect::<std::result::Result<Vec<_>, _>>()?;
            let audr = audr.iter().map(|r| -> Result<serde_json::Value> { Ok(serde_json::from_str(&r.try_get::<String, _>(0)?)?) }).collect::<Result<Vec<_>>>()?;
            Ok((kv, costs, audr))
        })
    }

    /// delete every row of this workspace's data (not its audit log)
    pub fn purge(&self) -> Result<()> {
        block(async {
            let mut tx = self.pg.tenant(&self.tenant).await?;
            for sql in [
                "delete from pricelab.kv where tenant_id = $1",
                "delete from pricelab.cost_events where tenant_id = $1",
                "delete from pricelab.audr_records where tenant_id = $1",
            ] {
                sqlx::query(sql).bind(self.t()).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    }
}

async fn put_in(tx: &mut sqlx::Transaction<'static, sqlx::Postgres>, t: &str, key: &str, json: &str) -> Result<()> {
    sqlx::query(
        "insert into pricelab.kv(tenant_id, key, value, updated) values ($1, $2, $3, $4)
         on conflict (tenant_id, key) do update set value = excluded.value, updated = excluded.updated",
    )
    .bind(t)
    .bind(key)
    .bind(json)
    .bind(chrono::Utc::now().timestamp())
    .execute(&mut **tx)
    .await?;
    Ok(())
}
