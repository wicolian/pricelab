---
title: Architecture
description: The crates and packages, where pricing math lives, and how a request flows from an agent or the app to Stripe.
order: 71
section: Run it
---
# Architecture

One Rust binary serves the API, the MCP server and the web app. Pricing math lives in one place, the Rust core; every other surface calls it through the API.

```mermaid
flowchart TB
  subgraph clients["Clients"]
    APP["web app (web/)"]
    CLI["CLI (npm/cli.mjs)"]
    AG["agents over MCP"]
    H["your app + harness (harness/ts)"]
  end
  subgraph bin["pricelab binary (server/app)"]
    GATE["gate: credential, role, scope, flags, rate limit, audit"]
    V1["/v1 API + /api routes"]
    MCP["MCP tools"]
    HOOK["webhooks + digest"]
  end
  CORE["pricelab-core: margin, replay sums, guard, AUDR, ontology"]
  CONN["pricelab-connect: Stripe, Metronome, AI provider readers"]
  DB[("SQLite: workspace, accounts, audit")]
  STRIPE["Stripe sandbox"]
  APP --> GATE
  CLI --> GATE
  AG --> GATE
  H --> GATE
  GATE --> V1
  GATE --> MCP
  V1 --> CORE
  MCP --> CORE
  V1 --> DB
  V1 --> CONN
  CONN --> STRIPE
  V1 --> HOOK
```

## Crates and packages

| folder | name | what |
|---|---|---|
| `server/core` | `pricelab-core` | pure pricing math and types: margin per customer, proposals, replay sums, guard rules, AUDR records, the ontology. No IO, no async runtime |
| `server/connect` | `pricelab-connect` | Stripe, Metronome and AI provider cost readers, each behind a core trait |
| `server/app` | `pricelab` | the binary: HTTP API, gate, database, MCP, webhooks, digest, CLI commands (`serve`, `seed`, `init`, `openapi`) |
| `server/migrations/postgres` | | Postgres migrations for the hosted store |
| `web` | | the React app, a thin client of the API |
| `harness/ts` | `@pricelab/harness` | wraps AI calls, sends AUDR records, asks the guard; fails open |
| `npm/cli.mjs` | `pricelab` | runs the binary, and asks a running pricelab over `/v1` |
| `openapi/v1.json` | | the generated `/v1` contract, checked in, drift-checked in CI |
| `docs/site` | | these docs |
| | `pricelab-pricing` | the pricing engine for any B2B contract <span class="soon">coming</span> |
| | `@pricelab/sdk`, `pricelab` (Python), `@pricelab/embed` | SDKs and embed <span class="soon">coming</span> |

## A request, end to end

1. The gate reads the credential: an api key (`pl_test_...`), a member token (`plm_...`), an MCP token, or the app's session cookie. The workspace comes from the credential, never from a header or a body, so one workspace can never read another.
2. The route's rule says which roles may call it and which key scope it needs. A key is capped by its maker's role. Writes are audited in a hash-chained log.
3. The handler reads the workspace's snapshot of Stripe and its cost records, and asks the core for the answer. Every answer carries `meta`: when Stripe was read, the window, the basis and how much cost is tied to a customer.
4. Anything that changes Stripe goes through propose and confirm: a diff bound to the replay, the drafts and the workspace, a confirmation id that works once, and a second person when four eyes is on.

## Flags

Every new capability ships behind a typed feature flag, off by default, per workspace or global, and every change is in the audit log. The flags `webhooks_out`, `mcp_tools_v2`, `mcp_write`, `approvals`, `digest_decision` and `agent_quote` gate the `/v1` layer.
