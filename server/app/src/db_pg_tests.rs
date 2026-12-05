//! the postgres workspace store gives the same answers as the SQLite file for the same
//! inputs, and one workspace never sees another's rows. skips without `PRICELAB_TEST_PG_URL`.

use crate::audr::AudrRec;
use crate::db::Db;
use crate::platform::pg_tests::{app_pool, tenant};
use pricelab_core::cost::CostEvent;

fn ev(id: &str, customer: &str, micros: i64, ts: i64) -> CostEvent {
    CostEvent { id: id.into(), customer: customer.into(), feature: "f".into(), model: "m".into(), input_tokens: 10, output_tokens: 5, cost_micros: micros, ts }
}

fn rec(id: &str, corrects: Option<&str>, component: &str, run: &str, outcome: Option<&str>, cost: Option<i64>, ts: i64) -> AudrRec {
    AudrRec {
        record_id: id.into(),
        corrects: corrects.map(Into::into),
        component: component.into(),
        merge_key: format!("{}:{run}:span-1", run.len()),
        run_id: run.into(),
        outcome: outcome.map(Into::into),
        customer: "cus_a".into(),
        feature: "triage".into(),
        model: "m".into(),
        provider: "openai".into(),
        input_tokens: 100,
        output_tokens: 20,
        cost_micros: cost,
        ts,
    }
}

/// everything a workspace answers, in a stable order
fn answers(db: &Db) -> serde_json::Value {
    db.insert_costs(&[ev("app-1", "cus_a", 500, 10), ev("app-2", "cus_b", 250, 90_000)]).unwrap();
    assert_eq!(db.insert_costs(&[ev("app-1", "cus_a", 999, 10)]).unwrap(), 0, "a repeated id is not added");
    db.replace_source_costs("openai", 0, 200_000, &[ev("src:openai:1", "cus_a", 700, 20), ev("src:openai:2", "cus_c", 300, 20)]).unwrap();
    db.replace_source_costs("openai", 0, 200_000, &[ev("src:openai:2", "cus_c", 333, 20)]).unwrap();
    let stored = db
        .ingest_audr(&[
            rec("r1", None, "router", "run-1", None, Some(400), 100_000),
            rec("r2", Some("r1"), "router", "run-1", Some("success"), Some(450), 100_010),
            rec("r3", Some("missing"), "router", "run-2", None, None, 100_020),
        ])
        .unwrap()
        .unwrap();
    let dup = db.ingest_audr(&[rec("r1", None, "router", "run-1", None, Some(400), 100_000)]).unwrap().unwrap();
    let wrong = db.ingest_audr(&[rec("r4", Some("r1"), "provider", "run-1", None, Some(1), 100_030)]).unwrap();
    let mut between = db.costs_between(0, 200_000).unwrap();
    between.sort_by(|a, b| (&a.customer, &a.feature, &a.model).cmp(&(&b.customer, &b.feature, &b.model)));
    let mut raw = db.costs_raw(0).unwrap();
    raw.sort_by(|a, b| a.id.cmp(&b.id));
    let mut tasks = db.audr_task_rows(Some("cus_a"), &[], 0, 200_000).unwrap();
    tasks.sort();
    db.put("analysis", &serde_json::json!({"n": 1})).unwrap();
    db.put("draft", &serde_json::json!({"v": 2})).unwrap();
    let promoted = db.promote::<serde_json::Value, String>("published", "draft", |p, d| Ok(serde_json::json!({"p": p, "d": d}))).unwrap().unwrap();
    db.del("analysis").unwrap();
    let (kv, costs, audr) = db.export_rows().unwrap();
    serde_json::json!({
        "stored": [stored.stored, stored.duplicates, stored.unpriced],
        "dup": [dup.stored, dup.duplicates],
        "wrong": wrong.err(),
        "between": between.iter().map(|r| (r.customer.clone(), r.cost_micros, r.tokens, r.events)).collect::<Vec<_>>(),
        "raw": raw.iter().map(|e| (e.id.clone(), e.cost_micros)).collect::<Vec<_>>(),
        "counts": [db.app_cost_count().unwrap(), db.cost_count().unwrap()],
        "outcomes": db.audr_run_outcomes().unwrap(),
        "tasks": tasks,
        "promoted": promoted,
        "get": [db.get::<serde_json::Value>("analysis").unwrap(), db.get::<serde_json::Value>("draft").unwrap(), db.get::<serde_json::Value>("published").unwrap()],
        "export": [kv.len(), costs.len(), audr.len()],
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn pg_store_gives_the_same_answers_as_sqlite_and_keeps_workspaces_apart() {
    let Some(pg) = app_pool().await else { return };
    let lite = answers(&Db::open(":memory:").unwrap());
    let (a, b) = (tenant(), tenant());
    let on_pg = answers(&Db::pg(pg.clone(), &a).unwrap());
    assert_eq!(on_pg, lite);
    // b sees none of a's rows
    let db_b = Db::pg(pg.clone(), &b).unwrap();
    assert_eq!(db_b.cost_count().unwrap(), 0);
    assert!(db_b.costs_raw(0).unwrap().is_empty());
    assert_eq!(db_b.get::<serde_json::Value>("published").unwrap(), None);
    // purge empties a only
    let db_a = Db::pg(pg.clone(), &a).unwrap();
    let other = Db::pg(pg, &b).unwrap();
    other.put("mine", &1).unwrap();
    db_a.purge().unwrap();
    let (kv, costs, audr) = db_a.export_rows().unwrap();
    assert_eq!((kv.len(), costs.len(), audr.len()), (0, 0, 0));
    assert_eq!(other.get::<i64>("mine").unwrap(), Some(1));
}
