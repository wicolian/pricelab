# @pricelab/sdk

Report what each AI call costs, per Stripe customer, to [pricelab](https://github.com/wicolian/pricelab). Ask pricelab before a call runs whether it should go ahead for that customer. Wraps the OpenAI client, the Anthropic client and the Vercel AI SDK.

The model guard fails open. If pricelab is down, slow, refuses the key or is unconfigured, the call goes ahead on the requested model.

Not published yet. Until it is, build it from this repo: `cd sdk/typescript && pnpm install && pnpm build && pnpm pack`, then install the `.tgz`.

## Quickstart

```ts
import OpenAI from 'openai'
import { wrap, withCustomer, flush } from '@pricelab/sdk'

const openai = wrap(new OpenAI())          // or new Anthropic(); reads PRICELAB_URL and PRICELAB_API_KEY
const messages = [{ role: 'user' as const, content: 'hello' }]

await withCustomer('cus_123', () => openai.chat.completions.create({ model: 'gpt-6-luna', messages }))
await flush()                              // a short script sends before it exits; a server does this in the background
```

`cus_123` is the Stripe customer to charge the call to. `wrap` returns the same client type, so nothing else in your code changes. Each call now sends one [AUDR](https://openaudr.dev) record: the customer, the model the provider answered with, and the token counts.

Set two environment variables:

```
PRICELAB_URL=http://localhost:8080      # your pricelab server: cargo run -- serve, or npx pricelab
PRICELAB_API_KEY=...                    # the server's PRICELAB_INGEST_TOKEN, or a workspace key (pl_live_..., pl_test_...)
```

Without `PRICELAB_URL` the sdk does nothing and logs one line.

### What works against the public demo today

The public demo (https://pricelab.kelashik.workers.dev) runs `main`, which does not have the AUDR intake or the guard yet (they ship in the pull request that adds `/api/audr` and `/api/harness/check`). Against the demo the sdk gets a refusal (a 405 today), the call goes ahead, and you see one warning. To send records, run a server from the branch that has the routes:

```
cd server && cargo run -- serve            # needs STRIPE_SECRET_KEY, a sandbox key, in .env
```

The demo is also view only. Even when the routes ship, it takes no records unless it is started with an ingest token.

## Guard: should this call go ahead?

```ts
import { createClient, CapError } from '@pricelab/sdk'
const pricelab = createClient({ check: true })     // PRICELAB_CHECK=1 does the same
const openai = pricelab.wrap(new OpenAI())

try {
  await pricelab.withCustomer('cus_123', () => openai.chat.completions.create({ model: 'gpt-6-luna', messages }))
} catch (e) {
  if (e instanceof CapError) { /* this customer is capped: show your own message */ }
  else throw e
}
```

Before each call the sdk asks `POST /api/harness/check`. The answer is one of:

| answer | what the sdk does |
|---|---|
| `allow` | calls the model you asked for |
| `downgrade` | calls the cheaper model your workspace rule names, and books the cost on it |
| `cap` | throws `CapError` before the provider is called |
| no answer in 150 ms, a 5xx, a page that is not JSON, anything it does not know | calls the model you asked for (fail open) |

The rule lives on the server and is off by default (every answer is `allow`). An answer is reused for 30 seconds per customer and model (`checkCacheMs`). `anthropic.messages.stream()` returns at once, so it uses the last answer and fetches one in the background for next time.

You can ask directly: `const { decision, model, losing } = await pricelab.check('cus_123', 'gpt-6-luna')`.

## Sandbox quotes and receipts

```ts
import { createClient } from '@pricelab/sdk'

const sandbox = createClient({ url: serverUrl, apiKey: scopedKey })
const quote = await sandbox.quote(
  { feature: 'app_events', expected_cost_micros: 20_001 },
  quoteKey,
)
const receipt = await sandbox.recordPaid({
  quote_id: quote.id,
  payment_reference: testReference,
  amount_cents: quote.price.price_cents,
  currency: quote.price.currency,
}, receiptKey)
```

Use a sandbox workspace with `agent_quote` enabled, SQLite storage and a `quote:write` API key or an authorized workspace member. Supply an event from that workspace's pricing ontology and the expected cost in USD millionths. The API returns the price. Use a unique reference starting with `test_` and keep each key and the receipt reference stable if you retry the same request. Non-success responses raise `PaymentApiError` with an HTTP status. These methods record simulated receipts.

Quote and receipt methods use the `/v1` API. AUDR ingest and the guard continue to use `/api/audr` and `/api/harness/check`.

## One task, many calls

```ts
const run = pricelab.run('cus_123', { name: 'support_ticket', feature: 'support' })
await run.with(async () => {
  await openai.chat.completions.create(...)     // every call inside is part of the run
  await claude.messages.create(...)
})
run.resolve()                                    // or run.escalate(), run.abandon(), run.fail('timeout')
```

Client counts a resolved run as a resolved task, so it can show cost per resolved task. `pricelab.withRun(customer, opts, fn)` does the same and marks the run failed if `fn` throws.

## Vercel AI SDK

```ts
import { wrapLanguageModel, generateText } from 'ai'
import { middleware } from '@pricelab/sdk'

const model = wrapLanguageModel({ model: openai('gpt-6-luna'), middleware: middleware() })
await generateText({ model, prompt, providerOptions: { pricelab: { customer: 'cus_123', feature: 'summarize' } } })
```

The customer can also come from `withCustomer()`. To let the guard downgrade, give it the cheaper model: `middleware({ models: { 'gpt-6-mini': openai('gpt-6-mini') } })`. Works for `generateText` and `streamText`.

## A call no wrapper sees

```ts
import { reportCost } from '@pricelab/sdk'
reportCost({ customer: 'cus_123', model: 'my-model', usage: { input_tokens: 900, output_tokens: 300 }, cost: 0.0042 })
```

`cost` is in US dollars. Leave it out and pricelab stores the usage but adds no cost, because it has no token price table. You can pass `price: (model, usage) => dollars` to `createClient` instead.

For your own AUDR records: `pricelab.record(record)` queues one; `await pricelab.sendRecords([...])` sends now and returns what pricelab stored; `await pricelab.flush()` sends the queue.

## Serverless

Records go out in the background every 2 seconds or 50 records. Before a handler returns: `waitUntil(flush())` on Vercel, `ctx.waitUntil(flush())` on Cloudflare.

## What it sends, and what it never does

- Only ids and numbers: the customer, the model name, token counts, a cost, run and span ids. The sdk has no code that reads `messages`, `input`, `prompt` or the completion text.
- Logs carry an operation, an HTTP status, a record count and a fixed word (`timeout`, `network error`). Never the text of a response or an exception.
- A record the server would refuse (a run id over 64 characters, a cost over 100 USD for one call, no customer on a production call) is fixed or left out before it is sent. If pricelab still refuses a batch with a 400, the sdk splits it so one bad record cannot sink the rest.
- A 429, a 5xx or no answer is retried twice (200 ms, then 800 ms). Every record has an id, so a retry never counts twice.
- A call with no customer is not reported and the sdk says so once. Pass `customer`, or use `withCustomer()`.
- The queue holds 10,000 records. Over that, the oldest are dropped.

## Options

`createClient({ ... })`, every one optional:

| option | default | |
|---|---|---|
| `url` | `PRICELAB_URL` | pricelab base url |
| `apiKey` | `PRICELAB_API_KEY`, then `PRICELAB_INGEST_TOKEN` | sent as `Authorization: Bearer`. `token` is the same |
| `environment` | `test` for `pl_test_` keys, else `production`; `PRICELAB_ENV` overrides | only `production` counts in margin |
| `check` | off; `PRICELAB_CHECK=1` | ask before each call |
| `checkTimeoutMs` | 150 | longest a check may take |
| `checkCacheMs` | 30000 | how long an answer is reused |
| `feature` | none | default `feature_id` |
| `price` | none | `(model, usage) => dollars`, when the provider does not report a cost |
| `batchSize`, `flushMs`, `maxQueue` | 50, 2000, 10000 | background sending |
| `retries`, `retryBaseMs`, `sendTimeoutMs` | 2, 200, 5000 | delivery |
| `warn` | `console.warn` | where warnings go |
| `fetch` | global `fetch` | for tests and proxies |

`wrap(client, { customer, feature })` takes a customer as a string or a function, for apps that know it per client.

## Limits today

- `wrap` watches `chat.completions.create`, `responses.create`, `embeddings.create` (OpenAI) and `messages.create`, `messages.stream` (Anthropic, and the `beta` ones). Calls through `client.withOptions(...)`, `.with_raw_response` or other methods are not seen.
- A stream that is read through `stream.tee()` or `toReadableStream()` is not seen. OpenAI chat streams only carry usage when you ask for it (`stream_options: { include_usage: true }`); without it the call is reported with no token counts.
- Context (`withCustomer`, `run.with`) uses `AsyncLocalStorage`: Node, Bun, Deno, and Cloudflare Workers with `nodejs_compat`.

Source available under the [pricelab License](LICENSE).

## Offline pricing

Build the private addon from the repo with `cd sdk/node && pnpm build` and install that local package alongside `@pricelab/sdk`. The client loads it when you call `client.priceContract({ contract, period })` or `client.customerMargin({ contract, period, cost_cents })`. Without the addon, these calls use `POST /v1/contracts` and `POST /v1/whatif` with the workspace's `what_if` flag and `ontology:read` scope. Contract and usage inputs stay local when the binding is loaded.

For an edge or browser bundle, build with `sh sdk/wasm/build.sh` using Rust's `wasm32-unknown-unknown` target and `wasm-bindgen-cli 0.2.127`. Initialize the generated module and pass it to the browser-safe adapter:

```ts
import init, * as wasm from '@pricelab/sdk-wasm'
import { createOfflinePricing } from '@pricelab/sdk/offline'

await init()
const pricing = createOfflinePricing(wasm)
const preview = pricing.quotePrice({ expected_cost_micros: 10_000, target_margin_pct: '80' })
```

For Node clients that prefer WebAssembly, pass the initialized module as `createClient({ offline: wasm })`. Edge runtimes that provide preloaded Wasm can pass the bytes or compiled module to `init({ module_or_path })`. The built modules also expose raw string-in, string-out methods for the full signed 64-bit range. Use the [request examples](../bindings/README.md) for price books, AUDR and other inputs.
