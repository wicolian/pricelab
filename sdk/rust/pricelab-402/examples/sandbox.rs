//! Exercise an HTTP 402 round trip against a configured pricelab sandbox.
#![forbid(unsafe_code)]

use axum::{Router, http::StatusCode, routing::get};
use pricelab_402::{QUOTE_ID_HEADER, Sandbox, SimulationKey, TEST_KEY_HEADER, TEST_RECEIPT_HEADER};
use pricelab_sdk::{Client, Quote, QuoteRequest};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let feature = args
        .next()
        .ok_or("supply an ontology feature event as the first argument")?;
    let cost = args
        .next()
        .ok_or("supply the expected cost in USD millionths")?
        .parse()?;
    let api = Client::new(
        &std::env::var("PRICELAB_URL")?,
        Some(&std::env::var("PRICELAB_API_KEY")?),
    )?;
    let key = SimulationKey::generate();
    let route = Router::new().route("/answer", get(|| async { "answer" }));
    let (bare, bare_server) = serve(route.clone()).await?;
    let sandbox = Sandbox::new(
        api,
        QuoteRequest {
            feature,
            expected_cost_micros: cost,
            customer: None,
        },
        key.clone(),
    );
    let (protected, protected_server) = serve(sandbox.protect(route)?).await?;
    let http = reqwest::Client::new();
    let before = http.get(bare).send().await?;
    println!("route without middleware: {}", before.status());
    let first = http.get(&protected).send().await?;
    let id = first
        .headers()
        .get(QUOTE_ID_HEADER)
        .ok_or("quote header missing")?
        .clone();
    let has_x402 = first.headers().contains_key("payment-required");
    let has_mpp = first.headers().contains_key("www-authenticate");
    let status = first.status();
    let quote: Quote = first.json().await?;
    println!(
        "{status}; {} {} cents; {}; mode={}; x402={has_x402}; mpp={has_mpp}",
        quote.price.currency, quote.price.price_cents, quote.price.unit, quote.mode
    );
    if status != StatusCode::PAYMENT_REQUIRED || !has_x402 || !has_mpp {
        return Err("the route did not issue both sandbox challenges".into());
    }
    let retry = || {
        http.get(&protected)
            .header(QUOTE_ID_HEADER, id.clone())
            .header(TEST_KEY_HEADER, key.expose())
            .send()
    };
    let paid = retry().await?;
    let receipt = paid.headers().contains_key(TEST_RECEIPT_HEADER);
    let body_status = paid.status();
    let body = paid.text().await?;
    let replay = retry().await?.status();
    println!("simulated retry: {body_status}; receipt={receipt}; body={body}; repeat: {replay}");
    bare_server.abort();
    protected_server.abort();
    if body_status != StatusCode::OK
        || !receipt
        || body != "answer"
        || replay != StatusCode::CONFLICT
    {
        return Err("the sandbox exchange did not complete exactly once".into());
    }
    Ok(())
}

async fn serve(router: Router) -> std::io::Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}/answer", listener.local_addr()?);
    Ok((
        origin,
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                tracing::error!(%error, "sandbox example listener stopped");
            }
        }),
    ))
}
