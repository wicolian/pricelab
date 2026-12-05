# pricelab

Pricing that follows the customer's revenue, for AI products.

pricelab finds the customers who cost more in AI than they pay, replays your real customers under three new pricing models with Stripe's own invoice math, and switches the ones you pick. Locked guardrails block a bad switch before Stripe sees it, a crash test runs simulated customers three months ahead on test clocks, and every customer can read their next invoice line by line and question it before it is final. pricelab charges the same way it tells you to price: 1% of your Stripe revenue, never under $9 or over $499 a month.

![pricelab margin page](docs/img/margin.png)

**Works with**

Billing: ![Stripe](https://img.shields.io/badge/Stripe-635BFF?logo=stripe&logoColor=white) ![Metronome](https://img.shields.io/badge/Metronome-111111)<br>
AI providers: ![OpenAI](https://img.shields.io/badge/OpenAI-000000) ![Anthropic](https://img.shields.io/badge/Anthropic-191919?logo=anthropic&logoColor=white) ![OpenRouter](https://img.shields.io/badge/OpenRouter-94A3B8?logo=openrouter&logoColor=white) ![Vercel AI Gateway](https://img.shields.io/badge/Vercel_AI_Gateway-000000?logo=vercel&logoColor=white) ![LiteLLM](https://img.shields.io/badge/LiteLLM-0117BE)<br>
Coding agents: ![Claude Code](https://img.shields.io/badge/Claude_Code-D97757?logo=claude&logoColor=white) ![Codex](https://img.shields.io/badge/Codex-000000)<br>
Finance context: ![Slack](https://img.shields.io/badge/Slack-4A154B)

**Live demo:** https://pricelab.kelashik.workers.dev. Open the link and the demo data loads, view only. Bring your own Stripe sandbox key to run the switch (it stays in server memory only, never on disk, and is dropped after 6 idle hours), or sign in with **Continue with Stripe**. Signed-out visitors land on a one-page pitch (also at `/pitch`). The **Start here** card walks six steps from sign up to payment; on the demo the one writable step is paying pricelab itself with test card 4242, and the **Your bill** page flips to Paid from the signed webhook. Pricing: free to find the leak, then 1% of your Stripe revenue, $9 to $499 a month ([details](#pricing)).

## Try it

On your own machine, with Node 20 or later and a Stripe sandbox key:

```
npx github:wicolian/pricelab            # downloads the server for your OS, opens http://localhost:8080
```

It fetches the build for your platform from the matching GitHub release, checks it against `SHA256SUMS`, and keeps its data in `~/.pricelab`. Paste your sandbox key in the app, or put `STRIPE_SECRET_KEY` in a `.env` file in the folder you run it from. `npx github:wicolian/pricelab seed` builds the demo business in the local data folder with no Stripe call and prints what the five money levers find in it; `seed --stripe` builds the same business in your sandbox instead. Live keys are refused unless the server has a licence (see [Licence](#licence)).

Or with Docker:

```
cp .env.example .env                     # add a Stripe sandbox secret key, and an OpenAI key if you have one
docker compose up --build                # http://localhost:8080
docker compose run --rm pricelab seed    # optional: a fictional AI coding assistant, 45 customers, 90 days, local data only
docker compose run --rm pricelab seed --stripe   # optional: the same business in your Stripe sandbox, on test clocks
```

No keys in a file? Leave `STRIPE_SECRET_KEY` empty and paste your keys in the app with **Connect Stripe**. Each browser gets its own workspace, keys stay in server memory, and pasted live keys are refused: live accounts connect through Continue with Stripe.

Without Docker: run `pnpm install && pnpm build` in `web/`, then `cargo run --release -- serve` in `server/`. For development, `pnpm dev` serves the UI on :5180 with the server on :8080.

## How it works

1. **Connections** imports your products, prices, meters, customers and invoices from Stripe.
2. **Margin** lines up what each customer paid with the AI cost they created, by feature and by plan, and flags losses every week.
3. **Pricing** drafts seat plus overage, unified credits and pay per output from your unit costs, at the target margin on AI usage you pick (50 to 80% on the page, 67% by default, so usage is priced at about 3x what it costs you). An LLM then tunes and explains them inside rails that keep that margin. The Margin, Replay and Switch pages colour each margin against that target, and Connections shows the markup it means.
4. **Replay** asks Stripe to price every customer, month and model with an invoice preview.
5. **Guardrails** are rules the server checks before it writes anything to Stripe: the first new bill is at most 50% above the last one, no bill goes above $2,000 a month, the new price starts at the first renewal at least 30 days away, and no customer with an open dispute or an unpaid invoice is moved. A blocked customer is skipped and the block is logged with its rule.
6. **Switch** creates the prices in Stripe, moves customers at renewal with subscription schedules, caps the first new bill with a credit grant, and shows that first bill on a test clock.
7. **Crash test** runs six simulated customers three months ahead on two Stripe test clocks (trial, mid-month upgrade, list price change, scheduled change, coupon, cancel) and checks every invoice against what the plan says. A bill that differs is flagged with the amount it should have been. Each run is $1 on the pricelab bill.
8. **Invoices** shows each customer's next invoice from Stripe's invoice preview, with a plain note under every line written by the LLM. A link gives the customer the same page with no app around it. They ask about a line; you answer with a credit (a negative invoice item on the subscription) before Stripe makes the invoice final, and both pages show the new total at once.
9. **Customer emails** drafts one price change email per customer you move, from their own bills. Every money amount is checked against the customer's numbers; a draft that quotes any other amount falls back to a plain template. pricelab never sends them: download each as an .eml draft or all of them as a CSV.

**Playground** puts any business in three SQL tables (customers, bills, usage) in your browser. Pick a business (the live demo, an AI call logger billed per event, an agent platform on seats, an AI writer that moved to a bigger model, exam prep with a busy season, an image generator on discounted deals), change it with SQL, upload your own CSV, or press **Copy for agent** to have any AI agent write one. Each change runs the same margin check and pricing drafts, without touching Stripe.

**Weekly alert** posts the weekly margin check to a Slack channel: the headline, gross margin, who loses money and the leak a month, with a link back. Open **Margin**, then **Weekly alert**, paste a Slack incoming webhook and press **Send a test now**. The webhook is sealed with the server key and pricelab posts only to `hooks.slack.com`. The public demo shows the preview only.

**Local prices** shows what a customer abroad pays for each price of the recommended model, in 12 currencies. Open **Pricing**, then **Local prices by country** in the menu next to the title. Two numbers sit side by side and are labelled: what **Stripe converts** (Adaptive Pricing at checkout, at Stripe's live rate read from the FX Quotes API, plus the 2 to 4% the customer pays on top) and what **pricelab suggests** as a manual currency price (the US price scaled by the local price level from the World Bank PPP conversion factor, never under half the US price because AI cost is billed in dollars). **Copy currency_options** gives the suggested prices ready for a Stripe price; **Download CSV** gives the table. The replay prices a customer who pays in another currency in that currency, at the price pricelab suggests, and counts them in dollars at Stripe's rate in the totals.

**Claude, ChatGPT and other MCP clients** can ask pricelab about your margin. Open **AI chat** in the sidebar (or **Ask in Claude or ChatGPT** in the Margin menu), make a key and paste the address into your AI app. The MCP server at `/mcp` speaks streamable HTTP and has five read-only tools: `margin_summary`, `losing_customers`, `replay_results`, `pricing_models` and `data_sources_coverage`. A key opens one workspace and can change nothing; pricelab keeps only its hash, so it is shown once. Send it as `Authorization: Bearer plm_...` or as part of the address (`/mcp/plm_...`) for apps that take only a URL. The public demo answers at `/mcp/demo` with demo data only:

```
claude mcp add --transport http pricelab https://pricelab.kelashik.workers.dev/mcp/demo
```

**Under the hood** (in the sidebar, under More tools) shows every Stripe, Metronome and LLM call live, with the reason for it.

## Stripe and Metronome APIs used

| Stripe | Used for |
|---|---|
| `POST /v1/invoices/create_preview` | The replay: Stripe prices past months under each model |
| Billing Meters, `meter_events`, `event_summaries` | Usage per customer per month, and new meters for credits |
| Products, prices (licensed, graduated tiers, metered) | The new pricing, plus licensed twins for previews |
| Subscriptions, `subscription_schedules` | Move customers at renewal, with no mid-month change |
| `billing/credit_grants`, `credit_balance_summary`, `credit_balance_transactions` | The first-bill guard rail, and pricelab's own credits |
| `test_helpers/test_clocks` | The seed's 90 days of history, the first bill after a switch, and the crash test |
| Coupons | Kept through previews and schedules |
| `oauth/token` (Stripe Apps) | Continue with Stripe: read-only sign-in, and write access only for a switch |
| `checkout/sessions` (subscription mode), `billing_portal/sessions` | pricelab's own bill: start the subscription with a card, manage it in the Customer Portal |
| Billing Meters, `billing/meter_events`, graduated tiered prices | pricelab's own fee: 1% of Stripe revenue with a $9 floor and a $499 cap, plus $1 per crash test run |
| `invoiceitems` (negative) | A credit on a customer's next invoice, after they question a line |
| `payment_links` | Enterprise, monthly or annual |
| `fx_quotes` (preview) | Live rates for Local prices: what Adaptive Pricing would charge in each currency |
| Webhooks | `checkout.session.completed`, `invoice.paid`, `customer.subscription.*`, with signature checks |

| Metronome | Used for |
|---|---|
| `billable-metrics`, `customers`, `ingest` | A cost ledger with token-level AI cost by model and feature |
| `usage/groups` | Cost by model, read back on the margin page |
| `contract-pricing/products`, `rate-cards` | A rate card for contract deals when you switch |
| `contracts/create` | Enterprise contract terms: a monthly platform commit on an annual contract |

Stripe API version `2026-10-28.endive`, called over plain HTTP from Rust so new Billing APIs are not held back by an SDK.

## Connect your data

```
npx github:wicolian/pricelab init        # in your app's folder; --dry-run to write nothing, --yes for CI
```

`init` ties your real AI cost to Stripe customers in seven steps, read only:

1. **Keys.** It finds keys in the environment and `.env`, and asks for the rest with a hidden prompt. For Stripe it asks for a restricted key with read access to customers, subscriptions, invoices, products, prices, billing meters and test clocks. Keys are never printed or written to a file.
2. **Sources.** Stripe and Metronome for billing; the OpenAI and Anthropic admin cost APIs, OpenRouter, the Vercel AI Gateway and a LiteLLM proxy for AI cost. Bedrock and Vertex have no read path yet and say so. Every call is a GET, except two read-only query endpoints (OpenRouter analytics, Metronome usage); the HTTP client refuses anything else.
3. **Match.** Each dollar goes to one customer by the best signal it has: a tag on the request (the Stripe id as `user`), then a key, project or workspace of its own, then Stripe metadata. A match on a name is shown as one to check. Cost nobody can be matched with is split by each customer's share of metered usage and labelled as an estimate. With an LLM key it can suggest matches for the rest; you confirm each one.
4. **Collection.** It writes `pricelab.config.json` (no keys in it), backfills 90 days and polls every 6 hours while pricelab runs. Re-runs replace the same days, so nothing is counted twice.
5. **Your code.** A read-only scan lists AI calls with no customer tag, with the snippet that fixes each one for your SDK.
6. **Pricing page.** Give it your public pricing page (`--pricing-url`) and up to three competitor pages (`--competitor`, repeatable). It reads them and stores the plans it finds, so the pricing step can explain itself against them.
7. **Report.** Coverage in dollars and percent, and the gaps, biggest first.

Every call goes to your own providers only, and lands in a local audit log (`.pricelab/audit.log` in that folder) with no keys or bodies. The **AI cost sources** page shows the same report in the app; on the demo the AI provider side is labelled example data.

## Pricing context

The pricing step reads your public pricing page and up to three competitor pages, and turns each into plans: price, currency, billing period, unit, what is included, limits, overage, free tier, and who the page sells to. Any price that is not in the page text is marked "Check this", and you can correct every field. The three models are then explained against that context, and each sentence carries chips for its sources (pricing page, Stripe, AI cost, the proposal, a competitor). pricelab checks every sentence after the model writes it and drops any that quotes a number found in no source; "How this was worked out" lists every fact it could use. Pages are fetched over https only, on port 443, with a 12 second timeout and a 2 MB cap, and any address that resolves to a private, loopback or link-local network is refused at every redirect. With no LLM key, a plain parser reads the plans and the explanations are written from the same facts. The demo reads a fictional pipwick page and two fictional competitors, Larkhook and Mossbyte, served by the app itself (`/demo/pipwick/pricing`), all prepared at startup.

## AI cost

pricelab needs to know what your AI costs. Either post cost events from your app:

```
curl -X POST localhost:8080/api/cost-events -H 'content-type: application/json' \
  -d '[{"id":"call_1","customer":"cus_123","feature":"pipwick_agent_run","model":"gpt-6-luna","input_tokens":900,"output_tokens":300,"cost_micros":4200,"ts":1796000000}]'
```

Or send [AUDR](https://openaudr.dev) records (Agent Usage Detail Record, an open format for one metered AI operation). Post one record, a JSON array, or NDJSON:

```
curl -X POST localhost:8080/api/audr -H 'content-type: application/json' -d '{
  "spec_version":"1.1.0","record_id":"01K4N8D2J4P7Q9R3S6T8V1W5X1",
  "emitter":{"component":"router","name":"@audr/openrouter","version":"0.5.1"},
  "timing":{"event_time":"2026-12-05T09:00:00.000Z"},
  "resource":{"provider":"anthropic","type":"model","name":"claude-sonnet-5-5","operation":"generation","modality":"text"},
  "run":{"run_id":"01K4N8B0M2C5F7H9J1L3N6P8QR","span_id":"model-call-1"},
  "attribution":{"environment":"production","account_id":"cus_123","feature_id":"agent_run"},
  "usage":{"llm":{"input_tokens":1200,"output_tokens":300}},
  "cost":{"total_cost":0.0084,"currency":"USD"}}'
```

`attribution.account_id` is the Stripe customer id, `attribution.feature_id` (or `labels.feature`) the feature, `resource.name` the model, and `cost.total_cost` in USD the cost. pricelab is the sink the spec describes: a `record_id` it has seen is skipped, a record with `corrects` replaces the one it names, and records from several emitters with the same Stripe customer, `run.run_id` and `run.span_id` count as one operation. A record with no `attribution.environment` is not counted, as the spec says. pricelab has no token price table, so a record with no USD cost is stored but adds no cost. The configured ingest token is required and the demo is always read-only for AUDR.

Each workspace uses one spend feed per billing source in margin. A configured collector or a successful one-time import supplies the entire source's spend, even with partial coverage or an empty day. An ordinary OpenRouter key, for example, covers just that key's monthly spend. Other sources use AUDR. Keys pasted for a one-time import are used only for that request. Their imported spend stays active until the workspace removes the import from margin or switches to AUDR. Restart the server or run source collection to apply a change to collector configuration.

Each live AUDR operation counts once. A router observation sets its billing source. For a direct operation, the record that supplies the cost also supplies the resource provider when present. AUDR supplies token counts where it reports them for the same customer, billing source, UTC day and model. The collector's tokens fill gaps, and an explicit AUDR count of zero is kept. The existing priority of app cost events sent to `/api/cost-events` still applies.

`GET /api/sources` shows the active choice for each source in `cost_sources` and lists the explicit overrides in `audr_spend_sources`. Use `PUT /api/sources/spend` in the same workspace with `{"audr":["openrouter"]}` to use AUDR for OpenRouter spend. This replaces the workspace's override list. Send `{"audr":[]}` to restore the defaults. Include `"remove_imports":["openrouter"]` in the same request to stop using a one-time import as a feed while keeping its bill in storage. A configured collector still supplies spend unless the workspace picks AUDR. The server recalculates saved margin from stored rows before publishing a new choice, including on startup after an upgrade. The source report's coverage totals describe collector attribution, and the margin analysis includes the effective `cost_sources`.

Or set a cost per unit for each meter on the **Connections** page.

## Pricing harness

`harness/ts` (`@pricelab/harness`, not published yet) wraps each AI call in your app. It tags the Stripe customer, keeps a run id and a span id per call, and sends one AUDR record per call to `/api/audr`, batched in the background. It can also ask pricelab first (`check: true`): a customer who already costs more than they pay can be moved to a cheaper model or capped, if your workspace turns that rule on. Sending and checking fail open: if pricelab is slow (150 ms) or down, the call goes ahead and records are dropped with a warning.

```ts
import { createHarness } from '@pricelab/harness'
const pricelab = createHarness({ url: process.env.PRICELAB_URL!, token: process.env.PRICELAB_INGEST_TOKEN, check: true })

const run = pricelab.run(customer.stripeId, { feature: 'agent_run' })
const msg = await run.call({ model: 'claude-opus-5-5', provider: 'anthropic' }, (model) =>
  anthropic.messages.create({ model, max_tokens: 1024, messages }),
)
run.resolve() // or run.fail('timeout'), run.escalate()

// Vercel AI SDK: const model = wrapLanguageModel({ model: gateway('anthropic/claude-opus-5-5'), middleware: pricelab.middleware() })
// then generateText({ model, prompt, providerOptions: { pricelab: { customer: customer.stripeId } } })
```

Cost comes from the provider when it reports it (OpenRouter, AI Gateway), else from your `price(model, usage)` function: pricelab has no token price table. The rule is per workspace and off by default (every answer is allow, a losing customer is only logged):

```
curl -X POST localhost:8080/api/harness/rule -H 'content-type: application/json' -d '{"action":"downgrade","cheaper_model":"claude-haiku-5-5","source_models":["claude-opus-5-5"]}'
curl -X POST localhost:8080/api/harness/check -H 'content-type: application/json' -d '{"customer":"cus_123","model":"claude-opus-5-5"}'
# {"decision":"downgrade","model":"claude-haiku-5-5","losing":true,"reason":"..."}
```

`action` is `allow` (log only), `downgrade` or `cap`. A downgrade only applies to the requested model IDs in `source_models`. A losing customer is one the last margin check found costing more than they paid. On the public demo the rule cannot be changed.

## Pricing ontology

One approved map of what your pricing words mean, so the harness, the AUDR intake and the pricing drafts agree. It names the customer (the Stripe customer id), each plan (Stripe product and its prices), each feature and what one billable unit of it is (the meter event), a task (a harness run), what counts as a resolved task, which costs count (AI only for now), and the margin target.

```
curl -X POST localhost:8080/api/ontology/draft      # a first version from Stripe plans and meters, cost events and harness runs
curl localhost:8080/api/ontology                     # the approved version, else the draft (marked draft)
curl -X POST localhost:8080/api/ontology/approve -H 'content-type: application/json' -d '{"approved_by":"you"}'
```

You can send an edited copy as `ontology` in the approve call. Approval applies edits to definitions and rules and keeps the Stripe observations from the server draft. Each approval is a new version. Once one is approved, its outcome rule decides what a resolved task is (`{"kind":"harness_outcome","values":["resolved"]}`, or `{"kind":"event","name":"ticket_closed"}` for a run with a record of that name), which `/api/audr` and `/api/harness/check` report as `tasks`; and its `margin_target.default_pct` is the margin the pricing drafts use (change it by approving a new version). On the public demo you can read a draft but not save or approve one. Pricing drafts charge a multiple of these costs set by your target margin.

## Screens

| Replay | Switch |
|---|---|
| ![replay](docs/img/replay.png) | ![switch](docs/img/switch.png) |

On the demo business (pipwick, a fictional AI coding assistant), Stripe ran 405 invoice previews. Unified credits takes it from 47.5% to 79.0% gross margin and from 7 customers losing money to none, and the switch goes live with a paid first invoice on a test clock.

## Pricing

| Plan | Price | What you get |
|---|---|---|
| Free | $0 | Unlimited margin checks and replays. Sandboxes and test keys need no account. Live accounts connect read only with Continue with Stripe. |
| Revenue share | 1% of your Stripe revenue | At least $9 and at most $499 a month. Guardrails, switch and invoices included; crash tests are $1 a run. |
| Enterprise | from $499 a month, or $4,990 a year | Slack finance context, several Stripe accounts, Metronome contracts, priority support. SSO later. |

**How the fee is counted.** Once a month pricelab adds up the paid invoices on your Stripe account (in US cents) and sends that total as one event to a Stripe Billing Meter (`pricelab_stripe_revenue`). A graduated tiered price turns it into the fee: a flat $9 for the first $900, then 1 cent per dollar up to $49,900, then nothing more. So the floor and the cap are Stripe rules, not pricelab code. Each crash test run sends one event to a second meter (`pricelab_crash_test_runs`, $1 a run) on the same subscription. You start the subscription with Stripe Checkout and manage the card in the Customer Portal; the `invoice.paid` webhook marks the month Paid on the **Your bill** page. pricelab still measures recovered revenue (what moved customers now pay above their old bill) and shows it next to the fee. In a sandbox, pricelab's own billing customer sits on a test clock, and **Close the month** moves it forward so you can see the fee invoice.

**Continue with Stripe.** Sign-in uses Stripe Apps OAuth with read permissions only. Tokens are stored server side, encrypted with ChaCha20-Poly1305 (`PRICELAB_TOKEN_KEY`, 32 bytes, base64), refreshed every 5 minutes, and never sent to the browser. A switch asks once for write access, through a second app, after a consent screen that lists what it creates. Set `PRICELAB_STRIPE_READER_APP_URL` and `PRICELAB_STRIPE_SWITCH_APP_URL` to each app's install link, and `PRICELAB_STRIPE_APP_OWNER_KEY` to the secret key of the account that owns the apps.

**Slack finance context** (Enterprise on live accounts, free in a sandbox). Connect a Slack workspace with the smallest read scopes (`channels:read`, `channels:history`, `groups:read`, `groups:history`) and pick channels. An LLM reads the last 90 days and lists price locks, custom deals, discounts, plan exceptions, renewal dates and cost notes, each tied to a customer and linked to its message. You can edit every note. The switch skips customers under a running price lock or custom deal, and explanations cite the note. Nothing is posted to Slack, and no message text is stored beyond the notes. The demo shows a labelled fictional example. Set `PRICELAB_SLACK_CLIENT_ID` and `PRICELAB_SLACK_CLIENT_SECRET` to turn it on.

`pricelab enterprise` creates the Enterprise prices and payment links in Stripe, and, with a Metronome key, the rate card and an example contract.

## Running it in public

Set `PRICELAB_DEFAULT_READONLY=on` so the server's own workspace is a view-only demo: at start it builds the margin check, the pricing models and one replay, shows only the business in `PRICELAB_SCOPE`, and refuses every write. Visitors run things on their own keys, billed in their own sandbox. `PRICELAB_SHARED_LLM=on` lets visitors without an LLM key use the server's. Set `PRICELAB_INGEST_TOKEN` before you accept cost events from apps.

**Reset demo.** Set `PRICELAB_OWNER_TOKEN` (24 characters or more) and open `/owner`, which no page links to. After the token, **Reset demo** puts the public demo back to its seeded state: it releases switch schedules, voids transition credits, deletes first-bill twins, archives switch products and turns off the credits meter in the sandbox, then builds the margin check, pricing models and replay again. Seeded customers, subscriptions and usage stay. The token goes in an `Authorization: Bearer` header only. Without it set, the owner routes answer 404; a wrong token gets 401.

## Hosting on Cloudflare

`deploy/` runs the same Docker image on Cloudflare Containers behind a Worker. A push to `main` deploys it (`.github/workflows/deploy.yml`, needs `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID`). The demo keys are Actions secrets (`STRIPE_DEMO_KEY`, `OPENAI_DEMO_KEY`, `METRONOME_DEMO_KEY`, `STRIPE_DEMO_WEBHOOK_SECRET`); the workflow passes them to the Worker as secrets and the Worker hands them to the container env. Visitors can connect their own sandbox, at most 100 at a time.

To move the demo to another sandbox: run `pricelab seed --stripe` against it, update the `STRIPE_DEMO_KEY` secret, and run the deploy workflow. Set `PRICELAB_COUNT_METERS=pipwick_agent_run` on the demo server too, so the unbilled usage lever compares the agent runs meter with the records.

## More

- [One-page write-up](docs/writeup.md)

## Licence

From version 0.3.0, pricelab is source available under the [pricelab License](LICENSE). It is free for Stripe sandboxes and test mode, for evaluation (30 days), for companies under $100k revenue, and for personal use. Production use on live Stripe data needs a paid licence. Version 0.2.0 and earlier, and every commit before the licence change, stay under the [MIT License](LICENSE-MIT) they were released with.

The server refuses live keys and live Stripe sign-ins unless it holds a valid licence key: an Ed25519-signed key that names the Stripe accounts it covers and when it expires. It is checked offline against a public key compiled into the binary, the same way on the hosted service and on a self-hosted build. There is no switch or environment variable that turns the check off. Put the key in `PRICELAB_LICENCE`, or its path in `PRICELAB_LICENCE_FILE`, and check it with:

```
pricelab licence acct_123     # which accounts and plan this licence covers, and until when
```

Forged, expired, missing and other-account licences are all refused. To buy one, use the Enterprise links on the pricing page.

## Stack

Rust (axum, tokio, reqwest, rusqlite) for the API, replay and seed. React 19, Vite 8 and TypeScript 7 for the UI. One binary serves both.
