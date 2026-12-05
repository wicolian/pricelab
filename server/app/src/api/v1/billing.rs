//! Two transports for a complete, workspace-bound billing import.
#![forbid(unsafe_code)]

use super::{
    App, Ctx, WriteScope, Ws, audit,
    error::{self, Code, V1Error},
};
use crate::{
    csv_billing::{self, Bundle, RowError},
    platform::flags::Flag,
};
use axum::{
    Json,
    extract::{Multipart, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use utoipa::ToSchema;

pub const UPLOAD: &str = "/v1/billing/csv";
pub const PUSH: &str = "/v1/billing/push";

#[allow(dead_code)] // Describes the multipart form in OpenAPI.
#[derive(ToSchema)]
#[schema(as = BillingImportFiles)]
struct CsvFiles {
    /// UTC date (YYYY-MM-DD) at the end of the imported window.
    as_of: String,
    #[schema(value_type = String, format = Binary)]
    customers: String,
    #[schema(value_type = String, format = Binary)]
    prices: String,
    #[schema(value_type = String, format = Binary)]
    invoices: String,
    #[schema(value_type = String, format = Binary)]
    usage: String,
    #[schema(value_type = Option<String>, format = Binary)]
    invoice_lines: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = BillingImportReceipt)]
pub struct Receipt {
    source: &'static str,
    import_id: String,
    as_of: String,
    customers: usize,
    invoices: usize,
    usage_rows: usize,
}

#[allow(dead_code)]
#[derive(ToSchema)]
#[schema(as = BillingImportInvalidRows)]
struct InvalidRows {
    error: Details,
    code: Code,
}

#[allow(dead_code)]
#[derive(ToSchema)]
#[schema(as = BillingImportErrorDetails)]
struct Details {
    code: Code,
    message: String,
    issues: Vec<RowError>,
}

pub fn need_csv(ws: &Ws) -> Result<(), V1Error> {
    if ws.billing.id() == csv_billing::ID {
        return Ok(());
    }
    Err(V1Error::conflict(
        "Use a workspace configured for CSV billing",
    ))
}

fn invalid_row(e: &RowError) -> Response {
    tracing::info!(target: "pricelab::csv_billing", file = e.file, row = e.row, column = e.column, "billing row rejected");
    let mut body = error::body(
        Code::BadRequest,
        "Correct the indicated row and send the full import again",
    );
    body["error"]["issues"] = json!([e]);
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

fn invalid_multipart(status: StatusCode) -> Response {
    V1Error::new(
        status,
        Code::for_status(status),
        "Send the required CSV files as a multipart form within the body limit",
    )
    .into_response()
}

/// Replace billing data using four CSV files and optional metered invoice lines.
#[utoipa::path(post, path = "/v1/billing/csv", tag = "connect",
    request_body(content = CsvFiles, content_type = "multipart/form-data"),
    params(("Idempotency-Key" = Option<String>, Header, description = "Replay a previously accepted request on SQLite")),
    responses((status = 200, body = Receipt), (status = 400, body = error::ErrorBody),
        (status = 403, body = error::ErrorBody), (status = 409, body = error::ErrorBody),
        (status = 413, body = error::ErrorBody), (status = 422, body = InvalidRows)),
    security(("api_key" = ["write"])))]
pub async fn upload(
    State(app): State<App>,
    c: Ctx<WriteScope>,
    mut form: Multipart,
) -> Result<Json<Receipt>, Response> {
    let mut files = BTreeMap::new();
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|error| invalid_multipart(error.status()))?
    {
        let name = match field.name() {
            Some(
                n @ ("as_of" | "customers" | "prices" | "invoices" | "usage" | "invoice_lines"),
            ) => n,
            _ => {
                return Err(
                    V1Error::bad("Use the documented multipart field names").into_response()
                );
            }
        }
        .to_string();
        if files.contains_key(&name) {
            return Err(V1Error::bad(format!("Send one {name} part")).into_response());
        }
        let bytes = field
            .bytes()
            .await
            .map_err(|error| invalid_multipart(error.status()))?;
        files.insert(name, bytes.to_vec());
    }
    let as_of = files
        .remove("as_of")
        .ok_or_else(|| V1Error::bad("Send the as_of date").into_response())?;
    let as_of = String::from_utf8(as_of)
        .map_err(|_| V1Error::bad("Send the as_of date as UTF-8").into_response())?;
    let bundle = csv_billing::read_csv(as_of, &files).map_err(|error| invalid_row(&error))?;
    import(&app, &c, bundle, true).await
}

/// Replace billing data with typed JSON rows in one API request.
#[utoipa::path(post, path = "/v1/billing/push", tag = "connect",
    request_body = Bundle,
    params(("Idempotency-Key" = Option<String>, Header, description = "Replay a previously accepted request on SQLite")),
    responses((status = 200, body = Receipt), (status = 400, body = error::ErrorBody),
        (status = 403, body = error::ErrorBody), (status = 409, body = error::ErrorBody),
        (status = 413, body = error::ErrorBody), (status = 422, body = InvalidRows)),
    security(("api_key" = ["write"])))]
pub async fn push(
    State(app): State<App>,
    c: Ctx<WriteScope>,
    Json(bundle): Json<Bundle>,
) -> Result<Json<Receipt>, Response> {
    import(&app, &c, bundle, false).await
}

async fn import(
    app: &App,
    c: &Ctx<WriteScope>,
    bundle: Bundle,
    is_csv: bool,
) -> Result<Json<Receipt>, Response> {
    let dataset = csv_billing::prepare(&bundle, is_csv).map_err(|error| invalid_row(&error))?;
    {
        let _guard = c.ws.syncing.lock().await;
        super::need_flag(app, &c.ws, Flag::CsvBilling)
            .await
            .map_err(IntoResponse::into_response)?;
        csv_billing::publish(&c.ws.db, &dataset)
            .map_err(|e| V1Error::internal(e).into_response())?;
    }
    let receipt = Receipt {
        source: csv_billing::ID,
        import_id: dataset.revision,
        as_of: bundle.as_of,
        customers: bundle.customers.len(),
        invoices: bundle.invoices.len(),
        usage_rows: bundle.usage.len(),
    };
    audit(
        app,
        &c.ws,
        &c.who,
        "billing.imported",
        "workspace",
        &c.ws.id,
        json!(&receipt),
    )
    .await;
    tracing::info!(target: "pricelab::csv_billing", workspace = %crate::platform::handle(&c.ws.id),
        import_id = %receipt.import_id, customers = receipt.customers, invoices = receipt.invoices,
        usage_rows = receipt.usage_rows, "billing import published");
    Ok(Json(receipt))
}

#[cfg(test)]
mod tests;
