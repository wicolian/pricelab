# pricelab

a pricing guard for ai products. it finds the customers who cost more in ai than they pay, replays your real customers under three new pricing models with stripe's own invoice math, and switches the ones you pick without bill shock.

![pricelab margin page](docs/img/margin.png)

## try it

```
cp .env.example .env        # add a stripe sandbox secret key, and an openai key if you have one
docker compose up --build   # http://localhost:8080
docker compose run --rm pricelab seed   # optional: a fictional ai tutoring app, 45 customers, 90 days
```

no keys in a file? leave `STRIPE_SECRET_KEY` empty and paste them in the app with **Connect Stripe**. each browser gets its own workspace, keys stay in server memory, live keys are refused.

no docker: `cargo run --release -- serve` in `server/`, and `pnpm install && pnpm build` in `web/` first (or `pnpm dev` on :5180 with the server on :8080).

## the flow

1. **workspace** imports your products, prices, meters, customers and invoices from stripe
2. **margin** lines up what each customer paid with the ai they burned, by feature and by plan, and flags losses weekly
3. **pricing** drafts seat plus overage, unified credits and pay per output from your unit costs, then an llm tunes and explains them
4. **replay** asks stripe to price every customer, month and model with an invoice preview
5. **switch** creates the prices in stripe, moves customers at renewal with subscription schedules, caps the first new bill with a credit grant, and shows that first bill on a test clock

**under the hood** (top right) shows every stripe, metronome and llm call live, with the reason.

## stripe and metronome, everything it touches

| stripe | used for |
|---|---|
| `POST /v1/invoices/create_preview` | the replay: stripe prices past months under each model |
| billing meters, `meter_events`, `event_summaries` | usage per customer per month; new meters for credits |
| products, prices (licensed, graduated tiers, metered) | the new pricing, plus licensed twins for previews |
| subscriptions, `subscription_schedules` | move customers at renewal, no mid-month change |
| `billing/credit_grants`, `credit_balance_summary`, `credit_balance_transactions` | the first-bill guard rail, and pricelab's own credits |
| `test_helpers/test_clocks` | the seed's 90 days of history, and the first bill after a switch |
| coupons | kept through previews and schedules |
| `checkout/sessions`, `payment_intents` (off session) | credit top-ups (adaptive pricing shows local currency) and auto top-up |
| `billing/alerts` | a usage alert before pricelab credits run out |
| webhooks | `checkout.session.completed`, signature checked |

| metronome | used for |
|---|---|
| `billable-metrics`, `customers`, `ingest` | a cost ledger with token-level ai cost by model and feature |
| `usage/groups` | cost by model read back on the margin page |
| `contract-pricing/products`, `rate-cards` | a rate card for contract deals when you switch |

stripe api version `2026-10-28.endive`, called with plain http from rust so new billing apis are not stuck behind an sdk.

## ai cost

pricelab needs to know what your ai costs. either post cost events from your app:

```
curl -X POST localhost:8080/api/cost-events -H 'content-type: application/json' \
  -d '[{"id":"call_1","customer":"cus_123","feature":"tutorly_tutor_session","model":"gpt-6-luna","input_tokens":900,"output_tokens":300,"cost_micros":4200,"ts":1796000000}]'
```

or set a cost per unit for each meter on the workspace page.

## what it looks like

| replay | switch |
|---|---|
| ![replay](docs/img/replay.png) | ![switch](docs/img/switch.png) |

the run behind these screenshots: 405 stripe invoice previews in 25s. unified credits takes the demo business from 46.6% to 65.2% gross margin with 0 customers losing money, and the switch goes live with a paid first invoice on a test clock.

## running it in public

set `PRICELAB_DEFAULT_READONLY=on` so the server's own workspace is look-only and visitors run things on their own keys. `PRICELAB_SHARED_LLM=on` lets visitors without an llm key use the server's. set `PRICELAB_INGEST_TOKEN` before accepting cost events from apps.

## docs

- [3 minute demo script](docs/demo.md)
- [one page write-up](docs/writeup.md)

## stack

rust (axum, tokio, reqwest, rusqlite) for the api, replay and seed. react 19 + vite 8 + typescript 7 for the ui. one binary serves both. mit licensed.
