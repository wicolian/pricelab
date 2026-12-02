# pricelab

A pricing guard for AI products. It finds the customers who cost more in AI than they pay, replays your real customers under three new pricing models with Stripe's own invoice math, and switches the ones you pick without bill shock.

![pricelab margin page](docs/img/margin.png)

**Live demo:** https://pricelab.kelashik.workers.dev. Open the link and the demo data loads, view only. Bring your own Stripe sandbox key to run the switch (it stays in server memory only, never on disk, and is dropped after 6 idle hours).

## Try it

On your own machine, with Node 20 or later and a Stripe sandbox key:

```
npx github:wicolian/pricelab            # downloads the server for your OS, opens http://localhost:8080
```

It fetches the build for your platform from the matching GitHub release, checks it against `SHA256SUMS`, and keeps its data in `~/.pricelab`. Paste your sandbox key in the app, or put `STRIPE_SECRET_KEY` in a `.env` file in the folder you run it from. `npx github:wicolian/pricelab seed` builds the demo business in your sandbox. Live keys are refused.

Or with Docker:

```
cp .env.example .env                     # add a Stripe sandbox secret key, and an OpenAI key if you have one
docker compose up --build                # http://localhost:8080
docker compose run --rm pricelab seed    # optional: a fictional AI tutoring app, 45 customers, 90 days
```

No keys in a file? Leave `STRIPE_SECRET_KEY` empty and paste your keys in the app with **Connect Stripe**. Each browser gets its own workspace, keys stay in server memory, and live keys are refused.

Without Docker: run `pnpm install && pnpm build` in `web/`, then `cargo run --release -- serve` in `server/`. For development, `pnpm dev` serves the UI on :5180 with the server on :8080.

## How it works

1. **Workspace** imports your products, prices, meters, customers and invoices from Stripe.
2. **Margin** lines up what each customer paid with the AI cost they created, by feature and by plan, and flags losses every week.
3. **Pricing** drafts seat plus overage, unified credits and pay per output from your unit costs. An LLM then tunes and explains them.
4. **Replay** asks Stripe to price every customer, month and model with an invoice preview.
5. **Switch** creates the prices in Stripe, moves customers at renewal with subscription schedules, caps the first new bill with a credit grant, and shows that first bill on a test clock.

**Playground** puts any business in three SQL tables (customers, bills, usage) in your browser. Pick a business (the live demo, an AI call logger billed per event, an agent platform on seats, an AI writer that moved to a bigger model, exam prep with a busy season, an image generator on discounted deals), change it with SQL, upload your own CSV, or press **Copy for agent** to have any AI agent write one. Each change runs the same margin check and pricing drafts, without touching Stripe.

**Under the hood** (top right) shows every Stripe, Metronome and LLM call live, with the reason for it.

## Stripe and Metronome APIs used

| Stripe | Used for |
|---|---|
| `POST /v1/invoices/create_preview` | The replay: Stripe prices past months under each model |
| Billing Meters, `meter_events`, `event_summaries` | Usage per customer per month, and new meters for credits |
| Products, prices (licensed, graduated tiers, metered) | The new pricing, plus licensed twins for previews |
| Subscriptions, `subscription_schedules` | Move customers at renewal, with no mid-month change |
| `billing/credit_grants`, `credit_balance_summary`, `credit_balance_transactions` | The first-bill guard rail, and pricelab's own credits |
| `test_helpers/test_clocks` | The seed's 90 days of history, and the first bill after a switch |
| Coupons | Kept through previews and schedules |
| `checkout/sessions`, `payment_intents` (off session) | Credit top-ups (Adaptive Pricing shows local currency) and auto top-up |
| `billing/alerts` | A usage alert before pricelab credits run out |
| Webhooks | `checkout.session.completed`, with signature checks |

| Metronome | Used for |
|---|---|
| `billable-metrics`, `customers`, `ingest` | A cost ledger with token-level AI cost by model and feature |
| `usage/groups` | Cost by model, read back on the margin page |
| `contract-pricing/products`, `rate-cards` | A rate card for contract deals when you switch |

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

Every call goes to your own providers only, and lands in a local audit log (`.pricelab/audit.log` in that folder) with no keys or bodies. The **Data** page shows the same report in the app; on the demo the AI provider side is labelled example data.

## Pricing context

The pricing step reads your public pricing page and up to three competitor pages, and turns each into plans: price, currency, billing period, unit, what is included, limits, overage, free tier, and who the page sells to. Any price that is not in the page text is marked "Check this", and you can correct every field. The three models are then explained against that context, and each sentence carries chips for its sources (pricing page, Stripe, AI cost, the proposal, a competitor). pricelab checks every sentence after the model writes it and drops any that quotes a number found in no source; "How this was worked out" lists every fact it could use. Pages are fetched over https only, on port 443, with a 12 second timeout and a 2 MB cap, and any address that resolves to a private, loopback or link-local network is refused at every redirect. With no LLM key, a plain parser reads the plans and the explanations are written from the same facts. The demo reads a fictional tutorly page and two fictional competitors served by the app itself (`/demo/tutorly/pricing`), all prepared at startup.

## AI cost

pricelab needs to know what your AI costs. Either post cost events from your app:

```
curl -X POST localhost:8080/api/cost-events -H 'content-type: application/json' \
  -d '[{"id":"call_1","customer":"cus_123","feature":"tutorly_tutor_session","model":"gpt-6-luna","input_tokens":900,"output_tokens":300,"cost_micros":4200,"ts":1796000000}]'
```

Or set a cost per unit for each meter on the workspace page.

## Screens

| Replay | Switch |
|---|---|
| ![replay](docs/img/replay.png) | ![switch](docs/img/switch.png) |

On the demo business, Stripe ran 405 invoice previews in 25 seconds. Unified credits takes it from 46.6% to 65.2% gross margin with no customer losing money, and the switch goes live with a paid first invoice on a test clock.

## Running it in public

Set `PRICELAB_DEFAULT_READONLY=on` so the server's own workspace is a view-only demo: at start it builds the margin check, the pricing models and one replay, shows only the business in `PRICELAB_SCOPE`, and refuses every write. Visitors run things on their own keys, billed in their own sandbox. `PRICELAB_SHARED_LLM=on` lets visitors without an LLM key use the server's. Set `PRICELAB_INGEST_TOKEN` before you accept cost events from apps.

## Hosting on Cloudflare

`deploy/` runs the same Docker image on Cloudflare Containers behind a Worker. A push to `main` deploys it (`.github/workflows/deploy.yml`, needs `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID`). The demo keys are Actions secrets (`STRIPE_DEMO_KEY`, `OPENAI_DEMO_KEY`, `METRONOME_DEMO_KEY`, `STRIPE_DEMO_WEBHOOK_SECRET`); the workflow passes them to the Worker as secrets and the Worker hands them to the container env. Visitors can connect their own sandbox, at most 100 at a time.

To move the demo to another sandbox: run `pricelab seed` against it, update the `STRIPE_DEMO_KEY` secret, and run the deploy workflow.

## More

- [One-page write-up](docs/writeup.md)

## Stack

Rust (axum, tokio, reqwest, rusqlite) for the API, replay and seed. React 19, Vite 8 and TypeScript 7 for the UI. One binary serves both. MIT licensed.
