//! Reviewed findings survive new check windows. The switch proposal and its finding
//! transition share one SQLite transaction.
use super::{Finding, FindingStatus, V1Error};
use crate::db::Db;
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::BTreeMap;

const KEY: &str = "v1_findings";

pub(in crate::api::v1) fn load(db: &Db) -> Result<BTreeMap<String, Finding>, V1Error> {
    Ok(db.get(KEY)?.unwrap_or_default())
}

fn read(tx: &Transaction<'_>) -> Result<BTreeMap<String, Finding>, V1Error> {
    let raw: Option<String> = tx
        .query_row("select value from kv where key=?1", [KEY], |r| r.get(0))
        .optional()
        .map_err(V1Error::internal)?;
    Ok(raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(V1Error::internal)?
        .unwrap_or_default())
}

fn save(tx: &Transaction<'_>, rows: &BTreeMap<String, Finding>) -> Result<(), V1Error> {
    let raw = serde_json::to_string(rows).map_err(V1Error::internal)?;
    tx.execute(
        "insert into kv(key,value,updated) values (?1,?2,?3) on conflict(key) do update set value=excluded.value, updated=excluded.updated",
        params![KEY, raw, chrono::Utc::now().timestamp()],
    ).map_err(V1Error::internal)?;
    Ok(())
}

pub(in crate::api::v1) fn transition(
    tx: &Transaction<'_>,
    finding: &Finding,
    status: FindingStatus,
    proposal: Option<&str>,
) -> Result<Finding, V1Error> {
    let mut rows = read(tx)?;
    if finding.status != FindingStatus::Open || rows.contains_key(&finding.id) {
        return Err(V1Error::conflict(
            "This finding was already reviewed. Refresh to see its status",
        ));
    }
    let mut reviewed = finding.clone();
    reviewed.status = status;
    reviewed.switch_proposal_id = proposal.map(str::to_owned);
    rows.insert(finding.id.clone(), reviewed.clone());
    save(tx, &rows)?;
    Ok(reviewed)
}

pub(in crate::api::v1) fn resolve(tx: &Transaction<'_>, proposal: &str) -> Result<(), V1Error> {
    let mut rows = read(tx)?;
    if let Some(row) = rows
        .values_mut()
        .find(|f| f.switch_proposal_id.as_deref() == Some(proposal))
    {
        row.status = FindingStatus::Resolved;
        save(tx, &rows)?;
    }
    Ok(())
}

pub(in crate::api::v1) fn dismiss(db: &Db, finding: &Finding) -> Result<Finding, V1Error> {
    if finding.status != FindingStatus::Open {
        return Err(V1Error::conflict(
            "This finding was already reviewed. Refresh to see its status",
        ));
    }
    if let Some(pg) = db.postgres() {
        let mut reviewed = finding.clone();
        reviewed.status = FindingStatus::Dismissed;
        let entry = BTreeMap::from([(&finding.id, &reviewed)]);
        let raw = serde_json::to_string(&entry).map_err(V1Error::internal)?;
        if !pg.add_finding_review(KEY, &finding.id, &raw)? {
            return Err(V1Error::conflict(
                "This finding was already reviewed. Refresh to see its status",
            ));
        }
        return Ok(reviewed);
    }
    let mut conn = db.conn();
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(V1Error::internal)?;
    let row = transition(&tx, finding, FindingStatus::Dismissed, None)?;
    tx.commit().map_err(V1Error::internal)?;
    Ok(row)
}
