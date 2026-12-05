---
title: Money found
description: One number for the money a company loses on pricing, with the levers under it. Coming with the levers layer.
order: 53
section: Guides
---
# Money found <span class="soon">coming</span>

Money found is one number: what the company loses on pricing each month, with the levers under it, each with its own amount and the next step. It lands with the levers layer of this stack. Until then nothing here runs, so this page has no code samples.

| lever | what it finds |
|---|---|
| margin X-ray | customers who cost more in AI than they pay (built today: `GET /v1/customers?losing=true`, the `losing_customers` tool) |
| ledger check | usage Stripe billed that does not match your own records, and the reverse |
| discounts and trials past term | a discount or trial still running after its end date |
| unpaid still costing | customers with unpaid invoices who still run up AI cost |
| cheaper model | calls a cheaper model would answer as well, by your own rules |

Each lever says how sure it is: `confirmed` (from Stripe's own invoice preview or a paid invoice) or `estimate`. The routes will be `GET /v1/levers` and `GET /v1/levers/{id}`, the MCP tools `money_found` and `levers`, and the CLI `pricelab found` and `pricelab levers`; the webhook `lever.found` tells you when a new one appears.

Today, the margin X-ray is the lever you can use: see the [quickstart](quickstart.html) and the [API reference](api.html#op-customers).
