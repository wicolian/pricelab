use super::{App, Authorized, Code, V1Error, Ws, data, denied, record, scoped_workspace};
use crate::{
    invoice,
    platform::flags::Flag,
    stripe::Form,
    sync::{Customer, Snapshot},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const QUESTIONS: &str = "inv_questions";

pub(super) fn find(ws: &Ws, customer: &str) -> Result<(Snapshot, Customer), V1Error> {
    if !stripe_id(customer, "cus_") {
        return Err(V1Error::not_found("No such customer"));
    }
    let snapshot: Snapshot = ws
        .db
        .get("snapshot")?
        .ok_or_else(|| V1Error::not_ready("Read customers in pricelab first"))?;
    let customer = snapshot
        .customers
        .iter()
        .find(|c| c.id == customer)
        .cloned()
        .ok_or_else(|| V1Error::not_found("No such customer"))?;
    Ok((snapshot, customer))
}

fn stripe_id(value: &str, prefix: &str) -> bool {
    value.len() <= 100
        && value.strip_prefix(prefix).is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
}

fn upstream(_error: impl std::fmt::Display) -> V1Error {
    tracing::warn!(target: "pricelab::embed", "customer billing read failed");
    V1Error::new(
        StatusCode::BAD_GATEWAY,
        Code::UpstreamError,
        "Could not read billing details",
    )
}

#[derive(Serialize, Deserialize)]
struct Usage {
    label: String,
    used: f64,
    included: Option<u64>,
    from: i64,
    through: i64,
}

fn included(price: &Value) -> Option<u64> {
    if price["billing_scheme"] != "tiered" || price["tiers_mode"] != "graduated" {
        return None;
    }
    let tier = price["tiers"].as_array()?.first()?;
    let unit = tier["unit_amount_decimal"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| tier["unit_amount"].as_f64());
    let flat = tier["flat_amount_decimal"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| tier["flat_amount"].as_f64());
    (unit == Some(0.0) && flat.is_none_or(|n| n == 0.0))
        .then(|| tier["up_to"].as_u64())
        .flatten()
}

async fn usage(ws: &Ws, snapshot: &Snapshot, customer: &Customer) -> Result<Vec<Usage>, V1Error> {
    let Some(sub) = customer
        .subscription_id
        .as_deref()
        .filter(|id| stripe_id(id, "sub_"))
    else {
        return Ok(vec![]);
    };
    let stripe = ws
        .st
        .clone()
        .read_only()
        .why("Customer embed: read current usage");
    let subscription = stripe
        .get(
            &format!("/v1/subscriptions/{sub}"),
            &Form::new().set("expand[]", "items.data.price.tiers"),
        )
        .await
        .map_err(upstream)?;
    if subscription["customer"].as_str() != Some(&customer.id) {
        return Err(upstream("subscription customer mismatch"));
    }
    let items = subscription["items"]["data"]
        .as_array()
        .ok_or_else(|| upstream("subscription items missing"))?;
    let mut reads = Vec::new();
    let now = super::now();
    for item in items {
        let price = &item["price"];
        let Some(meter_id) = price["recurring"]["meter"].as_str() else {
            continue;
        };
        let Some(meter) = snapshot
            .meters
            .iter()
            .find(|m| m.id == meter_id && stripe_id(meter_id, "mtr_"))
        else {
            continue;
        };
        let Some(start) = item["current_period_start"]
            .as_i64()
            .filter(|t| *t > 0 && *t < now)
        else {
            continue;
        };
        let Some(_end) = item["current_period_end"].as_i64().filter(|t| *t > now) else {
            continue;
        };
        // Stripe only accepts minute-aligned bounds. Use complete minutes.
        let from = (start.saturating_add(59) / 60) * 60;
        let through = now.div_euclid(60) * 60;
        if from >= through {
            continue;
        }
        let summaries = stripe
            .list_all(
                &format!("/v1/billing/meters/{}/event_summaries", meter.id),
                &Form::new()
                    .set("customer", &customer.id)
                    .set("start_time", from)
                    .set("end_time", through),
            )
            .await
            .map_err(upstream)?;
        // Without a grouping window Stripe returns one aggregate. Summing
        // multiple rows would be wrong for gauges such as last-value meters.
        let used = match summaries.as_slice() {
            [] => 0.0,
            [row] => row["aggregated_value"]
                .as_f64()
                .or_else(|| row["aggregated_value"].as_str()?.parse().ok())
                .filter(|n: &f64| n.is_finite())
                .ok_or_else(|| upstream("meter aggregate missing"))?,
            _ => return Err(upstream("more than one ungrouped meter aggregate")),
        };
        reads.push(Usage {
            label: meter.display_name.clone(),
            used,
            included: included(price),
            from,
            through,
        });
        if reads.len() == 8 {
            break;
        }
    }
    Ok(reads)
}

fn history(snapshot: &Snapshot, customer: &Customer) -> Vec<Value> {
    snapshot.meters.iter().take(8).filter_map(|meter| {
        let points = snapshot.windows.iter().zip(&customer.months).filter_map(|(window, month)| {
            Some(json!({"label": window.label, "units": month.usage.get(&meter.event_name)?}))
        }).collect::<Vec<_>>();
        (!points.is_empty()).then(|| json!({"label": meter.display_name, "points": points}))
    }).collect()
}

async fn next_draft(ws: &Ws, customer: &Customer) -> Result<Option<Value>, V1Error> {
    let Some(sub) = customer
        .subscription_id
        .as_deref()
        .filter(|id| stripe_id(id, "sub_"))
    else {
        return Ok(None);
    };
    let stripe = ws
        .st
        .clone()
        .read_only()
        .why("Customer embed: read the current draft invoice");
    let list = stripe
        .get(
            "/v1/invoices",
            &Form::new()
                .set("customer", &customer.id)
                .set("subscription", sub)
                .set("status", "draft")
                .set("limit", 1),
        )
        .await
        .map_err(upstream)?;
    let invoices = list["data"]
        .as_array()
        .ok_or_else(|| upstream("invoice list missing"))?;
    let Some(draft) = invoices.first() else {
        return Ok(None);
    };
    if draft["customer"].as_str() != Some(&customer.id)
        || draft["status"] != "draft"
        || !draft["id"].as_str().is_some_and(|id| stripe_id(id, "in_"))
    {
        return Err(upstream(
            "invoice does not match the requested customer and status",
        ));
    }
    Ok(Some(draft.clone()))
}

async fn draft_lines(ws: &Ws, draft: &Value) -> Result<Vec<Value>, V1Error> {
    let id = draft["id"]
        .as_str()
        .ok_or_else(|| upstream("invoice id missing"))?;
    ws.st
        .clone()
        .read_only()
        .why("Customer embed: read draft invoice lines")
        .list_all(&format!("/v1/invoices/{id}/lines"), &Form::new())
        .await
        .map_err(upstream)
}

async fn invoice_view(ws: &Ws, customer: &Customer) -> Result<Option<Value>, V1Error> {
    let Some(draft) = next_draft(ws, customer).await? else {
        if customer.subscription_id.is_none() {
            return Ok(None);
        }
        // Stripe's create_preview endpoint only calculates an invoice. The
        // shared helper calls that fixed operation, never creates an invoice.
        let preview = invoice::preview(&ws.st, customer).await.map_err(upstream)?;
        return Ok(Some(json!({
            "id": null, "currency": preview.currency, "total": preview.total,
            "lines": preview.lines.iter().take(100).map(|line| json!({
                "id": line.key, "description": line.description, "amount": line.amount,
                "note": line.explain,
            })).collect::<Vec<_>>(),
            "finalizes_at": (preview.bills_at > 0).then_some(preview.bills_at),
        })));
    };
    let currency = draft["currency"]
        .as_str()
        .ok_or_else(|| upstream("invoice currency missing"))?;
    let total = draft["total"]
        .as_i64()
        .ok_or_else(|| upstream("invoice total missing"))?;
    let lines = draft_lines(ws, &draft)
        .await?
        .iter()
        .take(100)
        .map(|raw| {
            let id = raw["id"].as_str().unwrap_or_default();
            let description = raw["description"].as_str().unwrap_or("Invoice line");
            let amount = raw["amount"]
                .as_i64()
                .ok_or_else(|| upstream("invoice line amount missing"))?;
            let note = if raw["parent"]["subscription_item_details"]["proration"] == true {
                "Stripe adjusted this charge for a change during your billing period.".to_owned()
            } else if let Some(quantity) = raw["quantity"].as_i64() {
                format!("Stripe billed a quantity of {quantity} on this line.")
            } else {
                "This amount comes from the draft Stripe invoice.".to_owned()
            };
            Ok(json!({
                "id": id, "description": description, "amount": amount, "note": note,
            }))
        })
        .collect::<Result<Vec<_>, V1Error>>()?;
    Ok(Some(json!({
        "id": draft["id"], "currency": currency, "total": total, "lines": lines,
        "finalizes_at": draft["automatically_finalizes_at"],
    })))
}

fn approved_change(ws: &Ws, customer: &Customer) -> Result<Option<Value>, V1Error> {
    let Some(run) = ws.db.get::<crate::switch::Run>("switch_run")? else {
        return Ok(None);
    };
    if run.status != "done" {
        return Ok(None);
    }
    let Some((_, _, starts)) = run.schedules.iter().find(|(id, _, _)| id == &customer.id) else {
        return Ok(None);
    };
    let Some(id) = super::super::act::proposal_of_run(ws, &run.id) else {
        return Ok(None);
    };
    let response = super::super::act::status_json(ws, Some(&id))?;
    let approved = &response["switch"];
    if approved["status"] != "done" || approved["confirmed_at"].is_null() {
        return Ok(None);
    }
    let diff = &approved["diff"];
    let Some(amounts) = diff["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["customer"].as_str() == Some(&customer.id))
    else {
        return Ok(None);
    };
    let replay = ws.db.get::<crate::replay::Replay>("replay")?;
    let projected_bills = replay
        .as_ref()
        .filter(|r| {
            r.status == "done"
                && diff["replay_id"] == super::super::decide::replay_id(r)
                && diff["drafts_hash"] == r.proposals_hash
        })
        .and_then(|r| {
            r.rows.iter().find(|row| {
                row.customer == customer.id && row.currency.eq_ignore_ascii_case(&customer.currency)
            })
        })
        .and_then(|row| {
            let projected = row.models.get(diff["model"].as_str()?)?;
            Some(row.actual_cents.iter().zip(projected).take(3)
                .map(|(previous, projected)| json!({"previous": previous, "projected": projected}))
                .collect::<Vec<_>>())
        });
    // The switch diff writes 0 for both amounts when its replay has no row for the customer.
    // Show amounts only when that replay row exists, so the card never shows a made-up $0.00.
    let (previous, projected) = if projected_bills.is_some() {
        (amounts["pays_now_cents"].clone(), amounts["would_pay_cents"].clone())
    } else {
        (Value::Null, Value::Null)
    };
    // Replay rows are already recorded in the customer's invoice currency.
    Ok(Some(json!({
        "new_plan": diff["model_name"], "starts_at": starts, "currency": customer.currency,
        "previous": previous, "projected": projected,
        "comparison": projected_bills.unwrap_or_default(),
    })))
}

/// Read one customer's usage, billing history and next invoice.
#[utoipa::path(get, path = "/v1/embed/{workspace}/customers/{customer}", tag = "embed",
    params(("workspace" = String, Path, description = "Workspace handle returned at issuance"),
        ("customer" = String, Path, description = "The customer bound to this token"),
        ("x-pricelab-embed-audience" = String, Header, description = "The exact origin bound to this token")),
    responses((status = 200, description = "Customer usage and billing view", body = Object),
        (status = 401, body = super::super::error::ErrorBody), (status = 403, body = super::super::error::ErrorBody),
        (status = 404, body = super::super::error::ErrorBody), (status = 409, body = super::super::error::ErrorBody),
        (status = 503, body = super::super::error::ErrorBody)),
    security(("embed_token" = [])))]
