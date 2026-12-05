//! local state: ai cost events (stripe has no idea what a token costs you)
//! and a small key/value store for cached snapshots, proposals and runs.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// the SQLite connection (the default), and the postgres store when the server runs on one.
/// with postgres set, every method below goes to postgres and the SQLite handle is an
/// unused in-memory database
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>, Option<crate::db_pg::PgDb>);

pub use pricelab_core::cost::{AudrStored, CostEvent, CostRow};
use pricelab_core::cost::CostStore;

pub use pricelab_core::cost::SpendFeed;

#[derive(Default)]
pub struct SpendPolicy {
    pub collectors: BTreeSet<String>,
    pub imported_collectors: BTreeSet<String>,
    /// the [from, to) spans each one-time import covered. outside them AUDR stays the feed
    pub imported_windows: BTreeMap<String, Vec<(i64, i64)>>,
    pub audr: BTreeSet<String>,
}

impl SpendPolicy {
    fn collector_feeds(&self) -> impl Iterator<Item = &String> {
        self.collectors.union(&self.imported_collectors).filter(|source| !self.audr.contains(*source))
    }

    /// (source, from, to) where the collector is the feed; no bounds means every day.
    /// an import saved before spans were kept has no span and keeps every day
    fn collector_spans(&self) -> Vec<(&String, Option<i64>, Option<i64>)> {
        let mut out = vec![];
        for source in self.collector_feeds() {
            match self.imported_windows.get(source) {
                Some(spans) if !self.collectors.contains(source) && !spans.is_empty() => {
                    out.extend(spans.iter().map(|&(from, to)| (source, Some(from), Some(to))));
                }
                _ => out.push((source, None, None)),
            }
        }
        out
    }

    /// a connected one-time import becomes the feed for the days it covered. returns true on a change
    pub fn record_import(&mut self, source: &str, from: i64, to: i64) -> bool {
        let fresh = self.imported_collectors.insert(source.to_string());
        let spans = self.imported_windows.entry(source.to_string()).or_default();
        if fresh {
            spans.clear();
        }
        let before = spans.clone();
        spans.push((from, to));
        spans.sort_unstable();
        let mut merged: Vec<(i64, i64)> = vec![];
        for (from, to) in spans.drain(..) {
            match merged.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => merged.push((from, to)),
            }
        }
        *spans = merged;
        fresh || *spans != before
    }

    pub fn remove_imports(&mut self, sources: &BTreeSet<String>) {
        self.imported_collectors.retain(|id| !sources.contains(id));
        self.imported_windows.retain(|id, _| !sources.contains(id));
    }
}

