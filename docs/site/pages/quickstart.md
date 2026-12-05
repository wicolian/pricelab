---
title: Quickstart
description: From zero to your first AUDR record and your first guard answer, in the terminal or through your coding agent.
order: 20
section: Start
---
# Quickstart

Send AI cost from your app, then ask pricelab before a call whether a customer still pays for what they use. Six steps, about five minutes. Read the demo first if you only want to look; every write step runs against your own pricelab with your own Stripe sandbox, never the demo.

| step | you get | time |
|---|---|---|
| 1 look at the demo | the one number, from an agent's point of view | 10 s |
| 2 run pricelab, make a test key | `pl_test_...`, shown once | 1 min |
| 3 read Stripe | your customers and what they were billed | 10 s |
| 4 send your first AUDR record | `"stored":1` | 1 min |
| 5 ask the guard | `allow`, `downgrade` or `cap`, with the reason | 10 s |
| 6 margin and what is next | your worst customer, and the next step | 10 s |

## Or let your agent do it

Paste this into Claude Code, Cursor or any coding agent. It holds no key.

```text
Set up pricelab in this repo. Follow
https://github.com/wicolian/pricelab/blob/main/docs/site/pages/quickstart.md
step by step: run pricelab locally with my Stripe sandbox key
from the environment, make a test api key, send one AUDR record
for one of my Stripe test customers, and ask the guard about
that customer. Show me each answer. Never use a live key.
```

## 1. Look at the demo

The demo is a made-up business in a Stripe sandbox. Ask it the one number, the same way an agent does, over MCP:

```sh run=demo expect="customers cost more in AI than they pay"
curl -s https://pricelab.kelashik.workers.dev/mcp/demo \
  -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"margin_summary","arguments":{}}}' \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const r=JSON.parse(JSON.parse(s).result.content[0].text);console.log(r.business+": "+r.alarm.headline+", "+r.alarm.leak_per_month+" a month")})'
```

It answers like `pipwick: 7 customers cost more in AI than they pay, $2,217.14 a month`. The numbers change when the demo data does.

**If it fails:** a `5xx` or no answer means the demo is restarting; try again in a minute.

## 2. Run pricelab and make a test key

Run pricelab on your machine with a Stripe sandbox or test key. pricelab refuses live keys.

The `/v1` API is not in a release yet. Today `npx github:wicolian/pricelab` serves v0.2.0, which has no `/v1` routes and no api commands, so steps 2 to 6 do not work with it. Run this branch from a clone:

```sh run=none why="clones the repo and starts a server that keeps running; scripts/local-stack.sh runs the same binary for the checks"
git clone https://github.com/wicolian/pricelab.git && cd pricelab
git checkout open/9-docs
cp .env.example .env     # add your Stripe sandbox key, and PRICELAB_KEY_PEPPER (32 or more random characters)
sed -i.bak '/^PRICELAB_SCOPE=/d' .env     # the example scopes sync to the seeded demo app; remove it to read every customer
cd server && cargo run -p pricelab -- serve     # or: docker compose up --build, see Self-host
```

After the next release the same thing is one line: `npx github:wicolian/pricelab --no-open`.

Point the next steps at it:

```sh run=none why="sets variables for your shell; the local checks set them for you"
export PRICELAB_URL=http://localhost:8080
```

Make a test api key. On your own local pricelab the browser session is the workspace owner, so this call needs no key. The answer shows the key once: copy it now.

```sh run=local expect='"shown_once":true'
curl -s -X POST "$PRICELAB_URL/v1/keys" -H 'content-type: application/json' \
  -d '{"name":"quickstart","environment":"test","scopes":["read","write","ingest:write","policy:read"]}'
```

```sh run=none why="puts your own key in your shell; the local checks use a key they made"
export PRICELAB_API_KEY=pl_test_the_key_from_the_answer
```

`pricelab keys create --scope ingest --mode test` does the same from the CLI <span class="soon">coming</span>.

**If it fails:** `keys_off` means the server has no `PRICELAB_KEY_PEPPER`; set one (32 or more random characters) and restart. `428` "Connect a Stripe sandbox key" means `STRIPE_SECRET_KEY` is not set or did not work: the server log says why.

