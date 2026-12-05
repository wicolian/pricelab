---
title: pricelab docs
description: Find every customer who costs more in AI than they pay, from the terminal, an agent or the API.
order: 10
section: Start
---
# pricelab docs

pricelab reads a company's Stripe account and the AI cost each customer burns, then says who costs more than they pay, drafts new prices, replays the last 90 days under each draft with Stripe's own invoice previews, and switches the customers you pick after a second person confirms.

These docs lead with the API, the MCP tools and the CLI. The pricelab app is a thin client of the same API.

## Start here

| you want to | go to |
|---|---|
| send your first AI cost record and get a first guard answer in five minutes | [Quickstart](quickstart.html) |
| ask pricelab from Claude, ChatGPT or Cursor | [MCP tools](mcp.html) |
| call it from code | [API reference](api.html), [keys, errors and limits](auth.html) |
| run it on your own machine or server | [Self-host](self-host.html) |
| know how it is built | [Architecture](architecture.html) |

## Every sample runs

Each code sample on these pages carries a mark that says where it runs:

- **runs against the live demo**: [pipwick](https://pricelab.kelashik.workers.dev/margin), a made-up AI coding assistant in a Stripe sandbox. Read only. The demo runs the code on `main`, so it answers `/api` routes and the five read MCP tools, not `/v1` yet.
- **runs against a local stack**: your own pricelab on your machine, with your own Stripe sandbox key. Every write sample runs here, never on the demo.
- **runs on your machine, no server**: plain code, such as checking a webhook signature.

A script in the repo runs every sample and fails when one breaks: `node docs/site/run-samples.mjs` runs the demo and offline ones (CI blocks on the offline ones and runs the demo ones without blocking, retried once), and `bash docs/site/scripts/local-stack.sh` starts a throwaway local pricelab and runs the local ones. See [how the samples are checked](self-host.html#check-the-samples).

## What is built and what is coming

| part | state |
|---|---|
| `/v1` API: margin, customers, coverage, ontology, drafts, replays, switches by propose and confirm, webhooks, digest, keys | built, on this branch; not on the live demo yet |
| MCP: five read tools (`pricing_ontology` is the sixth, with AUDR intake) | live on the demo |
| MCP: `customer_margin`, `switch_status` (read) and the write tools | built, each behind a flag |
| CLI against `/v1` | built, from a clone (`node npm/cli.mjs`); the npx form works after the next release |
| AI cost intake: AUDR records, the pre-call guard, the TypeScript harness | built (`/api/audr`, `/api/harness/check`, `harness/ts`) |
| pricing engine contracts (any B2B shape) | <span class="soon">coming</span> with the pricing engine layer, see [Contracts and units](contracts.html) |
| money found and levers | <span class="soon">coming</span>, see [Money found](levers.html) |
| TypeScript and Python SDKs, embed components | <span class="soon">coming</span>, see [SDKs](sdk-typescript.html) and [Embed](embed.html) |
| `pricelab login`, `keys create`, `test-record`, `tail` | <span class="soon">coming</span> in the CLI; the quickstart shows the API call that does the same today |

The marketing site and product tour live in `site/` (landing pages); these docs only link to them.

## More to read

- [How pricelab was built](https://github.com/wicolian/pricelab/blob/main/docs/writeup.md): the writeup.
- [The Stripe App plan](https://github.com/wicolian/pricelab/blob/main/docs/stripe-app.md): margin inside the Stripe dashboard, planned, not built.
