# pricelab Rust SDK

The `pricelab` crate provides typed quotes and simulated receipts, AUDR reporting and the model guard. The client uses the pricing returned by pricelab. For local math, use the shared Rust engine re-exported as `pricelab::pricing`.

```toml
[dependencies]
pricelab = { path = "path/to/pricelab/sdk/rust/pricelab-sdk" }
```

Create a `Client` with the server origin and bearer credential. Call `check` for a structured guard decision, or `guard` for the model to call. A server cap is a typed `Error::Cap`. A guard failure within its 150 ms request budget lets the original model proceed. Use `report_cost` for one observed call or `report_audr` for a batch of existing records. Keep the AUDR record IDs stable when resending an application-level batch.

For a sandbox quote, call `quote` with a `QuoteRequest` and a caller-generated idempotency key. Set the feature to an event from the workspace's pricing ontology and the expected cost in USD millionths. For `record_paid`, copy the quote ID, amount in cents and currency from the API response, and choose a unique `test_` payment reference. Reuse the key and reference when retrying the same write.

Quote and receipt methods use `/v1/quotes` and `/v1/paid-requests`. AUDR ingest and the guard use `/api/audr` and `/api/harness/check` pending versioned endpoints.

## Sandbox HTTP 402 for Axum

`pricelab-402` wraps the routes already present in an Axum router. Configure a `QuoteRequest` for that route group, generate a `SimulationKey`, and apply `Sandbox::protect` after adding routes. An empty router returns a setup error. Put application authentication outside the sandbox layer. Share the simulation key with the authorized test runner through your test environment.

1. Call the protected route. HTTP 402 includes the API quote, x402 v2 `PAYMENT-REQUIRED` and MPP `WWW-Authenticate`.
2. Repeat the method and URI on the same middleware instance. Send the returned `pricelab-quote-id` and the separate `pricelab-test-key`.
3. The middleware records the simulated receipt and then runs the protected handler. The response carries `pricelab-test-receipt`. A replay of the quote gets HTTP 409.

The middleware keeps outstanding challenges in process until expiry or redemption, with capacity for 1,024 per instance. Use a single instance for the exchange. A handler failure can occur after the sandbox receipt is recorded. This flow uses inert challenge fixtures and accepts only the separate simulation key for redemption.

To run the local exchange, configure a test-mode pricelab server using SQLite, set `agent_quote` for the fixture workspace, and export `PRICELAB_URL` and `PRICELAB_API_KEY` for a `quote:write` key or an authorized workspace member. From this directory:

```sh
cargo run --locked -p pricelab-402 --example sandbox -- app_events 20001
```

Substitute the feature event and expected cost for your sandbox ontology. The example starts two loopback routes and prints the bare response, challenge, successful retry and replay refusal.

Both crates have `publish = false`. Keep this workspace under `sdk/rust` and run its Cargo commands there.

## Licence

The `pricelab` and `pricelab-402` crates are open source under the [Apache License 2.0](pricelab-sdk/LICENSE-APACHE). Neither is published to crates.io yet.
