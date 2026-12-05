//! who may change what in a workspace. see platform::roles for the full table.

use super::*;
use crate::platform::audit::Actor;

/// what a change needs
#[derive(Clone, Copy, Debug)]
pub enum Need {
    /// owner or admin
    Admin,
}

/// the caller, if allowed to make a governed change in this workspace.
/// - an api key never gets a role: keys have scopes, so a key is refused here
/// - the public demo's workspace is look-only for everyone
/// - the server's own workspace, when PRICELAB_INGEST_TOKEN is set, needs that token (as for api keys today)
/// - otherwise a browser session is the owner of its own workspace (one person per visitor workspace)
pub async fn require(app: &App, ws: &Ws, headers: &HeaderMap, _need: Need) -> Result<Actor, ApiError> {
    if bearer(headers).is_some_and(crate::keys::looks_like_key) && !is_legacy(app, headers) {
        return Err(bad(StatusCode::FORBIDDEN, "An api key has scopes, not a role: it cannot make this change"));
    }
    if is_demo(app, ws) {
        return Err(bad(StatusCode::FORBIDDEN, "This is demo data, so it is view only. Connect your own sandbox to change this."));
    }
    if ws.id == DEFAULT_WS && app.ingest_token.is_some() {
        if !is_legacy(app, headers) {
            return Err(bad(StatusCode::UNAUTHORIZED, "Changing this workspace needs the ingest token (PRICELAB_INGEST_TOKEN) as a bearer"));
        }
        return Ok(Actor::new("legacy_token", &ws.id, "owner"));
    }
    Ok(Actor::new("session", &ws.id, "owner"))
}
