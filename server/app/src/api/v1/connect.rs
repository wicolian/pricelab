//! Connect: refresh billing, the pricing ontology (the business map), api keys, unit costs, sources.
//! keys, unit costs and sources reuse the app's own handlers; these wrappers only give them a /v1 path
//! and a place in the OpenAPI document.

use super::super::{App, NewKey, SourcesRun, W, current_ontology, do_sync, keys_create as api_keys_create, keys_list as api_keys_list, keys_revoke as api_keys_revoke, run_sources, set_unit_costs};
use super::error::{Code, V1Error};
use super::{Ctx, OntologyScope, Out, WriteScope, audit, need_writable};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct SyncOut {
    /// the margin after this read, the same answer as GET /v1/margin
    pub margin: super::see::MarginOut,
    pub stripe_calls: Option<u64>,
    pub took_ms: Option<u64>,
}

/// Refresh the selected billing source and check margin.
#[utoipa::path(post, path = "/v1/sync", tag = "connect",
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 200, body = SyncOut),
        (status = 403, description = "CSV billing is disabled", body = super::error::ErrorBody),
        (status = 409, description = "Import billing first", body = super::error::ErrorBody),
        (status = 502, description = "Stripe could not be read (upstream_error)", body = super::error::ErrorBody)),
    security(("api_key" = ["write"])))]
pub async fn sync(State(app): State<App>, c: Ctx<WriteScope>) -> Out<SyncOut> {
    need_writable(c.demo, "check margin again")?;
    let csv = c.ws.billing.id() == crate::csv_billing::ID;
    if csv && c.ws.db.get::<serde_json::Value>(crate::csv_billing::STORE)?.is_none() {
        return Err(V1Error::not_ready("Import billing first through /v1/billing/csv or /v1/billing/push"));
    }
    do_sync(&app, &c.ws).await.map_err(|e| {
        if csv {
            return V1Error::internal(e);
        }
        tracing::warn!(target: "pricelab::v1", workspace = %c.ws.id, "sync failed: {e:#}");
        V1Error::new(StatusCode::BAD_GATEWAY, Code::UpstreamError, format!("Stripe could not be read: {e:#}"))
    })?;
    let snap: Option<crate::sync::Snapshot> = c.ws.db.get("snapshot")?;
    audit(&app, &c.ws, &c.who, "sync.ran", "workspace", &c.ws.id, json!({})).await;
    Ok(Json(SyncOut {
        margin: super::see::margin_out(&c.ws, c.demo)?,
        stripe_calls: snap.as_ref().map(|s| s.stripe_calls as u64),
        took_ms: snap.as_ref().map(|s| s.took_ms as u64),
    }))
}

/// a stable id for an ontology document: changes when any part of it changes
pub fn ontology_id(doc: &Value) -> String {
    let h = hex::encode(Sha256::digest(doc.to_string().as_bytes()));
    format!("ont_{}", &h[..16])
}

#[derive(Serialize, ToSchema)]
pub struct OntologyOut {
    /// ont_ and a fingerprint of the document
    pub id: String,
    /// approved: an owner or admin approved it and drafts price against it.
    /// draft: saved, waiting for approval. preview: built now from the last sync, not saved
    pub status: String,
    /// a saved draft is waiting while another version is approved
    pub draft_pending: bool,
    /// the document: products, units, cost drivers, margin target
    #[schema(value_type = Object)]
    pub ontology: Value,
}

fn ontology_out(ws: &super::Ws) -> Result<OntologyOut, V1Error> {
    let (doc, approved, saved) = current_ontology(ws)?;
    let pending = approved && crate::ontology::draft(&ws.db)?.is_some();
    Ok(OntologyOut {
        id: ontology_id(&doc),
        status: if approved { "approved" } else if saved { "draft" } else { "preview" }.into(),
        draft_pending: pending,
        ontology: doc,
    })
}

/// the pricing ontology: the approved one, else the saved draft, else a preview
#[utoipa::path(get, path = "/v1/ontology", tag = "connect",
    responses((status = 200, body = OntologyOut)), security(("api_key" = ["ontology:read"])))]
pub async fn ontology(c: Ctx<OntologyScope>) -> Out<OntologyOut> {
    Ok(Json(ontology_out(&c.ws)?))
}

/// draft the ontology again from the last sync and save it. an owner or admin approves it
#[utoipa::path(post, path = "/v1/ontology/drafts", tag = "connect",
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 201, body = OntologyOut)), security(("api_key" = ["write"])))]
pub async fn ontology_draft(State(app): State<App>, c: Ctx<WriteScope>) -> Result<(StatusCode, Json<OntologyOut>), V1Error> {
    need_writable(c.demo, "draft a pricing ontology")?;
    let snap: Option<crate::sync::Snapshot> = c.ws.db.get("snapshot")?;
    let d = crate::ontology::build_draft(snap.as_ref(), &c.ws.db, super::super::target_margin(&c.ws), chrono::Utc::now().timestamp())?;
    crate::ontology::save_draft(&c.ws.db, &d)?;
    let doc = serde_json::to_value(&d).map_err(|e| V1Error::internal(format!("{e}")))?;
    let id = ontology_id(&doc);
    audit(&app, &c.ws, &c.who, "ontology.drafted", "ontology", &id, json!({})).await;
    Ok((StatusCode::CREATED, Json(OntologyOut { id, status: "draft".into(), draft_pending: false, ontology: doc })))
}

