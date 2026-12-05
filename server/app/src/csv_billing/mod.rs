//! Workspace-local, read-only billing from a complete imported ledger.
#![forbid(unsafe_code)]

mod tables;

use crate::{db::Db, sync::Snapshot};
use anyhow::{Result, anyhow};
use pricelab_core::{
    connector::{BillingSource, BoxFuture},
    levers::{Facts, LeverSource},
};
use serde::{Deserialize, Serialize};

pub use tables::{Bundle, RowError, prepare, read_csv};

pub const ID: &str = "csv";
pub const STORE: &str = "csv_billing";
pub const ACCOUNT: &str = "billing_csv";

#[derive(Serialize, Deserialize)]
pub struct Dataset {
    pub revision: String,
    pub snapshot: Snapshot,
    pub facts: Facts,
}

pub struct CsvBilling(pub Db);

impl BillingSource for CsvBilling {
    fn id(&self) -> &str {
        ID
    }

    fn read(&self) -> BoxFuture<'_, Result<Snapshot>> {
        Box::pin(async {
            let mut snapshot = self
                .0
                .get::<Dataset>(STORE)?
                .ok_or_else(|| {
                    anyhow!("Import billing on /v1/billing/csv or /v1/billing/push first")
                })?
                .snapshot;
            snapshot.synced_at = chrono::Utc::now().timestamp();
            Ok(snapshot)
        })
    }
}

impl LeverSource for Dataset {
    fn facts<'a>(&'a self, _snap: &'a Snapshot) -> BoxFuture<'a, Result<Facts>> {
        Box::pin(async { Ok(self.facts.clone()) })
    }
}

pub fn source_mode() -> Result<bool> {
    match std::env::var("PRICELAB_BILLING_SOURCE").as_deref() {
        Ok("csv") => Ok(true),
        Ok("stripe" | "") | Err(std::env::VarError::NotPresent) => Ok(false),
        _ => anyhow::bail!("PRICELAB_BILLING_SOURCE must be stripe or csv"),
    }
}

pub fn matches_revision(raw: Option<&str>, expected: &str) -> Result<bool> {
    #[derive(Deserialize)]
    struct Revision {
        revision: String,
    }
    Ok(raw
        .map(serde_json::from_str::<Revision>)
        .transpose()?
        .is_some_and(|r| r.revision == expected))
}

pub fn publish(db: &Db, dataset: &Dataset) -> Result<crate::margin::Analysis> {
    save(db, dataset, dataset.snapshot.clone(), false)
}

pub async fn refresh(ws: &crate::api::Ws) -> Result<crate::margin::Analysis> {
    let dataset = ws
        .db
        .get::<Dataset>(STORE)?
        .ok_or_else(|| anyhow!("Import billing on /v1/billing/csv or /v1/billing/push first"))?;
    let snapshot = ws.billing.read().await?;
    save(&ws.db, &dataset, snapshot, true)
}

fn save(
    db: &Db,
    dataset: &Dataset,
    mut snapshot: Snapshot,
    refresh: bool,
) -> Result<crate::margin::Analysis> {
    let start = std::time::Instant::now();
    crate::sync::attach_costs(&mut snapshot.customers, &snapshot.windows, db)?;
    let analysis = crate::margin::analyse(&snapshot, db)?;
    snapshot.took_ms = start.elapsed().as_millis();
    anyhow::ensure!(
        db.put_csv_margin(dataset, &snapshot, &analysis, refresh)?,
        "The billing import changed. Run sync again"
    );
    Ok(analysis)
}

/// Attach source-accurate wording to the existing detector output.
pub fn label_findings(report: &mut pricelab_core::levers::Report) {
    use pricelab_core::levers::Lever;
    fn label(text: &mut String) {
        *text = text
            .replace("Stripe's usage", "imported usage")
            .replace("Stripe meter", "imported meter")
            .replace("Stripe billed", "the imported invoices billed")
            .replace("and Stripe were", "and imported billing were");
    }
    for finding in &mut report.findings {
        if finding.lever == Lever::Unbilled {
            label(&mut finding.explanation);
            label(&mut finding.action.steps);
            if finding.action.kind == "draft_invoice_item" {
                finding.action.steps =
                    "Review the missing units and any adjustment in your billing system.".into();
                finding.action.route.clear();
            }
        }
    }
    for status in &mut report.statuses {
        match status.lever {
            Lever::Discounts => {
                status.reason = "CSV billing has no discount or trial term evidence".into();
                status.fix = Some("Review discounts and trials in your billing system".into());
            }
            Lever::Unbilled => {
                label(&mut status.reason);
                status.fix.iter_mut().for_each(label);
                status.notes.iter_mut().for_each(label);
            }
            _ => {}
        }
    }
}