pub(in crate::api::v1) async fn get(
    State(app): State<App>,
    Extension(access): Extension<Authorized>,
    Path((workspace, customer)): Path<(String, String)>,
) -> Result<Response, V1Error> {
    let ws = &access.ws;
    scoped_workspace(ws, &workspace)?;
    if access.claims.customer.as_deref() != Some(&customer) {
        return Err(denied());
    }
    let (snapshot, customer) = find(ws, &customer)?;
    let (usage, invoice) = stripe_reads(ws, &snapshot, &customer).await;
    let questions = invoice::questions(&ws.db, Some(&customer.id))
        .iter()
        .filter(|q| q.line_key.starts_with("embed:"))
        .take(30)
        .map(question_view)
        .collect::<Vec<_>>();
    let change = if app.gov.flag_on(Flag::Approvals, &ws.id).await {
        approved_change(ws, &customer)?
    } else {
        None
    };
    Ok(data(
        ws,
        json!({
            "customer": customer.id, "name": customer.name, "plan": customer.plan_name,
            "usage_error": usage.is_err(), "usage": usage.unwrap_or_default(),
            "history": history(&snapshot, &customer), "as_of": snapshot.as_of,
            "invoice_error": invoice.is_err(), "invoice": invoice.unwrap_or_default(),
            "questions": questions, "question_create": access.claims.question_create,
            "change": change,
        }),
    ))
}