/// approve the saved draft with this id. only an owner or admin, never an api key
#[utoipa::path(post, path = "/v1/ontology/drafts/{id}/approve", tag = "connect", params(("id" = String, Path, description = "ont_... of the saved draft")),
    responses((status = 200, body = OntologyOut), (status = 409, description = "The saved draft is not this id (stale_proposal), or there is none", body = super::error::ErrorBody)),
    security(("session" = [])))]
pub async fn ontology_approve(State(app): State<App>, c: Ctx<OntologyScope>, Path(id): Path<String>) -> Out<OntologyOut> {
    super::need_flag(&app, &c.ws, crate::platform::flags::Flag::OntologyApprove).await?;
    need_writable(c.demo, "approve a pricing ontology")?;
    let draft = crate::ontology::draft(&c.ws.db)?.ok_or_else(|| V1Error::conflict("No saved draft to approve. POST /v1/ontology/drafts first"))?;
    let doc = serde_json::to_value(&draft).map_err(|e| V1Error::internal(format!("{e}")))?;
    if ontology_id(&doc) != id {
        return Err(V1Error::new(StatusCode::CONFLICT, Code::StaleProposal, "The saved draft changed after you read it. GET /v1/ontology and approve the id you see"));
    }
    crate::ontology::approve(&c.ws.db, None, &c.who.id(), chrono::Utc::now().timestamp())?.map_err(|e| match e {
        crate::ontology::ApproveError::NoDraft => V1Error::conflict("No saved draft to approve"),
        crate::ontology::ApproveError::Invalid(m) => V1Error::bad(m),
    })?;
    audit(&app, &c.ws, &c.who, "ontology.approved", "ontology", &id, json!({})).await;
    Ok(Json(ontology_out(&c.ws)?))
}

// ---- the app's own handlers, at /v1 paths. browser session or member token only ----

#[derive(Deserialize, ToSchema)]
pub struct KeyIn {
    pub name: Option<String>,
    /// read, ingest:write, ontology:read, write, switch:write, switch:approve, webhooks:write, quote:write
    pub scopes: Option<Vec<String>>,
    /// live or test; must be the workspace's own
    pub environment: Option<String>,
}

/// the workspace's api keys (never the secret)
#[utoipa::path(get, path = "/v1/keys", tag = "connect", responses((status = 200, description = "The keys")), security(("session" = [])))]
pub async fn keys_list(state: State<App>, w: W, headers: HeaderMap) -> Response {
    api_keys_list(state, w, headers).await.into_response()
}

/// make an api key. the answer shows the key once
#[utoipa::path(post, path = "/v1/keys", tag = "connect", request_body = KeyIn,
    responses((status = 200, description = "The key, shown once"), (status = 403, description = "switch:approve asked by someone not an owner or admin", body = super::error::ErrorBody)),
    security(("session" = [])))]
pub async fn keys_create(state: State<App>, w: W, caller: Option<axum::Extension<super::gate::Caller>>, headers: HeaderMap, Json(k): Json<KeyIn>) -> Response {
    api_keys_create(state, w, caller, headers, Json(NewKey { name: k.name, scopes: k.scopes, environment: k.environment })).await.into_response()
}

/// revoke an api key at once
#[utoipa::path(delete, path = "/v1/keys/{id}", tag = "connect", params(("id" = String, Path, description = "the key's id")),
    responses((status = 200, description = "Revoked"), (status = 404, body = super::error::ErrorBody)), security(("session" = [])))]
pub async fn keys_revoke(state: State<App>, w: W, headers: HeaderMap, id: Path<String>) -> Response {
    api_keys_revoke(state, w, headers, id).await.into_response()
}

/// set the AI cost of one unit of each meter, in US dollars (an estimate until cost records come in)
#[utoipa::path(post, path = "/v1/unit-costs", tag = "connect", request_body = BTreeMap<String, f64>,
    responses((status = 200, description = "Saved")), security(("session" = [])))]
pub async fn unit_costs(state: State<App>, w: W, costs: Json<BTreeMap<String, f64>>) -> Response {
    set_unit_costs(state, w, costs).await.into_response()
}

#[derive(Deserialize, ToSchema, Default)]
pub struct SourcesIn {
    /// provider id to key, used for this one run and never stored
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    pub litellm_base_url: Option<String>,
    /// days to read, 1 to 365 (90 when left out)
    pub days: Option<u32>,
}

/// read the AI providers now and store their cost
#[utoipa::path(post, path = "/v1/sources/run", tag = "connect", request_body = SourcesIn,
    responses((status = 200, description = "The sources report")), security(("session" = [])))]
pub async fn sources_run(state: State<App>, w: W, body: Option<Json<SourcesIn>>) -> Response {
    let body = body.map(|Json(b)| Json(SourcesRun { keys: b.keys, litellm_base_url: b.litellm_base_url, days: b.days }));
    run_sources(state, w, body).await.into_response()
}
