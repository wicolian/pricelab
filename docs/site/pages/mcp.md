---
title: MCP tools
description: Use pricelab from Claude, ChatGPT, Cursor or any MCP client. The tool list is read from the server code.
order: 30
section: Use it from agents
---
# MCP tools

pricelab is an MCP server. An agent asks it the same questions the app answers: who loses money, what the drafts would have billed, where the AI cost comes from. Read tools are on by default. Write tools need a flag and an api key with the right scope, and a price switch is always two calls: one person proposes, an owner or admin confirms.

## Connect

| where | address | auth |
|---|---|---|
| the public demo | `https://pricelab.kelashik.workers.dev/mcp/demo` | none, read only |
| your own pricelab | `https://your-pricelab/mcp` | `Authorization: Bearer pl_test_...` (an api key) |
| your own pricelab, a client that cannot send headers | `https://your-pricelab/mcp/<token>` | an MCP token from the app (Settings, AI chat) in the path |

In Claude Code:

```sh run=none why="changes your Claude Code settings"
claude mcp add --transport http pricelab-demo https://pricelab.kelashik.workers.dev/mcp/demo
```

In Cursor, `.cursor/mcp.json`:

```json
{ "mcpServers": { "pricelab": { "url": "https://pricelab.kelashik.workers.dev/mcp/demo" } } }
```

Then ask "Which customers cost more in AI than they pay?".

## Tools

This table is made from the server source (`server/app/src/mcp.rs` and `server/app/src/api/v1/mcp_tools.rs`) when the docs build.

{{mcp_tools}}

The live demo runs `main` and shows five of them today; `pricing_ontology` reaches it when the AUDR intake layer merges. A client only sees the tools its workspace's flags and its key's scopes allow; a tool it cannot use is not in its list.

## Ask the demo

List the tools:

```sh run=demo expect="margin_summary"
curl -s https://pricelab.kelashik.workers.dev/mcp/demo \
  -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).result.tools.map(t=>t.name).join("\n")))'
```

Call one. The answer is JSON in a text block, with money as US dollar strings:

```sh run=demo expect="margin_pct"
curl -s https://pricelab.kelashik.workers.dev/mcp/demo \
  -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"losing_customers","arguments":{"limit":3}}}' \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).result.content[0].text))'
```

## Ask your own pricelab

With an api key, the list grows with the flags you turned on (here `mcp_tools_v2`, which adds `customer_margin` and `switch_status`):

```sh run=local expect="customer_margin"
curl -s "$PRICELAB_URL/mcp" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).result.tools.map(t=>t.name).join("\n")))'
```

Turn a flag on as an owner or admin of the workspace: `PUT /api/flags/mcp_tools_v2` with `{"on": true}`. Write tools also need `mcp_write`, and `propose_switch` and `confirm_switch` need `approvals`.

## Write tools, safely

- `propose_switch` returns the exact diff and a confirmation id that works once, for 15 minutes. Nothing changes in Stripe.
- `confirm_switch` runs only that diff, only for a key with `switch:approve` (which only an owner or admin can make), and only if the replay and drafts did not change since. With four eyes on, the confirming key must belong to another person than the proposer.
- The server checks the role and the rule on every call, whatever the client.
