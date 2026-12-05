//! Workspace cloud costs over HTTP and MCP.
#![forbid(unsafe_code)]

use super::{
    App, Ctx, Out, ReadScope, V1Error, WriteScope,
    error::Code,
    page::{PageQuery, page},
};
use crate::cloud_cost::{
    CloudExportFormat, CloudExportReceipt, Store, StoreError,
    allocation::{self, CloudAllocationEvidence, CloudAllocationRules},
    import::{self, CloudRowError, ImportError},
};
use axum::{
    Json,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use utoipa::{IntoParams, ToSchema};

pub(super) const UPLOAD: &str = "/v1/cloud-cost/sources/{source}/{period}/{format}";
pub(super) const SOURCES: &str = "/v1/cloud-cost/sources";
pub(super) const RULES: &str = "/v1/cloud-cost/allocation-rules";
pub(super) const ALLOCATIONS: &str = "/v1/cloud-cost/allocations";

fn store_error(error: StoreError) -> V1Error {
    match error {
        StoreError::Database(error) => V1Error::internal(error),
        _ => V1Error::conflict(error.to_string()),
    }
}

#[derive(Serialize, ToSchema)]
pub(super) struct ImportFailure {
    error: super::error::ErrorDetail,
    code: Code,
    row_error: CloudRowError,
}

#[derive(ToSchema)]
#[schema(format = Binary)]
struct CloudExportBytes(#[allow(dead_code, reason = "OpenAPI request body schema")] String);

fn import_error(error: ImportError) -> Response {
    match error {
        ImportError::Row(row_error) => {
            tracing::info!(row = row_error.row, reason = %row_error.reason, "cloud cost row refused");
            let code = Code::BadRequest;
            let error = super::error::ErrorDetail {
                code,
                message: row_error.to_string(),
            };
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(ImportFailure {
                    error,
                    code,
                    row_error,
                }),
            )
                .into_response()
        }
        ImportError::Limit => V1Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            Code::PayloadTooLarge,
            error.to_string(),
        )
        .into_response(),
        ImportError::UnsupportedFormat => V1Error::bad(error.to_string()).into_response(),
    }
}

/// Replace the complete export for this source and UTC month. Upload raw CSV or gzip CSV,
/// up to 1 MiB (4 MiB decoded), 10,000 rows and 512 columns. Charges must be in USD.
#[utoipa::path(put, path = "/v1/cloud-cost/sources/{source}/{period}/{format}", tag = "connect",
    params(("source" = String, Path, description = "Stable name for this billing scope"),
           ("period" = String, Path, description = "UTC calendar month, YYYY-MM"),
           ("format" = CloudExportFormat, Path)),
    request_body(content(
        (String = "text/csv"),
        (inline(CloudExportBytes) = "application/gzip"),
        (inline(CloudExportBytes) = "application/octet-stream"),
    )),
    responses((status = 200, body = CloudExportReceipt),
              (status = 400, body = super::error::ErrorBody),
              (status = 403, body = super::error::ErrorBody),
              (status = 409, body = super::error::ErrorBody),
              (status = 413, body = super::error::ErrorBody),
              (status = 422, body = ImportFailure)),
    security(("api_key" = ["write"])))]
pub(super) async fn upload(
    State(app): State<App>,
    c: Ctx<WriteScope>,
    Path((source, period, format)): Path<(String, String, CloudExportFormat)>,
    request: Request,
) -> Result<Json<CloudExportReceipt>, Response> {
    if !crate::cloud_cost::valid_slug(&source) {
        return Err(V1Error::bad(
            "Source must be a slug of 1 to 64 lowercase letters, digits, hyphens or underscores",
        )
        .into_response());
    }
    let period = import::period(&period)
        .ok_or_else(|| V1Error::bad("Send a UTC calendar month as YYYY-MM").into_response())?;
    let raw = to_bytes(request.into_body(), import::MAX_UPLOAD_BYTES)
        .await
        .map_err(|_| {
            V1Error::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                Code::PayloadTooLarge,
                "The upload exceeds 1 MiB",
            )
            .into_response()
        })?;
    let workspace = c.ws.clone();
    // Decode outside the async executor. Only a complete validated file is written.
    let receipt = tokio::task::spawn_blocking(move || {
        let file = import::read(&raw, source, period, format).map_err(import_error)?;
        Store::put_file(&workspace.db, &file).map_err(|e| store_error(e).into_response())?;
        Ok::<_, Response>(file.receipt)
    })
    .await
    .map_err(|e| V1Error::internal(e).into_response())??;
    tracing::info!(workspace = %crate::platform::handle(&c.ws.id), rows = receipt.rows, "cloud cost export stored");
    super::audit(&app, &c.ws, &c.who, "cloud_cost.uploaded", "cloud_cost_export", &receipt.source,
        json!({"period": receipt.period, "file_sha256": receipt.file_sha256, "format": receipt.format, "rows": receipt.rows})).await;
    Ok(Json(receipt))
}

