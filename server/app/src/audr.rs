//! AUDR records on the server: checking a record is pricelab_core::audr, storing
//! it is Db::ingest_audr. the test here runs both, against a real database.

pub use pricelab_core::audr::*;
#[cfg(test)]
use serde_json::Value;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn rec(record_id: &str, component: &str, cost: f64, now: i64) -> Value {
        // shaped like spec/examples/multi-emitter-run/01-router-model-call.json
        let when = chrono::DateTime::from_timestamp(now - 3600, 0)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        serde_json::json!({
            "spec_version": "1.0.0",
            "record_id": record_id,
            "emitter": {"component": component, "name": "@audr/openrouter", "version": "0.5.1"},
            "timing": {"event_time": when},
            "resource": {"provider": "anthropic", "type": "model", "name": "claude-sonnet-4-20250514", "operation": "generation", "modality": "text"},
            "run": {"run_id": "01K4N8B0M2C5F7H9J1L3N6P8QR", "span_id": "model-call-1"},
            "attribution": {"environment": "production", "account_id": "cus_acme", "labels": {"feature": "ticket-triage"}},
            "usage": {"llm": {"input_tokens": 1200, "output_tokens": 300, "cache_read_tokens": 800}},
            "cost": {"total_cost": cost, "currency": "USD"}
        })
    }

    fn keep(v: &Value, now: i64) -> AudrRec {
        match parse(v, now).unwrap() {
            Parsed::Keep(r) => r,
            other => panic!("expected a kept record, got {other:?}"),
        }
    }

    #[test]
    fn an_audr_record_counts_once_for_its_customer_even_when_replayed_or_sent_by_a_second_emitter()
    {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        let router = keep(
            &rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "router", 0.0084, now),
            now,
        );
        assert_eq!(
            db.ingest_audr(&[router.clone()]).unwrap().unwrap().stored,
            1
        );
        let total = || -> Vec<(String, String, i64, i64)> {
            db.costs_between(0, now + 86_400)
                .unwrap()
                .into_iter()
                .map(|r| (r.customer, r.feature, r.cost_micros, r.tokens))
                .collect()
        };
        assert_eq!(
            total(),
            vec![("cus_acme".into(), "ticket-triage".into(), 8_400, 2_300)]
        );
        // the same record again: deduplicated on record_id
        let again = db.ingest_audr(&[router]).unwrap().unwrap();
        assert_eq!((again.stored, again.duplicates), (0, 1));
        // a harness record for the same (run_id, span_id) also asserts a cost: merged, not added
        let harness = keep(
            &rec("01K4N8D2J4P7Q9R3S6T8V1W5H1", "harness", 0.0084, now),
            now,
        );
        db.ingest_audr(&[harness]).unwrap().unwrap();
        assert_eq!(
            total(),
            vec![("cus_acme".into(), "ticket-triage".into(), 8_400, 2_300)]
        );
    }

    #[test]
    fn audr_preserves_partial_provider_spend_without_double_counting_full_coverage() {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        let mut value = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "harness", 0.004, now);
        value["emitter"]["name"] = "@pricelab/harness".into();
        let r = keep(&value, now);
        let provider = |id: &str, model: &str, cost_micros| crate::db::CostEvent {
            id: format!("src:anthropic:{id}"),
            customer: r.customer.clone(),
            feature: "Anthropic".into(),
            model: model.into(),
            input_tokens: 0,
            output_tokens: 0,
            cost_micros,
            ts: r.ts,
        };
        db.replace_source_costs("anthropic", 0, now, &[
            provider("matching-model", &r.model, 10_000),
            provider("other-model", "unrelated-model", 5_000),
        ]).unwrap();
        let total = || db.costs_between(0, now).unwrap().iter().map(|r| r.cost_micros).sum::<i64>();
        db.ingest_audr(&[r]).unwrap().unwrap();
        assert_eq!(total(), 15_000, "partial coverage should preserve provider spend");

        let mut extra = rec("01K4N8D2J4P7Q9R3S6T8V1W5X2", "harness", 0.006, now);
        extra["emitter"]["name"] = "@pricelab/harness".into();
        extra["run"]["span_id"] = "model-call-2".into();
        db.ingest_audr(&[keep(&extra, now)]).unwrap().unwrap();
        assert_eq!(total(), 15_000, "full coverage should count each cost once");
    }

    #[test]
    fn audr_billing_openrouter_and_collector_count_one_charge() {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["openrouter"]).unwrap();
        let call = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "router", 0.0084, now), now);
        let day = call.ts / 86_400 * 86_400;
        db.replace_source_costs("openrouter", day, now, &[crate::db::CostEvent {
            id: format!("src:openrouter:{day}:fixture"),
            customer: call.customer.clone(),
            feature: "OpenRouter".into(),
            model: call.model.clone(),
            input_tokens: 2_000,
            output_tokens: 300,
            cost_micros: 8_400,
            ts: day,
        }]).unwrap();
        db.ingest_audr(&[call]).unwrap().unwrap();

        let spend: i64 = db.costs_between(day, now).unwrap().iter().map(|r| r.cost_micros).sum();
        assert_eq!(spend, 8_400);
        assert!(db.costs_raw(day).unwrap().iter().any(|event| event.feature == "ticket-triage" && event.cost_micros == 8_400));
    }

    #[test]
    fn audr_billing_counts_independent_calls_without_a_collector() {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        let first = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "router", 0.0084, now);
        let mut second = rec("01K4N8D2J4P7Q9R3S6T8V1W5X2", "router", 0.0084, now);
        second["run"]["span_id"] = "model-call-2".into();
        db.ingest_audr(&[keep(&first, now), keep(&second, now)]).unwrap().unwrap();

        let costs = db.costs_between(0, now).unwrap();
        assert_eq!(costs.iter().map(|r| (r.events, r.cost_micros)).collect::<Vec<_>>(), vec![(2, 16_800)]);
    }

    #[test]
    fn audr_billing_partial_rollout_keeps_the_collectors_entire_total() {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        let mut value = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "harness", 0.004, now);
        value["emitter"]["name"] = "@pricelab/harness".into();
        value["resource"]["name"] = "anthropic/claude-sonnet-4-20250514".into();
        value["attribution"]["labels"]["feature"] = "Anthropic".into();
        let call = keep(&value, now);
        let day = call.ts / 86_400 * 86_400;
        let collector_event = |key: &str, model: &str, cost_micros| crate::db::CostEvent {
            id: format!("src:anthropic:{day}:{key}"),
            customer: call.customer.clone(),
            feature: "Anthropic".into(),
            model: model.into(),
            input_tokens: 0,
            output_tokens: 0,
            cost_micros,
            ts: day,
        };
        db.replace_source_costs("anthropic", day, now, &[
            collector_event("covered", "anthropic/claude-sonnet-4-20250514", 10_000),
            collector_event("other", "another-model", 5_000),
        ]).unwrap();
        db.ingest_audr(&[call]).unwrap().unwrap();

        let costs = db.costs_between(day, now).unwrap();
        assert_eq!(costs.iter().map(|r| (r.model.as_str(), r.cost_micros)).collect::<Vec<_>>(),
            vec![("another-model", 5_000), ("anthropic/claude-sonnet-4-20250514", 10_000)]);
    }

    fn collected(id: &str, call: &AudrRec, day: i64, cost_micros: i64) -> crate::db::CostEvent {
        crate::db::CostEvent {
            id: id.into(),
            customer: call.customer.clone(),
            feature: "Collector".into(),
            model: call.model.clone(),
            input_tokens: 0,
            output_tokens: 0,
            cost_micros,
            ts: day,
        }
    }

    #[test]
    fn audr_round_four_removed_collector_leaves_imported_rows_but_uses_audr_spend() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        let call = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "provider", 0.004, now), now);
        let day = call.ts / 86_400 * 86_400;
        let bill = collected("src:anthropic:fixture", &call, day, 15_000);
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        db.replace_source_costs("anthropic", day, now, &[bill]).unwrap();
        db.ingest_audr(&[call]).unwrap().unwrap();

        let spend = || db.costs_between(day, now).unwrap().iter().map(|r| r.cost_micros).sum::<i64>();
        assert_eq!(spend(), 15_000);
        db.put("active_cost_collectors", &Vec::<String>::new()).unwrap();
        assert!(db.costs_raw(day).unwrap().iter().any(|r| r.id == "src:anthropic:fixture"));
        assert_eq!(spend(), 4_000);
        assert_eq!(db.cost_sources(&db.spend_policy().unwrap()).unwrap()["anthropic"], crate::db::SpendFeed::Audr);
    }

    #[test]
    fn audr_round_four_zero_price_zero_tokens_still_count_one_operation() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        let mut raw = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "provider", 0.0, now);
        raw["usage"]["llm"] = serde_json::json!({"input_tokens": 0, "output_tokens": 0});
        db.ingest_audr(&[keep(&raw, now)]).unwrap().unwrap();
        let rows = db.costs_between(0, now).unwrap();
        assert_eq!(rows.iter().map(|r| (r.cost_micros, r.tokens, r.events)).collect::<Vec<_>>(), vec![(0, 0, 1)]);
    }

    #[test]
    fn audr_round_four_direct_billing_uses_the_priced_observations_provider() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        let call = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "provider", 0.004, now - 1), now);
        let mut summary = rec("01K4N8D2J4P7Q9R3S6T8V1W5X2", "harness", 0.0, now);
        summary.as_object_mut().unwrap().remove("cost");
        summary["resource"]["provider"] = "anthropic-wrapper".into();
        let day = call.ts / 86_400 * 86_400;
        let bill = collected("src:anthropic:fixture", &call, day, 15_000);
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        db.replace_source_costs("anthropic", day, now, &[bill]).unwrap();
        db.ingest_audr(&[call, keep(&summary, now)]).unwrap().unwrap();
        let rows = db.costs_between(day, now).unwrap();
        assert_eq!(rows.iter().map(|r| r.cost_micros).sum::<i64>(), 15_000);
        assert!(!db.cost_sources(&db.spend_policy().unwrap()).unwrap().contains_key("anthropic-wrapper"));
    }

    #[test]
    fn audr_round_four_only_reported_token_counts_replace_collector_usage() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        let mut raw = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "provider", 0.004, now);
        raw["usage"]["llm"] = serde_json::json!({"requests": 1});
        let call = keep(&raw, now);
        let day = call.ts / 86_400 * 86_400;
        let mut bill = collected("src:anthropic:fixture", &call, day, 15_000);
        bill.input_tokens = 50_000;
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        db.replace_source_costs("anthropic", day, now, &[bill]).unwrap();
        db.ingest_audr(&[call]).unwrap().unwrap();
        let usage = || db.costs_between(day, now).unwrap().iter().map(|r| (r.tokens, r.events))
            .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        assert_eq!(usage(), (50_000, 1));

        raw["record_id"] = "01K4N8D2J4P7Q9R3S6T8V1W5X2".into();
        raw["corrects"] = "01K4N8D2J4P7Q9R3S6T8V1W5X1".into();
        raw["usage"]["llm"]["input_tokens"] = 0.into();
        db.ingest_audr(&[keep(&raw, now)]).unwrap().unwrap();
        assert_eq!(usage(), (0, 1));
    }

    #[test]
    fn audr_round_five_keeps_collector_tokens_for_a_different_model() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        let mut raw = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "provider", 0.004, now - 1);
        raw["resource"]["name"] = "model-b".into();
        raw["usage"]["llm"] = serde_json::json!({"input_tokens": 1});
        let call = keep(&raw, now);
        let day = call.ts / 86_400 * 86_400;
        let mut bill = collected("src:anthropic:fixture", &call, day, 15_000);
        bill.model = "model-a".into();
        bill.input_tokens = 50_000;
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        db.replace_source_costs("anthropic", day, now, &[bill]).unwrap();
        db.ingest_audr(&[call]).unwrap().unwrap();

        let tokens: i64 = db.costs_between(day, now).unwrap().iter().map(|row| row.tokens).sum();
        assert_eq!(tokens, 50_001);
    }

    #[test]
    fn audr_round_four_publishing_a_policy_updates_saved_margin_from_rows() {
        use crate::{db::SpendFeed, margin::Analysis, playground::{to_snapshot, CustomerRow, Tables}, sources::update_spend_policy, sync::Snapshot};

        let now = 20_000 * 86_400;
        let db = Db::open(":memory:").unwrap();
        let call = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "provider", 0.04, now), now);
        let mut snap = to_snapshot(&Tables {
            customers: vec![CustomerRow { id: call.customer.clone(), name: "Test account".into(), plan: "Test plan".into(), seats: 1 }],
            ..Default::default()
        }, now).unwrap();
        snap.customers[0].months.last_mut().unwrap().cost_micros = 190_000;
        db.put("snapshot", &snap).unwrap();
        db.put("analysis", &crate::margin::analyse(&snap, &db).unwrap()).unwrap();
        let bill = collected("src:anthropic:fixture", &call, call.ts / 86_400 * 86_400, 150_000);
        db.replace_source_costs("anthropic", 0, now, &[bill]).unwrap();
        db.ingest_audr(&[call]).unwrap().unwrap();

        let mut policy = db.spend_policy().unwrap();
        policy.collectors.insert("anthropic".into());
        update_spend_policy(&db, &policy).unwrap();
        let analysis: Analysis = db.get("analysis").unwrap().unwrap();
        assert_eq!((analysis.totals.cost_cents, analysis.cost_sources["anthropic"]), (15, SpendFeed::Collector));

        policy.audr.insert("anthropic".into());
        update_spend_policy(&db, &policy).unwrap();
        let analysis: Analysis = db.get("analysis").unwrap().unwrap();
        let snap: Snapshot = db.get("snapshot").unwrap().unwrap();
        assert_eq!((analysis.totals.cost_cents, analysis.cost_sources["anthropic"]), (4, SpendFeed::Audr));
        let month = snap.customers[0].months.last().unwrap();
        assert_eq!((month.cost_micros, month.tokens), (40_000, 2_300));
        assert!(db.spend_policy().unwrap().audr.contains("anthropic"));
    }

    #[test]
    fn audr_spend_uses_router_billing_with_a_priced_provider_observation() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["openrouter"]).unwrap();
        let router = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "router", 0.0084, now), now);
        let provider = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5P1", "provider", 0.0084, now), now);
        let day = now / 86_400 * 86_400;
        let bill = collected("src:openrouter:fixture", &router, day, 8_400);
        db.replace_source_costs("openrouter", day, now, &[bill]).unwrap();
        db.ingest_audr(&[router, provider]).unwrap().unwrap();
        let spend: i64 = db.costs_between(day, now).unwrap().iter().map(|r| r.cost_micros).sum();
        assert_eq!(spend, 8_400);
    }

    #[test]
    fn audr_spend_keeps_usage_with_a_cost_only_bill() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        let mut raw = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "harness", 0.004, now);
        let call = keep(&raw, now);
        let day = now / 86_400 * 86_400;
        let bill = collected("src:anthropic:fixture", &call, day, 15_000);
        db.replace_source_costs("anthropic", day, now, &[bill]).unwrap();
        raw.as_object_mut().unwrap().remove("cost");
        db.ingest_audr(&[keep(&raw, now)]).unwrap().unwrap();
        let rows = db.costs_between(day, now).unwrap();
        assert_eq!(rows.iter().map(|r| r.cost_micros).sum::<i64>(), 15_000);
        assert_eq!(rows.iter().map(|r| (r.tokens, r.events)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)), (2_300, 1));
    }

    #[test]
    fn audr_spend_defaults_by_workspace_source_even_with_empty_coverage() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["openrouter"]).unwrap();
        let router = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "router", 0.0084, now), now);
        let mut raw = rec("01K4N8D2J4P7Q9R3S6T8V1W5X2", "harness", 0.004, now);
        raw["run"]["span_id"] = "model-call-2".into();
        let direct = keep(&raw, now);
        let day = now / 86_400 * 86_400;
        db.replace_source_costs("openrouter", day - 86_400, day, &[]).unwrap();
        db.ingest_audr(&[router, direct]).unwrap().unwrap();
        let spend: i64 = db.costs_between(day, now).unwrap().iter().map(|r| r.cost_micros).sum();
        assert_eq!(spend, 4_000);
    }

    #[test]
    fn audr_spend_setting_replaces_the_bill_for_one_source() {
        let now = 20_000 * 86_400 + 7_200;
        let db = Db::open(":memory:").unwrap();
        db.put("active_cost_collectors", &["anthropic"]).unwrap();
        let call = keep(&rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "harness", 0.004, now), now);
        let day = now / 86_400 * 86_400;
        let bill = collected("src:anthropic:fixture", &call, day, 15_000);
        db.replace_source_costs("anthropic", day, now, &[bill]).unwrap();
        db.ingest_audr(&[call]).unwrap().unwrap();
        let spend = || db.costs_between(day, now).unwrap().iter().map(|r| r.cost_micros).sum::<i64>();
        assert_eq!(spend(), 15_000);
        db.put("audr_spend_sources", &["anthropic"]).unwrap();
        assert_eq!(spend(), 4_000);
        db.put("audr_spend_sources", &Vec::<String>::new()).unwrap();
        assert_eq!(spend(), 15_000);
    }

    #[test]
    fn audr_run_and_span_identity_are_local_to_each_customer() {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        let mut a = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "harness", 0.004, now);
        a["run"]["outcome"] = "resolved".into();
        let mut b = rec("01K4N8D2J4P7Q9R3S6T8V1W5X2", "harness", 0.006, now);
        b["attribution"]["account_id"] = "cus_second".into();
        let records = [keep(&a, now), keep(&b, now)];
        db.ingest_audr(&records).unwrap().unwrap();
        let costs: std::collections::BTreeMap<_, _> = db.costs_between(0, now).unwrap().into_iter()
            .map(|r| (r.customer, r.cost_micros)).collect();
        assert_eq!(costs, [("cus_acme".into(), 4_000), ("cus_second".into(), 6_000)].into());
        let runs: Vec<_> = records.iter().map(|r| (r.customer.as_str(), r.run_id.as_str())).collect();
        let tasks = db.audr_task_rows(None, &runs, 0, 0).unwrap();
        assert_eq!(crate::ontology::count_tasks(&crate::ontology::OutcomeRule::default(), &tasks), (1, 2));
    }

    #[test]
    fn audr_correction_waits_for_its_original_then_replaces_it() {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        let mut original = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "harness", 0.010, now);
        original["run"]["outcome"] = "failed".into();
        let mut correction = rec("01K4N8D2J4P7Q9R3S6T8V1W5X2", "harness", 0.004, now);
        correction["corrects"] = original["record_id"].clone();
        correction["run"]["outcome"] = "resolved".into();
        let original = keep(&original, now);
        let correction = keep(&correction, now);
        db.ingest_audr(&[correction]).unwrap().unwrap();
        assert!(db.costs_between(0, now).unwrap().is_empty());
        assert!(db.audr_task_rows(Some("cus_acme"), &[], 0, now).unwrap().is_empty());

        db.ingest_audr(&[original]).unwrap().unwrap();
        let rows = db.costs_between(0, now).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cost_micros, 4_000);
        let tasks = db.audr_task_rows(Some("cus_acme"), &[], 0, now).unwrap();
        assert_eq!(crate::ontology::count_tasks(&crate::ontology::OutcomeRule::default(), &tasks), (1, 1));
    }

    #[test]
    fn audr_non_usd_costs_are_kept_as_unpriced() {
        let now = chrono::Utc::now().timestamp();
        let mut value = rec("01K4N8D2J4P7Q9R3S6T8V1W5X1", "router", 101.0, now);
        value["cost"]["currency"] = "JPY".into();
        assert_eq!(keep(&value, now).cost_micros, None);
        value["cost"]["currency"] = "USD".into();
        assert!(parse(&value, now).is_err());
    }
}
