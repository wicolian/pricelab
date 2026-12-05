//! the OpenAPI 3.1 document, generated from the /v1 handlers' own annotations (utoipa 6.0.0).
//! served at GET /v1/openapi.json and checked into the repo at `openapi/v1.json`. a test fails when
//! the two differ; `PRICELAB_WRITE_OPENAPI=1 cargo test` (or `pricelab openapi > openapi/v1.json`)
//! writes the file again.

use super::{act, cloud_cost, connect, decide, digest, embed, engine, error, lever_routes, quotes, see, webhooks};
use axum::{
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use utoipa::{
    Modify, OpenApi,
    openapi::security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme},
};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "pricelab api",
        version = "1.0.0",
        description = "See margin and money levers, compare prices using the pricing engine or Stripe invoice previews, and switch with a confirmation step. Errors are {\"error\": {\"code\", \"message\"}}. Writes take an Idempotency-Key. Paginated lists take limit and cursor.",
        license(name = "pricelab License 1.0")
    ),
    paths(
        see::margin, see::customers, see::customer, see::coverage, see::onboarding, lever_routes::get,
        engine::contracts, engine::calculate, engine::what_if, engine::contract_replay, quotes::quote, quotes::paid,
        decide::drafts, decide::make_drafts, decide::start_replay, decide::replay,
        act::list, act::propose, act::get, act::confirm,
        cloud_cost::upload, cloud_cost::sources, cloud_cost::get_rules, cloud_cost::put_rules, cloud_cost::get_allocations,
        connect::sync, connect::ontology, connect::ontology_draft, connect::ontology_approve,
        connect::keys_list, connect::keys_create, connect::keys_revoke, connect::unit_costs, connect::sources_run,
        webhooks::list, webhooks::create, webhooks::remove, webhooks::test_send, webhooks::deliveries,
        digest::settings, digest::save, digest::preview, digest::test_send,
        embed::issue, embed::views::admin, embed::customer::get, embed::customer::ask,
    ),
    components(schemas(error::ErrorBody, error::ErrorDetail, error::Code, super::Meta, super::CoverageShort,
        embed::IssueIn, embed::IssuedToken, embed::customer::Ask)),
    modifiers(&Security),
    tags(
        (name = "see", description = "Margin, money levers and coverage"),
        (name = "decide", description = "Pricing drafts, contract pricing, replays and sandbox quotes"),
        (name = "act", description = "Confirmed price switches and simulated agent receipts"),
        (name = "connect", description = "Stripe, the pricing ontology, keys, unit costs, AI cost sources"),
        (name = "webhooks", description = "Signed events to your endpoints"),
        (name = "digest", description = "The weekly margin digest"),
        (name = "embed", description = "Signed browser embeds for workspace and customer billing views"),
    )
)]
pub struct ApiDoc;

struct Security;

impl Modify for Security {
    fn modify(&self, doc: &mut utoipa::openapi::OpenApi) {
        let c = doc.components.get_or_insert_with(Default::default);
        let mut key = Http::new(HttpAuthScheme::Bearer);
        key.bearer_format = Some("pl_test_... or pl_live_...".into());
        key.description = Some("A workspace api key. Its scopes say which routes it may call. An invited member's token (plm_...) works here too, with the member's role.".into());
        c.add_security_scheme("api_key", SecurityScheme::Http(key));
        let mut embed = Http::new(HttpAuthScheme::Bearer);
        embed.bearer_format = Some("ple_v1_...".into());
        embed.description = Some("A short-lived token issued for one exact host origin and workspace, optionally bound to one customer.".into());
        c.add_security_scheme("embed_token", SecurityScheme::Http(embed));
        c.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                super::super::COOKIE,
                "The pricelab app's browser session, or a member token (plm_...) as a bearer. Api keys are refused on these routes.",
            ))),
        );
    }
}

/// the document, as bytes the same on every build
pub fn spec_json() -> String {
    ApiDoc::openapi().to_pretty_json().map(|s| s + "\n").unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}\n"))
}

/// GET /v1/openapi.json
pub async fn serve() -> Response {
    let mut r = spec_json().into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked_in() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../openapi/v1.json")
    }

    #[test]
    fn the_checked_in_openapi_document_matches_the_code() {
        let now = spec_json();
        let path = checked_in();
        if std::env::var("PRICELAB_WRITE_OPENAPI").is_ok_and(|v| v == "1") {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &now).unwrap();
        }
        let saved = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            saved == now,
            "openapi/v1.json is not what the code generates. Run `PRICELAB_WRITE_OPENAPI=1 cargo test --locked openapi` in server/ and commit openapi/v1.json"
        );
    }

    #[test]
    fn the_document_is_openapi_3_1_and_every_v1_route_is_in_it() {
        let doc: serde_json::Value = serde_json::from_str(&spec_json()).unwrap();
        assert_eq!(doc["openapi"], "3.1.0");
        let table = super::super::super::table();
        for (method, path) in table.rules.iter().map(|(m, p, _)| (m.as_str().to_ascii_lowercase(), *p)) {
            if !path.starts_with("/v1/") || path == "/v1/openapi.json" {
                continue;
            }
            assert!(doc["paths"][path][&method].is_object(), "{method} {path} is served but not in the OpenAPI document");
        }
        // and nothing documented that is not served
        for (path, item) in doc["paths"].as_object().unwrap() {
            for method in item.as_object().unwrap().keys() {
                let served = table.rules.iter().any(|(m, p, _)| *p == path && m.as_str().eq_ignore_ascii_case(method));
                assert!(served, "{method} {path} is documented but not served");
            }
        }
    }
}
