//! Browser-only capabilities. Validate the token before touching a workspace and
//! never let a token reach the app's session or API-key authorization paths.
#![forbid(unsafe_code)]

pub(super) mod customer;
#[cfg(test)]
mod tests;
pub(super) mod views;

use super::{App, Code, Scope, V1Error, Ws, gate, need_flag};
use crate::keys::{KeyRecord, WorkspaceId, bound, permit};
use crate::platform::{
    audit::{Actor, Event},
    flags::Flag,
    limits::Class,
    roles::{MONEY, Rule::Public},
};
use axum::{
    Extension, Json,
    extract::{MatchedPath, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use std::{sync::Arc, sync::atomic::Ordering, time::Instant};
use utoipa::ToSchema;

const PREFIX: &str = "ple_v1_";
const MAX_TOKEN_BYTES: usize = 4096;
const DEFAULT_TTL: u8 = 5;
const MAX_TTL: u8 = 15;
const ISSUE: &str = "/v1/embed/tokens";
const ADMIN: &str = "/v1/embed/{workspace}/{view}";
const CUSTOMER: &str = "/v1/embed/{workspace}/customers/{customer}";
const QUESTION: &str = "/v1/invoices/{id}/questions";
const AUDIENCE: &str = "x-pricelab-embed-audience";
const WORKSPACE: &str = "x-pricelab-workspace";

pub(in crate::api) struct Signing {
    mac: Hmac<Sha256>,
    seal: crate::vault::Vault,
}

impl Signing {
    pub(in crate::api) fn from_env() -> Option<Arc<Self>> {
        let configured = std::env::var("PRICELAB_EMBED_SIGNING_KEY").ok()?;
        let signing = Self::new(configured.trim()).map(Arc::new);
        if signing.is_none() {
            tracing::warn!(
                "embed signing is off: PRICELAB_EMBED_SIGNING_KEY must be 32 random bytes in base64"
            );
        }
        signing
    }

    fn new(encoded: &str) -> Option<Self> {
        let key: [u8; 32] = STANDARD.decode(encoded).ok()?.try_into().ok()?;
        let derive = |purpose: &[u8]| {
            let mut hmac = Hmac::<Sha256>::new_from_slice(&key).ok()?;
            hmac.update(purpose);
            Some(hmac.finalize().into_bytes())
        };
        let mac = Hmac::new_from_slice(&derive(b"pricelab embed v1 signing")?).ok()?;
        let seal = crate::vault::Vault::from_b64(
            &STANDARD.encode(derive(b"pricelab embed v1 encryption")?),
        )
        .ok()?;
        Some(Self { mac, seal })
    }

    fn mint(&self, claims: &Claims) -> Result<String, V1Error> {
        let plain = serde_json::to_string(claims).map_err(V1Error::internal)?;
        let sealed = self.seal.seal(&plain).map_err(V1Error::internal)?;
        let body = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(sealed));
        let mut mac = self.mac.clone();
        mac.update(body.as_bytes());
        Ok(format!(
            "{body}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        ))
    }

    fn verify(&self, token: &str, now: i64) -> Result<Claims, V1Error> {
        let parse = || {
            if token.len() > MAX_TOKEN_BYTES {
                return None;
            }
            let (body, signature) = token.split_once('.')?;
            let sealed = body.strip_prefix(PREFIX)?;
            let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
            let mut mac = self.mac.clone();
            mac.update(body.as_bytes());
            mac.verify_slice(&signature).ok()?;
            let sealed = String::from_utf8(URL_SAFE_NO_PAD.decode(sealed).ok()?).ok()?;
            let plain = self.seal.open(&sealed).ok()?;
            serde_json::from_str::<Claims>(&plain).ok()
        };
        let claims = parse().ok_or_else(invalid_token)?;
        if claims.expires_at <= now {
            return Err(V1Error::new(
                StatusCode::UNAUTHORIZED,
                Code::InvalidKey,
                "The embed token expired",
            ));
        }
        Ok(claims)
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Claims {
    // The raw workspace id is also a session credential. These claims are encrypted.
    workspace: WorkspaceId,
    issuer: String,
    audience: String,
    customer: Option<String>,
    question_create: bool,
    expires_at: i64,
}

#[derive(Clone)]
pub(super) struct Authorized {
    ws: Arc<Ws>,
    claims: Claims,
    finance: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct IssueIn {
    /// The exact HTTPS host origin, or an HTTP loopback origin.
    audience: String,
    /// Omit to issue a workspace-view token.
    customer: Option<String>,
    /// 1 to 15 minutes. Defaults to 5.
    ttl_minutes: Option<u8>,
    #[serde(default, rename = "question:create")]
    question_create: bool,
}

#[derive(Serialize, ToSchema)]
pub(super) struct IssuedToken {
    token: String,
    /// Unix time in seconds.
    expires_at: i64,
    workspace: String,
    customer: Option<String>,
    audience: String,
}

fn invalid_token() -> V1Error {
    V1Error::new(
        StatusCode::UNAUTHORIZED,
        Code::InvalidKey,
        "Send a valid embed token",
    )
}

fn denied() -> V1Error {
    V1Error::new(
        StatusCode::FORBIDDEN,
        Code::Forbidden,
        "The embed token cannot access this resource",
    )
}

fn unavailable() -> V1Error {
    V1Error::new(
        StatusCode::SERVICE_UNAVAILABLE,
        Code::Unavailable,
        "Embed token signing is unavailable",
    )
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn canonical_origin(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value).ok()?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback) {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    (value == origin).then_some(origin)
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

pub(in crate::api) fn routes(r: gate::Routes) -> gate::Routes {
    r.post(
        ISSUE,
        issue,
        Public("workspace api key checked by the embed boundary"),
    )
    .get(ADMIN, views::admin, Public("signed workspace embed token"))
    .get(
        CUSTOMER,
        customer::get,
        Public("signed customer embed token"),
    )
    .post(
        QUESTION,
        customer::ask,
        Public("signed customer embed token with question:create"),
    )
}

fn owns(path: &str) -> bool {
    matches!(path, ISSUE | ADMIN | CUSTOMER | QUESTION)
}

pub(in crate::api) async fn versioned_layer(
    state: State<App>,
    matched: Option<MatchedPath>,
    req: Request,
    next: Next,
) -> Response {
    if matched.as_ref().is_some_and(|m| owns(m.as_str())) {
        return next.run(req).await;
    }
    super::idem::layer(state, matched, req, next).await
}

type BoundaryState = (App, Option<Arc<Signing>>);

pub(in crate::api) async fn boundary(
    State((app, signing)): State<BoundaryState>,
    matched: Option<MatchedPath>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = matched.as_ref().map_or("", MatchedPath::as_str);
    if !owns(path) {
        // The legacy API can treat an unknown bearer as a session. Reject embed
        // credentials there even when a valid session cookie is also present.
        if req
            .headers()
            .get_all(header::AUTHORIZATION)
            .iter()
            .any(|h| {
                h.to_str()
                    .ok()
                    .and_then(super::super::bearer_token)
                    .is_some_and(|t| {
                        t.get(..PREFIX.len())
                            .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
                    })
            })
        {
            return denied().into_response();
        }
        return next.run(req).await;
    }

    let origin = single_header(req.headers(), "origin").and_then(canonical_origin);
    let allowed_method = if matches!(path, QUESTION | ISSUE) {
        "POST"
    } else {
        "GET"
    };
    let mut response = if req.method() == Method::OPTIONS && path != ISSUE {
        if origin.is_some()
            && single_header(req.headers(), "access-control-request-method") == Some(allowed_method)
        {
            let mut res = StatusCode::NO_CONTENT.into_response();
            res.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static(allowed_method),
            );
            res.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static(
                    "authorization, content-type, x-pricelab-embed-audience, x-pricelab-workspace",
                ),
            );
            res
        } else {
            denied().into_response()
        }
    } else if req.method().as_str() != allowed_method
        && !(allowed_method == "GET" && req.method() == Method::HEAD)
    {
        denied().into_response()
    } else if path == ISSUE {
        match signing {
            Some(signer) => {
                req.extensions_mut().insert(signer);
                next.run(req).await
            }
            None => unavailable().into_response(),
        }
    } else {
        match authorize(&app, signing.as_deref(), req.headers(), path).await {
            Ok(access) => {
                req.extensions_mut().insert(access);
                next.run(req).await
            }
            Err(error) => {
                tracing::debug!(
                    route = path,
                    code = error.code.as_str(),
                    "embed request refused"
                );
                error.into_response()
            }
        }
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if path != ISSUE {
        headers.append(
            header::VARY,
            HeaderValue::from_static("Origin, Access-Control-Request-Method"),
        );
        if let Some(origin) = origin.and_then(|o| HeaderValue::from_str(&o).ok()) {
            // The browser must be able to read errors to recover an expired token.
            // Authorization above independently verifies the signed exact origin.
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        }
    }
    response
}

/// Exchange a workspace API key for a short-lived browser token.
#[utoipa::path(post, path = "/v1/embed/tokens", tag = "embed", request_body = IssueIn,
    responses((status = 201, body = IssuedToken), (status = 400, body = super::error::ErrorBody),
        (status = 401, body = super::error::ErrorBody), (status = 403, body = super::error::ErrorBody),
        (status = 404, body = super::error::ErrorBody), (status = 503, body = super::error::ErrorBody)),
    security(("api_key" = [])))]
pub(super) async fn issue(
    State(app): State<App>,
    Extension(signing): Extension<Arc<Signing>>,
    headers: HeaderMap,
    Json(input): Json<IssueIn>,
) -> Result<(StatusCode, Json<IssuedToken>), Response> {
    let gate::Credential::ApiKey(key) = gate::classify(&app, &headers) else {
        return Err(V1Error::new(
            StatusCode::UNAUTHORIZED,
            Code::InvalidKey,
            "Send a workspace API key",
        )
        .into_response());
    };
    // Session cookies carry no authority on this endpoint, even when sent by a proxy.
    // Only a key with the dedicated read-only `embed` scope mints browser tokens.
    let (ws, issuer) = super::super::key_access(&app, &HeaderMap::new(), key, Scope::Embed).await?;
    let audience = canonical_origin(&input.audience).ok_or_else(|| {
        V1Error::bad("Send one HTTPS host origin, or an HTTP loopback origin").into_response()
    })?;
    let ttl = input.ttl_minutes.unwrap_or(DEFAULT_TTL);
    if !(1..=MAX_TTL).contains(&ttl) {
        return Err(V1Error::bad("ttl_minutes must be 1 to 15").into_response());
    }
    let claims = Claims {
        workspace: issuer.workspace.clone(),
        issuer: issuer.id.clone(),
        audience,
        customer: input.customer,
        question_create: input.question_create,
        expires_at: now() + i64::from(ttl) * 60,
    };
    check_permissions(&app, &ws, &issuer, &claims)
        .await
        .map_err(IntoResponse::into_response)?;
    if claims.question_create && claims.customer.is_none() {
        return Err(V1Error::bad("question:create requires a customer").into_response());
    }
    if let Some(customer) = &claims.customer {
        customer::find(&ws, customer).map_err(IntoResponse::into_response)?;
    }
    if headers.contains_key(WORKSPACE)
        && single_header(&headers, WORKSPACE) != Some(&crate::platform::handle(&ws.id))
    {
        return Err(denied().into_response());
    }
    let token = signing.mint(&claims).map_err(IntoResponse::into_response)?;
    record(
        &app,
        &ws,
        "key",
        &issuer.id,
        "embed.token_issued",
        "workspace",
        &crate::platform::handle(&ws.id),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(IssuedToken {
            token,
            expires_at: claims.expires_at,
            workspace: crate::platform::handle(&ws.id),
            customer: claims.customer,
            audience: claims.audience,
        }),
    ))
}

async fn authorize(
    app: &App,
    signing: Option<&Signing>,
    headers: &HeaderMap,
    route: &str,
) -> Result<Authorized, V1Error> {
    let token = single_header(headers, "authorization")
        .and_then(super::super::bearer_token)
        .ok_or_else(invalid_token)?;
    let claims = signing.ok_or_else(unavailable)?.verify(token, now())?;
    if single_header(headers, AUDIENCE) != Some(claims.audience.as_str())
        || headers.contains_key(header::ORIGIN)
            && single_header(headers, "origin") != Some(claims.audience.as_str())
        || headers.contains_key(WORKSPACE)
            && single_header(headers, WORKSPACE)
                != Some(&crate::platform::handle(claims.workspace.as_str()))
    {
        return Err(denied());
    }
    match route {
        ADMIN if claims.customer.is_some() => return Err(denied()),
        CUSTOMER if claims.customer.is_none() => return Err(denied()),
        QUESTION if claims.customer.is_none() || !claims.question_create => return Err(denied()),
        _ => {}
    }
    if !app.keys.enabled() {
        return Err(invalid_token());
    }
    let id = claims.workspace.as_str();
    let ws = match super::super::served(app, id).map_err(|_| unavailable())? {
        Some(ws) => ws,
        None if id != super::super::DEFAULT_WS => super::super::restore_session(app, id)
            .await
            .ok_or_else(invalid_token)?,
        None => return Err(invalid_token()),
    };
    let issuer = app
        .keys
        .list(&claims.workspace)?
        .into_iter()
        .find(|rec| rec.id == claims.issuer && rec.revoked_at.is_none())
        .ok_or_else(invalid_token)?;
    let finance = check_permissions(app, &ws, &issuer, &claims).await?;
    // One bucket per issuer and end customer, so one busy customer page cannot slow the
    // embeds of every other customer of the same host. Questions take the write bucket.
    let (bucket, class) = limit_bucket(&issuer.id, &claims, route);
    if let Err(wait) = app.gov.limits.take(&bucket, class, Instant::now()) {
        return Err(V1Error::new(
            StatusCode::TOO_MANY_REQUESTS,
            Code::RateLimited,
            format!("Try again in {wait} seconds"),
        ));
    }
    ws.last_seen.store(now(), Ordering::Relaxed);
    Ok(Authorized {
        ws,
        claims,
        finance,
    })
}

async fn check_permissions(
    app: &App,
    ws: &Ws,
    issuer: &KeyRecord,
    claims: &Claims,
) -> Result<bool, V1Error> {
    need_flag(app, ws, Flag::Embed).await?;
    if claims.customer.is_some() {
        need_flag(app, ws, Flag::EmbedEndCustomer).await?;
    }
    bound(
        issuer,
        super::super::ws_account(ws),
        app.ingest_token.is_some(),
    )
    .map_err(|_| invalid_token())?;
    let require = |scope| {
        permit(issuer, scope, super::super::ws_env(ws)).map_err(|_| {
            V1Error::new(
                StatusCode::FORBIDDEN,
                Code::MissingScope,
                "The workspace key needs the scopes for this embed",
            )
        })
    };
    let maker = super::key_maker(app, ws, &issuer.id).await?;
    // The embed scope alone opens the read-only views. A key that can also move money is
    // refused, so a host's embed key never doubles as a switch or quote key.
    require(Scope::Embed)?;
    if issuer.scopes.iter().any(|s| Scope::MONEY.contains(s)) {
        return Err(V1Error::new(
            StatusCode::FORBIDDEN,
            Code::Forbidden,
            "An embed key cannot also hold switch:write, switch:approve or quote:write",
        ));
    }
    super::require_maker(&maker, Scope::Embed)?;
    let finance = matches!(maker, super::KeyMaker::Active(role) if MONEY.has(role));
    if claims.question_create {
        if app.accounts.postgres().is_some() {
            return Err(V1Error::new(
                StatusCode::NOT_IMPLEMENTED,
                Code::Unavailable,
                "Invoice questions require the SQLite workspace key store",
            ));
        }
        require(Scope::Write)?;
        if !finance {
            return Err(denied());
        }
        super::need_writable(super::is_demo(app, ws), "ask about an invoice line")?;
    }
    Ok(finance)
}

fn limit_bucket(issuer: &str, claims: &Claims, route: &str) -> (String, Class) {
    let who = claims.customer.as_deref().unwrap_or("workspace");
    let class = if route == QUESTION {
        Class::Writes
    } else {
        Class::Reads
    };
    (format!("embed:{issuer}:{who}"), class)
}

async fn record(app: &App, ws: &Ws, actor: &str, id: &str, action: &str, kind: &str, target: &str) {
    let event = Event {
        tenant: ws.id.clone(),
        actor: Actor::new(actor, id, ""),
        action: action.into(),
        target_type: kind.into(),
        target_id: target.into(),
        detail: json!({}),
    };
    if let Err(error) = app.gov.record(event).await {
        tracing::error!(workspace = %crate::platform::handle(&ws.id), action, %error, "embed audit failed");
    }
}

fn scoped_workspace(ws: &Ws, workspace: &str) -> Result<(), V1Error> {
    if workspace != crate::platform::handle(&ws.id) {
        return Err(denied());
    }
    Ok(())
}

fn data(ws: &Ws, value: serde_json::Value) -> Response {
    if ws.id == super::super::DEFAULT_WS {
        return Json(value).into_response();
    }
    // A Stripe label or a saved JSON property can contain the raw session credential.
    let body = value
        .to_string()
        .replace(&ws.id, &crate::platform::handle(&ws.id));
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}
