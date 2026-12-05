---
title: Pricing ontology
description: One approved map of the business's pricing words, plans, features, units, what counts as a resolved task, the cost basis and the margin target.
order: 51
section: Guides
---
# Pricing ontology

The ontology is the business map every pricelab answer uses: which Stripe meters are which features, what one unit is, which plans exist, what counts as a resolved task, what goes into cost, and the margin target. pricelab drafts it from Stripe and your cost records; an owner or admin approves it. Until then, answers use the draft and say so.

```mermaid
flowchart LR
  S["Stripe: customers, meters, plans"] --> D["Draft (POST /v1/ontology/drafts)"]
  C["Cost records (AUDR)"] --> D
  D --> A["Approve (owner or admin, in the app)"]
  A --> U["Every answer: margin, replay, guard, MCP"]
```

## Read it

The approved version, else the saved draft, else a preview built now from the last sync:

```sh run=local expect='"features":'
curl -s "$PRICELAB_URL/v1/ontology" -H "authorization: Bearer $PRICELAB_API_KEY" | head -c 500; echo
```

`status` is `approved`, `draft` or `preview`. The answer also has `evidence`: how many Stripe customers and meters, cost records and finished tasks the draft was built from.

The same map, from an agent, with the `pricing_ontology` MCP tool (on your own pricelab; the live demo gets this tool when the AUDR intake layer merges):

```sh run=local expect="preview|draft|approved"
curl -s "$PRICELAB_URL/mcp" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"pricing_ontology","arguments":{}}}' \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const r=JSON.parse(JSON.parse(s).result.content[0].text);console.log(r.business+": "+r.status)})'
```

## The parts

| part | what it says |
|---|---|
| `customer` | who pays: a Stripe customer id, and how cost records name it (`attribution.account_id`) |
| `features` | each Stripe meter, its event name and what one unit is |
| `plans` | the plans and their prices, from Stripe |
| `task`, `outcome` | what one task is and what counts as resolved, for cost per resolved task |
| `cost_basis` | what goes into cost (AI by default) |
| `margin_target` | the margin drafts aim for |
| `version`, `status`, `approved_by`, `approved_at` | which version this is and who approved it |

## Draft and approve

`POST /v1/ontology/drafts` (scope `write`) drafts it again from the last sync and saves it with an id. `POST /v1/ontology/drafts/{id}/approve` approves exactly that draft; only an owner or admin, from the app session, never an api key. A newer draft does not replace the approved one until it is approved.

Contracts and units for any B2B shape (seats, credits, commits, tenants) join the ontology with the pricing engine <span class="soon">coming</span>: see [Contracts and units](contracts.html).
