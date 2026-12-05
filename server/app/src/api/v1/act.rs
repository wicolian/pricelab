//! Act: switch customers to a drafted price, in two calls.
//!
//! 1. `POST /v1/switches` proposes: it checks the draft, the replay and the customers,
//!    freezes what would change (the diff) and returns a confirmation id that works once,
//!    for 15 minutes. nothing is written to Stripe.
//! 2. `POST /v1/switches/{id}/confirm` with that id runs the switch, only for an owner
//!    or admin (or a key an owner or admin made with `switch:approve`), only for that exact
//!    diff, and only if the replay and the drafts are still the ones the diff was made from.
//!    four eyes: when the workspace has more than one owner or admin, the person (or key)
//!    who proposed cannot confirm.
//!
//! the run itself is the same code as the app's Switch button (`begin_switch`): the same
//! guardrails, finance holds and Stripe steps, checked again when it runs.

use super::super::{App, SwitchReq, begin_switch};
use super::error::{Code, V1Error};
use super::page::{PageQuery, page};
use super::{ApproveScope, Ctx, Out, Principal, ReadScope, SwitchScope, audit, need_flag, need_writable};
use crate::platform::{flags::Flag, roles::Role};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

/// how long a confirmation id works
pub const CONFIRM_SECS: i64 = 15 * 60;
const STORE: &str = "v1_switches";
const KEEP: usize = 50;

#[derive(Serialize, Deserialize, Clone, ToSchema, PartialEq, Debug)]
pub struct DiffRow {
    pub customer: String,
    pub name: String,
    /// the customer's last month as Stripe billed it
    pub pays_now_cents: i64,
    /// the same month priced on the draft by a Stripe invoice preview
    pub would_pay_cents: i64,
}

