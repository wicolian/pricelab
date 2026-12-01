//! local state: ai cost events (stripe has no idea what a token costs you)
//! and a small key/value store for cached snapshots, proposals and runs.

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostEvent {
    pub id: String,
    pub customer: String,
    pub feature: String,
    pub model: String,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    /// cost in millionths of a usd, so tiny calls stay exact
    pub cost_micros: i64,
    pub ts: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CostRow {
    pub customer: String,
    pub feature: String,
    pub model: String,
    pub cost_micros: i64,
    pub tokens: i64,
    pub events: i64,
}

impl Db {
    pub fn open(path: &str) -> Result<Self> {
        if let Some(dir) = std::path::Path::new(path).parent() {
            std::fs::create_dir_all(dir).ok();
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "pragma journal_mode=wal;
             create table if not exists cost_events(
               id text primary key, customer text not null, feature text not null, model text not null,
               input_tokens integer not null default 0, output_tokens integer not null default 0,
               cost_micros integer not null, ts integer not null);
             create index if not exists cost_events_cust_ts on cost_events(customer, ts);
             create table if not exists kv(key text primary key, value text not null, updated integer not null);",
        )?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    pub fn insert_costs(&self, events: &[CostEvent]) -> Result<usize> {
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

    /// cost grouped by customer, feature and model inside [from, to).
    /// events the app reported itself win: provider cost collected by `pricelab init`
    /// (ids start with "src:") counts only on days the customer has no app events,
    /// so the same spend is never counted twice and other days are not lost.
    pub fn costs_between(&self, from: i64, to: i64) -> Result<Vec<CostRow>> {
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare(
            "select customer, feature, model, sum(cost_micros), sum(input_tokens+output_tokens), count(*)
             from cost_events e where ts >= ?1 and ts < ?2
               and (substr(e.id, 1, 4) != 'src:' or not exists (
                 select 1 from cost_events a where a.customer = e.customer and substr(a.id, 1, 4) != 'src:'
                   and a.ts >= ?1 and a.ts < ?2 and a.ts / 86400 = e.ts / 86400))
             group by customer, feature, model",
        )?;
        let rows = stmt
            .query_map(params![from, to], |r| {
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
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare(
            "select id,customer,feature,model,input_tokens,output_tokens,cost_micros,ts from cost_events where ts >= ?1",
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
        let conn = self.0.lock().unwrap();
        Ok(conn.query_row("select count(*) from cost_events where substr(id, 1, 4) != 'src:'", [], |r| r.get(0))?)
    }

    pub fn cost_count(&self) -> Result<i64> {
        let conn = self.0.lock().unwrap();
        Ok(conn.query_row("select count(*) from cost_events", [], |r| r.get(0))?)
    }

    pub fn clear_costs(&self) -> Result<()> {
        self.0.lock().unwrap().execute("delete from cost_events", [])?;
        Ok(())
    }

    pub fn put<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value)?;
        let now = chrono::Utc::now().timestamp();
        self.0.lock().unwrap().execute(
            "insert into kv(key,value,updated) values(?1,?2,?3)
             on conflict(key) do update set value=excluded.value, updated=excluded.updated",
            params![key, json, now],
        )?;
        Ok(())
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let conn = self.0.lock().unwrap();
        let v: Option<String> = conn
            .query_row("select value from kv where key=?1", params![key], |r| r.get(0))
            .ok();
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

    pub fn del(&self, key: &str) -> Result<()> {
        self.0.lock().unwrap().execute("delete from kv where key=?1", params![key])?;
        Ok(())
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
        db.insert_costs(&[ev("app-1", "cus_a", 500, 10)]).unwrap();
        db.replace_source_costs("openai", 0, 1000, &[ev("src:openai:1", "cus_a", 700, 20), ev("src:openai:2", "cus_b", 300, 20)])
            .unwrap();
        // cus_a reports its own cost: the provider copy is not added on top
        assert_eq!(total(&db, "cus_a"), 500);
        // cus_b has no app events: provider cost counts
        assert_eq!(total(&db, "cus_b"), 300);
        // a day with no app events still counts its provider cost for cus_a
        let db = Db::open(":memory:").unwrap();
        db.insert_costs(&[ev("app-1", "cus_a", 500, 10)]).unwrap();
        db.replace_source_costs("openai", 0, 200_000, &[ev("src:openai:1", "cus_a", 700, 20), ev("src:openai:3", "cus_a", 900, 90_000)])
            .unwrap();
        assert_eq!(db.costs_between(0, 200_000).unwrap().iter().filter(|r| r.customer == "cus_a").map(|r| r.cost_micros).sum::<i64>(), 1_400);
    }

    #[test]
    fn rerunning_a_source_replaces_its_rows_instead_of_adding() {
        let db = Db::open(":memory:").unwrap();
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
}
