//! reads the workspace's billing source into one snapshot (stripe by default,
//! through pricelab_connect), puts the ai cost events the app reported on each
//! month, and saves it. everything later works off this snapshot.

use crate::{
    config::Config,
    db::{Db, SpendPolicy},
    stripe::Stripe,
};
use anyhow::Result;
use pricelab_connect::billing::StripeBilling;
use pricelab_core::connector::BillingSource;
pub use pricelab_core::snapshot::*;
use std::collections::BTreeMap;

/// the default billing source: the connected stripe account, scoped to the workspace's business
pub fn stripe_billing(st: &Stripe, cfg: &Config) -> StripeBilling {
    StripeBilling { stripe: st.clone(), scope: cfg.scope() }
}

/// read the billing source, attach the ai cost and save the snapshot. `took_ms`
/// is the whole run up to the cost attachment, not only the billing read.
pub async fn run(billing: &dyn BillingSource, db: &Db) -> Result<Snapshot> {
    let t0 = std::time::Instant::now();
    let mut snap = billing.read().await?;
    attach_costs(&mut snap.customers, &snap.windows, db)?;
    snap.took_ms = t0.elapsed().as_millis();
    db.put("snapshot", &snap)?;
    Ok(snap)
}

/// puts the ai cost on each customer month: reported cost events first, then
/// usage times the unit costs set on the workspace page for months without any
pub fn attach_costs(customers: &mut [Customer], windows: &[Window], db: &Db) -> Result<()> {
    attach_costs_with_policy(customers, windows, db, &db.spend_policy()?)
}

pub fn attach_costs_with_policy(customers: &mut [Customer], windows: &[Window], db: &Db, policy: &SpendPolicy) -> Result<()> {
    let mut rows = Vec::with_capacity(windows.len());
    for w in windows {
        rows.push(db.costs_with_policy(w.start, w.end, policy)?);
    }
    let unit_costs: BTreeMap<String, f64> = db.get("unit_costs")?.unwrap_or_default();
    pricelab_core::cost::attach(customers, windows, &rows, &unit_costs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::CostEvent;
    use pricelab_core::connector::BoxFuture;
    use serde_json::json;

    /// a billing system that is not stripe: one customer, one month, no network
    struct Ledger;

    impl BillingSource for Ledger {
        fn id(&self) -> &str {
            "ledger"
        }

        fn read(&self) -> BoxFuture<'_, Result<Snapshot>> {
            Box::pin(async {
                Ok(serde_json::from_value(json!({
                    "account_id": "acct_ledger", "account_name": "Ledger books", "as_of": 30 * DAY, "synced_at": 0,
                    "stripe_calls": 0, "took_ms": 0, "meters": [],
                    "windows": [{"start": 0, "end": 30 * DAY, "label": "w"}],
                    "customers": [{
                        "id": "cus_ledger_1", "name": "Northwind", "email": "", "country": "", "plan": "", "plan_name": "",
                        "price_id": "", "seats": 1, "quantity": 1, "items": 1, "mrr_cents": 5_000, "currency": "usd",
                        "subscription_id": null, "subscription_item_id": null, "sub_status": "active", "period_end": 0,
                        "test_clock": null, "discount_coupon": null, "schedule_id": null, "months": [{"billed_cents": 5_000, "paid_cents": 5_000,
                        "failed": false, "invoices": [], "usage": {}, "cost_micros": 0, "cost_by_feature": {}, "cost_by_model": {}, "tokens": 0}]
                    }]
                }))?)
            })
        }
    }

    #[tokio::test]
    async fn sync_reads_any_billing_source_and_puts_the_ai_cost_on_its_customers() {
        let db = Db::open(":memory:").unwrap();
        db.insert_costs(&[CostEvent {
            id: "evt_1".into(),
            customer: "cus_ledger_1".into(),
            feature: "chat".into(),
            model: "m".into(),
            input_tokens: 10,
            output_tokens: 5,
            cost_micros: 2_500,
            ts: 10 * DAY,
        }])
        .unwrap();

        let snap = run(&Ledger, &db).await.unwrap();

        assert_eq!(snap.account_id, "acct_ledger");
        assert_eq!((snap.customers[0].id.as_str(), snap.customers[0].months[0].cost_micros), ("cus_ledger_1", 2_500));
        let saved: Snapshot = db.get("snapshot").unwrap().unwrap();
        assert_eq!(saved.customers[0].months[0].cost_micros, 2_500);
    }
}