/// exactly what a confirmation runs. if any part of it changes, the proposal is stale
#[derive(Serialize, Deserialize, Clone, ToSchema, PartialEq, Debug)]
pub struct Diff {
    pub replay_id: String,
    /// the drafts' fingerprint when the proposal was made
    pub drafts_hash: String,
    pub model: String,
    pub model_name: String,
    /// the customers to move, sorted
    pub customers: Vec<String>,
    pub rows: Vec<DiffRow>,
    /// the guardrail list's fingerprint; the rules are checked again when the switch runs
    pub rules_version: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Stored {
    id: String,
    status: String,
    diff: Diff,
    confirm_hash: String,
    created_at: i64,
    expires_at: i64,
    proposed_by: String,
    /// the person behind the proposer (for a key, who made it); None when not known
    #[serde(default)]
    proposed_person: Option<String>,
    confirmed_by: Option<String>,
    confirmed_at: Option<i64>,
    self_approved: bool,
    run_id: Option<String>,
    note: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Receipt {
    /// running, done or error
    pub status: String,
    pub steps: Vec<ReceiptStep>,
    pub error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ReceiptStep {
    pub at: Option<String>,
    pub label: String,
    pub detail: String,
    /// the Stripe object this step made or touched
    pub object: Option<String>,
    pub ok: bool,
}

#[derive(Serialize, ToSchema)]
pub struct SwitchOut {
    /// sw_...
    pub id: String,
    /// proposed, running, done, error, expired, stale
    pub status: String,
    pub diff: Diff,
    pub created_at: Option<String>,
    pub expires_at: Option<String>,
    /// who proposed: member:..., session:... or key:...
    pub proposed_by: String,
    pub confirmed_by: Option<String>,
    pub confirmed_at: Option<String>,
    /// the only owner or admin confirmed their own proposal (recorded in the audit log)
    pub self_approved: bool,
    /// only in the answer to the proposal: send it to confirm. it works once
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmation_id: Option<String>,
    /// the switch run's step receipts, once confirmed
    pub receipt: Option<Receipt>,
    pub note: Option<String>,
    /// the next step, as a command
    pub next: String,
}

#[derive(Serialize, ToSchema)]
pub struct SwitchList {
    pub data: Vec<SwitchOut>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct ProposeIn {
    /// the draft's id, from GET /v1/drafts
    pub model: String,
    /// Stripe customer ids to move
    pub customers: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct ConfirmIn {
    /// the confirmation_id the proposal returned
    pub confirmation_id: String,
}

fn hash(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn rules_version() -> String {
    hash(&serde_json::to_string(&crate::guard::rules()).unwrap_or_default())[..16].to_string()
}

fn load(ws: &super::Ws) -> Result<Vec<Stored>, V1Error> {
    Ok(ws.db.get::<Vec<Stored>>(STORE)?.unwrap_or_default())
}

fn save(ws: &super::Ws, all: &[Stored]) -> Result<(), V1Error> {
    let start = all.len().saturating_sub(KEEP);
    ws.db.put(STORE, &all[start..].to_vec())?;
    Ok(())
}

fn receipt(ws: &super::Ws, run_id: &Option<String>) -> Option<Receipt> {
    let id = run_id.as_ref()?;
    let now = ws.switch.lock().ok().map(|r| r.clone());
    let run = match now {
        Some(r) if &r.id == id => r,
        _ => ws.db.get::<crate::switch::Run>("switch_run").ok().flatten().filter(|r| &r.id == id)?,
    };
    Some(Receipt {
        status: run.status.clone(),
        steps: run.steps.iter().map(|s| ReceiptStep { at: super::rfc3339(s.at), label: s.label.clone(), detail: s.detail.clone(), object: s.object.clone(), ok: s.ok }).collect(),
        error: run.error.clone(),
    })
}

fn out(ws: &super::Ws, s: &Stored, confirmation: Option<String>) -> SwitchOut {
    let receipt = receipt(ws, &s.run_id);
    let mut status = s.status.clone();
    if let Some(r) = receipt.as_ref().filter(|_| status == "running" || status == "confirmed") {
        status = r.status.clone();
    }
    let now = chrono::Utc::now().timestamp();
    if status == "proposed" && now > s.expires_at {
        status = "expired".into();
    }
    let next = match status.as_str() {
        "proposed" => format!("An owner or admin confirms: pricelab switch confirm {} --confirmation <id>", s.id),
        "running" => format!("pricelab switch status {}", s.id),
        "expired" | "stale" => "Propose again: pricelab switch request".into(),
        _ => "pricelab margin, after the next renewals".into(),
    };
    SwitchOut {
        id: s.id.clone(),
        status,
        diff: s.diff.clone(),
        created_at: super::rfc3339(s.created_at),
        expires_at: super::rfc3339(s.expires_at),
        proposed_by: s.proposed_by.clone(),
        confirmed_by: s.confirmed_by.clone(),
        confirmed_at: s.confirmed_at.and_then(super::rfc3339),
        self_approved: s.self_approved,
        confirmation_id: confirmation,
        receipt,
        note: s.note.clone(),
        next,
    }
}

/// the diff a proposal would freeze right now, or why there is none
fn current_diff(ws: &super::Ws, model: &str, customers: &[String]) -> Result<Diff, V1Error> {
    let p: crate::pricing::Proposals = ws.db.get("proposals")?.ok_or_else(|| V1Error::not_ready("No pricing drafts yet. POST /v1/drafts makes them"))?;
    let m = p.models.iter().find(|m| m.id == model).ok_or_else(|| V1Error::bad(format!("No draft with id {model}. GET /v1/drafts lists them")))?;
    let r: crate::replay::Replay = ws.db.get("replay")?.filter(|r: &crate::replay::Replay| r.status == "done").ok_or_else(|| V1Error::not_ready("No finished replay. POST /v1/replays, then propose"))?;
    if r.proposals_hash != p.hash {
        return Err(V1Error::new(StatusCode::CONFLICT, Code::StaleProposal, "The drafts changed after the last replay. Replay again (POST /v1/replays), then propose"));
    }
    let snap: crate::sync::Snapshot = ws.db.get("snapshot")?.ok_or_else(|| V1Error::not_ready("No margin check yet. POST /v1/sync first"))?;
    let mut ids: Vec<String> = customers.iter().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err(V1Error::bad("Name at least one customer to move"));
    }
    if ids.len() > 500 {
        return Err(V1Error::bad("Propose at most 500 customers at once"));
    }
    let unknown: Vec<&String> = ids.iter().filter(|id| !snap.customers.iter().any(|c| &c.id == *id)).collect();
    if !unknown.is_empty() {
        return Err(V1Error::bad(format!("Not customers of this workspace: {}", unknown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))));
    }
    let rows = ids
        .iter()
        .map(|id| {
            let row = r.rows.iter().find(|x| &x.customer == id);
            DiffRow {
                customer: id.clone(),
                name: snap.customers.iter().find(|c| &c.id == id).map(|c| c.name.clone()).unwrap_or_default(),
                pays_now_cents: row.and_then(|x| x.actual_cents.last().copied()).unwrap_or(0),
                would_pay_cents: row.and_then(|x| x.models.get(model)).and_then(|v| v.last().copied()).unwrap_or(0),
            }
        })
        .collect();
    Ok(Diff {
        replay_id: super::decide::replay_id(&r),
        drafts_hash: p.hash.clone(),
        model: m.id.clone(),
        model_name: m.name.clone(),
        customers: ids,
        rows,
        rules_version: rules_version(),
    })
}

/// propose a switch: shared by POST /v1/switches and the MCP propose_switch tool
pub async fn propose_core(app: &App, ws: &super::Ws, who: &Principal, demo: bool, req: ProposeIn) -> Result<SwitchOut, V1Error> {
    need_flag(app, ws, Flag::Approvals).await?;
    need_writable(demo, "switch customers")?;
    let diff = current_diff(ws, &req.model, &req.customers)?;
    let now = chrono::Utc::now().timestamp();
    let id = format!("sw_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]);
    let confirmation = format!("swc_{}", uuid::Uuid::new_v4().simple());
    let s = Stored {
        id: id.clone(),
        status: "proposed".into(),
        diff,
        confirm_hash: hash(&confirmation),
        created_at: now,
        expires_at: now + CONFIRM_SECS,
        proposed_by: who.id(),
        proposed_person: who.person.clone(),
        confirmed_by: None,
        confirmed_at: None,
        self_approved: false,
        run_id: None,
        note: None,
    };
    let mut all = load(ws)?;
    all.push(s.clone());
    save(ws, &all)?;
    audit(app, ws, who, "switch.proposed", "switch", &id, json!({"model": s.diff.model, "customers": s.diff.customers.len(), "replay": s.diff.replay_id})).await;
    let o = out(ws, &s, Some(confirmation));
    super::webhooks::emit(app, ws, "switch.approval_requested", json!({"switch": o.id, "model": o.diff.model_name, "customers": o.diff.customers.len(), "expires_at": o.expires_at})).await;
    Ok(o)
}

/// how many people may approve in this workspace (owners and admins)
async fn approvers(app: &App, ws: &super::Ws) -> usize {
    match app.gov.members(&ws.id).await {
        Ok(m) => m.iter().filter(|m| matches!(m.role, Role::Owner | Role::Admin)).count(),
        // when the list cannot be read, assume more than one: four eyes stays on
        Err(_) => 2,
    }
}

/// confirm a switch: shared by POST /v1/switches/{id}/confirm and the MCP confirm_switch tool
pub async fn confirm_core(app: &App, ws: &std::sync::Arc<super::Ws>, who: &Principal, demo: bool, id: &str, confirmation_id: &str) -> Result<SwitchOut, V1Error> {
    need_flag(app, ws, Flag::Approvals).await?;
    need_writable(demo, "switch customers")?;
    if !who.approver() {
        return Err(V1Error::new(StatusCode::FORBIDDEN, Code::ForbiddenRole, "Only an owner or admin confirms a switch (or a key an owner or admin made with switch:approve)"));
    }
    let mut all = load(ws)?;
    let Some(i) = all.iter().position(|s| s.id == id) else {
        return Err(V1Error::not_found("No such switch proposal in this workspace"));
    };
    let now = chrono::Utc::now().timestamp();
    let s = all[i].clone();
    if s.status != "proposed" {
        return Err(V1Error::conflict(format!("This proposal is {}, not waiting for a confirmation", s.status)));
    }
    if hash(confirmation_id.trim()) != s.confirm_hash {
        tracing::info!(target: "pricelab::v1", workspace = %ws.id, switch = %id, "confirmation id refused");
        return Err(V1Error::new(StatusCode::FORBIDDEN, Code::ConfirmationMismatch, "That confirmation id is not this proposal's"));
    }
    if now > s.expires_at {
        all[i].status = "expired".into();
        save(ws, &all)?;
        return Err(V1Error::new(StatusCode::GONE, Code::ConfirmationExpired, "The 15 minutes to confirm have passed. Propose again"));
    }
    // four eyes compares people, not credentials: a key counts as whoever made it, and a key
    // whose maker is not known never counts as a second person
    let same_person = match (&who.person, &s.proposed_person) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    };
    if same_person && approvers(app, ws).await > 1 {
        let why = if who.person.is_none() || s.proposed_person.is_none() {
            "Four eyes: pricelab cannot tell who is behind one of these keys, so another owner or admin must confirm, signed in or with a key they made"
        } else {
            "Four eyes: another owner or admin must confirm what you proposed, signed in or with a key they made"
        };
        return Err(V1Error::new(StatusCode::FORBIDDEN, Code::SecondApproverNeeded, why));
    }
    // the diff must still be the world as it is: same replay, same drafts, same customers' rows
    let fresh = current_diff(ws, &s.diff.model, &s.diff.customers);
    if fresh.as_ref().map(|d| d != &s.diff).unwrap_or(true) {
        all[i].status = "stale".into();
        all[i].note = Some(match fresh {
            Err(e) => e.message,
            Ok(_) => "The replay, the drafts or the guardrails changed after the proposal".into(),
        });
        save(ws, &all)?;
        return Err(V1Error::new(StatusCode::CONFLICT, Code::StaleProposal, "What this proposal was built on changed (replay, drafts or guardrails). Nothing ran. Propose again"));
    }
    // used once, whatever happens next
    all[i].status = "confirmed".into();
    all[i].confirmed_by = Some(who.id());
    all[i].confirmed_at = Some(now);
    all[i].self_approved = same_person;
    save(ws, &all)?;
    let run = begin_switch(app.clone(), ws.clone(), SwitchReq { model: s.diff.model.clone(), customers: s.diff.customers.clone() }).await;
    let mut all = load(ws)?;
    let Some(i) = all.iter().position(|x| x.id == id) else { return Err(V1Error::internal("proposal vanished")) };
    match run {
        Ok(r) => {
            all[i].status = "running".into();
            all[i].run_id = Some(r.id.clone());
        }
        Err(e) => {
            all[i].status = "error".into();
            all[i].note = Some(e.1.clone());
            save(ws, &all)?;
            audit(app, ws, who, "switch.confirm_failed", "switch", id, json!({"reason": e.1})).await;
            return Err(e.into());
        }
    }
    save(ws, &all)?;
    audit(app, ws, who, "switch.confirmed", "switch", id, json!({"self_approved": same_person, "proposed_by": s.proposed_by, "run": all[i].run_id})).await;
    Ok(out(ws, &all[i], None))
}

/// propose moving customers to a draft. nothing changes in Stripe until someone confirms
#[utoipa::path(post, path = "/v1/switches", tag = "act", request_body = ProposeIn,
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 201, description = "Proposed. The answer holds the confirmation_id, once", body = SwitchOut),
        (status = 409, description = "No replay, or the drafts changed after it (stale_proposal)", body = super::error::ErrorBody),
        (status = 403, description = "approvals flag off (flag_off), or the demo", body = super::error::ErrorBody)),
    security(("api_key" = ["switch:write"])))]
