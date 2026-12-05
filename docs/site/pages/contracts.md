---
title: Contracts and units
description: The pricing engine's contract format for any B2B pricing, units, price shapes, contracts and tenants. Coming with the pricing engine layer.
order: 52
section: Guides
---
# Contracts and units <span class="soon">coming</span>

The pricing engine is the one place pricelab does pricing math. It reads a contract and a customer's usage and gives back the invoices, to the cent, explains the contract in plain words, and says which parts Stripe prices on its own. It lands with the pricing engine layer of this stack; until then nothing on this page runs, so it has no code samples. The full format is in the engine's own doc: [docs/pricing-engine.md on the engine branch](https://github.com/wicolian/pricelab/blob/open/1b-pricing-engine/docs/pricing-engine.md).

## The four layers

A contract is a JSON document built from four layers.

| layer | what it says | examples |
|---|---|---|
| units | what a customer is billed for | `meter` (one raw event), `derived` (1 unit = 15,000 requests, with rounding), `seats` (the count on a day), `active_tenants`, `credits` (a weighted sum of meters) |
| price shapes | what a quantity costs | `flat`, `per_unit`, `package`, `tiered` with `graduated`, `volume` or `stair` |
| charges | a unit and a shape together | an allowance (`included`), a `cap`, one line `per_tenant` |
| contracts | one customer's deal on the list price | a term, discounts, custom rates or tiers, ramps and step-ups, each with a date window |

## Rules the engine keeps

- No floats for money and no clock, network or database reads. Bad input returns an error, never a panic.
- A tier's `up_to` is inclusive; the last tier has none.
- Proration follows Stripe's `proration_behavior` when the contract sets `billing.proration`.
- Golden files hold every fixture's invoices to the cent, and Stripe sandbox runs check the cases Stripe can price.

## How you will use it

`GET /v1/contracts`, `explain_contract` and `draft_contract` (MCP), `pricelab contract add` (CLI), and replays of contract shapes Stripe cannot price, labelled "priced by pricelab, not by Stripe". None of these exist yet.
