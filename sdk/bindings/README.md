# offline pricing inputs

Node and Wasm export camelCase functions. Python's `pricelab.offline` exports the corresponding snake_case functions. Each raw call accepts JSON text and returns JSON text. Malformed requests or rejected inputs raise an exception in the calling runtime.

| Function | Request fields | Result |
| --- | --- | --- |
| `priceContract` | `contract`, `period: { usage, to }` | Statement with invoices, line amounts and total in the contract price book's currency |
| `priceBook` | `plan`, `usage`, `from`, `to`, `rounding` | One invoice priced in the standalone price book's currency |
| `customerMargin` | `contract`, `period: { usage, to }`, `cost_cents` | Revenue, cost, margin percent and the statement |
| `quotePrice` | `expected_cost_micros`, `target_margin_pct` as a decimal string | `{ price_cents, currency: "usd" }` |
| `validateAudr` | `record`, `now` as Unix seconds | `{ status: "keep", record_id }` or `{ status: "ignore", record_id, reason }` |

Use ISO dates for `from` and `to`. Send earlier usage when a contract has credits or commitments. See the [golden contracts](../../server/pricing/tests/golden/) for complete example inputs and invoice outputs. The [shared boundary cases](tests/cases.json) give a 402 quote and an AUDR example. Money uses integer cents and the supplied cost must be in the same currency. The raw JSON functions preserve integer values through the signed 64-bit range. In JavaScript, use a lossless JSON reader for amounts outside the safe integer range.

The local quote calculates a unit price. Call the existing sandbox quote API to issue a quote ID, a payment challenge and an expiration time. AUDR validation runs the ingest parser's supported checks. Submit records through the existing ingest endpoint to store them. Standalone price books, explicit-target quote prices and read-only AUDR validation require a binding.