pub async fn propose(State(app): State<App>, c: Ctx<SwitchScope>, Json(req): Json<ProposeIn>) -> Result<(StatusCode, Json<SwitchOut>), V1Error> {
    Ok((StatusCode::CREATED, Json(propose_core(&app, &c.ws, &c.who, c.demo, req).await?)))
}

/// confirm a proposed switch and run it on Stripe. needs an Idempotency-Key
#[utoipa::path(post, path = "/v1/switches/{id}/confirm", tag = "act", request_body = ConfirmIn,
    params(("id" = String, Path, description = "sw_..."), ("Idempotency-Key" = String, Header, description = "required: this moves money")),
    responses((status = 200, description = "Confirmed and running", body = SwitchOut),
        (status = 403, description = "confirmation_mismatch, second_approver_needed, forbidden_role or flag_off", body = super::error::ErrorBody),
        (status = 409, description = "stale_proposal, or not waiting for a confirmation", body = super::error::ErrorBody),
        (status = 410, description = "confirmation_expired", body = super::error::ErrorBody)),
    security(("api_key" = ["switch:approve"])))]
pub async fn confirm(State(app): State<App>, c: Ctx<ApproveScope>, Path(id): Path<String>, Json(req): Json<ConfirmIn>) -> Out<SwitchOut> {
    Ok(Json(confirm_core(&app, &c.ws, &c.who, c.demo, &id, &req.confirmation_id).await?))
}

