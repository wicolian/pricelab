//! See: how much a workspace loses, on whom, and how sure the numbers are.
//! every number comes from the stored margin analysis (`margin::analyse`); nothing is computed here
//! but sorting, paging and unit conversion.

use super::page::{PageQuery, page};
use super::{Ctx, Meta, Out, ReadScope, V1Error, meta};
use crate::margin::Analysis;
use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

const NOT_CHECKED: &str = "No margin check yet. Run POST /v1/sync (or Check margin in the app), then ask again";

#[derive(Serialize, ToSchema)]
pub struct PlanRow {
    pub plan: String,
    pub customers: usize,
    pub billed_cents: i64,
    pub ai_cost_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_cost_cents: Option<i64>,
    pub margin_pct: f64,
    pub customers_losing_money: usize,
}

#[derive(Serialize, ToSchema)]
pub struct FeatureRow {
    pub feature: String,
    pub units: f64,
    pub ai_cost_cents: i64,
    pub share_of_cost_pct: f64,
    pub cost_on_losing_customers_cents: i64,
}

#[derive(Serialize, ToSchema)]
pub struct WorstCustomer {
    pub id: String,
    pub name: String,
    pub plan: String,
    pub billed_cents: i64,
    pub ai_cost_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_cost_cents: Option<i64>,
    pub margin_pct: f64,
    /// this customer's loss over the window divided by 3 and rounded down to the cent
    pub loss_per_month_cents: i64,
}

#[derive(Serialize, ToSchema)]
pub struct MarginOut {
    pub meta: Meta,
    pub customers: usize,
    pub billed_cents: i64,
    pub ai_cost_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_cost_cents: Option<i64>,
    pub gross_margin_pct: f64,
    pub customers_losing_money: usize,
    /// the money lost on customers below zero margin, a month: each losing customer's
    /// (cost minus billed) over the window, divided by 3, rounded down to the cent, summed
    pub loss_per_month_cents: i64,
    /// the customer who loses the most; null when nobody loses money
    pub worst_customer: Option<WorstCustomer>,
    /// Simulated agent receipts and estimated costs for the trailing 90 days.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_requests: Option<super::quotes::AgentRevenue>,
    pub by_plan: Vec<PlanRow>,
    pub by_feature: Vec<FeatureRow>,
    /// the one next step, as a command
    pub next: String,
}

pub(super) fn analysis(ws: &super::Ws) -> Result<Analysis, V1Error> {
    ws.db.get::<Analysis>("analysis")?.ok_or_else(|| V1Error::not_ready(NOT_CHECKED))
}

/// where a customer's cost came from, so no surface calls an estimate a fact
fn cost_basis(ws: &super::Ws, id: &str, cost: i64) -> &'static str {
    if cost == 0 {
        return "none";
    }
    let snap: Option<crate::sync::Snapshot> = ws.db.get("snapshot").ok().flatten();
    let estimated = snap.as_ref().and_then(|s| s.customers.iter().find(|c| c.id == id)).is_some_and(|c| c.months.iter().any(|m| m.cost_estimated));
    if estimated { "usage_x_unit_cost" } else { "records" }
}

pub(super) fn loss_per_month(margin_cents: i64) -> i64 {
    if margin_cents >= 0 { 0 } else { (-margin_cents) / 3 }
}

pub(super) fn worst(a: &Analysis) -> Option<WorstCustomer> {
    a.customers.iter().filter(|c| c.loss).min_by_key(|c| (c.margin_cents, c.id.clone())).map(|c| WorstCustomer {
        id: c.id.clone(),
        name: c.name.clone(),
        plan: c.plan_name.clone(),
        billed_cents: c.billed_cents,
        ai_cost_cents: c.cost_cents,
        cloud_cost_cents: c.cloud_cost_cents,
        margin_pct: c.margin_pct,
        loss_per_month_cents: loss_per_month(c.margin_cents),
    })
}

