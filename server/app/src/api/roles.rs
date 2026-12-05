//! who is making a governed change. the gate already checked the route's role rule;
//! this adds the rules that are not about roles.

use super::*;
use crate::platform::audit::Actor;

/// the caller of a governed change, as the gate saw it.
/// - an api key never gets a role: keys have scopes, so a key is refused here
/// - the public demo's workspace is look-only for everyone (the gate refuses first)
/// - the server's own workspace, when `PRICELAB_INGEST_TOKEN` is set, needs that token (as for api keys today)
pub fn require(app: &App, ws: &Ws, headers: &HeaderMap, caller: Option<&gate::Caller>) -> Result<Actor, ApiError> {
    if matches!(credential(app, headers), Cred::Key(_)) {
        return Err(bad(StatusCode::FORBIDDEN, "An api key has scopes, not a role: it cannot make this change"));
    }
    if is_demo(app, ws) {
        return Err(bad(StatusCode::FORBIDDEN, "This is demo data, so it is view only. Connect your own sandbox to change this."));
    }
    let member = caller.filter(|c| c.member);
    if member.is_none() && ws.id == DEFAULT_WS && app.ingest_token.is_some() {
        if !matches!(credential(app, headers), Cred::Legacy) {
            return Err(bad(StatusCode::UNAUTHORIZED, "Changing this workspace needs the ingest token (PRICELAB_INGEST_TOKEN) as a bearer"));
        }
        return Ok(Actor::new("legacy_token", &ws.id, "owner"));
    }
    Ok(caller.map_or_else(|| Actor::new("session", super::gate::SESSION_ACTOR, "owner"), |c| c.actor.clone()))
}
