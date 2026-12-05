//! Synchronous, read-only contract calculations. The caller supplies usage history and
//! expected cost. Approved contract IDs resolve only against this workspace's ontology.
#![forbid(unsafe_code)]

use super::{App, Ctx, OntologyScope, Out, V1Error, Ws};
use crate::platform::flags::Flag;
use axum::{Json, extract::State};
use chrono::NaiveDate;
use pricelab_core::{contracts, engine};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

const ENGINE_LABEL: &str = "priced by pricelab, not by Stripe";

#[derive(Deserialize)]
#[serde(untagged)]
pub enum ContractRef {
    /// An inline engine contract with its price book, start date and billing terms.
    Inline(Box<engine::Contract>),
    /// ID of a contract in this workspace's approved pricing ontology.
    Saved(String),
}

impl utoipa::PartialSchema for ContractRef {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, OneOfBuilder, Type};
        OneOfBuilder::new()
            .item(
                ObjectBuilder::new()
                    .schema_type(Type::Object)
                    .description(Some("Inline pricing engine contract")),
            )
            .item(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .description(Some("Approved contract ID in this workspace")),
            )
            .into()
    }
}

impl ToSchema for ContractRef {}

impl ContractRef {
    fn resolve(self, ws: &Ws) -> Result<engine::Contract, V1Error> {
        match self {
            Self::Inline(c) => Ok(*c),
            Self::Saved(id) => approved_contracts(ws)?
                .into_iter()
                .find(|c| c.id == id)
                .ok_or_else(|| {
                    V1Error::not_found("No approved contract with that id in this workspace")
                }),
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Period {
    /// Recorded usage through the cutoff, including earlier history for credits and commitments.
    #[schema(value_type = Vec<UsageRecord>)]
    usage: Vec<engine::Usage>,
    /// ISO date through which to issue invoices, measured from the start of the contract.
    #[schema(value_type = String, format = Date)]
    to: NaiveDate,
}

#[allow(dead_code)]
#[derive(ToSchema)]
struct UsageRecord {
    #[schema(value_type = String, format = Date)]
    day: NaiveDate,
    /// Optional UTC time of day for contracts that prorate a price change.
    time: Option<String>,
    meter: String,
    tenant: Option<String>,
    quantity: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContractIn {
    contract: ContractRef,
    period: Period,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WhatIfIn {
    current: ContractRef,
    proposed: ContractRef,
    period: Period,
    /// Cost in the same currency and smallest units as both contract price books.
    cost_cents: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ContractList {
    #[schema(value_type = Vec<Object>)]
    contracts: Vec<engine::Contract>,
}

#[derive(Serialize, ToSchema)]
pub struct ContractOut {
    priced_by: &'static str,
    priced_by_words: &'static str,
    stripe_native: bool,
    #[schema(value_type = Vec<Object>)]
    stripe_mapping: Vec<engine::Mapping>,
    #[schema(value_type = Object)]
    statement: engine::Statement,
}

#[derive(Serialize, ToSchema)]
pub struct WhatIfOut {
    priced_by: &'static str,
    priced_by_words: &'static str,
    current_stripe_native: bool,
    proposed_stripe_native: bool,
    #[schema(value_type = Object)]
    current: contracts::ContractMargin,
    #[schema(value_type = Object)]
    proposed: contracts::ContractMargin,
    change_cents: i64,
    change_pct: f64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplayIn {
    /// One row per contract and recorded period. Each row uses its own supplied usage history.
    rows: Vec<ContractIn>,
}

#[derive(Serialize, ToSchema)]
pub struct ReplayOut {
    rows: Vec<ContractOut>,
}

fn approved_contracts(ws: &Ws) -> Result<Vec<engine::Contract>, V1Error> {
    Ok(crate::ontology::approved(&ws.db)?
        .map(|o| o.pricing.contracts)
        .unwrap_or_default())
}

fn price_error(e: engine::Error) -> V1Error {
    V1Error::bad(e.to_string())
}

fn native(contract: &engine::Contract) -> bool {
    engine::priced_by(&engine::map(contract)) == engine::PricedBy::Stripe
}

pub(super) fn list(ws: &Ws) -> Result<ContractList, V1Error> {
    Ok(ContractList {
        contracts: approved_contracts(ws)?,
    })
}

pub(super) fn contract(ws: &Ws, input: ContractIn) -> Result<ContractOut, V1Error> {
    let contract = input.contract.resolve(ws)?;
    let statement =
        engine::statement(&contract, &input.period.usage, input.period.to).map_err(price_error)?;
    let stripe_mapping = engine::map(&contract);
    Ok(ContractOut {
        priced_by: "pricelab",
        priced_by_words: ENGINE_LABEL,
        stripe_native: engine::priced_by(&stripe_mapping) == engine::PricedBy::Stripe,
        stripe_mapping,
        statement,
    })
}

pub(super) fn compare(ws: &Ws, input: WhatIfIn) -> Result<WhatIfOut, V1Error> {
    let current = input.current.resolve(ws)?;
    let proposed = input.proposed.resolve(ws)?;
    if current.list.currency != proposed.list.currency || input.cost_cents < 0 {
        return Err(V1Error::bad(
            "Use the same currency for both contracts, with a nonnegative cost in that currency",
        ));
    }
    let mut out = contracts::what_if(
        &current,
        &proposed,
        &input.period.usage,
        input.cost_cents,
        input.period.to,
    )
    .map_err(price_error)?;
    // The compatibility words from core describe mappability. These amounts came from the engine.
    for row in [&mut out.current, &mut out.proposed] {
        row.priced_by = engine::PricedBy::Engine;
        row.priced_by_words = ENGINE_LABEL.into();
    }
    Ok(WhatIfOut {
        priced_by: "pricelab",
        priced_by_words: ENGINE_LABEL,
        current_stripe_native: native(&current),
        proposed_stripe_native: native(&proposed),
        current: out.current,
        proposed: out.proposed,
        change_cents: out.change_cents,
        change_pct: out.change_pct,
    })
}

pub(super) fn replay(ws: &Ws, input: ReplayIn) -> Result<ReplayOut, V1Error> {
    if !(1..=100).contains(&input.rows.len()) {
        return Err(V1Error::bad("Send 1 to 100 contract replay rows"));
    }
    let rows = input
        .rows
        .into_iter()
        .map(|row| contract(ws, row))
        .collect::<Result<_, _>>()?;
    Ok(ReplayOut { rows })
}

/// List approved contracts in this workspace. Requires the `what_if` flag.
#[utoipa::path(get, path = "/v1/contracts", tag = "decide",
    responses((status = 200, body = ContractList), (status = 403, body = super::error::ErrorBody)),
    security(("api_key" = ["ontology:read"])))]
pub async fn contracts(State(app): State<App>, c: Ctx<OntologyScope>) -> Out<ContractList> {
    super::need_flag(&app, &c.ws, Flag::WhatIf).await?;
    Ok(Json(list(&c.ws)?))
}

/// Validate a contract and return its engine-priced invoice lines through a cutoff date.
#[utoipa::path(post, path = "/v1/contracts", tag = "decide",
    request_body = ContractIn,
    responses((status = 200, body = ContractOut), (status = 400, body = super::error::ErrorBody),
        (status = 403, body = super::error::ErrorBody), (status = 404, body = super::error::ErrorBody)),
    security(("api_key" = ["ontology:read"])))]
pub async fn calculate(
    State(app): State<App>,
    c: Ctx<OntologyScope>,
    Json(input): Json<ContractIn>,
) -> Out<ContractOut> {
    super::need_flag(&app, &c.ws, Flag::WhatIf).await?;
    Ok(Json(contract(&c.ws, input)?))
}

/// Compare two contracts on the same recorded usage and cost.
#[utoipa::path(post, path = "/v1/whatif", tag = "decide",
    request_body = WhatIfIn,
    responses((status = 200, body = WhatIfOut), (status = 400, body = super::error::ErrorBody),
        (status = 403, body = super::error::ErrorBody), (status = 404, body = super::error::ErrorBody)),
    security(("api_key" = ["ontology:read"])))]
pub async fn what_if(
    State(app): State<App>,
    c: Ctx<OntologyScope>,
    Json(input): Json<WhatIfIn>,
) -> Out<WhatIfOut> {
    super::need_flag(&app, &c.ws, Flag::WhatIf).await?;
    Ok(Json(compare(&c.ws, input)?))
}

/// Replay up to 100 contract periods through the pricing engine.
#[utoipa::path(post, path = "/v1/replay", tag = "decide",
    request_body = ReplayIn,
    responses((status = 200, body = ReplayOut), (status = 400, body = super::error::ErrorBody),
        (status = 403, body = super::error::ErrorBody), (status = 404, body = super::error::ErrorBody)),
    security(("api_key" = ["ontology:read"])))]
pub async fn contract_replay(
    State(app): State<App>,
    c: Ctx<OntologyScope>,
    Json(input): Json<ReplayIn>,
) -> Out<ReplayOut> {
    super::need_flag(&app, &c.ws, Flag::WhatIf).await?;
    Ok(Json(replay(&c.ws, input)?))
}
