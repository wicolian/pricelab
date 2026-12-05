//! Forecasts use the saved, workspace-local billing and cost snapshot.

#![forbid(unsafe_code)]

use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json,
    extract::{Path, Query, State},
};
use chrono::{DateTime, NaiveDate};
use pricelab_core::{
    engine,
    ontology::Ontology,
    snapshot::{Customer, Snapshot},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use engine::forecast::{self, Forecast, Input, Month};

use super::{
    Ctx, Out, ReadScope, V1Error, need_flag,
    page::{PageQuery, page},
};
use crate::{
    api::{App, Ws},
    platform::flags::Flag,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum Availability {
    Ready,
    NeedsApprovedContract,
    AmbiguousContract,
    NeedsHistory,
    UnsupportedUsage,
    ContractCurrencyMismatch,
    CannotPrice,
}

#[derive(Serialize, ToSchema)]
pub struct ForecastRow {
    customer_id: String,
    status: Availability,
    message: Option<String>,
    forecast: Option<Forecast>,
}

#[derive(Serialize, ToSchema)]
pub struct ForecastPage {
    /// Calendar month the page is estimating.
    #[schema(value_type = String, format = Date)]
    from: NaiveDate,
    #[schema(value_type = String, format = Date)]
    to: NaiveDate,
    data: Vec<ForecastRow>,
    has_more: bool,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CustomerArgs {
    pub customer: String,
}

fn customer_id(id: &str) -> Result<(), V1Error> {
    if id.is_empty()
        || id.len() > 256
        || id.trim() != id
        || id.chars().any(|c| c.is_control() || c == '/')
    {
        return Err(V1Error::bad(
            "Send a customer ID of 1 to 256 bytes without slashes, control characters or surrounding whitespace",
        ));
    }
    Ok(())
}

fn day(seconds: i64) -> Result<NaiveDate, forecast::Error> {
    DateTime::from_timestamp(seconds, 0)
        .map(|t| t.date_naive())
        .ok_or(forecast::Error::History)
}

struct Dataset {
    snapshot: Snapshot,
    ontology: Option<Ontology>,
    as_of: NaiveDate,
}

impl Dataset {
    fn load(ws: &Ws) -> Result<Self, V1Error> {
        let snapshot: Snapshot = ws
            .db
            .get("snapshot")?
            .ok_or_else(|| V1Error::not_ready("Run a billing sync before forecasting customers"))?;
        let as_of = day(snapshot.as_of).map_err(V1Error::internal)?;
        Ok(Self {
            snapshot,
            ontology: crate::ontology::approved(&ws.db)?,
            as_of,
        })
    }

    fn forecast(&self, customer: &Customer) -> ForecastRow {
        let result = self.calculate(customer);
        match result {
            Ok(forecast) => ForecastRow {
                customer_id: customer.id.clone(),
                status: Availability::Ready,
                message: None,
                forecast: Some(forecast),
            },
            Err((status, message)) => ForecastRow {
                customer_id: customer.id.clone(),
                status,
                message: Some(message),
                forecast: None,
            },
        }
    }

    fn calculate(&self, customer: &Customer) -> Result<Forecast, (Availability, String)> {
        let needs_contract = || {
            (
                Availability::NeedsApprovedContract,
                "Approve a contract linked to this customer ID to forecast the bill.".into(),
            )
        };
        let ontology = self.ontology.as_ref().ok_or_else(needs_contract)?;
        let (from, to) = forecast::next_month(self.as_of).map_err(|err| history_error(&err))?;
        let mut matching = ontology.pricing.contracts.iter().filter(|c| {
            c.account
                .as_ref()
                .map_or(c.customer.as_str(), |a| a.id.as_str())
                == customer.id
                && c.start < to
                && c.end.is_none_or(|end| end > from)
        });
        let contract = matching.next().ok_or_else(needs_contract)?;
        if matching.next().is_some() {
            return Err((Availability::AmbiguousContract, "More than one approved contract names this customer ID. Keep one active contract for the forecast.".into()));
        }
        if !contract
            .list
            .currency
            .eq_ignore_ascii_case(&customer.currency)
        {
            return Err((
                Availability::ContractCurrencyMismatch,
                "The approved contract and the billing snapshot have different currencies.".into(),
            ));
        }
        let months = self
            .history(customer, contract)
            .map_err(|err| history_error(&err))?;
        let target = ontology
            .margin_target
            .by_plan
            .get(&customer.plan)
            .copied()
            .unwrap_or(ontology.margin_target.default_pct);
        let target_bps = target_bps(target);
        forecast::forecast(&Input {
            as_of: self.as_of,
            customer_id: &customer.id,
            contract,
            months: &months,
            target_bps,
        })
        .map_err(|err| history_error(&err))
    }

    fn history(
        &self,
        customer: &Customer,
        contract: &engine::Contract,
    ) -> Result<Vec<Month>, forecast::Error> {
        use engine::{OverTime, Source, TenantAggregation};

        if self.snapshot.windows.len() != customer.months.len() {
            return Err(forecast::Error::History);
        }
        let mut meters = BTreeSet::new();
        let mut known = BTreeSet::new();
        for unit in forecast::units_in_use(contract) {
            if unit.over_time != OverTime::Sum
                || matches!(
                    unit.source,
                    Source::Seats { .. }
                        | Source::ActiveTenants { .. }
                        | Source::Derived {
                            tenants: TenantAggregation::PerTenant,
                            ..
                        }
                )
                || contract
                    .list
                    .charges
                    .iter()
                    .any(|ch| ch.per_tenant && ch.unit.as_deref() == Some(&unit.id))
            {
                return Err(forecast::Error::UsageDetail(unit.name.clone()));
            }
            meters.extend(unit.meters());
        }
        known.extend(self.snapshot.meters.iter().map(|m| m.event_name.as_str()));
        self.snapshot
            .windows
            .iter()
            .zip(&customer.months)
            .map(|(window, observed)| {
                let mut usage = std::collections::BTreeMap::new();
                for &meter in &meters {
                    let quantity = match observed.usage.get(meter) {
                        Some(quantity) => whole_units(*quantity, meter)?,
                        None if known.contains(meter) => 0,
                        None => continue,
                    };
                    usage.insert((meter.into(), String::new()), quantity);
                }
                let has_cost = observed.cost_estimated
                    || observed.cost_micros != 0
                    || !observed.cost_by_feature.is_empty()
                    || !observed.cost_by_model.is_empty();
                Ok(Month {
                    from: day(window.start)?,
                    to: day(window.end)?,
                    usage,
                    cost_micros: has_cost.then_some(observed.cost_micros),
                    cost_estimated: observed.cost_estimated,
                    invoice_ids: observed.invoices.clone(),
                })
            })
            .collect()
    }
}

// The upstream snapshot uses f64. The engine's input is an integer event count;
// refuse fractional or unsafe values instead of quietly rounding them into a bill.
#[allow(clippy::cast_possible_truncation)]
fn whole_units(quantity: f64, meter: &str) -> Result<i64, forecast::Error> {
    if (0.0..=9_007_199_254_740_991.0).contains(&quantity) && quantity.fract() == 0.0 {
        Ok(quantity as i64)
    } else {
        Err(forecast::Error::UsageDetail(meter.into()))
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn target_bps(target: f64) -> u16 {
    (target.clamp(0.0, 100.0) * 100.0).round() as u16
}

fn history_error(error: &forecast::Error) -> (Availability, String) {
    let availability = match error {
        forecast::Error::History
        | forecast::Error::HistoryCoverage
        | forecast::Error::MissingMeter(_) => Availability::NeedsHistory,
        forecast::Error::UsageDetail(_) => Availability::UnsupportedUsage,
        forecast::Error::Engine(err) => {
            tracing::warn!(error = %err, "forecast pricing failed");
            return (
                Availability::CannotPrice,
                "The pricing engine could not price the approved contract with the saved history."
                    .into(),
            );
        }
    };
    (availability, error.to_string())
}

pub(super) async fn read(app: &App, ws: Arc<Ws>, id: String) -> Result<ForecastRow, V1Error> {
    need_flag(app, &ws, Flag::Forecast).await?;
    customer_id(&id)?;
    tokio::task::spawn_blocking(move || {
        let data = Dataset::load(&ws)?;
        let customer = data
            .snapshot
            .customers
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| V1Error::not_found("No customer with that ID in this workspace"))?;
        Ok(data.forecast(customer))
    })
    .await
    .map_err(V1Error::internal)?
}

/// Forecast the next month for one customer from saved workspace data.
/// A customer with incomplete inputs returns a status and a reason with no bill estimate.
#[utoipa::path(get, path = "/v1/forecasts/{id}", tag = "see",
    params(("id" = String, Path, description = "Customer ID from this workspace's billing snapshot")),
    responses((status = 200, body = ForecastRow), (status = 400, body = super::error::ErrorBody),
        (status = 401, body = super::error::ErrorBody), (status = 403, body = super::error::ErrorBody),
        (status = 404, body = super::error::ErrorBody), (status = 409, body = super::error::ErrorBody)),
    security(("api_key" = ["read"]), ("session" = [])))]
pub async fn customer(
    State(app): State<App>,
    c: Ctx<ReadScope>,
    Path(id): Path<String>,
) -> Out<ForecastRow> {
    Ok(Json(read(&app, c.ws, id).await?))
}

/// Forecast the next month for one page of customers in this workspace, ordered by customer ID.
#[utoipa::path(get, path = "/v1/forecasts", tag = "see", params(PageQuery),
    responses((status = 200, body = ForecastPage), (status = 400, body = super::error::ErrorBody),
        (status = 401, body = super::error::ErrorBody), (status = 403, body = super::error::ErrorBody),
        (status = 409, body = super::error::ErrorBody)),
    security(("api_key" = ["read"]), ("session" = [])))]
pub async fn list(
    State(app): State<App>,
    c: Ctx<ReadScope>,
    Query(query): Query<PageQuery>,
) -> Out<ForecastPage> {
    need_flag(&app, &c.ws, Flag::Forecast).await?;
    let out = tokio::task::spawn_blocking(move || {
        let data = Dataset::load(&c.ws)?;
        let (from, to) = forecast::next_month(data.as_of).map_err(V1Error::internal)?;
        let page = page(
            data.snapshot.customers.iter().collect(),
            |c| c.id.clone(),
            &query,
        )?;
        Ok::<_, V1Error>(ForecastPage {
            from,
            to,
            data: page.data.into_iter().map(|c| data.forecast(c)).collect(),
            has_more: page.has_more,
            next_cursor: page.next_cursor,
        })
    })
    .await
    .map_err(V1Error::internal)??;
    Ok(Json(out))
}
