---
title: TypeScript SDK
description: The planned @pricelab/sdk for Node and edge, and what to use today.
order: 60
section: SDKs and embed
---
# TypeScript SDK <span class="soon">coming</span>

`@pricelab/sdk` (planned name) will be a thin layer over the Rust pricing core: napi-rs for Node, wasm-bindgen for edge runtimes. It holds no pricing math of its own. Planned: `wrap(client)` to record every AI call, `withCustomer(id, fn)` to tag the customer, `createHarness()`, and read helpers (`client.margin()`, `client.coverage()`). It is not built yet, so this page has no SDK samples.

## Use today

- **Send cost and ask the guard:** the harness in `harness/ts` does this now, with the same AUDR records the SDK will send. See [AI cost and the guard](audr.html).
- **Read margin, customers, replays:** call the API with `fetch`. Every route, its scope and its answer are in the [API reference](api.html).

```ts run=local expect="customers lose money|No customer loses money"
// node sample.ts, Node 22.18 or newer
const url = process.env.PRICELAB_URL ?? 'http://localhost:8080'
const res = await fetch(`${url}/v1/margin`, { headers: { authorization: `Bearer ${process.env.PRICELAB_API_KEY}` } })
const body = await res.json()
if (!res.ok) throw new Error(`${body.error.code}: ${body.error.message}`)
console.log(body.customers_losing_money
  ? `${body.customers_losing_money} customers lose money, $${(body.loss_per_month_cents / 100).toFixed(2)} a month`
  : `No customer loses money. Gross margin ${body.gross_margin_pct.toFixed(1)}%`)
```

Types for every answer can be generated from `openapi/v1.json` with any OpenAPI generator.
