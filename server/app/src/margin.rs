//! margin alarm on the server: the math is pricelab_core::margin, the week of
//! cost rows comes from a cost store.

use crate::sync::Snapshot;
use anyhow::Result;
use pricelab_core::cost::CostStore;
pub use pricelab_core::margin::*;

/// the margin analysis, with the last week of cost rows read from a cost store (the database)
pub fn analyse(snap: &Snapshot, store: &impl CostStore) -> Result<Analysis> {
    let (from, to) = week_range(snap);
    let week = store.costs_between(from, to)?;
    let mut analysis = pricelab_core::margin::analyse(snap, &week, chrono::Utc::now().timestamp());
    analysis.cost_sources = store.cost_sources()?;
    Ok(analysis)
}