/// margin for the last 90 days: billed, AI cost, the loss a month and the worst customer
#[utoipa::path(get, path = "/v1/margin", tag = "see",
    responses((status = 200, body = MarginOut), (status = 409, description = "No margin check yet (not_ready)", body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub async fn margin(State(app): State<super::App>, c: Ctx<ReadScope>) -> Out<MarginOut> {
    let (a, _) = super::cloud_cost::margin_analysis(&app, &c.ws, analysis(&c.ws)?).await?;
    let mut out = margin_from_analysis(&c.ws, c.demo, &a);
    if app.gov.flag_on(crate::platform::flags::Flag::AgentQuote, &c.ws.id).await
        && !c.demo && super::quotes::need_sqlite(&app).is_ok() && super::quotes::need_test(&c.ws).is_ok()
    {
        out.agent_requests = Some(super::quotes::revenue(&c.ws)?);
    }
    Ok(Json(out))
}

pub(super) fn margin_out(ws: &super::Ws, demo: bool) -> Result<MarginOut, V1Error> {
    Ok(margin_from_analysis(ws, demo, &analysis(ws)?))
}

pub(super) fn margin_from_analysis(ws: &super::Ws, demo: bool, a: &Analysis) -> MarginOut {
    let worst = worst(a);
    let next = match &worst {
        Some(w) => format!("pricelab customer {} (why {} loses money), then pricelab drafts --new", w.id, w.name),
        None => "Nobody loses money today. pricelab coverage shows how sure that is".into(),
    };
    MarginOut {
        meta: meta(ws, demo),
        customers: a.totals.customers,
        billed_cents: a.totals.billed_cents,
        ai_cost_cents: a.totals.cost_cents,
        cloud_cost_cents: a.totals.cloud_cost_cents,
        gross_margin_pct: a.totals.margin_pct,
        customers_losing_money: a.totals.loss_customers,
        loss_per_month_cents: a.alarm.leak_per_month_cents,
        worst_customer: worst,
        agent_requests: None,
        by_plan: a.by_plan.iter().map(|p| PlanRow {
            plan: p.plan_name.clone(),
            customers: p.customers,
            billed_cents: p.billed_cents,
            ai_cost_cents: p.cost_cents,
            cloud_cost_cents: p.cloud_cost_cents,
            margin_pct: p.margin_pct,
            customers_losing_money: p.loss_customers,
        }).collect(),
        by_feature: a.by_feature.iter().map(|f| FeatureRow {
            feature: f.name.clone(),
            units: f.units,
            ai_cost_cents: f.cost_cents,
            share_of_cost_pct: f.cost_share,
            cost_on_losing_customers_cents: f.cost_on_loss_cents,
        }).collect(),
        next,
    }
}

#[derive(Serialize, ToSchema, Clone)]
pub struct CustomerRow {
    /// the Stripe customer id
    pub id: String,
    pub name: String,
    pub plan: String,
    pub billed_cents: i64,
    pub ai_cost_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_cost_cents: Option<i64>,
    pub margin_cents: i64,
    pub margin_pct: f64,
    /// Total attributed cost is higher than what the customer was billed
    pub losing_money: bool,
    pub loss_per_month_cents: i64,
    pub costliest_feature: String,
    pub failed_payment: bool,
    /// Where the AI cost came from: records, usage_x_unit_cost (an estimate), or none.
    pub cost_basis: String,
    /// confirmed only when the cost is from records and the Stripe read is complete
    pub certainty: String,
}

#[derive(Serialize, ToSchema)]
pub struct CustomerList {
    pub meta: Meta,
    pub data: Vec<CustomerRow>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CustomersQuery {
    /// only customers who lose money
    pub losing: Option<bool>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

fn row(ws: &super::Ws, a: &Analysis, c: &crate::margin::CustomerMargin, complete: bool) -> CustomerRow {
    let basis = cost_basis(ws, &c.id, c.cost_cents);
    CustomerRow {
        id: c.id.clone(),
        name: c.name.clone(),
        plan: c.plan_name.clone(),
        billed_cents: c.billed_cents,
        ai_cost_cents: c.cost_cents,
        cloud_cost_cents: c.cloud_cost_cents,
        margin_cents: c.margin_cents,
        margin_pct: c.margin_pct,
        losing_money: c.loss,
        loss_per_month_cents: loss_per_month(c.margin_cents),
        costliest_feature: a.by_feature.iter().find(|f| f.event == c.top_feature).map(|f| f.name.clone()).unwrap_or_else(|| c.top_feature.clone()),
        failed_payment: c.failed_payment,
        cost_basis: basis.into(),
        certainty: if basis == "records" && complete { "confirmed".into() } else { "estimate".into() },
    }
}

/// one customer's row as json, for the MCP customer_margin tool
pub(super) fn row_json(ws: &super::Ws, a: &Analysis, c: &crate::margin::CustomerMargin, complete: bool) -> serde_json::Value {
    serde_json::to_value(row(ws, a, c, complete)).unwrap_or_default()
}

/// customers, worst margin first. `losing=true` keeps only those who lose money
#[utoipa::path(get, path = "/v1/customers", tag = "see", params(CustomersQuery),
    responses((status = 200, body = CustomerList), (status = 409, description = "No margin check yet (not_ready)", body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub async fn customers(State(app): State<super::App>, c: Ctx<ReadScope>, Query(q): Query<CustomersQuery>) -> Out<CustomerList> {
    let (a, _) = super::cloud_cost::margin_analysis(&app, &c.ws, analysis(&c.ws)?).await?;
    let m = meta(&c.ws, c.demo);
    let rows: Vec<CustomerRow> = a.customers.iter().filter(|x| !q.losing.unwrap_or(false) || x.loss).map(|x| row(&c.ws, &a, x, m.sync_complete)).collect();
    let p = page(rows, |r| (r.margin_cents, r.id.clone()), &PageQuery { limit: q.limit, cursor: q.cursor })?;
    Ok(Json(CustomerList { meta: m, data: p.data, has_more: p.has_more, next_cursor: p.next_cursor }))
}

#[derive(Serialize, ToSchema)]
pub struct CustomerOut {
    pub meta: Meta,
    pub customer: CustomerRow,
    /// Margin shortfalls caused by cloud spend in the workspace's billing windows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cloud_cost_findings: Vec<crate::cloud_cost::finding_parts::FindingParts>,
    /// usage per meter over the window
    pub usage: std::collections::BTreeMap<String, f64>,
}

/// one customer's margin
#[utoipa::path(get, path = "/v1/customers/{id}", tag = "see", params(("id" = String, Path, description = "Stripe customer id")),
    responses((status = 200, body = CustomerOut), (status = 404, body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub async fn customer(State(app): State<super::App>, c: Ctx<ReadScope>, Path(id): Path<String>) -> Out<CustomerOut> {
    let (a, mut findings) = super::cloud_cost::margin_analysis(&app, &c.ws, analysis(&c.ws)?).await?;
    findings.retain(|finding| finding.customer_id == id);
    let m = meta(&c.ws, c.demo);
    let x = a.customers.iter().find(|x| x.id == id).ok_or_else(|| V1Error::not_found("No customer with that id in this workspace"))?;
    Ok(Json(CustomerOut { customer: row(&c.ws, &a, x, m.sync_complete), usage: x.usage.clone(), meta: m, cloud_cost_findings: findings }))
}

#[derive(Serialize, ToSchema)]
pub struct SourceRow {
    pub id: String,
    pub name: String,
    /// ok, not_set, not_supported, error
    pub state: String,
    pub detail: String,
    pub next: String,
    pub ai_cost_cents: i64,
}

#[derive(Serialize, ToSchema)]
pub struct CoverageOut {
    pub meta: Meta,
    pub window: String,
    pub total_ai_cost_cents: i64,
    pub matched_exactly_pct: f64,
    pub matched_by_name_pct: f64,
    pub split_by_usage_pct: f64,
    pub not_matched_pct: f64,
    pub customers_with_cost: usize,
    pub sources: Vec<SourceRow>,
    /// what keeps cost from being matched, biggest first, with the fix
    pub gaps: Vec<String>,
}

/// where AI cost comes from and how much of it is tied to a customer, last 30 days
#[utoipa::path(get, path = "/v1/coverage", tag = "see",
    responses((status = 200, body = CoverageOut), (status = 409, description = "Sources not read yet (not_ready)", body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub async fn coverage(c: Ctx<ReadScope>) -> Out<CoverageOut> {
    let r: crate::sources::Report = c.ws.db.get("sources_report")?.ok_or_else(|| V1Error::not_ready("No data source read yet. Run POST /v1/sources/run (or Read sources in the app)"))?;
    let cov = &r.coverage;
    let pct = |v: i64| if cov.total_micros > 0 { (v as f64 / cov.total_micros as f64 * 1000.0).round() / 10.0 } else { 0.0 };
    let src = |s: &crate::sources::SourceView| SourceRow {
        id: s.id.clone(),
        name: s.name.clone(),
        state: s.state.clone(),
        detail: s.detail.clone(),
        next: s.next.clone(),
        ai_cost_cents: s.cost_micros / 10_000,
    };
    Ok(Json(CoverageOut {
        meta: meta(&c.ws, c.demo),
        window: "last 30 days".into(),
        total_ai_cost_cents: cov.total_micros / 10_000,
        matched_exactly_pct: pct(cov.exact_micros),
        matched_by_name_pct: pct(cov.name_micros),
        split_by_usage_pct: pct(cov.allocated_micros),
        not_matched_pct: pct(cov.unallocated_micros),
        customers_with_cost: cov.customers_with_cost,
        sources: std::iter::once(&r.stripe).chain(std::iter::once(&r.metronome)).chain(r.providers.iter()).map(src).collect(),
        gaps: r.gaps.clone(),
    }))
}

#[derive(Serialize, ToSchema)]
pub struct Step {
    /// stripe, cost, drafts, replay
    pub id: String,
    pub done: bool,
    pub detail: String,
    /// the command or route that does this step
    pub next: String,
}

#[derive(Serialize, ToSchema)]
pub struct OnboardingOut {
    pub meta: Meta,
    pub steps: Vec<Step>,
    /// the first step not done, or null when all are
    pub next: Option<String>,
}

/// how far the workspace is: Stripe read, AI cost in, drafts, replay
#[utoipa::path(get, path = "/v1/onboarding", tag = "see", responses((status = 200, body = OnboardingOut)), security(("api_key" = ["read"])))]
pub async fn onboarding(c: Ctx<ReadScope>) -> Out<OnboardingOut> {
    let ws = &c.ws;
    let m = meta(ws, c.demo);
    let a: Option<Analysis> = ws.db.get("analysis")?;
    let p: Option<crate::pricing::Proposals> = ws.db.get("proposals")?;
    let r: Option<crate::replay::Replay> = ws.db.get("replay")?;
    let has_cost = a.as_ref().is_some_and(|a| a.totals.cost_cents > 0);
    let steps = vec![
        Step {
            id: "stripe".into(),
            done: m.sync_complete,
            detail: match &a {
                Some(a) => format!("{} customers read from Stripe", a.totals.customers),
                None => "Stripe not read yet".into(),
            },
            next: "pricelab sync (POST /v1/sync)".into(),
        },
        Step {
            id: "cost".into(),
            done: has_cost,
            detail: if has_cost { "AI cost is in".into() } else { "No AI cost yet: margins would read 100%".into() },
            next: "pricelab init, or POST /v1/unit-costs".into(),
        },
        Step {
            id: "drafts".into(),
            done: p.is_some(),
            detail: p.as_ref().map(|p| format!("{} pricing drafts", p.models.len())).unwrap_or_else(|| "No pricing drafts yet".into()),
            next: "pricelab drafts --new (POST /v1/drafts)".into(),
        },
        Step {
            id: "replay".into(),
            done: r.as_ref().is_some_and(|r| r.status == "done"),
            detail: r.as_ref().map(|r| format!("Replay {}, {} Stripe previews", r.status, r.stripe_previews)).unwrap_or_else(|| "No replay yet".into()),
            next: "pricelab replay --new (POST /v1/replays)".into(),
        },
    ];
    let next = steps.iter().find(|s| !s.done).map(|s| s.next.clone());
    Ok(Json(OnboardingOut { meta: m, steps, next }))
}