impl Db {
    pub fn open(path: &str) -> Result<Self> {
        if let Some(dir) = std::path::Path::new(path).parent() {
            std::fs::create_dir_all(dir).ok();
        }
        let mut conn = Connection::open(path)?;
        conn.execute_batch(
            "pragma journal_mode=wal;
             create table if not exists cost_events(
               id text primary key, customer text not null, feature text not null, model text not null,
               input_tokens integer not null default 0, output_tokens integer not null default 0,
               cost_micros integer not null, ts integer not null);
             create index if not exists cost_events_cust_ts on cost_events(customer, ts);
             create table if not exists audr_records(
               record_id text primary key, corrects text, component text not null, merge_key text not null,
               run_id text not null, outcome text, customer text not null, feature text not null, model text not null,
               provider text not null, input_tokens integer not null, output_tokens integer not null, cost_micros integer,
               ts integer not null, confirmed integer not null);
             create index if not exists audr_records_key on audr_records(customer, merge_key);
             create index if not exists audr_records_corrects on audr_records(corrects);
             create index if not exists audr_records_run on audr_records(customer, run_id);
             create view if not exists audr_live_records as
               select r.* from audr_records r where r.confirmed = 1
                 and not exists (select 1 from audr_records c where c.corrects = r.record_id and c.confirmed = 1);
             create view if not exists audr_cost_events as
               select 'src:audr:' || length(customer) || ':' || customer || ':' || merge_key as id,
                      customer, feature, model, provider, input_tokens, output_tokens, cost_micros, ts
               from (
                 select r.*, row_number() over (
                   partition by customer, merge_key
                   order by case component when 'provider' then 0 when 'router' then 1 else 2 end, ts desc, record_id desc
                 ) as choice
                 from audr_live_records r where cost_micros is not null
               ) where choice = 1 and (cost_micros > 0 or input_tokens > 0 or output_tokens > 0);
             create table if not exists kv(key text primary key, value text not null, updated integer not null);",
        )?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let has_usage_column: bool = tx.query_row(
            "select exists (select 1 from pragma_table_info('audr_records') where name = 'token_counts_reported')",
            [], |row| row.get(0),
        )?;
        if !has_usage_column {
            tx.execute_batch("alter table audr_records add column token_counts_reported integer;
                              drop view if exists audr_operations;")?;
        }
        tx.execute_batch(
            "create view if not exists audr_operations as
               select customer, feature, model,
                      case when has_router or provider = '' then observed_source else provider end as billing_source,
                      tokens, cost_micros, ts
               from (
                 select r.*,
                   first_value(component = 'router' and provider <> '') over source as has_router,
                   first_value(provider) over source as observed_source,
                   first_value(case when has_token_counts then input_tokens + output_tokens end) over (
                     partition by customer, merge_key
                     order by has_token_counts desc, (input_tokens > 0 or output_tokens > 0) desc,
                              case component when 'provider' then 0 when 'router' then 1 else 2 end,
                              ts desc, record_id desc
                   ) as tokens,
                   row_number() over (
                     partition by customer, merge_key
                     order by cost_micros is null,
                              case component when 'provider' then 0 when 'router' then 1 else 2 end,
                              ts desc, record_id desc
                   ) as choice
                 from (
                   select *, coalesce(token_counts_reported, input_tokens > 0 or output_tokens > 0) as has_token_counts
                   from audr_live_records
                 ) r
                 window source as (
                   partition by customer, merge_key
                   order by (component = 'router' and provider <> '') desc, (provider = ''), ts desc, record_id desc
                 )
               ) where choice = 1;",
        )?;
        tx.commit()?;
        Ok(Self(Arc::new(Mutex::new(conn)), None))
    }

    /// one workspace's (tenant's) data on postgres
    pub fn pg(pg: crate::platform::pg::Pg, tenant: &str) -> Result<Self> {
        let tenant = crate::platform::pg::TenantId::new(tenant)?;
        Ok(Self(Arc::new(Mutex::new(Connection::open_in_memory()?)), Some(crate::db_pg::PgDb { pg, tenant })))
    }

    /// the postgres store behind this handle, if any
    pub fn postgres(&self) -> Option<&crate::db_pg::PgDb> {
        self.1.as_ref()
    }

    pub fn insert_costs(&self, events: &[CostEvent]) -> Result<usize> {
        if let Some(p) = &self.1 {
            return p.insert_costs(events);
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        let mut n = 0;
        {
            let mut stmt = tx.prepare(
                "insert or ignore into cost_events(id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts)
                 values (?1,?2,?3,?4,?5,?6,?7,?8)",
            )?;
            for e in events {
                n += stmt.execute(params![
                    e.id, e.customer, e.feature, e.model, e.input_tokens, e.output_tokens, e.cost_micros, e.ts
                ])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn spend_policy(&self) -> Result<SpendPolicy> {
        let mut policy = SpendPolicy::default();
        let mut take = |key: &str, value: &str| -> Result<()> {
            match key {
                "active_cost_collectors" => policy.collectors = serde_json::from_str(value)?,
                "imported_cost_collectors" => policy.imported_collectors = serde_json::from_str(value)?,
                "imported_cost_windows" => policy.imported_windows = serde_json::from_str(value)?,
                _ => policy.audr = serde_json::from_str(value)?,
            }
            Ok(())
        };
        if let Some(p) = &self.1 {
            for (key, value) in p.get_many_raw(&["active_cost_collectors", "imported_cost_collectors", "imported_cost_windows", "audr_spend_sources"])? {
                take(&key, &value)?;
            }
            return Ok(policy);
        }
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare("select key, value from kv where key in ('active_cost_collectors', 'imported_cost_collectors', 'imported_cost_windows', 'audr_spend_sources')")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            take(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?)?;
        }
        Ok(policy)
    }

    /// Include stored and configured sources even when they have no current AUDR rows.
    pub fn cost_sources(&self, policy: &SpendPolicy) -> Result<BTreeMap<String, SpendFeed>> {
        let names = if let Some(p) = &self.1 {
            p.cost_source_names()?
        } else {
            let conn = self.0.lock().unwrap();
            let mut stmt = conn.prepare(
                "select distinct billing_source from audr_operations
                 union
                 select substr(substr(id, 5), 1, instr(substr(id, 5), ':') - 1)
                   from cost_events where id glob 'src:*'",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut sources = BTreeMap::new();
        for source in names {
            if !source.is_empty() {
                sources.insert(source, SpendFeed::Audr);
            }
        }
        sources.extend(policy.audr.iter().map(|source| (source.clone(), SpendFeed::Audr)));
        sources.extend(policy.collector_feeds().map(|source| (source.clone(), SpendFeed::Collector)));
        Ok(sources)
    }

    /// Spend follows the workspace's selection across the whole range. Keep the
    /// legacy app-cost precedence and prefer observed AUDR usage when present.
    #[cfg(test)]
    pub fn costs_between(&self, from: i64, to: i64) -> Result<Vec<CostRow>> {
        self.costs_with_policy(from, to, &self.spend_policy()?)
    }

    pub fn costs_with_policy(&self, from: i64, to: i64, policy: &SpendPolicy) -> Result<Vec<CostRow>> {
        let collectors = serde_json::to_string(&policy.collector_spans())?;
        if let Some(p) = &self.1 {
            return p.costs_with_policy(from, to, &collectors);
        }
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare(
            "with collectors as (
               select json_extract(value, '$[0]') as id, json_extract(value, '$[1]') as from_ts,
                      json_extract(value, '$[2]') as to_ts
               from json_each(?3)
             ),
             audr as (
               select * from audr_operations where ts >= ?1 and ts < ?2
             ), existing as (
               select e.*, substr(id, 1, 4) = 'src:' as source,
                      substr(substr(id, 5), 1, instr(substr(id, 5), ':') - 1) as billing_source
               from cost_events e where ts >= ?1 and ts < ?2
                 and (substr(e.id, 1, 4) != 'src:' or not exists (
                   select 1 from cost_events a where a.customer = e.customer and substr(a.id, 1, 4) != 'src:'
                     and a.ts >= ?1 and a.ts < ?2 and a.ts / 86400 = e.ts / 86400))
             ), costs as (
               select e.customer, e.feature, e.model,
                      case when not e.source or exists (
                        select 1 from collectors c where c.id = e.billing_source
                          and (c.from_ts is null or e.ts >= c.from_ts) and (c.to_ts is null or e.ts < c.to_ts))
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
                      case when exists (
                        select 1 from collectors c where c.id = audr.billing_source
                          and (c.from_ts is null or audr.ts >= c.from_ts) and (c.to_ts is null or audr.ts < c.to_ts))
                      then 0 else coalesce(cost_micros, 0) end,
                      coalesce(tokens, 0), 1
                 from audr
             )
             select customer, feature, model, sum(cost_micros), sum(tokens), sum(events)
             from costs group by customer, feature, model
             having sum(cost_micros) <> 0 or sum(tokens) <> 0 or sum(events) <> 0",
        )?;
        let rows = stmt
            .query_map(params![from, to, collectors], |r| {
                Ok(CostRow {
                    customer: r.get(0)?,
                    feature: r.get(1)?,
                    model: r.get(2)?,
                    cost_micros: r.get(3)?,
                    tokens: r.get(4)?,
                    events: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn costs_raw(&self, from: i64) -> Result<Vec<CostEvent>> {
        if let Some(p) = &self.1 {
            return p.costs_raw(from);
        }
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare(
            "select id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts from cost_events where ts >= ?1
             union all
             select id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts from audr_cost_events where ts >= ?1",
        )?;
        let rows = stmt
            .query_map(params![from], |r| {
                Ok(CostEvent {
                    id: r.get(0)?,
                    customer: r.get(1)?,
                    feature: r.get(2)?,
                    model: r.get(3)?,
                    input_tokens: r.get(4)?,
                    output_tokens: r.get(5)?,
                    cost_micros: r.get(6)?,
                    ts: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// swap one provider's collected cost for [from, to) in one transaction, so a
    /// re-run (or a changed mapping) never leaves old rows or double counts
    pub fn replace_source_costs(&self, provider: &str, from: i64, to: i64, events: &[CostEvent]) -> Result<usize> {
        let prefix = format!("src:{provider}:");
        if let Some(bad) = events.iter().find(|e| !e.id.starts_with(&prefix)) {
            anyhow::bail!("source event {} does not belong to {provider}", bad.id);
        }
        if let Some(p) = &self.1 {
            return p.replace_source_costs(provider, from, to, events);
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "delete from cost_events where substr(id, 1, ?1) = ?2 and ts >= ?3 and ts < ?4",
            params![prefix.len() as i64, prefix, from, to],
        )?;
        let mut n = 0;
        {
            let mut stmt = tx.prepare(
                "insert or replace into cost_events(id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts)
                 values (?1,?2,?3,?4,?5,?6,?7,?8)",
            )?;
            for e in events {
                n += stmt.execute(params![
                    e.id, e.customer, e.feature, e.model, e.input_tokens, e.output_tokens, e.cost_micros, e.ts
                ])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    /// cost events the app reported itself (not collected from a provider)
    pub fn app_cost_count(&self) -> Result<i64> {
        if let Some(p) = &self.1 {
            return p.app_cost_count();
        }
        let conn = self.0.lock().unwrap();
        Ok(conn.query_row("select (select count(*) from cost_events where substr(id, 1, 4) != 'src:') +
                                   (select count(*) from audr_cost_events)", [], |r| r.get(0))?)
    }

    pub fn cost_count(&self) -> Result<i64> {
        if let Some(p) = &self.1 {
            return p.cost_count();
        }
        let conn = self.0.lock().unwrap();
        Ok(conn.query_row("select (select count(*) from cost_events) + (select count(*) from audr_cost_events)", [], |r| r.get(0))?)
    }

    /// (customer, run_id, outcome, resource name) of live AUDR records.
    /// Use the requested customer/date window or the explicit customer/run pairs.
    pub fn audr_task_rows(&self, customer: Option<&str>, runs: &[(&str, &str)], from: i64, to: i64) -> Result<Vec<crate::ontology::TaskRow>> {
        if let Some(p) = &self.1 {
            return p.audr_task_rows(customer, runs, from, to);
        }
        let conn = self.0.lock().unwrap();
        let mut out = vec![];
        let mut push = |r: &rusqlite::Row| -> rusqlite::Result<()> {
            out.push((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
            Ok(())
        };
        if runs.is_empty() {
            let mut stmt = conn.prepare(
                "select customer, run_id, outcome, model from audr_live_records where customer = ?1 and ts >= ?2 and ts < ?3"
            )?;
            let mut rows = stmt.query(params![customer.unwrap_or(""), from, to])?;
            while let Some(r) = rows.next()? {
                push(r)?;
            }
        } else {
            let mut stmt = conn.prepare(
                "select customer, run_id, outcome, model from audr_live_records where customer = ?1 and run_id = ?2"
            )?;
            for (customer, run) in runs {
                let mut rows = stmt.query(params![customer, run])?;
                while let Some(r) = rows.next()? {
                    push(r)?;
                }
            }
        }
        Ok(out)
    }

    /// (runs, runs with a harness outcome) among live account-scoped runs.
    pub fn audr_run_outcomes(&self) -> Result<(i64, i64)> {
        if let Some(p) = &self.1 {
            return p.audr_run_outcomes();
        }
        let conn = self.0.lock().unwrap();
        Ok(conn.query_row(
            "select count(*), coalesce(sum(has_outcome), 0) from (
               select max(outcome is not null) as has_outcome from audr_live_records group by customer, run_id
             )",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn clear_costs(&self) -> Result<()> {
        if let Some(p) = &self.1 {
            return p.clear_costs();
        }
        self.0.lock().unwrap().execute_batch("delete from cost_events; delete from audr_records;")?;
        Ok(())
    }

    /// Store each record once. An out-of-order correction becomes visible
    /// only when its whole chain reaches an original in the same account and emitter component.
    pub fn ingest_audr(&self, recs: &[crate::audr::AudrRec]) -> Result<std::result::Result<AudrStored, String>> {
        if let Some(p) = &self.1 {
            return p.ingest_audr(recs);
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        let mut out = AudrStored::default();
        for r in recs {
            let seen: bool = tx.query_row(
                "select exists (select 1 from audr_records where record_id = ?1)", params![r.record_id], |x| x.get(0)
            )?;
            if seen {
                out.duplicates += 1;
                continue;
            }
            let confirmed = if let Some(old) = &r.corrects {
                let parent: Option<(String, String, bool)> = tx.query_row(
                    "select component, customer, confirmed from audr_records where record_id = ?1",
                    params![old], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
                ).optional()?;
                match parent {
                    Some((component, customer, _)) if component != r.component || customer != r.customer => {
                        return Ok(Err("corrects must refer to a record from the same customer and emitter component".into()));
                    }
                    Some((_, _, confirmed)) => confirmed,
                    None => false,
                }
            } else {
                true
            };
            tx.execute(
                "insert into audr_records(record_id,corrects,component,merge_key,run_id,outcome,customer,feature,model,provider,input_tokens,output_tokens,cost_micros,ts,confirmed,token_counts_reported)
                 values (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
                params![r.record_id, r.corrects, r.component, r.merge_key, r.run_id, r.outcome, r.customer, r.feature, r.model, r.billing_source, r.input_tokens, r.output_tokens, r.cost_micros, r.ts, confirmed, r.token_counts_reported],
            )?;
            if confirmed {
                tx.execute(
                    "with recursive ready(id) as (
                       select ?1 union all
                       select c.record_id from ready join audr_records c on c.corrects = ready.id
                       where c.confirmed = 0 and c.customer = ?2 and c.component = ?3
                     )
                     update audr_records set confirmed = 1 where record_id in (select id from ready where id != ?1)",
                    params![r.record_id, r.customer, r.component],
                )?;
            }
            out.stored += 1;
            if r.cost_micros.is_none() {
                out.unpriced.push(r.record_id.clone());
            }
        }
        tx.commit()?;
        Ok(Ok(out))
    }

    /// Replace the published document and consume its draft in one write transaction.
    pub fn promote<T: DeserializeOwned + Serialize, E>(
        &self,
        published: &str,
        draft: &str,
        update: impl FnOnce(Option<T>, Option<T>) -> std::result::Result<T, E>,
    ) -> Result<std::result::Result<T, E>> {
        if let Some(p) = &self.1 {
            let mut kept = None;
            let out = p.promote_raw(published, draft, |a, b| {
                let parse = |v: Option<String>| -> Result<Option<T>> { Ok(v.map(|v| serde_json::from_str(&v)).transpose()?) };
                match update(parse(a)?, parse(b)?) {
                    Ok(value) => {
                        let json = serde_json::to_string(&value)?;
                        kept = Some(value);
                        Ok(Ok(json))
                    }
                    Err(e) => Ok(Err(e)),
                }
            })?;
            return Ok(match out {
                Ok(_) => Ok(kept.ok_or_else(|| anyhow::anyhow!("promote wrote no value"))?),
                Err(e) => Err(e),
            });
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let read = |key| -> Result<Option<T>> {
            let json: Option<String> = tx.query_row("select value from kv where key = ?1", [key], |r| r.get(0)).optional()?;
            Ok(json.map(|value| serde_json::from_str(&value)).transpose()?)
        };
        let value = match update(read(published)?, read(draft)?) {
            Ok(value) => value,
            Err(e) => return Ok(Err(e)),
        };
        tx.execute(
            "insert into kv(key,value,updated) values(?1,?2,?3)
             on conflict(key) do update set value=excluded.value, updated=excluded.updated",
            params![published, serde_json::to_string(&value)?, chrono::Utc::now().timestamp()],
        )?;
        tx.execute("delete from kv where key = ?1", [draft])?;
        tx.commit()?;
        Ok(Ok(value))
    }

    pub fn put_margin(&self, snap: &crate::sync::Snapshot, analysis: &crate::margin::Analysis) -> Result<()> {
        if let Some(p) = &self.1 {
            return p.write_many_raw(&[("snapshot", serde_json::to_string(snap)?), ("analysis", serde_json::to_string(analysis)?)], &[]);
        }
        Self::write_margin(&self.0.lock().unwrap(), snap, analysis)
    }

    fn write_margin(conn: &Connection, snap: &crate::sync::Snapshot, analysis: &crate::margin::Analysis) -> Result<()> {
        let snapshot = serde_json::to_string(snap)?;
        let analysis = serde_json::to_string(analysis)?;
        conn.execute(
            "insert into kv(key, value, updated) values ('snapshot', ?1, unixepoch()), ('analysis', ?2, unixepoch())
             on conflict(key) do update set value=excluded.value, updated=excluded.updated",
            params![snapshot, analysis],
        )?;
        Ok(())
    }

    /// Publish the new policy and its matching cached margin together.
    pub fn put_spend_policy(&self, policy: &SpendPolicy, margin: Option<(&crate::sync::Snapshot, &crate::margin::Analysis)>) -> Result<()> {
        let collectors = serde_json::to_string(&policy.collectors)?;
        let imported_collectors = serde_json::to_string(&policy.imported_collectors)?;
        let imported_windows = serde_json::to_string(&policy.imported_windows)?;
        let audr = serde_json::to_string(&policy.audr)?;
        if let Some(p) = &self.1 {
            let mut puts = vec![
                ("active_cost_collectors", collectors),
                ("imported_cost_collectors", imported_collectors),
                ("imported_cost_windows", imported_windows),
                ("audr_spend_sources", audr),
            ];
            let dels: &[&str] = if let Some((snapshot, analysis)) = margin {
                puts.push(("snapshot", serde_json::to_string(snapshot)?));
                puts.push(("analysis", serde_json::to_string(analysis)?));
                &[]
            } else {
                &["snapshot", "analysis"]
            };
            return p.write_many_raw(&puts, dels);
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "insert into kv(key, value, updated) values ('active_cost_collectors', ?1, unixepoch()),
               ('imported_cost_collectors', ?2, unixepoch()), ('audr_spend_sources', ?3, unixepoch()),
               ('imported_cost_windows', ?4, unixepoch())
             on conflict(key) do update set value=excluded.value, updated=excluded.updated",
            params![collectors, imported_collectors, audr, imported_windows],
        )?;
        if let Some((snapshot, analysis)) = margin {
            Self::write_margin(&tx, snapshot, analysis)?;
        } else {
            tx.execute("delete from kv where key in ('snapshot', 'analysis')", [])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn put<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value)?;
        if let Some(p) = &self.1 {
            return p.put_raw(key, &json);
        }
        let now = chrono::Utc::now().timestamp();
        self.0.lock().unwrap().execute(
            "insert into kv(key,value,updated) values(?1,?2,?3)
             on conflict(key) do update set value=excluded.value, updated=excluded.updated",
            params![key, json, now],
        )?;
        Ok(())
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        // no row is "absent"; a read that fails is an error, never "absent" (on postgres too)
        let v: Option<String> = match &self.1 {
            Some(p) => p.get_raw(key)?,
            None => self.0.lock().unwrap().query_row("select value from kv where key=?1", params![key], |r| r.get(0)).optional()?,
        };
        Ok(match v {
            Some(s) => match serde_json::from_str(&s) {
                Ok(v) => Some(v),
                Err(e) => {
                    tracing::warn!("saved {key} no longer parses, ignoring it: {e}");
                    None
                }
            },
            None => None,
        })
    }

    /// write `put_key` and delete `del_key` in one transaction: both land or neither does
    pub fn put_and_del<T: Serialize>(&self, put_key: &str, value: &T, del_key: &str) -> Result<()> {
        let json = serde_json::to_string(value)?;
        if let Some(p) = &self.1 {
            return p.put_and_del_raw(put_key, &json, del_key);
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "insert into kv(key,value,updated) values(?1,?2,?3)
             on conflict(key) do update set value=excluded.value, updated=excluded.updated",
            params![put_key, json, chrono::Utc::now().timestamp()],
        )?;
        tx.execute("delete from kv where key=?1", params![del_key])?;
        tx.commit()?;
        Ok(())
    }

    /// write `value` only when `still` accepts what is stored now, in one transaction: a
    /// compare-and-set (on postgres the row is locked, so it holds across servers). true when written
    pub fn put_if<T: Serialize + DeserializeOwned>(&self, key: &str, still: impl FnOnce(Option<T>) -> bool, value: &T) -> Result<bool> {
        let json = serde_json::to_string(value)?;
        let check = |raw: Option<&str>| still(raw.and_then(|s| serde_json::from_str(s).ok()));
        if let Some(p) = &self.1 {
            return p.put_if_raw(key, check, &json);
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        let now: Option<String> = tx.query_row("select value from kv where key=?1", params![key], |r| r.get(0)).optional()?;
        if !check(now.as_deref()) {
            return Ok(false);
        }
        tx.execute(
            "insert into kv(key,value,updated) values(?1,?2,?3)
             on conflict(key) do update set value=excluded.value, updated=excluded.updated",
            params![key, json, chrono::Utc::now().timestamp()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn del(&self, key: &str) -> Result<()> {
        if let Some(p) = &self.1 {
            return p.del(key);
        }
        self.0.lock().unwrap().execute("delete from kv where key=?1", params![key])?;
        Ok(())
    }

    /// the connection, for stores that keep their own tables in this file (api keys)
    /// every row this workspace holds, for an export: (kv, cost events, audr records)
    pub fn export_rows(&self) -> Result<crate::db_pg::ExportRows> {
        if let Some(p) = &self.1 {
            return p.export_rows();
        }
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare("select key, value from kv order by key")?;
        let kv = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        let mut stmt = conn.prepare("select id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts from cost_events order by ts, id")?;
        let costs = stmt
            .query_map([], |r| {
                Ok(CostEvent { id: r.get(0)?, customer: r.get(1)?, feature: r.get(2)?, model: r.get(3)?, input_tokens: r.get(4)?, output_tokens: r.get(5)?, cost_micros: r.get(6)?, ts: r.get(7)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt = conn.prepare(
            "select json_object('record_id', record_id, 'corrects', corrects, 'component', component, 'run_id', run_id, 'outcome', outcome,
               'customer', customer, 'feature', feature, 'model', model, 'provider', provider, 'input_tokens', input_tokens,
               'output_tokens', output_tokens, 'cost_micros', cost_micros, 'ts', ts, 'confirmed', json(case when confirmed then 'true' else 'false' end))
             from audr_records order by ts, record_id",
        )?;
        let audr = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|j| -> Result<serde_json::Value> { Ok(serde_json::from_str(&j?)?) })
            .collect::<Result<Vec<_>>>()?;
        Ok((kv, costs, audr))
    }

    /// delete every row of this workspace's data
    pub fn purge(&self) -> Result<()> {
        if let Some(p) = &self.1 {
            return p.purge();
        }
        self.0.lock().unwrap().execute_batch("delete from kv; delete from cost_events; delete from audr_records;")?;
        Ok(())
    }

    pub fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap()
    }
}

/// the database is where cost events live, so pricelab-core's math can read them
impl CostStore for Db {
    fn insert_costs(&self, events: &[CostEvent]) -> Result<usize> {
        Db::insert_costs(self, events)
    }

    fn costs_between(&self, from: i64, to: i64) -> Result<Vec<CostRow>> {
        Db::costs_with_policy(self, from, to, &self.spend_policy()?)
    }

    fn replace_source_costs(&self, provider: &str, from: i64, to: i64, events: &[CostEvent]) -> Result<usize> {
        Db::replace_source_costs(self, provider, from, to, events)
    }

    fn cost_sources(&self) -> Result<BTreeMap<String, SpendFeed>> {
        Db::cost_sources(self, &self.spend_policy()?)
    }
}

/// the levers read per operation records (AUDR, one record per ai operation) added up per
/// customer, feature, model and utc day: the unbilled usage and cheaper model levers
impl pricelab_core::levers::RunStore for Db {
    fn runs_between(&self, from: i64, to: i64) -> Result<Vec<pricelab_core::levers::RunRow>> {
        if let Some(p) = &self.1 {
            return p.runs_between(from, to);
        }
        let conn = self.0.lock().map_err(|_| anyhow::anyhow!("the database lock is poisoned"))?;
        let mut stmt = conn.prepare(
            "select customer, feature, model, ts / 86400 * 86400 as day, count(*), sum(cost_micros)
             from audr_cost_events where ts >= ?1 and ts < ?2
             group by customer, feature, model, day order by customer, feature, model, day",
        )?;
        let rows = stmt
            .query_map(params![from, to], |r| {
                Ok(pricelab_core::levers::RunRow {
                    customer: r.get(0)?,
                    feature: r.get(1)?,
                    model: r.get(2)?,
                    day: r.get(3)?,
                    runs: r.get(4)?,
                    cost_micros: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

impl Db {
    /// cost rows in [from, to) that a provider total was split onto customers by usage
    /// (ids `src:...` in cost_events): margin built on them is an estimate
    pub fn split_cost_count(&self, from: i64, to: i64) -> Result<i64> {
        if let Some(p) = &self.1 {
            return p.split_cost_count(from, to);
        }
        let conn = self.0.lock().map_err(|_| anyhow::anyhow!("the database lock is poisoned"))?;
        Ok(conn.query_row(
            "select count(*) from cost_events where substr(id, 1, 4) = 'src:' and ts >= ?1 and ts < ?2",
            params![from, to],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: &str, customer: &str, micros: i64, ts: i64) -> CostEvent {
        CostEvent {
            id: id.into(),
            customer: customer.into(),
            feature: "f".into(),
            model: "m".into(),
            input_tokens: 0,
            output_tokens: 0,
            cost_micros: micros,
            ts,
        }
    }

    fn total(db: &Db, customer: &str) -> i64 {
        db.costs_between(0, 1000).unwrap().iter().filter(|r| r.customer == customer).map(|r| r.cost_micros).sum()
    }

    #[test]
    fn app_events_win_over_provider_cost_for_the_same_customer_and_day() {
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["openai"]).unwrap();
        db.insert_costs(&[ev("app-1", "cus_a", 500, 10)]).unwrap();
        db.replace_source_costs("openai", 0, 1000, &[ev("src:openai:1", "cus_a", 700, 20), ev("src:openai:2", "cus_b", 300, 20)])
            .unwrap();
        // cus_a reports its own cost: the provider copy is not added on top
        assert_eq!(total(&db, "cus_a"), 500);
        // cus_b has no app events: provider cost counts
        assert_eq!(total(&db, "cus_b"), 300);
        // a day with no app events still counts its provider cost for cus_a
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["openai"]).unwrap();
        db.insert_costs(&[ev("app-1", "cus_a", 500, 10)]).unwrap();
        db.replace_source_costs("openai", 0, 200_000, &[ev("src:openai:1", "cus_a", 700, 20), ev("src:openai:3", "cus_a", 900, 90_000)])
            .unwrap();
        assert_eq!(db.costs_between(0, 200_000).unwrap().iter().filter(|r| r.customer == "cus_a").map(|r| r.cost_micros).sum::<i64>(), 1_400);
    }

    #[test]
    fn rerunning_a_source_replaces_its_rows_instead_of_adding() {
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["openai"]).unwrap();
        db.replace_source_costs("openai", 0, 1000, &[ev("src:openai:1", "cus_a", 700, 20)]).unwrap();
        // the mapping changed: the same spend now belongs to cus_b
        db.replace_source_costs("openai", 0, 1000, &[ev("src:openai:1b", "cus_b", 700, 20)]).unwrap();
        assert_eq!(total(&db, "cus_a"), 0);
        assert_eq!(total(&db, "cus_b"), 700);
        // another provider's rows and the app's rows are left alone
        db.insert_costs(&[ev("app-1", "cus_c", 5, 10)]).unwrap();
        db.replace_source_costs("anthropic", 0, 1000, &[]).unwrap();
        assert_eq!(total(&db, "cus_b"), 700);
        assert_eq!(total(&db, "cus_c"), 5);
        assert!(db.replace_source_costs("openai", 0, 1000, &[ev("app-2", "cus_a", 1, 1)]).is_err());
    }

    #[test]
    fn ontology_approval_rolls_back_when_the_draft_cannot_be_consumed() {
        use crate::ontology::{approve, approved, build_draft, draft, save_draft};

        let db = Db::open(":memory:").unwrap();
        let original = build_draft(None, &db, 60.0, 100).unwrap();
        save_draft(&db, &original).unwrap();
        db.0.lock().unwrap().execute_batch(
            "create trigger keep_draft before delete on kv when old.key = 'ontology_draft'
             begin select raise(abort, 'fixture refused draft delete'); end;",
        ).unwrap();
        assert!(approve(&db, original.clone(), "reviewer", 101).is_err());
        assert!(approved(&db).unwrap().is_none(), "publication must roll back with the draft delete");
        assert_eq!(draft(&db).unwrap(), Some(original));
    }
}
