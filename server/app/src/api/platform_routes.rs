//! http for the governed platform: feature flags (read for everyone, change by
//! owner or admin, global by the server owner token) and the audit log.

use super::*;
use crate::platform::{
    audit::Actor,
    flags::{Flag, FlagSet, Scope},
};

/// the request's workspace when it has one. no workspace is not an error here
pub struct MaybeW(pub Option<Arc<Ws>>);

impl FromRequestParts<App> for MaybeW {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Self::Rejection> {
        Ok(MaybeW(W::from_request_parts(parts, app).await.ok().map(|W(ws)| ws)))
    }
}

/// the shape in contracts/flags.ts (FlagsResponse)
pub fn flags_view(set: &FlagSet) -> Value {
    json!({
        "workspace": set.workspace,
        "flags": set.flags,
        "detail": set.detail,
        "known": Flag::ALL.iter().map(|f| json!({"flag": f, "description": f.describe()})).collect::<Vec<_>>(),
    })
}

/// GET /api/flags: read only, for the web app and the embed
pub async fn flags_get(State(app): State<App>, MaybeW(ws): MaybeW) -> R<Value> {
    let set = app.gov.flags(ws.as_ref().map(|w| w.id.as_str())).await?;
    Ok(Json(flags_view(&set)))
}

#[derive(Deserialize)]
pub struct FlagChange {
    on: bool,
    #[serde(default)]
    scope: Option<String>,
}

/// PUT /api/flags/{flag}
pub async fn flags_put(
    State(app): State<App>,
    MaybeW(ws): MaybeW,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(body): Json<FlagChange>,
) -> R<Value> {
    let flag = Flag::parse(&name).ok_or_else(|| bad(StatusCode::NOT_FOUND, "No such flag"))?;
    let set = match body.scope.as_deref().unwrap_or("workspace") {
        "global" => {
            owner(&headers)?;
            app.gov.set_flag(flag, Scope::Global, body.on, Actor::operator()).await?
        }
        "workspace" => {
            let ws = ws.ok_or_else(|| bad(StatusCode::PRECONDITION_REQUIRED, "Connect a Stripe sandbox key to start"))?;
            let who = super::roles::require(&app, &ws, &headers, super::roles::Need::Admin).await?;
            app.gov.set_flag(flag, Scope::Workspace(ws.id.clone()), body.on, who).await?
        }
        _ => return Err(bad(StatusCode::BAD_REQUEST, "scope is \"workspace\" or \"global\"")),
    };
    Ok(Json(flags_view(&set)))
}
