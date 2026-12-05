//! File-based infrastructure costs owned by one workspace.
#![forbid(unsafe_code)]

pub mod allocation;
pub mod finding_parts;
pub mod import;

use self::allocation::{Allocation, CloudAllocationRules};
use crate::{api::Ws, db::Db};
use chrono::{NaiveDate, NaiveTime};
use pricelab_core::{
    connector::{BoxFuture, CostSource},
    snapshot::Snapshot,
    sources::{CostLine, Dim, DimKind, Provider, SourceView},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;

pub const MAX_FILES: usize = 24;
const MAX_WORKSPACE_ROWS: usize = 20_000;
const MAX_WORKSPACE_CSV_BYTES: usize = 12 * 1_048_576;
const STORE: &str = "cloud_cost_v1";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize, ToSchema)]
pub enum CloudExportFormat {
    #[serde(rename = "aws_cur_csv")]
    AwsCur,
    #[serde(rename = "azure_actual_csv")]
    AzureActual,
    #[serde(rename = "azure_amortized_csv")]
    AzureAmortized,
}

impl CloudExportFormat {
    fn provider(self) -> &'static str {
        match self {
            Self::AwsCur => "aws_cur",
            Self::AzureActual | Self::AzureAmortized => "azure_cost",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct CloudExportReceipt {
    pub source: String,
    /// UTC calendar month represented as its first date.
    #[schema(value_type = String, format = Date)]
    pub period: NaiveDate,
    pub format: CloudExportFormat,
    pub total_cents: i64,
    pub rows: usize,
    pub file_sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Export {
    pub receipt: CloudExportReceipt,
    csv_bytes: usize,
    rows: Vec<Row>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Row {
    number: u32,
    day: NaiveDate,
    cents: i64,
    tags: BTreeMap<String, String>,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Store {
    revision: u64,
    pub rules: CloudAllocationRules,
    pub files: Vec<Export>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Database(#[from] anyhow::Error),
    #[error(
        "The workspace can hold 24 files, 20000 cost rows and 12 MiB of decoded CSV. Replacing a file uses its existing slot"
    )]
    Capacity,
    #[error("This export is already loaded for that month under another source")]
    DuplicateFile,
    #[error("Use a separate source name for each cloud provider")]
    OtherProvider,
    #[error("Cloud costs changed while saving. Try again")]
    ConcurrentWrite,
}

impl Store {
    pub fn open(db: &Db) -> Result<Self, StoreError> {
        Ok(db.get(STORE)?.unwrap_or_default())
    }

    fn update(
        db: &Db,
        apply: impl Fn(&mut Self) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        for _ in 0..8 {
            let saved: Option<Self> = db.get(STORE)?;
            let previous = saved.as_ref().map(|s| s.revision);
            let mut state = saved.unwrap_or_default();
            apply(&mut state)?;
            state.revision = state
                .revision
                .checked_add(1)
                .ok_or(StoreError::ConcurrentWrite)?;
            if db.put_if(
                STORE,
                |s: Option<Self>| s.map(|s| s.revision) == previous,
                &state,
            )? {
                return Ok(());
            }
        }
        Err(StoreError::ConcurrentWrite)
    }

    pub fn put_file(db: &Db, file: &Export) -> Result<(), StoreError> {
        Self::update(db, |s| {
            let next = &file.receipt;
            for saved in &s.files {
                let old = &saved.receipt;
                if old.source == next.source && old.format.provider() != next.format.provider() {
                    return Err(StoreError::OtherProvider);
                }
                if old.source != next.source
                    && old.period == next.period
                    && old.file_sha256 == next.file_sha256
                    && old.format.provider() == next.format.provider()
                {
                    return Err(StoreError::DuplicateFile);
                }
            }
            s.files
                .retain(|f| f.receipt.source != next.source || f.receipt.period != next.period);
            if s.files.len() >= MAX_FILES
                || s.files.iter().map(|f| f.rows.len()).sum::<usize>() + file.rows.len()
                    > MAX_WORKSPACE_ROWS
                || s.files.iter().map(|f| f.csv_bytes).sum::<usize>() + file.csv_bytes
                    > MAX_WORKSPACE_CSV_BYTES
            {
                return Err(StoreError::Capacity);
            }
            s.files.push(file.clone());
            Ok(())
        })
    }

    pub fn put_rules(db: &Db, rules: &CloudAllocationRules) -> Result<(), StoreError> {
        Self::update(db, |s| {
            s.rules = rules.clone();
            Ok(())
        })
    }
}

/// Uploads read from the request body supplied by the workspace. The same
/// adapter feeds attributed cost lines into margin after applying its rules.
struct FileCostSource<'a> {
    allocations: &'a [Allocation<'a>],
    provider: Provider,
}

impl CostSource for FileCostSource<'_> {
    fn id(&self) -> &str {
        self.provider.id()
    }

    fn collect(&self, from: i64, to: i64) -> BoxFuture<'_, (SourceView, Vec<CostLine>)> {
        Box::pin(async move {
            let lines: Vec<_> = self
                .allocations
                .iter()
                .filter_map(|a| {
                    let day = day_start(a.evidence.day);
                    let customer = a.customer?;
                    (from <= day && day < to).then(|| CostLine {
                        provider: self.provider,
                        day,
                        cost_micros: a.evidence.amount_cents * 10_000,
                        model: a.evidence.rule.label(),
                        tokens: 0,
                        requests: 0,
                        dims: vec![Dim {
                            kind: DimKind::User,
                            id: customer.into(),
                            name: String::new(),
                        }],
                    })
                })
                .collect();
            let view = SourceView {
                id: self.id().into(),
                name: "Cloud cost exports".into(),
                state: "connected".into(),
                cost_micros: lines.iter().map(|l| l.cost_micros).sum(),
                lines: lines.len(),
                ..SourceView::default()
            };
            (view, lines)
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MarginError {
    #[error(transparent)]
    Storage(#[from] StoreError),
    #[error(transparent)]
    Allocation(#[from] allocation::AllocationError),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub struct Impact {
    pub costs: BTreeMap<String, pricelab_core::margin::InfrastructureCost>,
    pub findings: Vec<finding_parts::FindingParts>,
}

pub async fn impact(ws: &Ws, snapshot: &Snapshot) -> Result<Option<Impact>, MarginError> {
    let store = Store::open(&ws.db)?;
    let Some((first, last)) = snapshot.windows.first().zip(snapshot.windows.last()) else {
        return Ok(None);
    };
    let files: Vec<_> = store
        .files
        .iter()
        .filter(|f| {
            f.rows
                .iter()
                .any(|r| (first.start..last.end).contains(&day_start(r.day)))
        })
        .collect();
    if files.is_empty() {
        return Ok(None);
    }
    let allocations = allocation::allocate(files, &store.rules, Some(snapshot))?;
    let provider = Provider::register("cloud_cost")?;
    let source = FileCostSource {
        allocations: &allocations,
        provider,
    };
    let (_, lines) = source.collect(first.start, last.end).await;
    if lines.is_empty() {
        return Ok(None);
    }
    let mut costs: BTreeMap<String, pricelab_core::margin::InfrastructureCost> = BTreeMap::new();
    let (week_start, week_end) = pricelab_core::margin::week_range(snapshot);
    for line in lines {
        let Some(window) = snapshot
            .windows
            .iter()
            .position(|w| (w.start..w.end).contains(&line.day))
        else {
            continue;
        };
        let Some(customer) = line.dims.first() else {
            continue;
        };
        let costs = costs.entry(customer.id.clone()).or_insert_with(|| {
            pricelab_core::margin::InfrastructureCost {
                by_window: vec![0; snapshot.windows.len()],
                week_cents: 0,
            }
        });
        let cents = line.cost_micros / 10_000;
        costs.by_window[window] += cents;
        if (week_start..week_end).contains(&line.day) {
            costs.week_cents += cents;
        }
    }
    let target = crate::api::target_margin(ws);
    let findings = finding_parts::findings(snapshot, &costs, &allocations, target);
    Ok(Some(Impact { costs, findings }))
}

fn day_start(day: NaiveDate) -> i64 {
    day.and_time(NaiveTime::MIN).and_utc().timestamp()
}

pub fn valid_slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests;
