# pricelab: pricing that follows the customer's revenue

Make it Count, Usage-Based track. One page.

## The problem

AI products are priced like SaaS but cost like utilities. A flat plan with "unlimited AI" makes money on most customers and loses it on a few heavy ones, and nobody notices until the gross margin report.

- Replit's gross margin swung from 36% to negative 14% in a few months as its agent burned more model cost than its pricing covered ([The Information](https://www.theinformation.com/articles/replits-margins-illustrate-high-costs-coding-agents)). Lovable sat near 35% in the same period.
- [Bessemer, State of AI 2025](https://www.bvp.com/atlas/the-state-of-ai-2025) puts the fastest growing AI apps at about 25% gross margin; [ICONIQ, State of AI 2026](https://www.iconiq.com/growth/reports/state-of-ai-2026) puts AI products at 45% on average, against 70 to 80% for classic SaaS.
- When companies do change pricing, it goes wrong in public: Cursor's switch from 500 flat requests to usage pricing produced a widely shared $7,225 invoice and a public apology ([breakdown](https://www.news.aakashg.com/p/how-to-price-ai-products)).

So founders face two bad options: keep leaking margin, or change pricing blind and shock their best customers.

Stripe's own view ([Why I tried to kill token billing](https://stripe.com/blog/where-pricing-is-headed)) is that token passthrough is a bad customer-facing model, unified credits hide the model mix behind work done, and output pricing (count what the product produces) beats vague outcomes. pricelab turns that argument into numbers for one specific business.

## What pricelab does

1. **Connect.** Paste a Stripe sandbox key (and optionally Metronome and an LLM key). pricelab imports products, prices, meters, customers, subscriptions and 90 days of invoices. Each visitor gets an isolated workspace; keys live only in server memory.
2. **Margin alarm.** It lines up what each customer paid (Stripe invoices) with the AI they burned (cost events from the app, or a cost per unit you enter) and flags who costs more than they pay, by feature and by plan. It re-checks every week.
3. **Three pricing models.** A data-driven draft (unit costs, usage percentiles per plan) of seat plus overage, unified credits and pay per output. An LLM (OpenAI `gpt-6-luna` by default, any OpenAI-compatible API) tunes the numbers inside guard rails and explains each one in plain words.
4. **Replay.** For every real customer, every month and every model, Stripe prices the bill with `POST /v1/invoices/create_preview`. 405 previews in about 25 seconds. Every number on the screen is Stripe's math on real meter usage, including coupons.
5. **Safe switch.** One click creates the products, prices and meters, then moves the chosen subscribers with subscription schedules: they finish the month they paid for, the new price starts at renewal. A one-time credit grant, sized from last month's usage, keeps the first new bill near 1.5x the old one (never below cost plus 15%). A twin of the worst customer runs a month ahead on a test clock with their real usage, so you see the first real invoice before anyone gets it. For the credits model the app then reports credits to the new meter; pricelab shows the snippet.
6. **Guardrails.** Rules the server checks before any write to Stripe, not settings: at most 50% more on the first new bill, never above $2,000 a month, 30 days notice to the first renewal, and nobody with an open dispute or an unpaid invoice is moved. A blocked customer is skipped and logged with its rule, and a manual try at a blocked switch is refused the same way.
7. **Crash test.** Six simulated customers (trial, mid-month upgrade, list price change, scheduled change, coupon, cancel) run three months ahead on two Stripe test clocks. pricelab compares every invoice with what the plan says and flags any that differ. On the sandbox it caught a renewal still billed at the old list price.
8. **Invoices customers can question.** Each customer's next invoice comes from Stripe's invoice preview, with a plain note under every line written by the LLM. A link gives the customer the same page. They ask about a line; the owner answers with a credit (a negative invoice item) before Stripe makes it final, and both pages show the new total.
9. **pricelab follows the revenue too.** Finding the leak is free: unlimited margin checks and replays, on sandboxes with no account, and on live accounts through Continue with Stripe (Stripe Apps OAuth, read only; write access is asked for only at the switch, after a consent screen that lists what it creates). The paid plan is 1% of the account's own Stripe revenue, at least $9 and at most $499 a month: one meter event a month with the paid revenue, and a graduated tiered price in Stripe that applies the floor and the cap. Crash tests add $1 a run on a second meter. The subscription starts with Stripe Checkout and the `invoice.paid` webhook marks the month paid. Enterprise (from $499 a month, Payment Links, contract terms in Metronome) adds Slack finance context: an LLM reads the channels you pick and lists price locks, custom deals and renewal dates, which the switch respects and explanations cite.

**Connect your data.** `npx github:wicolian/pricelab init` reads real AI cost from the providers' own usage APIs (OpenAI and Anthropic admin cost APIs, OpenRouter, the Vercel AI Gateway, a LiteLLM proxy) and ties each dollar to a Stripe customer: a tag on the request first, then a key or project of its own, then Stripe metadata, with shared cost split by metered usage and labelled as an estimate. It is read only by construction (the HTTP client refuses any write), keeps keys out of files and logs, writes a config you can review, backfills 90 days, and points at the untagged AI calls in your code with the fix for each SDK. The Data page shows the coverage: on the demo business 83% of AI cost is matched to a customer and 17% is allocated by usage.

**Pricing context.** A price only makes sense against what the page promises. pricelab reads the public pricing page and up to three competitor pages, extracts the plans (shown, and editable, before they are used), and explains each model against them: "The page sells Business as unlimited AI for every engineer at $1,900 a month, while the heaviest Business account burns about $3,700 of AI a month". Each number must trace to the page, Stripe, the cost data or a competitor page; a sentence that quotes any other number is removed before it is shown. The answer streams in as it is written, with stop and retry, and the demo replays its stored answer the same way.

"Under the hood", a side panel, shows every Stripe, Metronome and LLM call live, with the endpoint, the reason in plain words, the status and the time.

## Results on the demo business

pipwick is a fictional AI coding assistant: 45 software teams across 18 countries on flat Pro and Business plans and a per seat Team plan, with unlimited completions, chat, agent runs and PR reviews. 90 days of real Stripe invoices on test clocks, 4 billing meters, three failed payments. A few power users run coding agents all day: the worst account, a 110 seat Business org, paid $5,700 in 90 days and burned $11,210 of AI.

| | Today | Unified credits |
|---|---|---|
| Gross margin, same 90 days | 47.5% | 79.2% |
| Customers losing money | 7 | 0 |
| Bills that do not change | | 24 of 45 |
| Where the number comes from | Stripe invoices | 405 Stripe invoice previews |

Moving only the 7 loss-makers takes the whole book from 46.6% to 63.7% gross margin. The switch goes live in Stripe: 3 products, 6 prices on a credits meter, 7 subscription schedules, a Metronome rate card for contract deals, and a test clock twin of the worst customer whose first invoice Stripe finalized and paid: $2,266.02 for usage that cost $1,983 in AI and used to bill $899. The AI pricing step varies a little between runs, so these are the numbers from the run in the screenshots.

## How it uses Stripe and Metronome

Stripe: Billing Meters and meter events, meter event summaries, invoice preview, products and prices (licensed, graduated tiered, metered), subscriptions and subscription schedules, coupons, test clocks, billing credit grants, Stripe Apps OAuth, Checkout in setup mode, metered prices with currency options, the Customer Portal, Payment Links, webhooks with signature checks.

Metronome: billable metrics, a cost-ledger customer, usage ingest of token-level cost, usage groups to read cost by model back, products and rate cards for outcome deals.

## Why it is real

The founder's question is not "what should my pricing be" in the abstract. It is "who exactly loses me money, what would each of them have paid, and can I change it without a support fire". pricelab answers with their own customers and Stripe's own invoice math, then makes the change in Stripe with the guard rails a careful finance lead would add by hand.

Built in Rust (axum) and React. One binary, one `docker compose up`. Source available from 0.3.0 (free for sandboxes, evaluation and companies under $100k revenue; live data needs a licence key, checked offline); earlier versions stay MIT.
