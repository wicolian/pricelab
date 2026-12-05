//! Synchronous, read-only contract calculations. The caller supplies usage history and
//! expected cost. Approved contract IDs resolve only against this workspace's ontology.
#![forbid(unsafe_code)]

mod schema;

use super::{App, Ctx, KeyMaker, OntologyScope, Out, Principal, V1Error, Ws, error::Code};
use crate::platform::flags::Flag;
use crate::platform::roles::EDITORS;
use axum::{Json, extract::State, http::StatusCode};
use chrono::NaiveDate;
use pricelab_core::{contracts, engine};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
            .item(<schema::InlineContract as utoipa::PartialSchema>::schema())
            .item(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .description(Some("Approved contract ID in this workspace")),
            )
            .into()
    }
}

impl ToSchema for ContractRef {
    fn schemas(
        schemas: &mut Vec<(
            String,
            utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>,
        )>,
    ) {
        schema::InlineContract::schemas(schemas);
    }
}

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
    /// Cost in minor units for contracts that use the same single currency.
    #[schema(minimum = 0)]
    cost_cents: Option<i64>,
    /// One nonnegative cost in minor units per currency across the two contracts.
    cost_by_currency: Option<BTreeMap<String, i64>>,
}

#[derive(Serialize, ToSchema)]
pub struct ContractList {
    #[schema(value_type = Vec<schema::InlineContract>)]
    contracts: Vec<engine::Contract>,
}

#[derive(Serialize, ToSchema)]
pub struct ContractOut {
    priced_by: &'static str,
    priced_by_words: &'static str,
    stripe_native: bool,
    #[schema(value_type = Vec<Object>)]
    stripe_mapping: Vec<engine::Mapping>,
    #[schema(value_type = schema::Statement)]
    statement: engine::Statement,
    /// Billing terms and invoice explanations for contracts using extended billing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    words: Vec<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum WhatIfOut {
    Single(ScalarWhatIf),
    ByCurrency(CurrencyWhatIf),
}

#[derive(Serialize, ToSchema)]
pub struct ScalarWhatIf {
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

#[derive(Serialize, ToSchema)]
pub struct CurrencyWhatIf {
    priced_by: &'static str,
    priced_by_words: &'static str,
    current_stripe_native: bool,
    proposed_stripe_native: bool,
    current: ContractOut,
    proposed: ContractOut,
    #[schema(value_type = BTreeMap<String, schema::CurrencyChange>)]
    change_by_currency: BTreeMap<String, contracts::CurrencyChange>,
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

/// Access for the new shapes on the existing read routes. Legacy calculations use the
/// route's ordinary ontology read permission.
pub(super) struct BillingAccess {
    enabled: bool,
    can_calculate: bool,
}

impl BillingAccess {
    pub(super) async fn for_caller(app: &App, ws: &Ws, who: &Principal) -> Result<Self, V1Error> {
        let enabled = app.gov.flag_on(Flag::ExtendedBilling, &ws.id).await;
        let role = if enabled && who.scopes.is_some() {
            Self::maker_role(app, ws, &who.actor.id).await?
        } else {
            who.role
        };
        Ok(Self::new(enabled, role))
    }

    pub(super) async fn for_mcp(
        app: &App,
        ws: &Ws,
        key: Option<&crate::keys::KeyRecord>,
    ) -> Result<Self, V1Error> {
        let enabled = app.gov.flag_on(Flag::ExtendedBilling, &ws.id).await;
        let role = match key {
            Some(key) if enabled => Self::maker_role(app, ws, &key.id).await?,
            _ => None,
        };
        Ok(Self::new(enabled, role))
    }

    async fn maker_role(
        app: &App,
        ws: &Ws,
        id: &str,
    ) -> Result<Option<crate::platform::roles::Role>, V1Error> {
        Ok(match super::key_maker(app, ws, id).await? {
            KeyMaker::Active(role) => Some(role),
            _ => None,
        })
    }

    fn new(enabled: bool, role: Option<crate::platform::roles::Role>) -> Self {
        Self {
            enabled,
            can_calculate: role.is_some_and(|role| EDITORS.has(role)),
        }
    }

