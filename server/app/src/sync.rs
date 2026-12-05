//! reads the connected billing account into one snapshot (pricelab_connect's
//! stripe billing source), puts the ai cost events the app reported on each
//! month, and saves it. everything later works off this snapshot.

use crate::{config::Config, db::Db, stripe::Stripe};
use anyhow::Result;
use pricelab_connect::billing::StripeBilling;
use pricelab_core::connector::BillingSource;
pub use pricelab_core::snapshot::*;
use std::collections::BTreeMap;

pub async fn run(st: &Stripe, cfg: &Config, db: &Db) -> Result<Snapshot> {
    let billing = StripeBilling { stripe: st.clone(), scope: cfg.scope() };
    let mut snap = billing.read().await?;
    attach_costs(&mut snap.customers, &snap.windows, db)?;
    db.put("snapshot", &snap)?;
    Ok(snap)
}

/// puts the ai cost on each customer month: reported cost events first, then
/// usage times the unit costs set on the workspace page for months without any
pub fn attach_costs(customers: &mut [Customer], windows: &[Window], db: &Db) -> Result<()> {
    let mut rows = Vec::with_capacity(windows.len());
    for w in windows {
        rows.push(db.costs_between(w.start, w.end)?);
    }
    let unit_costs: BTreeMap<String, f64> = db.get("unit_costs")?.unwrap_or_default();
    pricelab_core::cost::attach(customers, windows, &rows, &unit_costs);
    Ok(())
}