type StripeReads = (Result<Vec<Usage>, V1Error>, Result<Option<Value>, V1Error>);

/// How long one customer's Stripe reads are reused. A host page in front of many customers
/// would otherwise spend the workspace's Stripe rate limit on reloads.
const CACHE_SECONDS: u64 = 60;
/// Most customers kept at once in this process. Past it, expired entries go first, then all.
const CACHE_ENTRIES: usize = 2_048;

#[derive(Clone)]
struct CachedReads {
    at: std::time::Instant,
    usage: Value,
    invoice: Value,
}

type CacheKey = (String, String, String);

fn cache() -> &'static std::sync::Mutex<std::collections::HashMap<CacheKey, CachedReads>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<CacheKey, CachedReads>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The customer's usage and next invoice from Stripe, reused for up to 60 seconds per
/// workspace, Stripe account and customer. Failed reads are never kept.
async fn stripe_reads(ws: &Ws, snapshot: &Snapshot, customer: &Customer) -> StripeReads {
    let key = (
        ws.id.clone(),
        super::super::super::ws_account(ws).to_owned(),
        customer.id.clone(),
    );
    let now = std::time::Instant::now();
    let fresh = |entry: &CachedReads| {
        now.saturating_duration_since(entry.at) < std::time::Duration::from_secs(CACHE_SECONDS)
    };
    let hit = cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .filter(|entry| fresh(entry))
        .cloned();
    if let Some(entry) = hit {
        let usage = serde_json::from_value::<Vec<Usage>>(entry.usage).map_err(V1Error::internal);
        return (usage, Ok(Some(entry.invoice).filter(|v| !v.is_null())));
    }
    let (usage, invoice) =
        tokio::join!(usage(ws, snapshot, customer), invoice_view(ws, customer));
    if let (Ok(read), Ok(draft)) = (&usage, &invoice)
        && let Ok(usage) = serde_json::to_value(read)
    {
        let mut all = cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if all.len() >= CACHE_ENTRIES {
            all.retain(|_, entry| fresh(entry));
            if all.len() >= CACHE_ENTRIES {
                all.clear();
            }
        }
        all.insert(
            key,
            CachedReads {
                at: now,
                usage,
                invoice: draft.clone().unwrap_or(Value::Null),
            },
        );
    }
    (usage, invoice)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::api::v1) struct Ask {
    line_id: String,
    text: String,
}