    fn require(&self, extended: bool) -> Result<(), V1Error> {
        if !extended {
            return Ok(());
        }
        if !self.enabled {
            return Err(V1Error::new(
                StatusCode::FORBIDDEN,
                Code::FlagOff,
                "Ask an owner or admin to enable extended_billing for this workspace",
            ));
        }
        if !self.can_calculate {
            return Err(V1Error::new(
                StatusCode::FORBIDDEN,
                Code::ForbiddenRole,
                "Extended billing needs a developer, finance, admin or owner role, or an ontology key made by one",
            ));
        }
        Ok(())
    }
}

pub(super) fn list(ws: &Ws, access: &BillingAccess) -> Result<ContractList, V1Error> {
    let mut contracts = approved_contracts(ws)?;
    if !(access.enabled && access.can_calculate) {
        contracts.retain(|contract| !contract.uses_extended_billing());
    }
    Ok(ContractList { contracts })
}

fn contract_result(contract: &engine::Contract, statement: engine::Statement) -> ContractOut {
    let stripe_mapping = engine::map(contract);
    let mut words = vec![];
    if contract.uses_extended_billing() {
        words = engine::contract_words(contract);
        words.extend(engine::statement_words(&statement));
    }
    ContractOut {
        priced_by: "pricelab",
        priced_by_words: ENGINE_LABEL,
        stripe_native: engine::priced_by(&stripe_mapping) == engine::PricedBy::Stripe,
        stripe_mapping,
        statement,
        words,
    }
}

pub(super) fn contract(
    ws: &Ws,
    access: &BillingAccess,
    input: ContractIn,
) -> Result<ContractOut, V1Error> {
    let contract = input.contract.resolve(ws)?;
    access.require(contract.uses_extended_billing())?;
    let statement =
        engine::statement(&contract, &input.period.usage, input.period.to).map_err(price_error)?;
    Ok(contract_result(&contract, statement))
}

pub(super) fn compare(
    ws: &Ws,
    access: &BillingAccess,
    input: WhatIfIn,
) -> Result<WhatIfOut, V1Error> {
    let current = input.current.resolve(ws)?;
    let proposed = input.proposed.resolve(ws)?;
    access.require(
        current.uses_extended_billing()
            || proposed.uses_extended_billing()
            || input.cost_by_currency.is_some(),
    )?;
    match (input.cost_cents, input.cost_by_currency) {
        (Some(cost), None) => compare_single(&current, &proposed, &input.period, cost),
        (None, Some(costs)) => {
            let out = contracts::compare_currencies(
                &current,
                &proposed,
                &input.period.usage,
                &costs,
                input.period.to,
            )
            .map_err(price_error)?;
            let current = contract_result(&current, out.current);
            let proposed = contract_result(&proposed, out.proposed);
            Ok(WhatIfOut::ByCurrency(CurrencyWhatIf {
                priced_by: "pricelab",
                priced_by_words: ENGINE_LABEL,
                current_stripe_native: current.stripe_native,
                proposed_stripe_native: proposed.stripe_native,
                current,
                proposed,
                change_by_currency: out.by_currency,
            }))
        }
        _ => Err(V1Error::bad(
            "Send a nonnegative cost_cents or one nonnegative cost per currency in cost_by_currency",
        )),
    }
}

fn compare_single(
    current: &engine::Contract,
    proposed: &engine::Contract,
    period: &Period,
    cost: i64,
) -> Result<WhatIfOut, V1Error> {
    if current.currencies().len() > 1 || proposed.currencies().len() > 1 {
        return Err(V1Error::bad("Send cost_by_currency for a mixed agreement"));
    }
    if current.currencies() != proposed.currencies() || cost < 0 {
        return Err(V1Error::bad(
            "Use the same currency for both contracts, with a nonnegative cost in that currency",
        ));
    }
    let mut out = contracts::what_if(current, proposed, &period.usage, cost, period.to)
        .map_err(price_error)?;
    // The compatibility words from core describe mappability. These amounts came from the engine.
    for row in [&mut out.current, &mut out.proposed] {
        row.priced_by = engine::PricedBy::Engine;
        row.priced_by_words = ENGINE_LABEL.into();
    }
    Ok(WhatIfOut::Single(ScalarWhatIf {
        priced_by: "pricelab",
        priced_by_words: ENGINE_LABEL,
        current_stripe_native: native(current),
        proposed_stripe_native: native(proposed),
        current: out.current,
        proposed: out.proposed,
        change_cents: out.change_cents,
        change_pct: out.change_pct,
    }))
}

pub(super) fn replay(
    ws: &Ws,
    access: &BillingAccess,
    input: ReplayIn,
) -> Result<ReplayOut, V1Error> {
    if !(1..=100).contains(&input.rows.len()) {
        return Err(V1Error::bad("Send 1 to 100 contract replay rows"));
    }
    let rows = input
        .rows
        .into_iter()
        .map(|row| contract(ws, access, row))
        .collect::<Result<_, _>>()?;
    Ok(ReplayOut { rows })
}

/// List approved contracts in this workspace. Requires the `what_if` flag.
#[utoipa::path(get, path = "/v1/contracts", tag = "decide",
    responses((status = 200, body = ContractList), (status = 403, body = super::error::ErrorBody)),
    security(("api_key" = ["ontology:read"])))]
pub async fn contracts(State(app): State<App>, c: Ctx<OntologyScope>) -> Out<ContractList> {
    super::need_flag(&app, &c.ws, Flag::WhatIf).await?;
    Ok(Json(list(
        &c.ws,
        &BillingAccess::for_caller(&app, &c.ws, &c.who).await?,
    )?))
}

/// Validate a contract and return its engine-priced invoices through a cutoff date.
///
/// Monetary prepayments and currency-specific charges require `extended_billing`
/// and a developer, finance, admin or owner role (or a delegated ontology key).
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
    Ok(Json(contract(
        &c.ws,
        &BillingAccess::for_caller(&app, &c.ws, &c.who).await?,
        input,
    )?))
}

/// Compare two contracts on the same recorded usage and cost.
///
/// Supply `cost_by_currency` for mixed agreements. Extended shapes and currency-based
/// comparisons require `extended_billing` and its calculation permission.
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
    Ok(Json(compare(
        &c.ws,
        &BillingAccess::for_caller(&app, &c.ws, &c.who).await?,
        input,
    )?))
}

/// Replay up to 100 contract periods through the pricing engine.
///
/// Each row follows the same extended billing permissions as POST /v1/contracts.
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
    Ok(Json(replay(
        &c.ws,
        &BillingAccess::for_caller(&app, &c.ws, &c.who).await?,
        input,
    )?))
}