## 3. Read Stripe

```sh run=local expect='"sync_complete":true'
curl -s -X POST "$PRICELAB_URL/v1/sync" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' -d '{}' | head -c 300; echo
```

This reads customers, subscriptions, invoices and meters from your sandbox. It changes nothing there. A sandbox with a few hundred invoices takes a few seconds.

**If it fails:** `missing_scope` means the key has no `write` scope; make a new key with it. `not_connected` means the server has no Stripe key.

## 4. Send your first AUDR record

An AUDR record says one AI call happened, for which customer, and what it cost. Tag it with a real customer id from your sandbox:

```sh run=local expect='"stored":1'
CUSTOMER=$(curl -s "$PRICELAB_URL/v1/customers?limit=1" -H "authorization: Bearer $PRICELAB_API_KEY" \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const c=JSON.parse(s).data||[]
    if (!c.length) { console.error("pricelab has no customers yet: run step 3, and check that PRICELAB_SCOPE is not in .env"); process.exit(1) }
    process.stdout.write(c[0].id)})')
node -e '
const r = {
  spec_version: "1.0.0",
  record_id: crypto.randomUUID(),
  emitter: { component: "harness", name: "quickstart", version: "1" },
  timing: { event_time: new Date(Date.now() - 60000).toISOString() },
  resource: { provider: "openai", type: "model", name: "gpt-4.1-mini", operation: "generation", modality: "text" },
  run: { run_id: crypto.randomUUID(), span_id: "call-1" },
  attribution: { environment: "production", account_id: process.argv[1], labels: { feature: "chat" } },
  usage: { llm: { input_tokens: 1200, output_tokens: 300 } },
  cost: { total_cost: 0.0084, currency: "USD" },
}
console.log(JSON.stringify(r))' "$CUSTOMER" > first-record.json
curl -s -X POST "$PRICELAB_URL/api/audr" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' --data-binary @first-record.json; echo
rm first-record.json
```

The answer: `{"duplicates":0,"ignored":[],"stored":1,"tasks":{"resolved":0,"total":1},"unpriced":[]}`. Send the same record again and it counts as a duplicate, not a second cost.

In your app, the TypeScript harness builds and batches these records for you: see [AI cost and the guard](audr.html). A one-line `wrap()` SDK is <span class="soon">coming</span>.

**If it fails:** `400` names the record and the field, for example `record 1 (...): timing.event_time is in the future`. `missing_scope` means the key has no `ingest:write`.

## 5. Ask the guard

Before an expensive call, ask whether this customer still pays more than they cost:

```sh run=local expect='"decision":'
CUSTOMER=$(curl -s "$PRICELAB_URL/v1/customers?limit=1" -H "authorization: Bearer $PRICELAB_API_KEY" \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const c=JSON.parse(s).data||[]
    if (!c.length) { console.error("pricelab has no customers yet: run step 3, and check that PRICELAB_SCOPE is not in .env"); process.exit(1) }
    process.stdout.write(c[0].id)})')
curl -s "$PRICELAB_URL/api/harness/check?customer=$CUSTOMER&model=gpt-4.1-mini" \
  -H "authorization: Bearer $PRICELAB_API_KEY"; echo
```

The answer is `allow`, `downgrade` (to a cheaper model you named) or `cap`, with the reason, for example `{"decision":"allow","losing":false,"reason":"This customer pays more than they cost",...}`. The guard only acts on customers who lose money, and only after you turn its rule on.

## 6. See margin and what is next

```sh run=local expect="Next:"
node npm/cli.mjs margin
node npm/cli.mjs next
```

`margin` prints the one number first (your worst customer and what they lose a month) and the next step last. With no AI cost yet it says every margin is 100% and the next step is to add cost: send records from your app, or set a cost per unit.

## Where to go next

- [MCP tools](mcp.html): ask the same questions from Claude, ChatGPT or Cursor.
- [Webhooks](webhooks.html): get `customer.went_negative` when a customer starts losing money.
- [API reference](api.html): drafts, replays and switches.