fn question_view(q: &invoice::Question) -> Value {
    let parts = q.line_key.split(':').collect::<Vec<_>>();
    json!({
        "id": q.id, "at": q.at, "status": q.status, "reply": q.reply,
        "invoice_id": parts.get(1), "line_id": parts.get(2), "line": q.line, "text": q.text,
    })
}

/// Ask about a line on the customer's editable Stripe invoice.
#[utoipa::path(post, path = "/v1/invoices/{id}/questions", tag = "embed", request_body = Ask,
    params(("id" = String, Path, description = "The customer's draft Stripe invoice"),
        ("x-pricelab-embed-audience" = String, Header, description = "The exact origin bound to this token")),
    responses((status = 201, description = "New question receipt", body = Object),
        (status = 200, description = "Previously recorded question receipt", body = Object),
        (status = 400, body = super::super::error::ErrorBody), (status = 401, body = super::super::error::ErrorBody),
        (status = 403, body = super::super::error::ErrorBody), (status = 404, body = super::super::error::ErrorBody),
        (status = 501, body = super::super::error::ErrorBody)),
    security(("embed_token" = [])))]
pub(in crate::api::v1) async fn ask(
    State(app): State<App>,
    Extension(access): Extension<Authorized>,
    Path(id): Path<String>,
    Json(input): Json<Ask>,
) -> Result<Response, V1Error> {
    let ws = &access.ws;
    let customer = access.claims.customer.as_deref().ok_or_else(denied)?;
    let (_, customer) = find(ws, customer)?;
    let text = input.text.trim();
    if !stripe_id(&id, "in_") || !stripe_id(&input.line_id, "il_") {
        return Err(V1Error::not_found("No such invoice line"));
    }
    if text.is_empty() || text.chars().count() > invoice::MAX_QUESTION {
        return Err(V1Error::bad(
            "Write a question between 1 and 500 characters",
        ));
    }
    let key = format!("embed:{id}:{}", input.line_id);
    if let Some(q) = invoice::questions(&ws.db, Some(&customer.id))
        .iter()
        .find(|q| q.line_key == key)
    {
        return Ok(data(ws, question_view(q)));
    }
    let draft = next_draft(ws, &customer)
        .await?
        .filter(|draft| draft["id"].as_str() == Some(&id))
        .ok_or_else(|| V1Error::not_found("No editable invoice. Contact your billing team"))?;
    let lines = draft_lines(ws, &draft).await?;
    let line = lines
        .iter()
        .find(|line| line["id"].as_str() == Some(&input.line_id))
        .ok_or_else(|| V1Error::not_found("No such invoice line"))?;
    let q = invoice::Question {
        id: uuid::Uuid::new_v4().simple().to_string(),
        customer: customer.id.clone(),
        line_key: key,
        line: line["description"]
            .as_str()
            .unwrap_or("Invoice line")
            .into(),
        text: text.into(),
        at: super::now(),
        status: "open".into(),
        ..Default::default()
    };
    // Recheck Stripe after reading the lines so a finalized invoice cannot gain a question.
    // Stripe and the workspace store cannot share a transaction.
    let current = ws
        .st
        .clone()
        .read_only()
        .why("Customer embed: confirm invoice is editable")
        .get(&format!("/v1/invoices/{id}"), &Form::new())
        .await
        .map_err(upstream)?;
    if current["customer"].as_str() != Some(&customer.id) || current["status"] != "draft" {
        return Err(V1Error::not_found(
            "No editable invoice. Contact your billing team",
        ));
    }
    let (stored, created) = save_question(ws, &q)?;
    if created {
        record(
            &app,
            ws,
            "embed_customer",
            &customer.id,
            "question.created",
            "invoice_question",
            &stored.id,
        )
        .await;
    }
    let mut response = data(ws, question_view(&stored));
    *response.status_mut() = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok(response)
}

fn save_question(ws: &Ws, q: &invoice::Question) -> Result<(invoice::Question, bool), V1Error> {
    for _ in 0..8 {
        let before: Option<Vec<invoice::Question>> = ws.db.get(QUESTIONS)?;
        let mut rows = before.clone().unwrap_or_default();
        if let Some(found) = rows
            .iter()
            .find(|r| r.customer == q.customer && r.line_key == q.line_key)
        {
            return Ok((found.clone(), false));
        }
        if rows
            .iter()
            .filter(|r| r.customer == q.customer && r.status == "open")
            .count()
            >= invoice::MAX_OPEN
        {
            return Err(V1Error::conflict(
                "There are already 10 questions waiting for a reply",
            ));
        }
        let fingerprint = serde_json::to_string(&before).map_err(V1Error::internal)?;
        rows.push(q.clone());
        if ws.db.put_if(
            QUESTIONS,
            |current: Option<Vec<invoice::Question>>| {
                serde_json::to_string(&current).is_ok_and(|r| r == fingerprint)
            },
            &rows,
        )? {
            return Ok((q.clone(), true));
        }
    }
    Err(V1Error::conflict(
        "The invoice questions changed. Try again",
    ))
}