#[derive(Serialize, ToSchema)]
pub(super) struct SourcesOut {
    data: Vec<CloudExportReceipt>,
    has_more: bool,
    next_cursor: Option<String>,
}

/// List complete uploaded files, their cost basis and signed USD totals.
#[utoipa::path(get, path = "/v1/cloud-cost/sources", tag = "see", params(PageQuery),
    responses((status = 200, body = SourcesOut), (status = 403, body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub(super) async fn sources(c: Ctx<ReadScope>, Query(query): Query<PageQuery>) -> Out<SourcesOut> {
    let state = Store::open(&c.ws.db).map_err(store_error)?;
    let files = state.files.into_iter().map(|f| f.receipt).collect();
    let page = page(files, |f| (f.source.clone(), f.period), &query)?;
    Ok(Json(SourcesOut {
        data: page.data,
        has_more: page.has_more,
        next_cursor: page.next_cursor,
    }))
}

/// Read the ordered allocation rules stored for this workspace.
#[utoipa::path(get, path = "/v1/cloud-cost/allocation-rules", tag = "see",
    responses((status = 200, body = CloudAllocationRules), (status = 403, body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub(super) async fn get_rules(c: Ctx<ReadScope>) -> Out<CloudAllocationRules> {
    Ok(Json(Store::open(&c.ws.db).map_err(store_error)?.rules))
}

/// Replace all allocation rules in order. Unmatched amounts stay unallocated.
#[utoipa::path(put, path = "/v1/cloud-cost/allocation-rules", tag = "connect",
    request_body = CloudAllocationRules,
    responses((status = 200, body = CloudAllocationRules), (status = 400, body = super::error::ErrorBody),
              (status = 403, body = super::error::ErrorBody), (status = 422, body = super::error::ErrorBody)),
    security(("api_key" = ["write"])))]
pub(super) async fn put_rules(
    State(app): State<App>,
    c: Ctx<WriteScope>,
    Json(rules): Json<CloudAllocationRules>,
) -> Out<CloudAllocationRules> {
    rules.validate().map_err(V1Error::bad)?;
    Store::put_rules(&c.ws.db, &rules).map_err(store_error)?;
    super::audit(
        &app,
        &c.ws,
        &c.who,
        "cloud_cost.rules_changed",
        "cloud_cost_rules",
        "ordered",
        json!({"rules": rules.rules.len()}),
    )
    .await;
    Ok(Json(rules))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(super) struct AllocationQuery {
    /// The UTC calendar month (YYYY-MM).
    period: String,
    /// A customer ID, or omit to see all allocations including unallocated.
    customer: Option<String>,
    /// Number of evidence entries on a page, from 1 to 100.
    limit: Option<usize>,
    cursor: Option<String>,
}

#[derive(Serialize, ToSchema)]
struct AllocationTotal {
    /// Null is the explicit unallocated row.
    customer: Option<String>,
    amount_cents: i64,
}

#[derive(Serialize, ToSchema)]
struct EvidenceRow {
    customer: Option<String>,
    #[serde(flatten)]
    evidence: CloudAllocationEvidence,
}

#[derive(Serialize, ToSchema)]
pub(super) struct AllocationOut {
    #[schema(value_type = String, format = Date)]
    period: NaiveDate,
    /// Totals cover the whole workspace month, even when filtered by customer.
    file_total_cents: i64,
    allocated_cents: i64,
    unallocated_cents: i64,
    data: Vec<AllocationTotal>,
    evidence: Vec<EvidenceRow>,
    has_more: bool,
    next_cursor: Option<String>,
}

/// Read signed monthly infrastructure costs and their row and rule evidence.
#[utoipa::path(get, path = "/v1/cloud-cost/allocations", tag = "see", params(AllocationQuery),
    responses((status = 200, body = AllocationOut), (status = 400, body = super::error::ErrorBody),
              (status = 403, body = super::error::ErrorBody), (status = 404, body = super::error::ErrorBody),
              (status = 409, body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub(super) async fn get_allocations(
    c: Ctx<ReadScope>,
    Query(query): Query<AllocationQuery>,
) -> Out<AllocationOut> {
    Ok(Json(read(&c.ws, query)?))
}

pub(super) fn read(ws: &super::Ws, query: AllocationQuery) -> Result<AllocationOut, V1Error> {
    let period = import::period(&query.period)
        .ok_or_else(|| V1Error::bad("Send a UTC calendar month as YYYY-MM"))?;
    let store = Store::open(&ws.db).map_err(store_error)?;
    let snap: Option<crate::sync::Snapshot> = ws.db.get("snapshot")?;
    if let Some(id) = query.customer.as_deref()
        && !snap
            .as_ref()
            .is_some_and(|s| s.customers.iter().any(|c| c.id == id))
    {
        return Err(V1Error::not_found(
            "No customer with that id in this workspace",
        ));
    }
    let files: Vec<_> = store
        .files
        .iter()
        .filter(|f| f.receipt.period == period)
        .collect();
    let file_total_cents = files.iter().map(|f| f.receipt.total_cents).sum();
    let allocations = allocation::allocate(files, &store.rules, snap.as_ref())
        .map_err(|e| V1Error::conflict(e.to_string()))?;
    let mut totals = BTreeMap::new();
    let mut evidence = Vec::new();
    for entry in allocations {
        *totals.entry(entry.customer).or_insert(0_i64) += entry.evidence.amount_cents;
        if query
            .customer
            .as_deref()
            .is_none_or(|id| entry.customer == Some(id))
        {
            evidence.push(EvidenceRow {
                customer: entry.customer.map(str::to_string),
                evidence: entry.evidence,
            });
        }
    }
    let allocated_cents = totals
        .iter()
        .filter(|(customer, _)| customer.is_some())
        .map(|(_, cents)| cents)
        .sum();
    let unallocated_cents = totals.get(&None).copied().unwrap_or_default();
    let data = totals
        .into_iter()
        .filter(|(customer, _)| {
            query
                .customer
                .as_deref()
                .is_none_or(|id| *customer == Some(id))
        })
        .map(|(customer, amount_cents)| AllocationTotal {
            customer: customer.map(str::to_string),
            amount_cents,
        })
        .collect();
    let page = page(
        evidence,
        |r| {
            (
                r.evidence.source.clone(),
                r.evidence.row,
                r.customer.clone(),
            )
        },
        &PageQuery {
            limit: query.limit,
            cursor: query.cursor,
        },
    )?;
    Ok(AllocationOut {
        period,
        file_total_cents,
        allocated_cents,
        unallocated_cents,
        data,
        evidence: page.data,
        has_more: page.has_more,
        next_cursor: page.next_cursor,
    })
}

pub(super) fn mcp_input() -> Value {
    json!({"type":"object","required":["period"],"additionalProperties":false,"properties":{
        "period":{"type":"string","description":"UTC calendar month (YYYY-MM)"},
        "customer":{"type":"string","description":"Optional workspace customer id"},
        "limit":{"type":"integer","minimum":1,"maximum":100},
        "cursor":{"type":"string"}
    }})
}

pub(super) async fn margin_analysis(
    app: &App,
    ws: &super::Ws,
    baseline: crate::margin::Analysis,
) -> Result<
    (
        crate::margin::Analysis,
        Vec<crate::cloud_cost::finding_parts::FindingParts>,
    ),
    V1Error,
> {
    use crate::cloud_cost::{MarginError, impact};
    use crate::platform::flags::Flag;
    if !app.gov.flag_on(Flag::CloudCost, &ws.id).await {
        return Ok((baseline, Vec::new()));
    }
    let Some(snapshot) = ws.db.get::<crate::sync::Snapshot>("snapshot")? else {
        return Ok((baseline, Vec::new()));
    };
    let impact = impact(ws, &snapshot).await.map_err(|error| match error {
        MarginError::Allocation(error) => V1Error::conflict(error.to_string()),
        _ => V1Error::internal(error),
    })?;
    let Some(impact) = impact else {
        return Ok((baseline, Vec::new()));
    };
    let (from, to) = crate::margin::week_range(&snapshot);
    let policy = ws.db.spend_policy()?;
    let week = ws.db.costs_with_policy(from, to, &policy)?;
    let mut analysis = pricelab_core::margin::analyse_with_infrastructure(
        &snapshot,
        &week,
        baseline.alarm.checked_at,
        &impact.costs,
    );
    analysis.cost_sources = ws.db.cost_sources(&policy)?;
    Ok((analysis, impact.findings))
}
