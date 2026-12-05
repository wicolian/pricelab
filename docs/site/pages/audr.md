---
title: AI cost and the guard
description: Send AUDR records from your app, tag the customer, ask allow, downgrade or cap before a call. Every field pricelab receives.
order: 50
section: Guides
---
# AI cost and the guard

Margin needs two numbers per customer: what Stripe billed them, and what their AI cost. Stripe gives the first. The second comes from your app as AUDR records (one record per AI call), from your AI providers' usage APIs, from Metronome, or, until then, from a cost per unit you set.

## Send records from TypeScript

The harness in `harness/ts` (package `@pricelab/harness`, not published yet) wraps your calls, builds the records, batches them and sends them to `POST /api/audr`. It fails open: if pricelab is slow or down, your calls still run and the records are dropped with a warning. A wrapped `@pricelab/sdk` is <span class="soon">coming</span>; the record format stays the same.

```ts run=local expect="stored 1 record, guard said"
// run from the repo root: node sample.ts (Node 22.18 or newer runs TypeScript as is)
import { createHarness } from './sdk/typescript/src/index.ts'

const url = process.env.PRICELAB_URL!
const key = process.env.PRICELAB_API_KEY!
const customer = (await (await fetch(`${url}/v1/customers?limit=1`, { headers: { authorization: `Bearer ${key}` } })).json()).data[0].id

const h = createHarness({ url, token: key, name: 'docs-sample', version: '1', feature: 'chat', check: true })
const run = h.run(customer, { feature: 'chat' })
// your real call goes inside: the harness reads the usage from the answer
await run.call({ model: 'gpt-4.1-mini', provider: 'openai' }, async (model) => ({
  model,
  usage: { prompt_tokens: 1200, completion_tokens: 300 },
}))
run.resolve()
await h.flush()

const decision = await h.decide(customer, 'gpt-4.1-mini')
console.log(`stored 1 record, guard said ${decision}`)
```

The harness also has `middleware()` for the Vercel AI SDK, `decide()` and `check()` for the guard, and `CapError`, thrown when a customer is capped and the workspace turned that rule on.

## Send records from any language

`POST /api/audr` takes one record, a JSON array, or JSON lines, up to 5,000 records a call, with an api key that has `ingest:write`. See the [quickstart](quickstart.html#4-send-your-first-audr-record) for one record by curl. The answer counts what was stored, what was a duplicate (the same `record_id` again), what had no price, and what was ignored with the reason (for example a record with no `attribution.environment`, or a non-production record with no customer).

## Ask the guard before a call

`GET /api/harness/check?customer=cus_...&model=...` (or `POST` with the same fields) with `policy:read` answers `allow`, `downgrade` or `cap`, with the reason. The rule is off until an editor turns it on (`POST /api/harness/rule`); while off, every answer is `allow`. Only a customer who loses money is ever downgraded or capped.

```sh run=local expect='"decision":"allow"'
CUSTOMER=$(curl -s "$PRICELAB_URL/v1/customers?limit=1" -H "authorization: Bearer $PRICELAB_API_KEY" \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>process.stdout.write(JSON.parse(s).data[0].id))')
curl -s -X POST "$PRICELAB_URL/api/harness/check" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' -d "{\"customer\":\"$CUSTOMER\",\"model\":\"gpt-4.1-mini\"}"; echo
```

## Every field pricelab receives

For a security review. A record holds no prompt, no answer, no file and no message text. These are all the fields:

| field | what | example |
|---|---|---|
| `spec_version` | the AUDR version | `1.0.0` |
| `record_id` | unique per record; a repeat is a duplicate | a UUID |
| `emitter.component`, `name`, `version` | what sent it | `harness`, `@pricelab/harness`, `0.1.0` |
| `timing.event_time` | when the call happened (not in the future) | ISO 8601 |
| `resource.provider`, `type`, `name`, `operation`, `modality` | which model and what kind of call | `openai`, `model`, `gpt-4.1-mini`, `generation`, `text` |
| `run.run_id`, `span_id` | groups calls into one task | ids you or the harness make |
| `attribution.environment` | `production`, `staging`, `development`, `test` or `evaluation` | `production` |
| `attribution.account_id` | your Stripe customer id | `cus_...` |
| `attribution.labels` | your own short labels, such as the feature | `{"feature":"chat"}` |
| `usage.llm` | token counts | `input_tokens`, `output_tokens` |
| `cost.total_cost`, `currency` | what the call cost you, if known | `0.0084`, `USD` |
| `run.outcome` (optional, on a run's last record) | `resolved`, `escalated`, `abandoned` or `failed` | `resolved` |

Fail open: the harness never blocks or breaks a call because pricelab is down. Its check gives up after 150 ms by default.
