//! margin alarm on the server: the math is pricelab_core::margin, the week of
//! cost rows comes from a cost store.

use crate::db::{Db, SpendPolicy};
use crate::sync::Snapshot;
use anyhow::Result;
pub use pricelab_core::margin::*;

/// the margin analysis, with the last week of cost rows read from the database
/// under the workspace's spend policy
pub fn analyse(snap: &Snapshot, db: &Db) -> Result<Analysis> {
    analyse_with_policy(snap, db, &db.spend_policy()?)
}

pub fn analyse_with_policy(snap: &Snapshot, db: &Db, policy: &SpendPolicy) -> Result<Analysis> {
    let (from, to) = week_range(snap);
    let week = db.costs_with_policy(from, to, policy)?;
    let mut analysis = pricelab_core::margin::analyse(snap, &week, chrono::Utc::now().timestamp());
    analysis.cost_sources = db.cost_sources(policy)?;
    Ok(analysis)
}
