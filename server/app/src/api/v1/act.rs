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

use super::super::{App, SwitchFailure, SwitchReq, begin_switch};
use std::collections::BTreeMap;
use rusqlite::{OptionalExtension, Transaction};
use pricelab_core::finding::{Finding, FindingStatus};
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
    /// the selected customers, sorted
    pub customers: Vec<String>,
    pub rows: Vec<DiffRow>,
    /// selected customers excluded by subscription eligibility, finance holds or locked rules
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub excluded: BTreeMap<String, String>,
    /// the guardrail list's fingerprint; the rules are checked again when the switch runs
    pub rules_version: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Stored {
    id: String,
    status: String,
    diff: Diff,
    confirm_hash: String,
    #[serde(default)]
    execution_hash: Option<String>,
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
    /// running, done, error or interrupted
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
    /// proposed, running, done, error, expired, stale, interrupted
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

fn update<T>(db: &crate::db::Db, change: impl FnOnce(&mut Vec<Stored>) -> Result<T, V1Error>) -> Result<T, V1Error> {
    update_in(db, |_, rows| change(rows))
}

fn update_in<T>(db: &crate::db::Db, change: impl FnOnce(&Transaction<'_>, &mut Vec<Stored>) -> Result<T, V1Error>) -> Result<T, V1Error> {
    let mut conn = db.conn();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(V1Error::internal)?;
    let saved: Option<String> = tx.query_row("select value from kv where key = ?1", [STORE], |r| r.get(0))
        .optional().map_err(V1Error::internal)?;
    let mut all = saved.as_deref().map(serde_json::from_str).transpose().map_err(V1Error::internal)?.unwrap_or_default();
    let result = change(&tx, &mut all)?;
    let start = all.len().saturating_sub(KEEP);
    let encoded = serde_json::to_string(&all[start..]).map_err(V1Error::internal)?;
    tx.execute(
        "insert into kv(key,value,updated) values (?1,?2,?3) on conflict(key) do update set value=excluded.value, updated=excluded.updated",
        rusqlite::params![STORE, encoded, chrono::Utc::now().timestamp()],
    ).map_err(V1Error::internal)?;
    tx.commit().map_err(V1Error::internal)?;
    Ok(result)
}

fn transition(ws: &super::Ws, expected: &Stored, set: impl FnOnce(&mut Stored)) -> Result<Stored, V1Error> {
    update(&ws.db, |all| {
        let row = all.iter_mut().find(|row| row.id == expected.id)
            .ok_or_else(|| V1Error::not_found("No such switch proposal in this workspace"))?;
        if row != expected {
            return Err(V1Error::conflict("This proposal changed or was already confirmed"));
        }
        set(row);
        Ok(row.clone())
    })
}

fn unfinished(status: &str) -> bool {
    matches!(status, "confirmed" | "running")
}

const INTERRUPTED: &str = "The server stopped before this switch finished. Check Stripe for changes, then make a new proposal";

pub(crate) fn recover(db: &crate::db::Db) -> Result<(), V1Error> {
    let proposals = db.get::<Vec<Stored>>(STORE)?.unwrap_or_default();
    if !proposals.iter().any(|row| unfinished(&row.status)) {
        return Ok(());
    }
    let run = db.get::<crate::switch::Run>("switch_run")?;
    update_in(db, |tx, all| {
        for row in all.iter_mut().filter(|row| unfinished(&row.status)) {
            let terminal = run.as_ref().filter(|r| row.run_id.as_ref() == Some(&r.id) && matches!(r.status.as_str(), "done" | "error"));
            if let Some(r) = terminal {
                row.status.clone_from(&r.status);
                if r.status == "done" { super::findings::resolve(tx, &row.id)?; }
            } else {
                row.status = "interrupted".into();
                row.note = Some(INTERRUPTED.into());
            }
        }
        Ok(())
    })
}

pub(super) fn interrupted(ws: &super::Ws, id: &str) -> Result<bool, V1Error> {
    Ok(load(ws)?.iter().any(|row| row.id == id && row.status == "interrupted"))
}

pub(in crate::api) fn finish(ws: &super::Ws, run: &crate::switch::Run) -> Result<(), V1Error> {
    if !load(ws)?.iter().any(|row| row.run_id.as_ref() == Some(&run.id)) {
        return Ok(());
    }
    update_in(&ws.db, |tx, all| {
        if let Some(row) = all.iter_mut().find(|row| row.run_id.as_ref() == Some(&run.id) && unfinished(&row.status)) {
            row.status.clone_from(&run.status);
            if run.status == "done" { super::findings::resolve(tx, &row.id)?; }
        }
        Ok(())
    })
}

fn receipt(ws: &super::Ws, run_id: &Option<String>) -> Option<Receipt> {
    let id = run_id.as_ref()?;
    let now = ws.switch.lock().ok().map(|r| r.clone());
    let run = match now {
        Some(r) if &r.id == id => r,
        _ => ws.db.get::<crate::switch::Run>("switch_run").ok().flatten().filter(|r| &r.id == id)?,
    };
    let mask = |text: &str| text.replace(&ws.id, &crate::platform::handle(&ws.id));
    Some(Receipt {
        status: run.status.clone(),
        steps: run.steps.iter().map(|s| ReceiptStep { at: super::rfc3339(s.at), label: s.label.clone(), detail: mask(&s.detail), object: s.object.as_deref().map(mask), ok: s.ok }).collect(),
        error: run.error.as_deref().map(mask),
    })
}

fn out(ws: &super::Ws, s: &Stored, confirmation: Option<String>) -> SwitchOut {
    let mut receipt = receipt(ws, &s.run_id);
    if let Some(receipt) = receipt.as_mut().filter(|_| s.status == "interrupted") {
        receipt.status = "interrupted".into();
        receipt.error = Some(INTERRUPTED.into());
    }
    let mut status = s.status.clone();
    if let Some(r) = receipt.as_ref().filter(|_| unfinished(&status)) {
        status = r.status.clone();
    }
    let now = chrono::Utc::now().timestamp();
    if status == "proposed" && now > s.expires_at {
        status = "expired".into();
    }
    let next = match status.as_str() {
        "proposed" => format!("An owner or admin confirms: pricelab switch confirm {} --confirmation <id>", s.id),
        "running" => format!("pricelab switch status {}", s.id),
        "expired" | "stale" | "interrupted" => "Propose again: pricelab switch request".into(),
        _ => "pricelab margin, after the next renewals".into(),
    };
    SwitchOut {
        id: s.id.clone(),
        status,
        diff: s.diff.clone(),
        created_at: super::rfc3339(s.created_at),
        expires_at: super::rfc3339(s.expires_at),
        proposed_by: s.proposed_by.replace(&format!("session:{}", ws.id), &format!("session:{}", crate::platform::handle(&ws.id))),
        confirmed_by: s.confirmed_by.as_ref().map(|actor| actor.replace(&format!("session:{}", ws.id), &format!("session:{}", crate::platform::handle(&ws.id)))),
        confirmed_at: s.confirmed_at.and_then(super::rfc3339),
        self_approved: s.self_approved,
        confirmation_id: confirmation,
        receipt,
        note: s.note.as_ref().map(|note| note.replace(&ws.id, &crate::platform::handle(&ws.id))),
        next,
    }
}

/// All inputs the worker uses, captured together with the signed diff. A new request
/// recomputes the fingerprint, and the worker receives these values rather than reloading them.
pub(in crate::api) struct Execution {
    pub snapshot: crate::sync::Snapshot,
    pub proposals: crate::pricing::Proposals,
    pub replay: crate::replay::Replay,
    pub schedule: BTreeMap<String, crate::switch::BoundSchedule>,
    exclusions: BTreeMap<String, String>,
    pub account_guards: BTreeMap<String, crate::guard::Block>,
    local_hash: String,
    live_hash: String,
}

impl Execution {
    fn fingerprint(&self) -> String {
        hash(&format!("{}:{}", self.local_hash, self.live_hash))
    }

    pub(in crate::api) async fn recheck(self, ws: &super::Ws, model: &str, customers: &[String]) -> Result<Self, V1Error> {
        let (_, fresh) = current_plan(ws, model, customers).map_err(|_| stale())?;
        if fresh.local_hash != self.local_hash {
            return Err(stale());
        }
        let fresh = fresh.check_stripe(ws).await?;
        if fresh.fingerprint() != self.fingerprint() {
            return Err(stale());
        }
        Ok(fresh)
    }

    pub(in crate::api) fn check_local(&self, ws: &super::Ws, model: &str, customers: &[String]) -> Result<(), V1Error> {
        let (_, current) = current_plan(ws, model, customers).map_err(|_| stale())?;
        if current.local_hash != self.local_hash {
            return Err(stale());
        }
        Ok(())
    }

    async fn check_stripe(mut self, ws: &super::Ws) -> Result<Self, V1Error> {
        use futures::{StreamExt, TryStreamExt, stream};
        let st = ws.st.why("Switch: verify the account, subscriptions and schedules in the confirmation");
        let chosen: Vec<_> = self.snapshot.customers.iter().filter(|c| self.schedule.contains_key(&c.id)).cloned().collect();
        if chosen.is_empty() {
            return Ok(self);
        }
        let account = st.get("/v1/account", &crate::stripe::Form::new()).await.map_err(|_| stale())?;
        if account["id"].as_str() != Some(self.snapshot.account_id.as_str()) {
            return Err(stale());
        }
        let guard_inputs = chosen.iter().map(|c| (c.id.clone(), c.subscription_id.clone())).collect();
        // A Stripe account guard can already rule out a customer whose subscription changed.
        // Require exact subscription and schedule facts for the customers who can still move.
        self.account_guards = crate::guard::account_rules_many(&st, guard_inputs).await.into_iter()
            .filter_map(|(id, block)| block.map(|block| (id, block))).collect();
        if self.account_guards.values().any(|block| block.rule == "unchecked") {
            return Err(stale());
        }
        let chosen = chosen.into_iter().filter(|c| !self.account_guards.contains_key(&c.id));
        let facts: BTreeMap<String, (i64, serde_json::Value)> = stream::iter(chosen).map(|c| {
            let st = st.clone();
            async move {
                let sub = c.subscription_id.as_deref().ok_or_else(stale)?;
                let form = crate::stripe::Form::new().set("expand[]", "discounts");
                let live = st.get(&format!("/v1/subscriptions/{sub}"), &form).await.map_err(|_| stale())?;
                let item = &live["items"]["data"][0];
                let coupon = live["discounts"][0]["coupon"]["id"].as_str().or(live["discounts"][0]["source"]["coupon"].as_str());
                if live["id"].as_str() != Some(sub) || live["customer"].as_str() != Some(&c.id)
                    || live["status"].as_str() != Some(&c.sub_status) || live["currency"].as_str() != Some(&c.currency)
                    || live["schedule"].as_str() != c.schedule_id.as_deref()
                    || coupon != c.discount_coupon.as_deref()
                    || live["items"]["data"].as_array().map(Vec::len) != Some(1)
                    || item["id"].as_str() != c.subscription_item_id.as_deref()
                    || item["price"]["id"].as_str() != Some(&c.price_id)
                    || item["quantity"].as_i64().unwrap_or(1) != c.quantity
                    || item["current_period_end"].as_i64() != Some(c.period_end) {
                    return Err(stale());
                }
                let schedule = match &c.schedule_id {
                    Some(id) => st.get(&format!("/v1/subscription_schedules/{id}"), &crate::stripe::Form::new()).await.map_err(|_| stale())?,
                    None => serde_json::Value::Null,
                };
                let start = if c.schedule_id.is_some() {
                    schedule["current_phase"]["start_date"].as_i64()
                } else {
                    item["current_period_start"].as_i64()
                }.filter(|start| *start > 0 && *start < c.period_end).ok_or_else(stale)?;
                Ok((c.id.clone(), (start, schedule)))
            }
        }).buffer_unordered(8).try_collect().await?;
        for (id, (start, _)) in &facts {
            if let Some(schedule) = self.schedule.get_mut(id) {
                schedule.phase_start = *start;
            }
        }
        self.exclusions.extend(self.account_guards.iter().map(|(id, block)| (id.clone(), block.rule.clone())));
        self.live_hash = hash(&serde_json::to_string(&(facts, &self.account_guards)).map_err(V1Error::internal)?);
        Ok(self)
    }
}

fn stale() -> V1Error {
    V1Error::new(StatusCode::CONFLICT, Code::StaleProposal, "The account, pricing or schedule changed after this proposal. Propose again")
}

/// the diff a proposal would freeze right now, or why there is none
fn current_plan(ws: &super::Ws, model: &str, customers: &[String]) -> Result<(Diff, Execution), V1Error> {
    let p: crate::pricing::Proposals = ws.db.get("proposals")?.ok_or_else(|| V1Error::not_ready("No pricing drafts yet. POST /v1/drafts makes them"))?;
    let m = p.models.iter().find(|m| m.id == model).ok_or_else(|| V1Error::bad(format!("No draft with id {model}. GET /v1/drafts lists them")))?;
    if m.priced_by() == pricelab_core::engine::PricedBy::Engine {
        return Err(V1Error::new(StatusCode::CONFLICT, Code::MappedShapeNeedsPush,
            "This draft contains engine-priced shapes without switchable Stripe prices. No customers were moved"));
    }
    let saved: crate::replay::SavedReplay = ws.db.get("replay")?.filter(|r: &crate::replay::SavedReplay| r.replay.status == "done")
        .ok_or_else(|| V1Error::not_ready("No finished replay. POST /v1/replays, then propose"))?;
    let r = saved.replay;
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
    let diff = Diff {
        replay_id: super::decide::replay_id(&r),
        drafts_hash: p.hash.clone(),
        model: m.id.clone(),
        model_name: m.name.clone(),
        customers: ids,
        rows,
        excluded: BTreeMap::new(),
        rules_version: rules_version(),
    };
    let selected: Vec<_> = snap.customers.iter().filter(|c| diff.customers.contains(&c.id)).collect();
    let now = chrono::Utc::now().timestamp();
    let mut schedule = BTreeMap::new();
    let mut replay_bindings = BTreeMap::new();
    let notes: Vec<crate::finance::Note> = ws.db.get("finance_notes")?.unwrap_or_default();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let holds: Vec<_> = crate::finance::holds(&notes, &today).into_iter()
        .filter(|(id, _)| diff.customers.iter().any(|chosen| chosen == id)).collect();
    let mut exclusions: BTreeMap<_, _> = holds.iter().map(|(id, _)| (id.to_string(), "finance_hold".into())).collect();
    let has_subscriptions = selected.iter().any(|c| c.subscription_id.is_some());
    for c in &selected {
        if exclusions.contains_key(&c.id) {
            continue;
        }
        if c.subscription_id.is_none() || c.items != 1 {
            if has_subscriptions {
                exclusions.insert(c.id.clone(), "no_eligible_subscription".into());
            }
            continue;
        }
        let row = r.rows.iter().find(|row| row.customer == c.id).ok_or_else(stale)?;
        if row.actual_cents.is_empty() || row.models.get(model).is_none_or(Vec::is_empty)
            || row.previews.get(model).and_then(|ids| ids.last()).is_none_or(String::is_empty)
            || row.currency != c.currency
            || m.tier_for(&c.plan).is_none() || c.currency != "usd" {
            return Err(stale());
        }
        let binding = crate::replay::switch_binding(&snap, c, m);
        let replayed = saved.switch_bindings.get(&c.id).and_then(|models| models.get(model));
        let binding = binding.filter(|binding| Some(binding) == replayed)
            .ok_or_else(|| V1Error::new(StatusCode::CONFLICT, Code::StaleProposal,
                "The subscription or billing inputs differ from the replay. Replay again, then propose"))?;
        replay_bindings.insert(&c.id, binding);
        if let Some(block) = super::super::price_block(&r, model, c).and_then(|p| p.3) {
            exclusions.insert(c.id.clone(), block.rule);
            continue;
        }
        let at = crate::guard::switch_at(c.period_end, now.clamp(c.period_end - 31 * 86_400, c.period_end));
        schedule.insert(c.id.clone(), crate::switch::BoundSchedule { at, phase_start: 0 });
    }
    let ontology = crate::ontology::approved(&ws.db)?;
    let price_forms: Vec<_> = m.tiers.iter().map(|tier| {
        let forms: Vec<_> = tier.components.iter().map(|c| crate::replay::price_form(c, "usd").0).collect();
        (&tier.plan, forms)
    }).collect();
    let terms = json!({
        "account": snap.account_id, "linked_account": ws.account["id"],
        "connection": ws.link.as_ref().map(|(id, _)| id), "account_header": ws.cfg.stripe_account,
        "livemode": ws.st.is_live(), "ontology": ontology, "holds": holds,
        "model": m, "price_forms": price_forms, "schedule": schedule, "exclusions": exclusions, "customers": selected, "meters": snap.meters,
        "scope": ws.cfg.scope_meta(), "meter_prefix": ws.cfg.meter_prefix(),
        "shadow_prices": r.shadow_prices,
        "replay_bindings": replay_bindings,
        "rows": r.rows.iter().filter(|row| diff.customers.contains(&row.customer)).collect::<Vec<_>>(),
        "diff": diff,
    });
    let local_hash = hash(&terms.to_string());
    Ok((diff, Execution { snapshot: snap, proposals: p, replay: r, schedule, exclusions, account_guards: BTreeMap::new(), local_hash, live_hash: String::new() }))
}

/// propose a switch: shared by POST /v1/switches and the MCP propose_switch tool
pub async fn propose_core(app: &App, ws: &super::Ws, who: &Principal, demo: bool, req: ProposeIn) -> Result<SwitchOut, V1Error> {
    prepare_proposal(app, ws, who, demo, req, None).await
}

pub(super) async fn propose_for_finding(app: &App, ws: &super::Ws, who: &Principal, demo: bool, req: ProposeIn, finding: &Finding) -> Result<SwitchOut, V1Error> {
    prepare_proposal(app, ws, who, demo, req, Some(finding)).await
}

async fn prepare_proposal(app: &App, ws: &super::Ws, who: &Principal, demo: bool, req: ProposeIn, finding: Option<&Finding>) -> Result<SwitchOut, V1Error> {
    need_flag(app, ws, Flag::Approvals).await?;
    need_writable(demo, "switch customers")?;
    let (mut diff, plan) = current_plan(ws, &req.model, &req.customers)?;
    if finding.is_some_and(|f| !super::findings::matches_plan(f, &plan)) {
        return Err(stale());
    }
    let plan = plan.check_stripe(ws).await?;
    if finding.is_some() {
        super::findings::authorize_review(app, ws, who).await?;
        need_flag(app, ws, Flag::Approvals).await?;
        plan.check_local(ws, &req.model, &req.customers)?;
    }
    diff.excluded = plan.exclusions.clone();
    if diff.excluded.len() == diff.customers.len() {
        let skipped = diff.excluded.iter().map(|(id, reason)| format!("{id} ({reason})")).collect::<Vec<_>>();
        return Err(V1Error::conflict(format!("No selected customer can move. Skipped {}", skipped.join(", "))));
    }
    let now = chrono::Utc::now().timestamp();
    let id = format!("sw_{}", &uuid::Uuid::new_v4().simple().to_string()[..20]);
    let confirmation = format!("swc_{}", uuid::Uuid::new_v4().simple());
    let s = Stored {
        id: id.clone(),
        status: "proposed".into(),
        diff,
        confirm_hash: hash(&confirmation),
        execution_hash: Some(plan.fingerprint()),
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
    update_in(&ws.db, |tx, all| {
        if let Some(finding) = finding {
            super::findings::transition(tx, finding, FindingStatus::Approved, Some(&id))?;
        }
        all.push(s.clone());
        Ok(())
    })?;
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

/// Recheck the principal before claiming or dispatching a switch.
pub(in crate::api) async fn authorize_dispatch(app: &App, ws: &std::sync::Arc<super::Ws>, who: &Principal) -> Result<(), V1Error> {
    need_flag(app, ws, Flag::Approvals).await?;
    let forbidden = || V1Error::new(StatusCode::FORBIDDEN, Code::ForbiddenRole, "Only an active owner or admin can confirm a switch");
    if who.actor.kind == "key" {
        let scope = crate::keys::Scope::SwitchApprove;
        let maker = super::key_maker(app, ws, &who.actor.id).await?;
        super::require_maker(&maker, scope)?;
        let keys = app.keys.list(&crate::keys::WorkspaceId::new(&ws.id))?;
        let key = keys.iter().find(|key| key.id == who.actor.id)
            .ok_or_else(|| V1Error::new(StatusCode::UNAUTHORIZED, Code::InvalidKey, "This approval key is no longer available"))?;
        if key.revoked_at.is_some() {
            return Err(V1Error::new(StatusCode::UNAUTHORIZED, Code::KeyRevoked, "This approval key was revoked"));
        }
        if !app.keys.enabled() || crate::keys::permit(key, scope, super::super::ws_env(ws)).is_err()
            || super::key_person(app, &key.id).map_err(V1Error::internal)? != who.person {
            return Err(forbidden());
        }
    } else {
        let role = match who.actor.kind.as_str() {
            "member" => app.gov.members(&ws.id).await?.into_iter()
                .find(|member| member.id == who.actor.id && member.revoked_at.is_none()).map(|member| member.role),
            "session" => Some(app.gov.session_role(&ws.id).await?),
            _ => None,
        };
        if !role.is_some_and(|role| matches!(role, Role::Owner | Role::Admin)) {
            return Err(forbidden());
        }
    }
    // the platform's closed check: a workspace closed meanwhile (here or on another server) is not served
    if !super::super::served(app, &ws.id)?.is_some_and(|current| std::sync::Arc::ptr_eq(&current, ws)) {
        return Err(V1Error::not_found("This workspace connection changed. Connect again"));
    }
    Ok(())
}

/// confirm a switch: shared by POST /v1/switches/{id}/confirm and the MCP confirm_switch tool
pub async fn confirm_core(app: &App, ws: &std::sync::Arc<super::Ws>, who: &Principal, demo: bool, id: &str, confirmation_id: &str) -> Result<SwitchOut, V1Error> {
    need_flag(app, ws, Flag::Approvals).await?;
    need_writable(demo, "switch customers")?;
    if !who.approver() {
        return Err(V1Error::new(StatusCode::FORBIDDEN, Code::ForbiddenRole, "Only an owner or admin confirms a switch (or a key an owner or admin made with switch:approve)"));
    }
    let Some(s) = load(ws)?.into_iter().find(|s| s.id == id) else {
        return Err(V1Error::not_found("No such switch proposal in this workspace"));
    };
    let now = chrono::Utc::now().timestamp();
    if s.status != "proposed" {
        return Err(V1Error::conflict(format!("This proposal is {}, not waiting for a confirmation", s.status)));
    }
    if hash(confirmation_id.trim()) != s.confirm_hash {
        tracing::info!(target: "pricelab::v1", workspace = %ws.id, switch = %id, "confirmation id refused");
        return Err(V1Error::new(StatusCode::FORBIDDEN, Code::ConfirmationMismatch, "That confirmation id is not this proposal's"));
    }
    if now > s.expires_at {
        transition(ws, &s, |row| row.status = "expired".into())?;
        return Err(V1Error::new(StatusCode::GONE, Code::ConfirmationExpired, "The 15 minutes to confirm have passed. Propose again"));
    }
    // four eyes compares people, not credentials: a key counts as whoever made it, and a key
    // whose maker is not known never counts as a second person
    let same_person = match (&who.person, &s.proposed_person) {
        (Some(a), Some(b)) => a == b || (b == &format!("session:{}", ws.id) && a == &format!("session:{}", crate::platform::handle(&ws.id))),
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
    let fresh = match current_plan(ws, &s.diff.model, &s.diff.customers) {
        Ok((mut diff, plan)) => match plan.check_stripe(ws).await {
            Ok(plan) => {
                diff.excluded = plan.exclusions.clone();
                if diff == s.diff { Ok(plan) } else { Err(stale()) }
            }
            Err(error) => Err(error),
        },
        _ => Err(stale()),
    };
    let plan = match fresh {
        Ok(plan) if s.execution_hash.as_deref() == Some(plan.fingerprint().as_str()) => plan,
        _ => {
            transition(ws, &s, |row| row.status = "stale".into())?;
            return Err(stale());
        }
    };
    let now = chrono::Utc::now().timestamp();
    if now > s.expires_at {
        transition(ws, &s, |row| row.status = "expired".into())?;
        return Err(V1Error::new(StatusCode::GONE, Code::ConfirmationExpired, "The 15 minutes to confirm have passed. Propose again"));
    }
    authorize_dispatch(app, ws, who).await?;
    // Keep the claim and execution id in the same transaction. A second HTTP or MCP caller
    // cannot launch the same proposal even if the first run has already ended.
    let run_id = uuid::Uuid::new_v4().to_string();
    let claimed = transition(ws, &s, |row| {
        row.status = "confirmed".into();
        row.confirmed_by = Some(who.id());
        row.confirmed_at = Some(now);
        row.self_approved = same_person;
        row.run_id = Some(run_id.clone());
    })?;
    let req = SwitchReq { model: s.diff.model.clone(), customers: s.diff.customers.clone() };
    let run = begin_switch(app.clone(), ws.clone(), req, Some((run_id, plan, who))).await;
    let started = match run {
        Ok(_) => claimed,
        Err(error) => {
            let err = match error {
                SwitchFailure::App(error) => V1Error::from(error),
                SwitchFailure::Approval(error) => error,
            };
            transition(ws, &claimed, |row| {
                row.status = if err.code == Code::StaleProposal { "stale" } else { "error" }.into();
                row.note = Some(err.message.clone());
            })?;
            audit(app, ws, who, "switch.confirm_failed", "switch", id, json!({"code": err.code.as_str()})).await;
            return Err(err);
        }
    };
    audit(app, ws, who, "switch.confirmed", "switch", id, json!({"self_approved": same_person, "run": started.run_id})).await;
    Ok(out(ws, &started, None))
}

/// propose moving customers to a draft. nothing changes in Stripe until someone confirms
#[utoipa::path(post, path = "/v1/switches", tag = "act", request_body = ProposeIn,
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 201, description = "Proposed. The answer holds the confirmation_id, once", body = SwitchOut),
        (status = 409, description = "Replay missing or stale, or all selected customers excluded", body = super::error::ErrorBody),
        (status = 403, description = "approvals flag off (flag_off), or the demo", body = super::error::ErrorBody)),
    security(("api_key" = ["switch:write"])))]
pub async fn propose(State(app): State<App>, c: Ctx<SwitchScope>, Json(req): Json<ProposeIn>) -> Result<(StatusCode, Json<SwitchOut>), V1Error> {
    Ok((StatusCode::CREATED, Json(propose_core(&app, &c.ws, &c.who, c.demo, req).await?)))
}

/// confirm a proposed switch and run it on Stripe. needs an Idempotency-Key
#[utoipa::path(post, path = "/v1/switches/{id}/confirm", tag = "act", request_body = ConfirmIn,
    params(("id" = String, Path, description = "sw_..."), ("Idempotency-Key" = String, Header, description = "required: this moves money")),
    responses((status = 200, description = "Confirmed and running", body = SwitchOut),
        (status = 401, description = "Approval credential is no longer valid", body = super::error::ErrorBody),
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