/// one switch: its diff, who proposed and confirmed it, and the step receipts
#[utoipa::path(get, path = "/v1/switches/{id}", tag = "act", params(("id" = String, Path, description = "sw_...")),
    responses((status = 200, body = SwitchOut), (status = 404, body = super::error::ErrorBody)),
    security(("api_key" = ["read"])))]
pub async fn get(c: Ctx<ReadScope>, Path(id): Path<String>) -> Out<SwitchOut> {
    let all = load(&c.ws)?;
    let s = all.iter().find(|s| s.id == id).ok_or_else(|| V1Error::not_found("No such switch in this workspace"))?;
    Ok(Json(out(&c.ws, s, None)))
}

/// switches, newest first
#[utoipa::path(get, path = "/v1/switches", tag = "act", params(PageQuery),
    responses((status = 200, body = SwitchList)), security(("api_key" = ["read"])))]
pub async fn list(c: Ctx<ReadScope>, Query(q): Query<PageQuery>) -> Out<SwitchList> {
    let all = load(&c.ws)?;
    let p = page(all, |s| (-s.created_at, s.id.clone()), &q)?;
    Ok(Json(SwitchList { data: p.data.iter().map(|s| out(&c.ws, s, None)).collect(), has_more: p.has_more, next_cursor: p.next_cursor }))
}

/// the proposal a finished run belongs to, if any, for the price_switch.done event
pub fn proposal_of_run(ws: &super::Ws, run_id: &str) -> Option<String> {
    load(ws).ok()?.into_iter().find(|s| s.run_id.as_deref() == Some(run_id)).map(|s| s.id)
}

/// one switch, or the newest five, as json, for the MCP switch_status tool
pub fn status_json(ws: &super::Ws, id: Option<&str>) -> Result<serde_json::Value, V1Error> {
    let all = load(ws)?;
    let v = match id {
        Some(id) => {
            let s = all.iter().find(|s| s.id == id).ok_or_else(|| V1Error::not_found("No such switch in this workspace"))?;
            json!({"switch": out(ws, s, None)})
        }
        None => json!({"switches": all.iter().rev().take(5).map(|s| out(ws, s, None)).collect::<Vec<_>>()}),
    };
    Ok(v)
}
