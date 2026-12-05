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
        billing_source: "openai".into(),
        input_tokens: 100,
        output_tokens: 20,
        token_counts_reported: true,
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

/// what the spend settings, the margin cache and the levers read, in a stable order: the
/// selection of cost sources, the sources seen, spend under two selections, runs per day,
/// split provider totals, and the cached analysis the settings write
fn spend_answers(db: &Db) -> serde_json::Value {
    use crate::db::SpendPolicy;
    use std::collections::BTreeSet;
    let set = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<BTreeSet<_>>();
    db.insert_costs(&[ev("app-1", "cus_a", 500, 10)]).unwrap();
    db.replace_source_costs("openai", 0, 200_000, &[ev("src:openai:1", "cus_b", 700, 20)]).unwrap();
    db.replace_source_costs("anthropic", 0, 200_000, &[ev("src:anthropic:1", "cus_c", 900, 100_000)]).unwrap();
    // one operation: a router saw openrouter, the provider record has the cost but no source
    // and no token counts
    let routed = AudrRec { billing_source: "openrouter".into(), ..rec("o1", None, "router", "run-1", None, None, 100_000) };
    let priced = AudrRec {
        billing_source: String::new(),
        input_tokens: 0,
        output_tokens: 0,
        token_counts_reported: false,
        ..rec("o2", None, "provider", "run-1", None, Some(300), 100_001)
    };
    // an anthropic operation for the customer that also has an anthropic provider total that day
    let direct = AudrRec { customer: "cus_c".into(), billing_source: "anthropic".into(), ..rec("o3", None, "provider", "run-2", None, Some(50), 100_002) };
    db.ingest_audr(&[routed, priced, direct]).unwrap().unwrap();

    let audr_first = SpendPolicy { collectors: set(&["openai", "anthropic"]), imported_collectors: set(&["openai"]), audr: set(&["anthropic"]), ..Default::default() };
    let collectors_only = SpendPolicy { collectors: set(&["openai", "anthropic"]), imported_collectors: BTreeSet::new(), audr: BTreeSet::new(), ..Default::default() };
    // no snapshot yet: only the selection is written
    crate::sources::update_spend_policy(db, &audr_first).unwrap();
    let saved = db.spend_policy().unwrap();
    let rows = |p: &SpendPolicy| {
        let mut r = db.costs_with_policy(0, 200_000, p).unwrap();
        r.sort_by(|a, b| (&a.customer, &a.feature, &a.model).cmp(&(&b.customer, &b.feature, &b.model)));
        r.iter().map(|r| (r.customer.clone(), r.cost_micros, r.tokens, r.events)).collect::<Vec<_>>()
    };
    let snapshot: crate::sync::Snapshot = serde_json::from_value(serde_json::json!({
        "account_id": "acct", "account_name": "test", "as_of": 200_000, "synced_at": 0, "stripe_calls": 0, "took_ms": 0,
        "meters": [], "windows": [{"start": 0, "end": 200_000, "label": "w"}], "customers": []
    }))
    .unwrap();
    db.put("snapshot", &snapshot).unwrap();
    // with a snapshot, the new selection and its analysis land together
    crate::sources::update_spend_policy(db, &collectors_only).unwrap();
    let analysis = db.get::<serde_json::Value>("analysis").unwrap().unwrap_or_default();
    let cached = [analysis["cost_sources"].clone(), analysis["totals"].clone()];
    // a selection with no margin removes the cached margin
    db.put_spend_policy(&audr_first, None).unwrap();
    serde_json::json!({
        "saved": [&saved.collectors, &saved.imported_collectors, &saved.audr],
        "sources": db.cost_sources(&audr_first).unwrap(),
        "audr_first": rows(&audr_first),
        "collectors_only": rows(&collectors_only),
        "runs": pricelab_core::levers::RunStore::runs_between(db, 0, 200_000).unwrap(),
        "split": db.split_cost_count(0, 200_000).unwrap(),
        "cached": cached,
        "after_none": [db.get::<serde_json::Value>("snapshot").unwrap(), db.get::<serde_json::Value>("analysis").unwrap()],
        "policy_now": db.spend_policy().unwrap().audr,
    })
}

/// the spend selection, the sources list, spend per selection, the levers' runs and the
/// split-cost count read the shared postgres store, the same as the sqlite file, and only
/// for their own workspace
#[tokio::test(flavor = "multi_thread")]
async fn pg_store_answers_spend_and_levers_reads_like_sqlite() {
    let Some(pg) = app_pool().await else { return };
    let lite = spend_answers(&Db::open(":memory:").unwrap());
    let (a, b) = (tenant(), tenant());
    let on_pg = spend_answers(&Db::pg(pg.clone(), &a).unwrap());
    assert_eq!(on_pg, lite);
    // a second server opening the same workspace reads the same selection
    let again = Db::pg(pg.clone(), &a).unwrap();
    assert_eq!(again.spend_policy().unwrap().audr, lite["policy_now"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect());
    // b sees none of a's sources, runs or split rows
    let db_b = Db::pg(pg, &b).unwrap();
    assert!(db_b.cost_sources(&crate::db::SpendPolicy::default()).unwrap().is_empty());
    assert!(pricelab_core::levers::RunStore::runs_between(&db_b, 0, 200_000).unwrap().is_empty());
    assert_eq!(db_b.split_cost_count(0, 200_000).unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn pg_store_keeps_one_time_import_windows() {
    use crate::playground::{CustomerRow, Tables, to_snapshot};
    use crate::sources::{self, CostLine, DAY, Dim, DimKind, Provider, SourceView};

    let Some(pg) = app_pool().await else { return };
    let id = tenant();
    let db = Db::pg(pg.clone(), &id).unwrap();
    let now = 20_000 * DAY;
    let import_start = now - DAY;
    let customer = "cus_a";
    let mut snapshot = to_snapshot(&Tables {
        customers: vec![CustomerRow { id: customer.into(), name: "Test account".into(), plan: "Test plan".into(), seats: 1 }],
        ..Default::default()
    }, now).unwrap();
    db.ingest_audr(&[
        rec("before", None, "provider", "run-before", None, Some(4_000), import_start - 1),
        rec("inside", None, "provider", "run-inside", None, Some(6_000), import_start),
        rec("after", None, "provider", "run-after", None, Some(2_000), now),
    ]).unwrap().unwrap();

    let bill = CostLine {
        provider: Provider::Openai,
        day: import_start,
        cost_micros: 15_000,
        model: "m".into(),
        tokens: 0,
        requests: 1,
        dims: vec![Dim { kind: DimKind::User, id: customer.into(), name: String::new() }],
    };
    let view = SourceView { id: "openai".into(), state: "connected".into(), one_time: true, ..Default::default() };
    sources::apply(&db, &mut snapshot, &[bill], &[view], &Default::default(), import_start, now, true).unwrap();

    // A newly opened store must read and honor the saved bounds.
    let reopened = Db::pg(pg, &id).unwrap();
    let spend = |from, to| reopened.costs_between(from, to).unwrap().iter().map(|row| row.cost_micros).sum::<i64>();
    assert_eq!(spend(import_start - 1, import_start), 4_000);
    assert_eq!(spend(import_start, now), 15_000);
    assert_eq!(spend(now, now + 1), 2_000);
}
