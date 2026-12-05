# pricelab user journey

Written 5 Dec 2026, revised the same day for addenda 9 and 10 (any B2B pricing, every money lever) the Codex review of the first version, and the round 2 review (demo headline rule, mapped shapes, 402, package names, aliases, duplicates, names). The ui, embed, sell, landing and docs layers follow this one journey; the pricing engine, levers, tenancy, platform, api+mcp and sdk layers build the contracts it needs. The ui layer copies this file to `docs/journey.md` in the repo. The visual overview is `research/product-map.html`.

Layers are named here, never numbered, so a change in the stack order cannot make this file wrong: audr intake, core, pricing engine, levers, tenancy, platform, api+mcp (with the CLI, webhooks, digest and 402 quotes), sdk, ui, embed, sell, landing, docs. BRIEF.md holds the current order.

Sources: PRDs 00 to 06 in `prd/`; the product as it is on `main` (the code behind the live demo) and on branch `audr-ingest` (PR #48, the audr intake layer, not merged) (`web/src`, `server/src`, `npm/cli.mjs`, README); numbers from the public demo (pipwick, a made-up AI coding assistant in a Stripe sandbox), read through the read-only MCP tools on 5 Dec 2026; the pain points in `research/pm-research.md` (P1 to P45); the vendor checks in `research/competitor-teardown.md`; the levers and their IDs (L1 to L18) in `research/margin-levers.md`.

**How to read the numbers.** "Billed" means invoice totals as Stripe issued them; that is what the margin code uses today (`server/src/margin.rs`). PRD 00 section 3 defines revenue as paid invoice amount net of credits and refunds; until that basis ships, every margin says "billed basis". "Recovered" always uses the paid basis: money paid on Stripe invoices, net of credits and refunds. "Replay" means invoice previews priced by Stripe from past usage, run in pricelab's Stripe sandbox; it is a projection, not money. A replay row tagged `mapped` is a shape Stripe cannot price natively: the pricelab engine (the Rust core) prices it, the row says "priced by pricelab, not by Stripe", and in this stack it can be replayed but not switched (section 2). Numbers marked *illustrative* are examples of what a screen will show, not demo facts. Every demo number names its window: the demo window is the last 90 days, and a demo "month" is that window divided by 3.

**Exists today** means on `main`, the code behind the live demo at `https://pricelab.kelashik.workers.dev`. **On audr intake** means in PR #48 (branch `audr-ingest`): approved for this stack, not merged.

**Commands.** Nothing is published to npm, PyPI or crates.io in this stack. `pricelab <cmd>` in this file means `npx github:wicolian/pricelab <cmd>` today and `npx pricelab <cmd>` after publish. The package names `pricelab` (npm and PyPI), `@pricelab/sdk`, `@pricelab/embed` and the crates `pricelab-sdk` and `pricelab-402` are planned, not claimed: all returned 404 on their registries on 5 Dec 2026 (owner decision Q8).

**Names.** Maya's company is Lumenkite AI (made up). In sections 3 to 9 her customers and numbers are the pipwick demo customers and numbers (Uplander Logistics, $2,217.14), used as stand-ins for her own data so that every builder shows numbers that really exist; on a real workspace each comes from her own Stripe. The enterprise contract in L5 is the anonymised fixture contract (addendum 9); its customer is called "the fixture-contract customer".

> Stripe bills your customers. pricelab finds every dollar you lose on pricing, and gets it back safely.

## 0. First principles: work backwards

**The promise:** find every dollar a company loses on pricing, for any B2B pricing (AI usage, seats, tiers, credits, commits, sales contracts, tenants), and get it back safely. The sharpest first case: a founder never loses money on a customer without knowing, and fixes the price safely.

Work backwards from it. For the promise to be true, seven things must be true:

| # | Must be true | Smallest thing that makes it true | Exists today? |
|---|---|---|---|
| 1 | Revenue per customer is known, on a stated basis | Read-only Stripe access, synced; billed today, net paid later (PRD 00 section 3) | Yes, billed basis: Continue with Stripe, `/api/sync` |
| 2 | The pricing each customer is really on is known: units, shapes, contract terms | The business map (ontology) drafted from Stripe facts, plus contract terms typed once, explained in plain words | Partly: ontology draft and approve on the audr intake layer; units, shapes and contracts in the engine (pricing engine layer) |
| 3 | Cost per customer is known, and how sure it is | One cost number first, then the SDK; every answer carries freshness, coverage and how cost was allocated | Partly: `init` and `data_sources_coverage` (exist); AUDR ingest on audr intake |
| 4 | Every leak is found and sized in dollars, one number per workspace | Detectors, one per lever, adding to "money found" with no dollar counted twice | Margin leak only (`losing_customers`); the rest is the levers layer |
| 5 | She hears about it where she already is | Weekly digest and alerts in Slack and email; answers in Claude, ChatGPT and the terminal | Partly: Slack alert, 5 read-only MCP tools (a sixth, `pricing_ontology`, on audr intake) |
| 6 | A fix is proven before anything changes, and changes safely | What if, then Stripe-priced replay, a per-customer rehearsal, a named approver, server rules that refuse bad moves, a move at renewal, an email per customer | Partly: replay, guardrails, schedules, credit grants, email drafts |
| 7 | She can check that it worked | "Recovered" computed from reconciled paid invoices of the moved cohort | No |

**People do not live in our app.** They live in their code, their agents (Claude, ChatGPT, Cursor, Claude Code), Slack, email and the Stripe Dashboard. So every capability is built in this order, and stops as soon as the person is served:

```mermaid
flowchart LR
  API["1 Public /v1 API, OpenAPI, webhooks"] --> MCP["2 MCP tool: read by default, writes behind a scoped key and a flag"]
  MCP --> SDK["3 SDK and CLI over the same API"]
  SDK --> N["4 Notification: Slack, email"]
  N --> UI["5 UI panel, only if still needed"]
  UI --> EM["6 Embed, only for someone outside the company"]
```

There is one place for every number: the Rust core and engine (core and pricing engine layers). The API, MCP, CLI, SDK, UI and embed only call it. No surface does its own math.

A UI panel earns its place only for one of four reasons, and every panel in section 11 names which one:

- **Sign:** a person approves something that changes money and wants the whole diff in front of them (a switch, a rule turned on, an invoice item, the business map). The same approval can also be given through MCP or the CLI with a scoped key; the panel is for people who want to see it.
- **Drag:** the answer needs a hand on a control and the result moving at once (what if slider).
- **Type once:** a secret, a number or a contract term must go in, and the person has no terminal.
- **Answer a customer:** a reply with a credit, before an invoice is final.

Everything else is an answer: in Claude, in the terminal, in Slack, or in the Stripe Dashboard.

**What we will not build:** a browse-everything dashboard (agent answers), a code page for the SDK (docs and the CLI carry it), a month close page (an email with the file), a billing page of our own (Stripe Checkout and the Customer Portal), and a biller that replaces Stripe (we price, detect and replay on top of it, `pm-research.md` section 4).

## 1. The whole thing on one page

```mermaid
flowchart LR
  subgraph Doors["First touch"]
    A1["Claude or ChatGPT: add the demo address, ask where money leaks"]
    A2["Terminal: npx github:wicolian/pricelab found --demo"]
    A4["Landing page: open the demo"]
    A3["Stripe App: a plan, not in this stack"]
  end
  Doors --> AHA["Aha in under 60 s on the demo: money found, worst customer named"]
  AHA --> OWN["Own data, on its own clock: Stripe consent, sync, one cost number, back to the same client"]
  OWN --> H["Habit: Monday digest, money found and one decision"]
  H --> D["Decide: what if, upgrade, Stripe-priced replay"]
  D --> F["Act: rehearse, approve, switch at renewal, cap, or notify"]
  F --> R["Recovered, from paid invoices, as renewals land"]
  R --> S["Tell a friend: a scoped share"]
  S --> Doors
  OWN -. "invite my dev" .-> DV["Developer: own test workspace, exact cost"]
  DV -. "coverage rises, fewer estimates" .-> H
  F -. "email with own numbers" .-> E["End customer: own usage, invoice, a question"]
  E -. "fewer disputes" .-> R
```

The app has four nav destinations (Connect, See, Decide, Act), and most answers never need the app: section 11 and `product-map.html`.

Four people, one loop. The founder owns the loop. The finance lead keeps it honest and owns the contracts. The developer makes cost exact. The end customer makes it fair.

The numbers below are from the public demo (pipwick, made up), read on 5 Dec 2026, so every builder shows the same numbers:

| Fact (pipwick demo, last 90 days, billed basis) | Value |
|---|---|
| Customers | 45 |
| Billed | $58,152 (about $19,384 a month) |
| AI cost | $30,535.89 |
| Gross margin | 47.5% |
| Customers losing money | 7 |
| Margin below zero (L1 loss) | $2,217.14 a month; rule and formula: section 2, "The demo headline" |
| Target margin (demo setting) | 67%, the default (`GET /api/target-margin`) |
| Worst customer | Uplander Logistics, Business plan: billed $5,700, AI cost $11,203.49, margin -96.6%, costliest feature agent runs |
| Worst plan | pipwick Pro: 22 customers, margin -13.5% |
| Replay (5 Dec) | 405 Stripe-priced previews from past usage. Unified credits: margin 79%, 0 customers losing money, 20 pay more, 25 the same |
| Cost coverage (30 days) | 51.5% matched exactly, 34.3% by name, 14.2% split by usage |
| Money found on the demo | $2,217.14 a month, all L1 loss (section 2, "The demo headline"). On the demo only the margin lever can show dollars: the demo data cannot feed the other four, so they show "coming" with "no data for this lever yet", never a dollar figure |
| pricelab Growth fee at this revenue | 1% of $19,384 = $193.84 a month (floor $9, cap $999 as decided; the code caps at $499 today, Q9) |

## 2. Money found: one number, levers under it

The See job opens on one number per workspace: **"pricelab found $X a month. $Y recovered so far."** (definition is in `margin-levers.md` section 2). Under it sit the levers, in four groups. Each lever has the same four parts:

1. **Detector:** finds it, in dollars a month, from Stripe, the business map and cost records.
2. **Explanation:** plain words with that customer's own numbers.
3. **Safe action:** draft, then replay, then switch at renewal, cap, or notify a person; never a silent change. Nothing writes to Stripe without a named approver.
4. **Where it lands:** Decide (a draft and a replay) or Act (a switch, a rule, an invoice item for approval, a message).

| Group | Meaning | Levers (`margin-levers.md` IDs) |
|---|---|---|
| Revenue leaks | Money earned but not billed or not collected | L4 usage not billed, L5 discount past its term, L6 missed ramp or renewal uplift, L7 overage never charged, L8 commit or minimum not invoiced, L9 credit breakage handled wrong, L10 unpaid customers still burning cost, L11 trials and coupons that never ended |
| Margin leaks | Customers who cost more than they pay | L1 below target margin, L2 plan under cost after a model price change, L3 heavy feature bundled free |
| Cost savings | Lower the cost side | L12 cheaper model for losing customers, L13 caching and batching, L14 provider price change, L15 no per-customer cap |
| Pricing upside | Charge better | L16 tier edges, L17 volume discount deeper than needed, L18 value metric that does not track cost |

**L1 has two lines, and only one is added to money found.**

- **L1 loss (below zero):** for each customer whose AI cost is higher than what they were billed in the window: cost minus billed. A month is each customer's window total divided by 3, rounded down to the cent, then summed (`server/src/margin.rs:231` on `main`, returned as `leak_per_month`). This is money lost, so it counts in money found.
- **L1 short of target:** for each customer below the workspace target margin t: cost minus (1 - t) x billed, the dollars that would bring that customer to target. It is shown under L1 as its own line ("to reach your 67% target") and is **not** added to money found, because part of it is margin the customer already makes, not money lost. `margin-levers.md` L1 names this line as the detector's dollars; this file counts only the loss line in the headline (sent to the research worker in `fleet/FINDINGS.md`).

**The demo headline.** This is the one place for this number; every surface that repeats it cites this paragraph. pipwick demo, last 90 days, billed basis, read 5 Dec 2026 through `losing_customers` and `margin_summary`: 7 customers lose money, $6,651.48 in 90 days (Uplander Logistics $5,503.49, Yarrow Labs $289.45, Bluefin Studio $283.67, Pebble Labs $282.93, Fernhill Software $119.85, Mosswood Cloud $116.97, Yewbridge Logistics $55.12). Each divided by 3 and rounded down, then summed: **$2,217.14 a month**, the `leak_per_month` the demo returns (the total divided by 3 without per-customer rounding is $2,217.16). Money found on the demo = $2,217.14 a month, all L1 loss. Short of target at the demo's 67%: $5,149.97 a month over 26 customers, computed by hand from `/api/analysis` on 5 Dec (cost minus 0.33 x billed per customer below 67%, total divided by 3). The levers layer reproduces both as golden tests; the second stays a sub-line.

**Top 5 built in this stack (levers layer), as ranked in `margin-levers.md` section 1:**

| Rank | Lever | Detector (needs) | Explanation, in the customer's numbers | Safe action, and where it lands | Flag |
|---|---|---|---|---|---|
| 1 | L1 Customers below target margin | Margin per customer-month: the loss line (counted in money found) and the short-of-target line (shown, not counted), as defined above | "Uplander Logistics: billed $5,700, AI cost $11,203.49 in 90 days, margin -96.6%, mostly agent runs." | Draft, what if, replay, rehearse, switch at renewal (Decide, Act); or Keep on purpose | `lever_margin` |
| 2 | L4 + L7 Usage recorded but not billed, overage never charged | Like-for-like join of AUDR or cost-event units, Stripe meter event summaries and invoice line quantities (same unit, customer, meter, day, aggregation) | *Illustrative:* "Meter agent_runs, one Business customer, 1 to 30 Nov: your records 18,400 runs, Stripe meter 16,950. Gap 1,450 runs, about $87 at your price, not billed." | Notify the developer before the invoice is final; for a closed month, draft an invoice item for approval (Act, Invoices) | `ledger_check` |
| 3 | L5 + L11 Discounts, coupons and trials past their term | Subscription discounts, coupon duration, `trial_end`, plus contract terms from the business map; exact dollars from an invoice preview without the discount | *Illustrative, the anonymised fixture contract:* "Initial term ended 1 Oct. Still billed $0.81 a unit (10% off); the contract says list $0.90 after. 2,140 units in Nov: $192.60 not billed." | Remove at next renewal, with the customer email drafted; replay the next invoice first (Decide, Act) | `lever_discounts` |
| 4 | L10 Unpaid customers still burning AI cost | Stripe `past_due` and `unpaid` subscriptions joined with cost after the due date | *Illustrative:* "Brightline is 23 days past due on $1,200 and used $340 of AI since." | A harness cap in log-only, then a request and an approval; a notice to the owner (Act, Rules) | `lever_unpaid` |
| 5 | L12 Cheaper model for losing customers | Cost per run of the same feature on model A vs model B, from the workspace's own AUDR records (no price table needed) | *Illustrative:* "Routing Uplander's summaries to the smaller model you already use for Team would have saved $812 last month (estimate)." | A harness downgrade rule in log-only, then a request and an approval (Act, Rules) | `lever_model_savings` |

Next, not in this stack: contract levers L6 and L8 (they need the engine's contract layer first), tier edges L16 and discount depth L17 (they need replay on tiered shapes), caching L13 (needs token detail most teams do not send).

**Rules for the number** (from `margin-levers.md` section 2, plus the labels this journey needs):

- A dollar is counted by one lever only, per customer and billing month. Order: revenue leaks, then margin leaks on the corrected revenue, then cost savings on the remaining cost, then upside. An expired discount that also makes a customer lose money counts in L5 first; L1 counts only what is left.
- Upside counts only replay-proven deltas, and never on a customer-month that already has a margin finding.
- "Found" is the detector's estimate; "recovered" is money paid on Stripe invoices (net of credits and refunds) after the action, or the cost drop in AUDR records. Recovered never exceeds found.
- Every finding is labelled `confirmed` (exact records and Stripe objects) or `estimate` (allocated cost, partial sync, a model), and the headline shows the split: on the demo, "$2,217 found a month, all estimate, because 14.2% of cost is split by usage" (the number: "The demo headline" above; the split: decision Q3).
- A lever whose flag is off, or whose data is missing, says "not checked" and why, with the step that fixes it. It never shows $0 as if it had looked.
- **On the live demo only L1 shows dollars.** The pipwick demo data cannot feed L4 + L7, L5 + L11, L10 or L12, so on the demo those four show "coming" and "no data for this lever yet", never a made-up dollar figure. The *illustrative* examples in the table above are copy for real workspaces, never demo output.
- The number comes from one route (`GET /v1/levers`; the levers layer builds the detectors, the api+mcp layer registers the `/v1/levers/...` routes with `/api/levers/...` aliases, the names `margin-levers.md` uses) and is the same in MCP, CLI, digest, UI and on the landing page.

**Any pricing shape.** Contracts and custom units appear in two places:

- **Connect, business map:** the draft comes from Stripe facts (products, prices, tiers, meters, coupons, schedules). The person adds what Stripe does not hold, once: a derived unit ("1 unit = 15,000 API requests"), a contract rate and its term ("$0.81 a unit for the initial term, list $0.90 after"), included units that are not a minimum, a ramp, an account with its embedded tenants. The engine's `explain()` turns each contract back into plain words with the customer's numbers, and an approver signs the map.
- **Decide, replay any shape:** replay uses Stripe's own invoice preview where Stripe has a native shape. Where it has none (a ratio-derived unit, a discount that ends with the term), the pricelab engine prices the row (`priced_by: engine` in the engine crate), the row is tagged `mapped`, says "priced by pricelab, not by Stripe" and shows the mapping (for example "units computed by pricelab, sent as quantity on a per-unit price"). Totals keep Stripe-priced and engine-priced rows apart, so nobody mistakes engine math for a Stripe preview.
- **Switch for a mapped shape is blocked in this stack.** After such a switch, someone must compute the derived quantity every period and push it to Stripe before each invoice is final. If that push is late or fails, pricelab causes the L4 leak it sells against, and pricelab sits on the billing path, which breaks "billing never moves". So a mapped row shows status Blocked with the reason "needs the recurring quantity push, not in this stack"; the rest of the cohort can still switch, and the server refuses a mapped row on every surface (`mapped_shape_needs_push`). The push (owner layer, schedule, idempotency, a ledger check on its own output, an alert before invoice finalization, blocked and pending states) is owner decision Q7.

## 3. Personas

| Persona | Who | Lives in | The job | In their words (pm-research) | Done when |
|---|---|---|---|---|---|
| **Maya, founder** | CEO of an AI app or a B2B SaaS, 50 to 5,000 paying customers, on Stripe Billing: flat, seat, usage, tiers, a few sales contracts. Not a developer. | Claude or ChatGPT, Slack, the Stripe Dashboard, email | Find where pricing loses her money, and fix it without scaring the good customers. | "by March our 10 heaviest users cost more API than our whole revenue from the bottom 60" (P8). "Customer A is printing money at 60% margin, Customer B is bleeding cash at -15%, both on the same plan." (P2). "Not touching the model this week because I've already changed it too many times in 72 hours." (P32) | Money found is one number, each leak names the customer and the dollars, and one safe next step is offered. |
| **Rosa, finance lead** | Fractional CFO for three startups, or the first finance hire. Owns the contracts sales signed. | Email, spreadsheets, Claude for board prep, Slack | Know real margin by plan and customer, say how sure it is, catch billing errors and expired terms, own approvals. | "zero visibility into which enterprise customers are actually profitable after inference costs" (P1). "31 customers, $6,200 in refunds and one enterprise account that now wants a monthly usage export to cross verify" (P34). 45.9% run pricing and profitability as separate disciplines (P3, vendor survey). | Margin by plan with basis, coverage, ledger and discount checks and definitions version, in her inbox at month close. |
| **Theo, developer** | Backend engineer at Maya's company. Owns the AI calls and the meter pushes. | The terminal, his coding agent (Claude Code, Cursor, Codex), the repo, Slack | Tag every AI call with the customer, with no proxy, no latency, and a clean security review. | "the founder tried stripe metered billing first. spent a full week on webhook logic and gave up." (P41). "pricing changes ripple through the entire system" (P27). | First record in his own test workspace in under 2 minutes, 90% of cost tied to a customer within a day, one page listing every field sent. |
| **Jun, end customer** | Engineering manager at Uplander Logistics, a customer of Maya's app. Signs off the monthly invoice. | Maya's app, his email | Understand the bill, and not get a surprise. | "a staggering shift from a 'predictable subscription' to a 'stressful meter-based' service" (P38). "customers can't easily predict their own usage" (P40). "any increase feels like a betrayal" (P26). | Sees own usage, the reason for a change in his own numbers, and can question a line before it is final. |

Two lessons from the research shape every journey below: lead with the leak, not the chart (P2, P8); and every price change needs the customer's view, because Cursor, Replit and Copilot lost trust on surprise bills (P23, P24, P38).

## 4. Out of the box moments, judged

Two tests. **Pays for:** would a company pay pricelab for this? Only quantified losses, Stripe-priced replay, customer-specific rehearsal, a controlled switch and measured recovery pass it. **Adoption or trust:** it does not earn the fee, but it gets pricelab used or believed.

| # | Moment | Verdict | Test | Why |
|---|---|---|---|---|
| M1 | **Aha in the agent or the terminal.** On the demo, "where does pipwick lose money?" in Claude, or `npx github:wicolian/pricelab found --demo`, answers in under 60 seconds: money found, the worst customer with billed, cost, margin and feature, every number labelled demo and billed basis. | **Keep, the first touch** | Adoption | The answer arrives where she already is. Today the demo MCP returns the saved analysis. The timed CLI path is api+mcp layer work: today the launcher downloads the server binary first and has no `found` command, so `found --demo` must call the hosted demo API and download nothing. |
| M2 | **Money found, with levers under it.** One number per workspace, found and recovered, with each lever's dollars, explanation and next step (section 2). | **Keep, new** | Pays for | It turns "a margin dashboard" into "here is the money, here is how to get it back". |
| M3 | **What if slider.** Drag a price on the losing cohort; losers, margin and who pays more move. Each drag calls a debounced server estimate (`POST /v1/whatif`, engine math, the same answer as MCP and CLI), labelled estimate. A separate "Run on Stripe" starts the real replay. | **Keep, reshaped** | Pays for, with the replay | It answers "who gets hurt before I touch the price" (P32). No math runs in the browser; a live Stripe preview per drag would hit rate limits. |
| M4 | **Weekly digest with one decision.** Slack or email: money found, the trend, one button for the biggest lever's cohort. "pricelab found $2,217 a month, 4 weeks running. 7 customers lose money; biggest Uplander (Business). [See what would fix the 7]" (the number: section 2, "The demo headline"; "4 weeks running" is *illustrative*). Or "Nothing new this week." | **Keep** | Adoption | It is the habit. Today the Slack alert sends on elapsed time, checked every 6 hours, and skips the public demo; a Monday schedule and email are planned (api+mcp layer, test destinations only in this stack). |
| M5 | **Fair price view for the end customer.** An embed in Maya's app shows Jun his own usage against what his plan includes, and after an approved change, why his price moves, in his own numbers. Usage against included, never a balance draining to zero. | **Keep** | Trust | Fear of backlash is why price changes never happen (P23, P24, P26, P38). "people hated watching a number go down" (P25). |
| M6 | **Per-customer rehearsal (new).** Before approval, open any moving customer: the email with their numbers, the first new bill as a Stripe preview or a sandbox test-clock bill, and the screen they will see. Each amount says "preview", "test clock" or "not available". | **Keep, new** | Pays for | No vendor in the teardown drafts customer emails (0 of 15). Today's switch makes one test-clock bill for the worst eligible customer after it writes schedules; the crash test uses simulated customers. Rehearsal before approval, for any customer, is new (api+mcp layer API, sandbox only). |
| M7 | **Kept on purpose.** Mark a loser "keep" with a reason (design partner, logo). It joins the Never touch list (PRD 02 A7: rules always allow it), the digest stops nagging and shows the cost of all kept customers: "2 kept customers cost $410 this month" (*illustrative*). | **Keep, new** | Trust | Some founders keep losers on purpose (P21). A guilt list becomes a budget she chose. A kept customer is never offered a cap or a downgrade. |
| M8 | **Recovered, from paid invoices.** As each moved customer renews, pricelab reads their paid invoices and events. *Illustrative:* "Moved cohort, 30 days in: 12 of 38 renewed, 26 waiting for renewal. Recovered from paid invoices: $740. Projected for all 38 from the 5 Dec replay: +$2,310 a month. Disputes: 0 of 12. Downgrades: 1." With a share preview that shows percentages only. | **Keep, new** | Pays for | Measured recovery is the proof the fee is worth it. Partial periods and pending renewals are shown, never hidden. |
| M9 | **Fee next to what we found.** The fee email: "$193.84 this month. Found: $2,217 a month. Recovered so far: $740 (*illustrative*)." Found is the demo headline (section 2). | **Keep** | Trust | A 1% fee is easy to keep when the email explains it. |
| M10 | **Coverage drop after a deploy.** To Theo: "Coverage fell from 93% to 81% after Tuesday's deploy. 3 calls in summarize.ts lost the customer tag." | **Keep, new** | Adoption | Margin is only worth paying for if it stays exact. It needs no screen. |
| M11 | **Two sided hand-off.** The developer invite is a single-use link. When Theo's first production record lands, Maya gets: "Theo's first record: Uplander, $0.41, 3 seconds ago." | **Keep, small** | Adoption | It closes the loop between two people who never sit together, and avoids the week of webhook work in P41. |
| M12 | **Ledger check before the invoice is final (L4 + L7).** pricelab compares AUDR records, Stripe meter summaries and invoice lines like for like (unit, customer, meter, day, aggregation) and reports the gap and, separately, its likely invoice impact. Stripe returns meter event summaries per customer and window (daily, or hourly when a day is too coarse), never single events, so pricelab cannot see event ids on Stripe's side. A duplicate push is confirmed only from the customer's own push log: each push carries the Stripe meter event `identifier` (sent through the SDK or an AUDR field), and the same identifier pushed twice is a confirmed duplicate. With no push log, a summary above the records is "likely duplicate, not confirmed". | **Keep, new** | Pays for | Double pushes and missed usage are real and costly (P33, P34, P36). No vendor in the teardown flags usage vs billed gaps (0 of 15). |
| M13 | **Discount past its term (L5).** *Illustrative, the fixture contract:* "The fixture-contract customer's initial term ended 1 Oct; the coupon has no end date, so it is still $0.81 a unit, list is $0.90." With the removal at next renewal drafted, previewed and the email ready. | **Keep, new** | Pays for | Sales-signed discounts outlive their term; 42% of SaaS companies bill at least one subscription off the contracted rate (Cledara via Lago, second hand, `margin-levers.md`). |
| C1 | Live Stripe preview on every slider tick | **Cut** | | Rate limits and cost. Server estimate plus one replay feels the same. |
| C2 | Benchmarks ("teams like yours charge $0.99 per resolved task") | **Cut for now** | | Needs 10 or more opted-in companies per cell (PRD 06, section 7). |
| C3 | AI picks a price and applies it | **Cut** | | Every price change needs a named human approver (PRD 00, V3). The server enforces it on every surface. |
| C4 | pricelab sends the price change emails | **Cut** | | pricelab drafts; the founder sends. |
| C5 | A chatbot inside the app | **Cut** | | MCP puts answers in the chat she already uses. |
| C6 | An MCP tool that moves money with no human | **Cut** | | MCP can propose a switch and an owner or admin can confirm it with a scoped key; the server checks the role, the four-eyes rule and the exact diff. No tool moves money on its own. |
| C7 | Streaks, badges, tours | **Cut** | | The first answer teaches the product (PRD 05 non-goal). |
| C8 | Outcome ("per task") pricing in this stack's drafts | **Cut for now** | | PRD 00 puts outcome billing on Scale; PRD 03 O3 locks it until an approved outcome definition exists; PRD 04 B1 to B3 need enough confirmed outcomes. Later, with those prerequisites. |

Pays for: M2, M3 with the replay, M6, M8, M12, M13. Adoption or trust: M1, M4, M5, M7, M9, M10, M11.

## 5. Founder journey (Maya)

```mermaid
flowchart TD
  F1["F1 Demo aha in Claude or the terminal, under 60 s"] --> F2["F2 Own data: Stripe consent, read only"]
  F2 --> F3["F3 Sync: progress, a first answer only where supported"]
  F3 --> F4["F4 One AI cost number, and terms Stripe lacks"]
  F4 --> F5["F5 Money found on own data, levers, worst customer"]
  F5 --> F5a["Invite my dev"]
  F5 --> F5b["Keep on purpose"]
  F5 --> F6["F6 Habit: Monday digest, one decision"]
  F6 --> F7["F7 Decide: drafts, what if estimate"]
  F7 --> F8["F8 Run on Stripe: upgrade to Growth if live and on Free"]
  F8 --> F9["F9 Replay: Stripe-priced previews"]
  F9 --> F10["F10 Rehearse per customer, sandbox"]
  F10 --> F11["F11 Request and approve the switch"]
  F11 --> F12["F12 Recovered, as renewals land"]
  F12 --> F13["F13 Share a scoped result"]
  F13 --> F1
```

| Step | Surface | What she sees | What she does | The one number | Time | Dead end it avoids | Next action |
|---|---|---|---|---|---|---|---|
| F1 Demo aha | **Claude or ChatGPT** with the demo address `https://pricelab.kelashik.workers.dev/mcp/demo` (works today), or `npx github:wicolian/pricelab found --demo` (api+mcp layer, planned; calls the hosted demo API, downloads nothing) | "pipwick demo, last 90 days, billed basis: pricelab found $2,217.14 a month, all from customers who cost more than they are billed (section 2, "The demo headline"). 7 of 45 cost more in AI than they are billed. Worst: Uplander Logistics, Business, billed $5,700, AI cost $11,203.49, mostly agent runs." Ends with "Try it on your own Stripe". | Asks "where does pipwick lose money?" | $2,217 a month (demo, labelled) | under 60 s from a fresh client, timed by the api+mcp layer | A sign-up form, a questionnaire, a sales call. | Connect my Stripe |
| F2 Consent | `pricelab login`, the MCP connector sign-in (`mcp_oauth`, the api+mcp layer on the tenancy and platform layers), or the web sign-in | Stripe's own install screen: read only (customers, subscriptions, invoices, products, prices, meters, coupons, credit grants, disputes). | Installs. | 0 write permissions | 1 min | Pasting a secret key; a week of webhook code (P41). Cancelled: "Nothing was read. [Try again] [Back to the demo]". | Back to the client she started in |
| F3 Sync | Same client; progress also at `GET /v1/onboarding` | "Reading invoices: 2,931 of about 4,800 (as of 14:02)." A partial answer only where it holds: "For customers with usage on comparable meters in the same months: Uplander used the most per dollar billed. This is usage, not cost, and not all invoices are read yet." Customers with no comparable meter or no billed revenue get no rank: "add cost or send records from your app". | Waits, or goes on with F4. | Invoices read | Own clock: minutes, longer at 5,000 customers (PRD 05 N1). She is told when it is done, in the same client and by email. | A spinner; a fake 100% margin; a "worst customer" named from half the data. | Add AI cost |
| F4 Cost and terms | CLI prompt, MCP answer with a link to one field, or the one-field page (UI, type once) | "What did AI cost you last month? Or connect a read-only cost key: OpenAI, Anthropic, OpenRouter." Split by usage and labelled "estimate, allocated". Then: "2 subscriptions have a coupon with no end date. Do these follow a contract term? [Add the term]" | Types $18,400; adds the fixture-contract customer's term end and list price. | Last month's AI cost | 1 min, plus 1 min a contract | "Install our SDK first." A contract nobody remembers. | Show money found |
| F5 Aha on own data | Claude, terminal, the See screen | Found and recovered, the confirmed and estimate split, then each lever with dollars and its customers, and "not checked" levers with the reason. The worst margin customer as an X-ray: billed, cost, margin, costliest feature, each with period, basis, freshness, coverage and "estimate" where cost was allocated. Three next steps. | Reads it. | Money found a month | 30 s once F3 and F4 are done | A dashboard with charts and no answer. | Fix the biggest lever, Keep on purpose, Invite my dev |
| F6 Habit | Slack or email (api+mcp layer, behind `digest_decision`; Monday schedule planned), on Free too | "pricelab found $2,217 a month (section 2, "The demo headline"), 4 weeks running (*illustrative*). $0 recovered so far. 7 customers lose money; biggest Uplander (Business). Discounts: 1 past its term, $193 a month (*illustrative*). [See what would fix the 7]". Or "Nothing new this week." | Taps the button, or nothing. | Found this week | 20 s a week | Opening a dashboard to find nothing. | Opens F7 with that lever's cohort selected |
| F7 Decide | Claude (`pricing_models`, `what_if` when its flag is on), `pricelab whatif`, or the What if slider | The three drafted models for the cohort (outcome pricing is later work, C8), then the slider: losers 7 to 0, margin, pay more / same / less, each labelled "estimate, not Stripe yet". | Drags Pro to a credits model. | Customers losing money: 7 to 0 (estimate) | 2 min | Guessing in a spreadsheet; a blanket 20% rise. | Run on Stripe |
| F8 Pay pricelab | Upgrade sheet (sell layer), or the same text in the CLI and the MCP answer | Only on a live workspace on Free (decision Q4): "Stripe replay on live data is on Growth: $193.84 a month at your Stripe revenue (1%, never under $9 or over $999). Free keeps money found, what if and the digest." Stripe Checkout. | Starts Growth. | $193.84 a month next to $2,217 found | 1 min | Math on a pricing page. Cancelled or declined: back to the same draft, "Replay not started", nothing lost. | Replay starts on the same draft |
| F9 Replay | Decide, Replay tab; `pricelab replay`; MCP `run_replay` (write, flagged) and `replay_results` (read) | "405 Stripe-priced previews from Sep to Nov usage, run 5 Dec 14:10." Per customer: today, new, change, margin now and new, a `mapped` tag where Stripe has no native shape ("priced by pricelab, not by Stripe"), status Ready or Blocked with the rule named. Mapped rows are Blocked for Switch in this stack: "needs the recurring quantity push" (section 2). | Ticks who moves. | New margin: 79% (projected) | 15 s to run, 3 min to read | Trusting pricelab's own math; a contract shape quietly ignored. | Rehearse |
| F10 Rehearse | Act, Switch, Rehearse (UI: seen before signing); `pricelab rehearse cus_...` | One customer at a time: the email with their numbers, the first new bill as a Stripe preview or a sandbox test-clock bill, the screen Jun will see. Old customers keep their price until renewal (P28). A separate opt-in: "Run a crash test ($1, simulated customers)". | Opens Uplander and two small ones. Edits one email line. | Uplander's first new bill, capped at +50% with a credit (preview) | 3 min | Learning from an angry customer what it looked like (P23, P24). | Request approval |
| F11 Approve | Act, Switch, Approve (UI, sign); or MCP `propose_switch` then `confirm_switch`; or `pricelab switch request`. The approver gets Slack and email. | "Move 38 customers, each at renewal, 5 Jan to 3 Feb. Bound to replay rp_5Dec, policy v3, business map v8, live mode, this cohort. Creates in Stripe: 1 meter, 2 prices, 38 schedules, 6 credit grants. 38 email drafts (you send them). Expires in 72 h." With only read consent, a step asks for write consent and returns here. | Approves. With two or more owners or admins, a second one confirms. | Projected change in billed revenue: +$2,310 a month (*illustrative*) | 1 min | A raw Stripe edit; a mid-month change; months of engineering (P27). | Send the emails |
| F12 Recovered | Email and digest; a banner on See | M8: recovered from paid invoices for those who renewed, pending renewals named, projection kept apart, disputes and downgrades counted. | Reads it. | Recovered so far | 30 s | A change nobody measured; a projection sold as a result. | Share, or take the next lever |
| F13 Tell a friend | Share preview from the result | A preview of exactly what will be shared (*illustrative*): "Found 16% of our customers cost more than they were billed. 12 renewed on the new price, 0 disputes." Percentages only; no names or amounts unless she turns them on. Link to the demo address. | Shares it, or sends the demo address to a founder friend. | Share of customers fixed | 30 s | A screenshot with customer names. | The friend lands on F1 |

## 6. Finance lead journey (Rosa)

```mermaid
flowchart TD
  R1["R1 Invite email, role finance"] --> R2["R2 In Claude: margin by plan, basis and definitions"]
  R2 --> R3["R3 How sure: coverage, ledger check, discounts"]
  R3 --> R4["R4 Business map: units and contracts, request approval"]
  R4 --> R5["R5 Habit: month close email with the file"]
  R5 --> R6["R6 Requests a switch or an invoice item"]
  R6 --> R7["R7 Fee email: fee next to money found"]
  R7 --> R8["R8 Adds her next client company"]
  R8 --> R1
```

| Step | Surface | What she sees | What she does | The one number | Time | Dead end it avoids | Next action |
|---|---|---|---|---|---|---|---|
| R1 First touch | Email invite (single use, 7 days) | "Maya invited you to Lumenkite AI on pricelab, as finance." Two buttons: Add pricelab to Claude or ChatGPT, Open in the browser. | Accepts, adds it to Claude. | none | 1 min | A second org for the same Stripe account (PRD 05, N6). Expired: "Ask Maya for a new invite" with a button that sends her the request. | Ask a question |
| R2 Aha | Claude or ChatGPT (`margin_summary`, `pricing_ontology`, `money_found` when flagged) | "Last 90 days, billed basis: Pro -13.5%, Business 43.4%, Team 61.8%. Definitions version 7, approved 2 Dec by Maya (*illustrative*). Found $2,217 a month (section 2, "The demo headline")." | Asks about the worst plan. | Pro margin -13.5% | 1 min | A blended margin that hides the losing plan. | How sure is this? |
| R3 How sure | Claude (`data_sources_coverage`, `ledger_gaps`); fixes in See, Ledger tab | "51.5% of AI cost matched exactly, 34.3% by name, 14.2% split by usage. Ledger (*illustrative*): 3 of 4 meters match your records day by day; agent_runs differs on 3 Nov for 9 customers (Stripe's daily summary higher by 412 events, invoice impact about $96, estimate). Duplicates confirmed: 0, because no push log with meter event identifiers was sent for that meter. Discounts: 1 past its contract term." | Confirms name matches; sends the agent_runs gap to Theo before invoices finalize; opens the discount lever. | 51.5% matched exactly | 3 min | Presenting a soft number as hard; refunds after the fact (P34, P36). | Fix the business map |
| R4 Business map | Connect, Setup, Business map (UI, sign) | "We drafted this from Stripe and 14 days of usage. 6 things to check." Rows for units, shapes, contracts and tenants, each with `explain()` in plain words, Revert and Edit. | Fixes 2, adds a contract term, requests approval (finance cannot approve; an owner or admin does). | 6 things to check | 3 min | Numbers that changed and nobody knows why. Pending and rejected states in 12.2. | Version 8 once approved |
| R5 Habit | Email on the first working day (`month_close`, the api+mcp layer); also `pricelab export --month 2026-11` | *Illustrative:* "November closed. Gross margin 52.1% (billed basis). Definitions version 8. Ledger: 1 gap open. Discounts: clean. What changed: 2 plans, 1 rule." CSV attached, for the workspace only, sent only to members with finance, admin or owner role. | Drops it in the board deck. | Gross margin for the month, with version | 5 min a month | Rebuilding the same spreadsheet. A customer asking for "a monthly usage export to cross verify" (P34) gets a separate per-customer export (`POST /v1/exports` scoped to one customer, approved by finance, delivery and access logged), never the workspace file. | Request a fix when a lever stays open |
| R6 Request | `pricelab switch request`, or an invoice item request for L4 and L7; the approver gets Slack and email | "Requested by Rosa (finance)." Four-eyes: the approver cannot be the requester when there are two or more owners or admins. | Requests. Maya approves (F11). | Projected change | 2 min | One person moving prices alone. | Watch the request status |
| R7 Pay | Monthly fee email (sell layer) | M9. | Checks it against the Stripe invoice. | pricelab fee | 1 min | A vendor fee nobody can explain. | Open in Stripe |
| R8 Tell a friend | Org switcher; `pricelab orgs` | Each company she belongs to, with its own money found, read from that org only. "Add a company" sends a Continue with Stripe link to that client's founder. | Sends it to her next client. | Each client's money found | 1 min | A new tool per client. | The client's founder lands on F2 |

## 7. Developer journey (Theo)

The docs quickstart (docs layer) follows these steps exactly, in this order, with the same words. Read examples run against the public demo. Every write, validation and first-record step runs against the reader's own test workspace, never the demo.

```mermaid
flowchart TD
  D1["D1 Invite link, single use"] --> D2["D2 Accept, then pricelab login"]
  D2 --> D3["D3 Scoped test key, shown once, into env"]
  D3 --> D4["D4 Install the SDK, wrap the client, tag the customer"]
  D4 --> D5["D5 pricelab test-record: verdict in the terminal"]
  D5 --> D6["D6 First production record. Maya is told"]
  D6 --> D7["D7 Coverage within a day, untagged calls listed"]
  D7 --> D8["D8 Habit: coverage and ledger alerts"]
  D8 --> D4
  D7 --> D9["D9 Security page ends the review"]
  D9 --> D10["D10 Tells a friend: the repo, the agent prompt"]
```

| Step | Surface | What he sees | What he does | The one number | Time | Dead end it avoids | Next action |
|---|---|---|---|---|---|---|---|
| D1 First touch | Invite email (single use, 7 days, role developer), or the docs quickstart | "Send AI cost from your app. Accept the invite, then paste this into Claude Code or Cursor:" a prompt that runs D2 to D5. The prompt holds no key. | Accepts the invite. | 4 steps | 10 s | Finding the right page in an app he never uses. Expired link: "Ask Maya for a new invite". | D2 |
| D2 Sign in | Terminal | `pricelab login` opens the browser once and signs him in to the workspace he accepted. | Runs it, or his agent does. | 1 sign-in | 30 s | A key pasted from an email. | D3 |
| D3 Key | Terminal | `pricelab keys create --scope ingest --mode test` prints `PRICELAB_KEY=pl_test_...` once: "copy it now, shown once". Live keys come the same way with `--mode live`, by a member allowed to make them; a developer without that right runs `pricelab keys request --mode live`, which asks the owners and admins (12.2, D6). | Puts it in his local env. | none | 30 s | A key tied to a person (keys belong to the workspace); a key in the repo. | D4 |
| D4 Wrap and tag | His editor | Rust first: the `pricelab-sdk` crate (a git dependency today). TypeScript and Python are thin: bindings over the Rust core (napi-rs for Node, wasm-bindgen for edge, PyO3 for Python), and until a binding is ready they call the pricelab API; neither holds pricing math. Today they build from the repo (`sdk/typescript`, `sdk/python`); after publish, `npm i @pricelab/sdk` or `uv add pricelab` (planned names). `const openai = wrap(new OpenAI())`, then `withCustomer(org.id, () => ...)` with his own org id. `pricelab init` (exists) lists AI calls with no customer tag and the fix for each. | Edits two lines, or his agent does. | 2 lines | 3 min | A proxy in the request path; touching 40 call sites; learning Stripe ids. | D5 |
| D5 Test record | `pricelab test-record` (posts to `/v1/audr/validate` in his test workspace) | Valid and matched: "Record valid. Customer matched: Uplander (cus_Q2x, test). Cost read: $0.0084." Valid but not matched: "Record valid, customer org_77 not found in Stripe test mode. Map it: `pricelab map customer org_77 cus_...`". Invalid: the field, the rule, the fix. | Runs it; fixes and runs again. | 1 record valid and matched | 10 s | Deploying to find out it was wrong. | Deploy |
| D6 First real record | `pricelab tail` against live, and a message to Maya | "First record from production, 3 seconds ago, Uplander, $0.41." Maya gets "Theo's first record landed." | Deploys. | First record cost | 2 min after deploy | Two people asking "did it work?" | D7 |
| D7 Aha | `pricelab coverage`, or See, Ledger tab | "Coverage 93%. $412 a month not tied to a customer." Untagged call sites, biggest first, with the fix. Per customer, the "estimate" label goes when that customer's cost is no longer allocated. | Fixes the top two. | Coverage 93% | within a day | A margin nobody trusts. | Names for code: `pricelab map --code` |
| D8 Habit | Slack or email, only on change (api+mcp layer, test destinations in this stack) | M10. Or "agent_runs: Stripe got 412 more events than your records on 3 Nov. Send your push log with meter event identifiers to confirm duplicates." Or "New feature name seen: pr_review_v2. Add it to the business map?" | Fixes it. | Coverage | 5 min when it fires | A slow drift back to estimates; a double push found by a customer (P33). | D4 |
| D9 Security | Docs page (docs layer) | Every field the SDK sends; none is content. Fail open: if pricelab is down, calls still run. | Sends the link to security. | 0 content fields sent | 1 meeting | A two-week questionnaire. More questions: the page links the data processing terms and a contact. | Back to D7 with approval |
| D10 Tell a friend | GitHub, his agent | The SDK is open; the prompt works in any coding agent. | Shares the repo or the prompt. | 2 lines to install | 10 s | A closed SDK nobody can read. | The friend lands on the quickstart |

Theo never pays pricelab and never sees a paywall in the SDK. Over a plan limit the API answers 429; the SDK backs off and buffers (PRD 06, 5.2); the owner gets the email.

### 7.1 Agent price quotes (HTTP 402), developer path

For a developer who sells an API to AI agents that have no account. Bound by addenda 11 and 12. **Test mode only:** no real money, no wallets with funds; a live key or a live network is refused in this stack.

| Step | What happens |
|---|---|
| Q1 Add | `pricelab-402`, an axum middleware crate in Rust. It reuses x402-rs for x402, and implements MPP against its spec if no crate exists. TypeScript and Python wrappers come last, as thin layers over the bindings, or are cut. |
| Q2 Quote | A request with no payment gets a price from the Rust core (`POST /v1/quotes`): feature, expected cost, the workspace target margin, the ontology unit. The middleware answers 402 in both formats: x402 spec v2 (`PAYMENT-REQUIRED` header; `exact`, and `upto` for usage) and MPP, IETF draft-httpauth-payment rev 01 of 9 Sep 2026 (`charge`, and `session` for usage). Both versions are pinned in the crate and named in the docs. |
| Q3 Paid request | The agent pays in test mode, the middleware verifies the payment, the request runs, and `POST /v1/paid-requests` records it. |
| Q4 Margin | Paid requests land in their own revenue bucket, "anonymous agents", with the basis label "402 settled, test mode". They are never added to a Stripe customer's billed revenue unless the request carries a known customer id. Workspace margin shows the agents line next to the billed basis, with its own revenue and cost; that is what "margin covers agent traffic" means. |

Empty and error states: section 12.1, "Agent price quotes", and 12.2, "402 quote".

## 8. End customer journey (Jun)

Jun never needs to know pricelab exists. He lives in Maya's app and his inbox, so his surfaces are an embed and an email. The embed is read only by default. Asking about an invoice line is one separate permission on his token: `question:create`, for his own open invoices only. Credits are a finance or admin permission on Maya's side, never on his token.

```mermaid
flowchart TD
  J1["J1 In Maya's app: Usage, the embed"] --> J2["J2 Price change email with his own numbers"]
  J2 --> J3["J3 Aha: why his price moves, in his own usage"]
  J3 --> J4["J4 Habit: 80% of included, before month end"]
  J4 --> J5["J5 Next invoice: a plain note under every line"]
  J5 --> J6["J6 Asks about a line before it is final"]
  J6 --> J7["J7 Answer: a credit, or a reason"]
  J7 --> J8["J8 Renews"]
```

| Step | Surface | What he sees | What he does | The one number | Time | Dead end it avoids | Next action |
|---|---|---|---|---|---|---|---|
| J1 First touch | Embed in Maya's app (Settings, Usage), the embed layer | In Maya's colours: "Agent runs this month: 1,840. Your plan includes 2,000." Usage over time, by feature. Usage against included, not a balance going down (P25). | Glances at it. | 1,840 of 2,000 | 10 s | Seeing usage only on the invoice (P40). | See what changes for you |
| J2 The email | Email from Maya (drafted by pricelab, sent by Maya) | "From 5 Jan, Business includes 2,000 agent runs. Your last 3 months: 1,700 to 1,900. Your first new bill is capped at +50%." Every amount checked against his own bills. Link to his usage view. | Opens the link. | His first new bill | 1 min | "Prices are going up" with no reason (P23). | Open my usage |
| J3 Aha | Embed, "what changes for you" (after an approved switch only) | Old plan vs new, on his own last 3 months. | Sees it is about his usage, not a blanket rise. | His new monthly price | 1 min | Feeling betrayed by a rise with no proof (P26). | Contact Maya's team (host's support link) |
| J4 Habit | Email from Maya's app (planned), and the embed | "You are at 80% of included runs. The invoice will be final on 1 Feb, 14:00 UTC." | Checks once or twice a month. | Share of included used | 10 s | A surprise at invoice time (P38, P43). | See next invoice |
| J5 Next invoice | Invoice page (`/i/{token}`, live today) or its embed | Every line with a plain note. | Reads. | Next invoice total | 1 min | Calling support to decode a line. | Ask about a line |
| J6 Ask about a line | Same, with `question:create` | "Something wrong? Ask before 1 Feb." One question per line; sending the same question again returns the first one ("Already asked, waiting for an answer"). After the invoice is final: "This invoice is final. Your question goes to Maya's team as a support request." | Asks about one line. | Days until final | 1 min | Finding the error after it is charged. | Status: pending |
| J7 Answer | Same, plus email (reply delivery planned) | Pending: "Asked 2 Jan. Maya's team usually answers in a day." Answered with a credit: the new total, after the page refreshes (refresh planned; today the page shows the state at load). Rejected: the reason and the host's support link. | Reads. | New total, or the reason | same day | A refund and a dispute (P34). | Pay, or contact support |
| J8 Renews | Maya's app | Nothing about pricelab. His "tell" is that he renews and does not dispute. A "usage by pricelab" link is decision Q2. | Renews. | Disputes after the change | none | Churn after a price change (P25). | His next month in J1 |

An expired embed or invoice link: the host gets an event, fetches a new token, and the view says "updating". If the host cannot, the page says "This link has expired" with the host's support link, never a dead page (host recovery is planned; today the invoice page shows a generic recovery line).

## 9. Where the journeys cross

| Hand-off | From | To | What carries it | Proof it worked |
|---|---|---|---|---|
| Invite my dev | F5 | D1 | Single-use invite, role developer; key made after sign-in | D6: Maya is told |
| Finance invite | F5 or the org menu | R1 | Email invite, role finance | R5: the month close email arrives |
| Coverage rises | D7 | F5, R3 | Per-customer "estimate" labels drop as allocation ends | Answers say "from your app", not "estimate" |
| Ledger gap | R3 | D8 | Slack or email to the developer with meter, customer, day and the push-log ask (meter event identifiers) | The next month close says "Ledger: clean" |
| Discount past term | R3, R4 | F10 | Lever L5 drafts the removal at next renewal and the email | Recovered on the next invoice |
| Approval | R6, MCP `propose_switch` | F11 | One request object bound to replay, policy, map version, mode and cohort; four-eyes with two or more owners or admins | The audit log names both |
| Price change | F11 | J2 | Email drafts with own numbers, the embed | J8 |
| Recovered | F12 | F13, R7 | Email and digest | The friend lands on F1 |
| Add a company | R8 | F2 | Continue with Stripe link | One org per Stripe account |

## 10. Capabilities by surface: API first

Build order per row: API, then MCP, then SDK and CLI, then notification, then UI only if a rule in section 0 asks for it, then embed only for someone outside the company. "exists" means on `main` today (the live demo); "audr intake" means in PR #48, not merged; everything else is planned for the layer named.

**The contract (api+mcp layer) every row uses:**

- Every capability is a `/v1` route. Today's `/api/...` routes stay, unchanged, so the current web app and tests keep working. A `/v1` route is called an alias only when its request and its answer are the same as the `/api` route's; every other `/v1` route is new and sits next to the old one.
- OpenAPI 3.1 generated from the server code, served at `/v1/openapi.json`, checked into the repo, with a CI drift check.
- One error shape: `{"error": {"code", "message"}}`, with a documented list of codes.
- `Idempotency-Key` on every write: same key and same body give the same answer; same key and a different body give a conflict.
- Cursor pagination on every list.
- Signed outgoing webhooks (HMAC per endpoint, timestamped, retries, delivery log, test send), behind a flag: `customer.went_negative`, `ledger.gap_found`, `price_switch.done`, plus what this journey needs: `lever.found`, `switch.approval_requested`, `receipt.ready`, `question.created`. These are separate from the inbound Stripe webhook that exists today.
- Every answer carries `as_of`, `basis` (billed or net paid), `sync_complete`, `coverage` and, per customer, `allocation` (exact, by name, split by usage, none). No surface may call a customer definitely losing or healthy when its cost is unallocated or its invoices are not all read.

**MCP (api+mcp layer).** The read-only tools stay the default: five live on the demo today (`margin_summary`, `losing_customers`, `replay_results`, `pricing_models`, `data_sources_coverage`) and `pricing_ontology` (approved, lands with audr intake). New tools, each behind a flag:

- Read, behind `mcp_tools_v2`: `money_found` and `levers` (levers layer fills them), `ledger_gaps`, `what_if` (estimate only), `explain_contract` (a contract in plain words with the customer's numbers, from the engine's `explain()`), `quote_price` (402 quotes, also behind `agent_quote`).
- Write, behind `mcp_write` and a key with a write scope: `draft_prices`, `draft_contract` (adds a contract to a business map draft; it is live only after an owner or admin approves the map), `run_replay`, `propose_switch`, `confirm_switch`. `propose_switch` returns a confirmation id bound to the workspace, the actor, an immutable diff (replay id, policy version, business map version, mode, cohort) and an expiry. `confirm_switch` succeeds only for an owner or admin, only for that exact diff, and only for a second person when four-eyes applies. The server checks the role and the rule on every call, whatever the surface.
- The api+mcp layer proves the tools with a transcript from a real MCP client against the local stack.

| Capability | /v1 route (api+mcp layer unless named) | MCP tool | SDK (sdk layer) | CLI `pricelab` (api+mcp layer) | Notification, webhook | UI panel, and why it stays (ui layer) | Flag |
|---|---|---|---|---|---|---|---|
| Sign in, connect Stripe | `/auth/stripe/start`, `/callback` (exist); connector OAuth for MCP on the tenancy and platform layers' roles | connector sign-in | none | `login` | "Your data is ready" email | Stripe hosted consent; status in Setup | `mcp_oauth` |
| Sync status | `GET /v1/onboarding` (new; `/api/state` and `/api/sync` exist and stay) | every answer carries `sync_complete` | none | `status` | none | Setup progress row | `onboarding_v2` |
| AI cost, one number or a key | `POST /v1/costs/total` (new: one monthly total); `POST /v1/unit-costs` (alias of `/api/unit-costs`, a map of per-unit costs); `POST /v1/sources/run` (alias of `/api/sources/run`) | answer links to the field | none | `cost set 18400 --month 2026-11`; `init` (exists) | none | One field, three key buttons (type once) | `onboarding_v2` |
| Business map: units, shapes, contracts, tenants | `GET /v1/ontology` (alias of `/api/ontology`, audr intake); `POST /v1/ontology/drafts`, `POST /v1/ontology/drafts/{id}/approve` (new, with draft ids; `/api/ontology/draft` and `/api/ontology/approve` on audr intake stay); pricing engine types and `explain()` | `pricing_ontology` (audr intake, read), `explain_contract` (read, `mcp_tools_v2`), `draft_contract` (write, `mcp_write`, approved like the map) | names for code | `map`, `map --code`, `contract add` | "6 things to check", "New in Stripe" | Review, add terms, approve (type once, sign) | `ontology_review` |
| Money found and levers | `GET /v1/levers`, `GET /v1/levers/{id}`, with `/api/levers/...` aliases (detectors from the levers layer, routes registered by the api+mcp layer) | `money_found`, `levers` | `client.levers()` | `found`, `levers` | Digest headline, `lever.found` | See: the number and the lever list (home in a browser) | `money_found`, one per lever (section 2) |
| Margin and losers, X-ray (L1) | `GET /v1/margin`, `GET /v1/customers?losing=true` (new, over the same analysis as `/api/analysis`, which stays) | `margin_summary`, `losing_customers` (exist) | `client.margin()` | `margin`, `losers` | `customer.went_negative` | See: X-ray card | `margin_xray`, `lever_margin` |
| Ledger check (L4 + L7) | `GET /v1/ledger/gaps?month=` | `ledger_gaps` | `client.ledgerGaps()` | `gaps` | `ledger.gap_found` to the developer | See, Ledger tab: confirm a name match (sign) | `ledger_check` |
| Discounts and trials past term (L5 + L11) | `GET /v1/levers/discounts` | `levers` | none | `levers --id discounts` | `lever.found` | See: lever row; the removal goes to Act, Switch | `lever_discounts` |
| Unpaid still costing (L10) | `GET /v1/levers/unpaid` | `levers` | policy cap in the SDK | `levers --id unpaid` | Owner notice | See: lever row; the cap goes to Act, Rules | `lever_unpaid` |
| Cheaper model (L12) | `GET /v1/levers/model-savings` | `levers` | policy downgrade in the SDK | `levers --id model-savings` | `lever.found` | See: lever row; the rule goes to Act, Rules | `lever_model_savings` |
| Coverage | `GET /v1/coverage` (new, over the same data as `/api/sources`, which stays) | `data_sources_coverage` (exists) | `client.coverage()` | `coverage` | Coverage drop alert | Inside the Ledger tab | `coverage_alert` |
| Kept on purpose | `POST /v1/customers/{id}/keep` (adds to Never touch) | `losing_customers` returns `kept` | none | `keep cus_... --reason "design partner"` | Digest line | A row action | `margin_kept` |
| Pricing drafts | `GET /v1/drafts` (alias of `GET /api/proposals`), `POST /v1/drafts` (new; `/api/proposals/stream` stays) | `pricing_models` (read), `draft_prices` (write) | none | `models`, `draft` | none | Decide, Drafts tab: side by side | none (exists) |
| What if | `POST /v1/whatif` (estimate, engine math, debounced by the UI) | `what_if` | `client.whatIf()` | `whatif --plan Pro --price 39 --included 300` | none | Slider (drag) | `pricing_what_if` |
| Replay any shape | `POST /v1/replays`, `GET /v1/replays/{id}` (new; `GET /api/replay` stays); `mapped` rows priced by the engine and labelled "priced by pricelab, not by Stripe" | `run_replay` (write), `replay_results` (read) | none | `replay` | "Replay done" | Decide, Replay tab | `charts_v2` for new charts |
| Rehearsal | `GET /v1/switches/rehearsal/{customer}`, sandbox only, with a preview receipt and retry | none | none | `rehearse cus_...` | none | Act, Switch, Rehearse | `switch_rehearsal` |
| Crash test (opt in, $1) | `/api/crash` (exists), `/v1/crash-tests` | none | none | `crash-test` | none | A separate button inside Rehearse | none (exists) |
| Switch request, approval, run | `POST /v1/switches` (creates a request, does not run), `POST /v1/switches/{id}/approve`, `GET /v1/switches/{id}` with step receipts, `POST /v1/switches/{id}/resume`; `/api/switch` keeps today's behaviour; a `mapped` row is refused with `mapped_shape_needs_push` in this stack | `propose_switch`, `confirm_switch` | none | `switch request`, `switch status`, `switch resume` | `switch.approval_requested`, `price_switch.done` | Act, Switch, Approve (sign) | `approvals` |
| Customer emails | `POST /v1/switches/{id}/emails` (new; `/api/emails/stream` stays) | none | none | `emails --out drafts/` | none | Inside Rehearse | none (exists) |
| Invoice items (L4, L7, closed month) | `POST /v1/invoice-items/requests`, approved like a switch | none in this stack | none | `invoice-item request` | `switch.approval_requested` | Act, Invoices (sign) | `lever_invoice_items` |
| Recovered | `GET /v1/switches/{id}/receipt` from reconciled paid invoices | in `margin_summary` after a switch | none | `receipt` | Email and digest, `receipt.ready` | A banner on See | `switch_receipt` |
| Rules (caps, downgrades) | `GET /v1/policy`, `POST /v1/rules`, `POST /v1/rules/{id}/approve` (`/api/harness/*` on audr intake; `/api/guardrails` exists) | none | in-process pre-call check (allow, downgrade, cap; `CapError`), policy fetched with the workspace flags | `rules` | "Would have acted on 4 customers, saved $812" | Act, Rules: turn on (sign) | `harness_rules`, `harness_enforce` |
| Cost in (harness) | `POST /v1/audr`, `POST /v1/audr/validate` (`/api/cost-events` exists; `/api/audr` on audr intake) | none | `pricelab-sdk` (Rust) first; `wrap()`, `withCustomer()`, `createHarness()` in `@pricelab/sdk` and Python `pricelab` (planned names), thin over the core | `init` (exists), `test-record`, `tail` | Coverage drop; first record to the founder | Setup: one status line | `harness_setup` |
| Agent price quote (HTTP 402) | `POST /v1/quotes`, `POST /v1/paid-requests`, test mode only (section 7.1) | `quote_price` | `pricelab-402` (Rust axum middleware, reuses x402-rs); thin TS and Python wrappers last, or cut (sdk layer) | `quote --feature summarize --cost 0.02` | none | none | `agent_quote` |
| Keys | `POST /v1/keys`, `GET /v1/keys`, `DELETE /v1/keys/{id}` (the MCP token exists: `/api/mcp/token`) | none | none | `keys create --scope ingest,read,embed,mcp,write --mode test` | Rotation reminder | Keys list: revoke without a terminal | `api_keys` |
| Invoices and questions | `/v1/invoices/...`, `POST /v1/invoices/{id}/questions` (customer token, `question:create`), `POST /v1/questions/{id}/credit` (finance) (`/api/i/{token}`, `/api/i/{token}/ask`, `/api/invoices/{customer}/credit` exist) | none | embed component | `invoices --open` | `question.created`, Slack and email | Act, Invoices: answer with a credit | none (exists) |
| Month close | `GET /v1/exports?month=` (workspace, finance role); `POST /v1/exports` for one customer (approved, audited) | `margin_summary` | `client.export()` | `export --month 2026-11` | "November closed" email with the CSV | One menu item | `month_close` |
| Weekly digest | `GET /v1/digest/preview`, `POST /v1/digest/test` (`/api/alert`, `/api/alert/test` exist) | n/a | n/a | `digest --preview` | Slack and email, test destinations only in this stack | A drawer: where it goes | `digest_decision` |
| Webhooks out | `POST /v1/webhooks`, deliveries, test send | none | verify helper | `webhooks test` | the events above | A list in Setup, Keys | `webhooks_out` |
| Embed | `POST /v1/embed/tokens` (customer or admin scope) | n/a | `@pricelab/embed` (planned name, embed layer) | `keys create --scope embed` | none | Setup makes the key; preview in docs | `embed`, `embed_end_customer` |
| pricelab's own bill | `/api/bill/...` (exist) | n/a | n/a | `bill` | Fee email (sell layer) | Upgrade sheet (sell layer); Checkout and Portal | `growth_upgrade` |
| Team and orgs | `/v1/members`, `/v1/invites` (tenancy layer) | n/a | n/a | `invite theo@lumenkite.example --role developer`, `orgs` | Invite email | Team list, org switcher | `team_invites`, `org_switcher` |
| Stripe App view | a plan in `docs/stripe-app.md` (api+mcp layer); reads `GET /v1/margin?customer=` | n/a | n/a | n/a | n/a | Inside Stripe, not built in this stack | `stripe_app_view` |

### 10.1 UI cut because another surface already covers it

| Cut | Covered by | Why |
|---|---|---|
| A browse page per question (who loses, how sure, what to charge) | MCP tools and the CLI | The agent answers with the same numbers, basis and source |
| Harness page with code tabs | Docs quickstart, the agent prompt, `pricelab init`, `test-record` | Theo lives in the terminal. Setup keeps one status line |
| Month close pack page | Email with the CSV, `pricelab export` | Rosa wants the file in her inbox |
| Results screen | Email, digest, share preview, one banner | The result should reach her |
| Coverage and ledger alert screens | Slack, email and webhooks to the developer | The fix is in code; the Ledger tab lists open gaps |
| AI chat page (`Mcp.tsx`) | One "Add to Claude or ChatGPT" line in Setup, the docs | The address and key are one copy |
| Embed live preview in Setup | Docs embed guide | The person embedding reads docs |
| Our own billing page | Stripe Checkout, Customer Portal, the fee email | Stripe already does it |
| Plans page in the app | The landing site | Marketing inside the product is a dead end |
| Kept customers page | A row action, a filter, a digest line | It is a tag |
| One page per lever | One lever list in See; each lever opens the screen where its action lives | A lever is a finding, not a place |
| Business map browse view | `pricing_ontology` in the agent | Only review, add terms and approve need a screen |
| SQL data editor on the Pricing screen | The public demo playground and developer tools | A founder deciding a price does not edit tables |
| Under the hood in the nav | Command palette (cmd+k) and `pricelab log` | A trust tool for the demo, not a job |

## 11. Product map: four nav destinations

Users need one place per job, not a page per feature. Today the app has 18 pages and sheets in `web/src`, grouped in the nav as "The path" plus a folded "More tools" (`web/src/App.tsx`), and also a six-step card, a pitch, an about tour and a playground. They fold into **exactly four primary nav destinations**, in the order the journey runs. Act holds three tabs; they never become top-level links. Account things (team, plan, keys) sit in the org menu. Every old route keeps working as a deep link or a redirect to its new home.

| Nav destination | The question | Screen and tabs | Why it is a screen | Main action |
|---|---|---|---|---|
| **Connect** | Is my data in, and does pricelab know my pricing? | Setup: Stripe, AI cost, your app, business map (units, contracts, tenants), keys and webhooks | Type once (cost, terms, keys), sign (business map) | The next unfinished step |
| **See** | How much do I lose, and where? | Money found (home): the number, the levers, the X-ray; tabs Customers, Plans, Features, Ledger | Home for anyone in a browser or from a link | Fix the biggest lever |
| **Decide** | What should we charge, and who gets hurt? | Pricing: Drafts, What if, Replay, Context | Drag (what if), compare side by side | Run on Stripe |
| **Act** | Change it safely, keep it safe, answer customers | Act: tabs Switch (Rehearse, Approve), Rules, Invoices | Sign, answer a customer | Approve / Turn on / Answer with a credit |

### 11.1 How the jobs feed each other

```mermaid
flowchart LR
  subgraph C["Connect"]
    C1["Setup: Stripe, AI cost, your app, business map with contracts, keys"]
  end
  subgraph S["See"]
    S0["Money found: found and recovered"]
    S1["Levers: revenue, margin, cost, upside"]
    S2["Ledger tab: gaps, coverage"]
  end
  subgraph D["Decide"]
    D1["Drafts"]
    D2["What if, server estimate"]
    D3["Replay any shape on Stripe"]
  end
  subgraph A["Act"]
    A1["Switch: rehearse, approve"]
    A2["Rules: log only, then on"]
    A3["Invoices: items, questions, credits"]
  end
  C1 -- "data and terms in" --> S0
  S0 --> S1
  S2 -- "fix a gap" --> C1
  S2 -- "fewer estimates" --> S0
  S1 -- "margin lever" --> D1
  S1 -- "discount past term" --> A1
  D1 --> D2 --> D3
  D3 -- "rehearse the change" --> A1
  S1 -- "unbilled usage, overage" --> A3
  S1 -- "unpaid, cheaper model; not kept" --> A2
  A2 -- "policy runs in the SDK" --> C1
  A1 -- "recovered, from paid invoices" --> S0
  A1 -- "email and embed" --> E["End customer, in your app"]
  E -- "a question" --> A3
  A3 -- "credit" --> S0
```

One sentence: Connect brings in data and the real pricing, See adds it up into money found, each lever hands you to Decide (draft, what if, replay) or straight to Act (a switch at renewal, an invoice item, a rule), and what is recovered from paid invoices brings you back to See.

Outside the app, the same jobs answer in other places: See in Claude, the CLI, Slack and (planned) the Stripe customer page; Decide in Claude and the CLI; Act starts in the CLI, Slack or MCP and is approved by an owner or admin on any surface that shows the full diff.

### 11.2 Where every page goes

Old page means a file in `web/src` today (on `main`, the live demo; the same files are on `audr-ingest`). Planned means a surface named in the PRDs or addenda.

| Old page (file) | New home: nav, screen, panel | Merged, cut or kept, and why | Main action there |
|---|---|---|---|
| Margin (`pages/Margin.tsx`) | See, Money found home and its tabs | Stays home. Gains money found, the levers and the X-ray | Fix the biggest lever |
| Weekly alert (`Alert.tsx`) | See, drawer "Weekly digest" | Merged: a setting. The digest lives in Slack and email | Send a test |
| Connections (`pages/Workspace.tsx`) | Connect, Setup, step 1 "Stripe" | Merged into one checklist | Continue with Stripe |
| Connect sandbox keys (`Connect.tsx`) | Connect, Setup, step 1 "use a sandbox", and sign-in | Merged: same job | Paste a sandbox key |
| AI cost sources (`pages/Sources.tsx`) | Sources: Connect, Setup, step 2. Gaps: See, Ledger tab | Split by question | Fix the biggest gap |
| Pricing drafts (`pages/Models.tsx`) | Decide, Drafts tab | Stays | Try it in what if |
| Pricing context (`pages/PricingContext.tsx`) | Decide, Context tab | Already a panel | Add your pricing page |
| Finance notes (`pages/Finance.tsx`) | Decide, Context tab, "What finance said" | Merged | Connect Slack |
| Local prices (`LocalPrices.tsx`) | Decide, a sheet from Drafts | Stays a sheet | Copy currency options |
| Replay (`pages/Replay.tsx`) | Decide, Replay tab | Merged, leaves the nav; `/replay` redirects | Rehearse |
| Playground (`pages/Playground.tsx`) | Public demo and developer tools, linked from docs; not in the nav and not on Decide | Kept for the demo; the slider uses the server estimate, not its browser engine | none on the founder path |
| Switch (`pages/Switch.tsx`) | Act, Switch tab: Rehearse, then Approve | Stays; the result is an email | Approve |
| Customer emails (`Emails.tsx`) | Act, Switch, Rehearse, per customer | Moves into the rehearsal | Download drafts |
| Crash test (`pages/Crash.tsx`) | Act, Switch, Rehearse, a separate opt-in button | Kept distinct: paid, simulated customers; leaves the nav | Run crash test ($1) |
| Invoices (`pages/Invoices.tsx`) | Act, Invoices tab | Stays: answer a customer, approve invoice items | Answer with a credit |
| Customer invoice page (`pages/CustomerInvoice.tsx`) | Outside the app: `/i/{token}` and the end customer embed | Stays; also a component | Ask about a line |
| AI chat (`Mcp.tsx`) | Connect, Setup, one line "Add to Claude or ChatGPT" | Cut as a page (10.1) | Copy the address |
| Your bill (`pages/Bill.tsx`) | Org menu, a small panel; Checkout and Portal | Cut down (10.1) | Manage in Stripe |
| Plans page (`pages/Pricing.tsx`) | Landing site (landing layer) | Cut from the app | Start Growth |
| Pitch (`Pitch.tsx`, `/pitch`) | Landing site; `/pitch` redirects | Cut once the landing layer ships | Continue with Stripe |
| About and tour (`About.tsx`) | Landing and docs | Cut from the app: it opens over the work | none |
| Start here card (`Start.tsx`) | Connect, Setup, as its checklist; a "Setup 3 of 5" chip until done | Merged; "Pay pricelab" dropped from setup | Next unfinished step |
| Under the hood (`Hood.tsx`) | Command palette and `pricelab log` | Out of the nav | none |
| Command palette (`Palette.tsx`) | Global, cmd+k | Stays | none |
| Owner (`pages/Owner.tsx`) | Hidden ops tool | Stays unlinked | none |
| Planned: money found and levers | See, home | The first thing in See | Fix the biggest lever |
| Planned: ledger check | See, Ledger tab | A tab | Confirm a match |
| Planned: business map review, contracts | Connect, Setup, step 4; version chips on numbers link here | Review, add terms, approve | Approve |
| Planned: API keys, webhooks | Connect, Setup, Keys (also in the org menu) | One list | Create key |
| Planned: SDK quickstart | Docs and CLI; Setup step 3 is a status line | Cut as a page | `pricelab test-record` |
| Planned: embed | Docs; Setup makes the key | No page | Create embed key |
| Planned: charts | Inside See tabs, What if and Replay | Not a page | none |
| Planned: rehearsal | Act, Switch, Rehearse | A step | Request approval |
| Planned: harness rules, caps, downgrades | Act, Rules tab | The one place rules are turned on | Request to turn on |
| Planned: invoice item requests | Act, Invoices tab | Same approval as a switch | Approve |
| Planned: 402 quotes | API, MCP and SDK only | No page | none |
| Planned: team, invites, org switcher | Org menu | Account, not a job | Invite |
| Planned: month close pack | Email and `pricelab export`; one menu item | Cut as a page | none |
| Planned: Stripe App view | Inside Stripe (a plan) | Not in this stack | none |

Result: 4 nav destinations, down from 13 nav items and 6 sheets or overlays.

### 11.3 Dead ends removed

| Dead end today | Why | Fix |
|---|---|---|
| Plans page inside the app | A signed-in user reads marketing with no action that fits | Gone; the upgrade sheet shows her fee at her revenue |
| About tour opening over the work | Written for a judge; blocks the first screen | Gone; landing and docs carry it |
| Start here "Pay pricelab" step | Asks for money as a setup chore | Payment moves to Run on Stripe (F8) |
| Replay as its own nav item | Reachable with no draft | A tab after Drafts and What if |
| Crash test as its own nav item | Run alone, it proves nothing about a planned change | An opt-in inside that change's rehearsal |
| Coverage on the AI cost sources page | You see the gap, the fix lives elsewhere | Ledger rows open the Setup step that fixes them |
| A margin answer with no cost | 100% margin, or a blank | "Needs AI cost" with one field or `pricelab cost set` |
| A lever with no data | $0 that looks like "nothing wrong" | "Not checked", the reason, and the step that fixes it |

### 11.4 Feature flags

Flags are a small first-party system in the platform layer: typed (a Rust enum, not free strings), global and per workspace, read at request time on every entry point (API, MCP, CLI through the API, webhooks, digest, embed tokens, the SDK's policy fetch), every change written to the audit log, exposed read only to the web app and the embed. New risky features default **off** on hosted and self-hosted workspaces, and are turned on in the public demo when ready. With a flag off, every surface behaves exactly as today. No third-party flag service.

| Flag | Capability | Surfaces it gates | Layer |
|---|---|---|---|
| `nav_four_jobs` | Four nav destinations, merged screens, redirects | UI | ui |
| `onboarding_v2` | Sync progress, one cost number, resumable steps | API, CLI, UI | api+mcp, ui |
| `mcp_oauth` | Connector sign-in with Stripe as the identity | MCP | api+mcp on tenancy, platform |
| `mcp_tools_v2` | New read tools: money found, levers, ledger gaps, what if | MCP | api+mcp |
| `mcp_write` | MCP write tools with scoped keys, propose and confirm | MCP, API | api+mcp |
| `money_found` | The number and the lever list | API, MCP, CLI, digest, UI | levers, ui |
| `lever_margin` | L1 | API, MCP, CLI, notification, UI | levers |
| `ledger_check` | L4 + L7: records vs meter vs invoice | API, MCP, CLI, webhook, UI | api+mcp, levers |
| `lever_discounts` | L5 + L11 | API, MCP, CLI, notification, UI | levers |
| `lever_unpaid` | L10 | API, MCP, CLI, notification, UI, SDK policy | levers, sdk |
| `lever_model_savings` | L12 | API, MCP, CLI, notification, UI, SDK policy | levers, sdk |
| `lever_invoice_items` | Draft invoice items for a closed month, for approval | API, CLI, UI | api+mcp, levers, ui |
| `coverage_alert` | Coverage drop after a deploy | Notification | api+mcp |
| `margin_xray` | The X-ray and the usage-per-dollar partial answer | API, MCP, CLI, UI | api+mcp, ui |
| `margin_kept` | Kept on purpose, Never touch | API, MCP field, CLI, digest, UI | api+mcp, ui |
| `ontology_review` | Draft, review, contract terms, approve, version chips | API, CLI, UI | pricing engine, api+mcp, ui |
| `pricing_what_if` | Server what if estimate | API, MCP, CLI, UI slider | pricing engine, api+mcp, ui |
| `charts_v2` | New charts (addendum 1) | UI | ui |
| `switch_rehearsal` | Per-customer rehearsal, sandbox only | API, CLI, UI | api+mcp, ui, embed |
| `approvals` | Switch request, four-eyes, step receipts, resume | API, MCP, CLI, notification, UI | api+mcp, ui |
| `switch_receipt` | Recovered, from reconciled invoices | API, MCP field, CLI, notification, UI banner | api+mcp, sell |
| `harness_rules`, `harness_enforce` | Rules in log only, then enforced after approval | API, SDK policy, CLI, notification, UI | api+mcp, sdk, ui |
| `harness_setup` | Test record, first record message, status line | API, CLI, notification, UI | api+mcp, sdk, ui |
| `api_keys` | One key list with scopes and modes | API, CLI, UI | tenancy, api+mcp, ui |
| `webhooks_out` | Signed outgoing webhooks | API | api+mcp |
| `digest_decision` | Digest with money found and one decision, email | Notification, UI drawer | api+mcp, ui |
| `month_close` | Month close export and email; per-customer export | API, CLI, notification | api+mcp |
| `agent_quote` | HTTP 402 price quotes and paid requests | API, MCP, SDK | api+mcp, sdk |
| `embed`, `embed_end_customer` | Admin components; customer-scoped usage, invoice, questions | SDK, API tokens | embed |
| `team_invites`, `org_switcher` | Invites and roles; several orgs per user | API, CLI, notification, UI | tenancy, ui |
| `growth_upgrade` | Upgrade at Run on Stripe, fee email | API, notification, UI sheet | sell |
| `stripe_app_view` | Margin on the Stripe customer page | Stripe App (plan only) | later |

In this stack, the digest, alerts and webhooks send only to test destinations (a local catcher), never a real Slack or inbox. Today's weekly Slack alert keeps its saved webhook and its current behaviour.

### 11.5 Where pricelab wins, and where it does not yet

From `competitor-teardown.md`, 16 tools checked on 5 Dec 2026. Novelty claims hold for the vendors checked there, nothing wider.

| Rival | What they do | What pricelab does instead |
|---|---|---|
| The hackathon rival (a ledger "third umpire") | Could not be found in public; nothing about it is guessed (teardown section 1) | If its job is checking usage records against billing, that is lever L4 here, one of 18, feeding a fix |
| Small join tools (MarginWard, Costr, Margint) | Margin per customer from cost next to Stripe revenue | The join is step 1. None of them replays a price on past usage or switches customers |
| Orb (Adyen) | Replays prices on history, on Orb's own billing data, with no cost side | Replay on the customer's Stripe, with cost, contracts and a safe switch |
| Metronome (Stripe since Jan 2026), Lago | Usage billing; re-model the catalog and move billing first | Read-only Stripe, the first answer in Claude in a minute, billing never moves |
| Stigg, Schematic | Entitlements and in-app components | Money found and a safe price move on top of the same Stripe |
| Paid | Billing for agents | Keep Stripe; prove on Stripe-priced previews; move at renewal |
| Stripe Billing | The biller | The decision layer above it |

What the teardown found: no vendor drafts price-change emails (0 of 15) and none flags usage vs billed gaps (0 of 15); only Orb replays on history in general release.

**Where pricelab does not win yet (Connect):** a published SDK that wraps OpenAI, Anthropic and the AI SDK (Stigg, Lago, Margint, Autumn, Polar ship one; the sdk layer closes it); embeddable customer components (Stigg, Schematic, Metronome, Flexprice, Amberflo; the embed layer closes it); a model price table so cost works with zero setup (Lago, Flexprice, Margint, Autumn; pricelab takes cost from the provider or the customer's own records instead, a real gap for teams that call providers directly).

To an acquirer this reads as: an API and an agent surface above any biller, where every action ends in a Stripe object (a preview, a schedule, a credit grant, an invoice item), never in a new billing system. Stripe now owns a usage biller (Metronome) and agreed to buy OpenRouter on the cost side (19 Aug 2026, per `pm-research.md`); pricelab is the decision layer between them, and with HTTP 402 quotes (addendum 11) the price-setting layer for agent payments too.

## 12. Every surface and every step: empty, error, next action

No dead ends: every row has a forward action, a way back (origin, never only the browser), and help (a docs link or a "how" line). Agent answers and CLI output follow the same rules as screens: they name the period, basis and source, carry freshness and coverage, and end with the next step.

### 12.1 By surface

| Surface | Steps | Layer | Exists today | Empty state | Error state | The one number | Next action |
|---|---|---|---|---|---|---|---|
| MCP answers | F1, F3, F5, F7, R2, R3 | api+mcp | 5 read-only tools (`pricing_ontology` on audr intake) | Before Stripe: "Not connected. Try the demo address, or connect your Stripe: <link>." Before cost: the usage-per-dollar answer only where supported, else "add cost" | Key revoked: "This address stopped working on 3 Dec. Make a new one in Setup." Write tool with a read key or flag off: refused with the code and how to get the scope | The one the question asks for | The link or command in the last line |
| CLI | F1 to F5, D2 to D8, R5, R6 | api+mcp | `serve`, `seed`, `init` | Not signed in: "Run pricelab login (opens Stripe, read only)." | Each error says what broke and the command that fixes it; exit code not 0 | Printed first, on its own line | The next command, printed last |
| Weekly digest | F6, R5 | api+mcp | Slack alert: elapsed time, checked every 6 hours, skips the demo | "Nothing new this week" with the trend | Send fails: banner on See "Last digest did not send: Slack said 404" [Fix the webhook] | Found this week | One pre-filled button |
| Other notifications and webhooks | F11, D6, D8, R3, J6, F12, R7, R5 | api+mcp | Slack posting | n/a (sent on an event) | Delivery fails: listed under "not delivered" with retry; webhook delivery log | The event's number | One link |
| Landing home | F1 | landing | no (in-app `Pitch.tsx`) | n/a, demo numbers labelled | Demo API down: last saved demo numbers with their date | Found on the demo | Add to Claude, or Continue with Stripe |
| Sign in | F2, R1, D2 | ui | partly (`Connect.tsx`) | n/a | Install cancelled: "Nothing was read." [Try again] [Back to the demo] | 0 write permissions | Back to the client she came from |
| Connect, Setup | F2 to F4, D3, R4 | ui | parts (`Workspace.tsx`, `Sources.tsx`, `Start.tsx`) | No subscriptions: "pricelab works on recurring revenue." [Use a sandbox]. No meters: "No usage meters in Stripe, so cost is needed to rank customers." No contracts: "None found; add one if sales signed terms Stripe does not hold." | 429: keeps the count, "Stripe asked us to slow down, still reading". Fails twice: uses what it has, says where it stopped, shows the Stripe request id, [Retry now]. Wrong admin key scope: names the scope | Customers read, cost given, terms added | Next unfinished step |
| See: money found, levers, X-ray, Ledger | F5, R3, D7 | levers, ui | Margin exists; the rest new | No cost: "needs AI cost", never 100%. Nothing found: "Every checked lever is clean", with the levers not checked and why. On the live demo: only L1 has dollars; the other four levers show "coming" and "no data for this lever yet", never a dollar figure. No gaps: "Records match Stripe's meters for the checked days." | Sync stale: "Last synced 3 days ago" [Sync now]. Partial sync: no "worst customer", only "so far" | Found a month | Fix the biggest lever |
| Decide: Drafts, What if, Replay, Context | F7, F9 | pricing engine, api+mcp, ui | Drafts, Replay, Context exist; What if new | No losers: the slider still works, "nobody loses money today". Replay not run: "About 15 seconds." [Run on Stripe] | Some previews fail: rows say "not priced" with the error; totals say how many are left out. A shape Stripe cannot preview: "mapped" with how. Estimate route down: the slider greys with "estimate unavailable" and Run on Stripe stays | Losers before and after; new margin | Run on Stripe, then Rehearse |
| Upgrade sheet | F8 | sell | partly (`Bill.tsx`, Checkout) | n/a | Declined or cancelled: back to the same draft, "Replay not started" | Fee at her revenue | Start Growth |
| Act, Switch: Rehearse, Approve | F10, F11, R6 | api+mcp, ui, embed | `Switch.tsx`, `Emails.tsx`, `Crash.tsx`; rehearsal and the request object new | Nobody ready: "All 7 are blocked", each rule named. No email in Stripe: draft kept, "add an email in Stripe or send it yourself" (exists) | See 12.2 for rejection, expiry, changed inputs and partial Stripe writes | Projected change | Approve, then download drafts |
| Act, Rules | L10, L12 | api+mcp, ui | no screen (`/api/harness/*` on audr intake) | "No rules yet. Start with log only: nothing changes until someone approves." Kept customers are never offered | Quality guard pauses a rule: "Paused: resolved rate fell 5 points." | Would-have savings | Request to turn on |
| Act, Invoices | J6, J7, L4, L7 | ui | `Invoices.tsx` | "No open questions." "No invoice items waiting." | Credit fails: invoice already final, says so, offers a credit on the next invoice | Open questions | Answer with a credit |
| Team, org switcher, keys | R1, R8, D3 | tenancy, ui | MCP keys in `Mcp.tsx` | "Only you here. Invite your developer to make cost exact." "No keys yet." | Invite expired after 7 days: "Ask Maya for a new one" [Request]. Key revoked: who and when | Members; keys in use | Invite; Create key |
| Embed, end customer | J1 to J7 | embed | invoice page `/i/{token}` | "No usage this month yet." "No invoice yet. Your first one is on 1 Feb." | Token expired: host refresh, then the host's support link. Wrong scope: refused, no data. Bad link: "This invoice link does not work" (exists) | Own usage against included; next invoice total | See next invoice; Ask about a line |
| Embed, admin components | Maya's own admin | embed | no | Same as the full screens | Token errors as above | Same as the full screen | Open in pricelab |
| Agent price quotes (402) | Q1 to Q4 (7.1) | api+mcp, sdk | no | No cost for the feature: the quote is refused with `no_cost`, never a made-up price, and the developer's setting decides if the request is served free or blocked. No target set: the workspace default (67%) is used and the answer says so | Payment fails verification: 402 again, nothing recorded. Underpaid: 402 with the quote, nothing recorded. Live key or live network: refused in this stack | Price per request | Set a cost for the feature |
| Docs quickstart, security page | D1 to D9 | docs | no | n/a | Each step shows what failure looks like and the fix | 4 steps; 0 content fields | Next step |

### 12.2 By step: blocked, pending and terminal states

| Step | Blocked or failed | Pending | Done or terminal | Next action from each |
|---|---|---|---|---|
| F3 Sync | Stripe error twice: what was read, request id | "2,931 of about 4,800" | "All invoices read, 14:20" | Retry / Add cost meanwhile / Show money found |
| F4 Cost | Admin key with the wrong scope: names the scope | Provider cost import running | "Cost for Nov in, split by usage" | Fix the key / Wait, we email you / Show money found |
| F8 Upgrade | Card declined | Checkout open | Growth active | Back to the draft / Finish in Stripe / Replay starts |
| F9 Replay | All customers blocked: each rule named. Mapped rows: priced by pricelab and labelled; Blocked for Switch with "needs the recurring quantity push, not in this stack" | "Pricing 405 previews, 210 done" | Replay ready, dated, mapped rows apart | Change the draft, or take mapped customers out of the cohort / Wait / Rehearse |
| F10 Rehearse | Sandbox preview fails: "preview not available", retry | Test-clock bill running | Each amount labelled preview or test clock | Retry, or rehearse another customer / Wait / Request approval |
| F11 Consent | Write consent denied or expired: "pricelab can still read; nothing was written" | Consent screen open | Write consent given | Ask again / Finish in Stripe / Back to the request |
| F11 Approval | Rejected: the approver's reason; the draft is kept | Waiting for a second owner or admin; expires in 72 h | Approved and queued for each renewal | Edit and request again / Remind / Send the emails |
| F11 Changed inputs | The replay, policy, map version or cohort changed after the request: the request goes stale, nothing runs | n/a | Stale request closed | Re-run the replay and request again |
| F11 Run | Guardrails and the approved cohort are checked again at execution: a customer that now fails a rule is skipped and named. A Stripe write fails part way (a schedule made, its credit grant not): that customer stops, the run keeps step receipts per customer (done, pending, failed), and no new run is started | Running: per customer, done and pending | `price_switch.done` | Resume the same change (`POST /v1/switches/{id}/resume`), which reads Stripe first and writes only what is missing; or the approver cancels that customer's schedule |
| F12 Recovered | Invoices not reconciled yet | "12 of 38 renewed, 26 waiting" | All renewed, final numbers | Wait / Share the partial with its date / Take the next lever |
| R4 Map | Approval rejected: the reason | Waiting for an owner or admin since 10:12 | Version 8 live | Edit and request again / Remind or cancel the request / See what changed |
| R6 Request | Only one owner or admin: they approve their own request, and the audit log says so | Waiting | Approved | as F11 |
| D6 First real record | No live key and the developer role cannot make one: `pricelab keys request --mode live` asks the owners and admins by Slack and email | Waiting for a live key. No record 10 minutes after deploy: `pricelab tail` says so, with the usual causes (test key in production, no customer tag, outgoing calls blocked) and `pricelab test-record --mode live` | First record landed; Maya is told | Ask an admin, or remind / Check the causes and re-run / D7 |
| D5 Test record | Invalid: field, rule, fix. Valid, customer not matched: the map command | n/a | Valid and matched | Fix and re-run / `pricelab map customer ...` / Deploy |
| D9 Security | More questions from security | Review in progress | Approved | Data terms and contact / Wait / Back to D7 |
| R8 Add a company | That Stripe account is already connected to another org (one org per Stripe account): "Already connected. Ask its owner to invite you." with a button that sends the owner the request; nothing is read | Invite requested | Joined that org as finance | Request an invite / Remind / R2 in that org |
| Invoice item (L4, L7) | Rejected: the approver's reason; the draft is kept. Invoice already final or paid: nothing is added to it; a draft on the next open invoice is offered instead. The customer disputes the item: counted, Maya is told, the item is never sent again | Waiting for an owner or admin; expires in 72 h | Item on the open invoice, approved by name, in the audit log | Edit and request again / Remind / See the invoice |
| 402 quote (7.1) | No cost data: `no_cost`, no price made up. Payment fails verification or underpays: 402 again, nothing recorded. Live mode: refused | Payment waiting for verification | Paid request recorded in the anonymous agents bucket | Set a cost / Retry with the quote / See the agents line in margin |
| J6 Question | Invoice final: becomes a support request to the host | Pending, with the usual answer time | Answered | Host support link / Wait / J7 |
| J7 Answer | Rejected: the reason | n/a | Credit applied, new total | Host support link / Pay |
| J8 Renewal | Dispute filed: counted in the result, Maya is told | n/a | Renewed | Maya answers the dispute in Stripe / J1 next month |

## 13. What each layer must build

Bullets follow the layer list at the top of this file. The order inside every layer is API, then MCP, then SDK and CLI, then notification, then UI. A UI panel for a capability with no API route is not done.

- **audr intake:** records carry their own ids, and the push log carries the Stripe meter event `identifier` of each push, so a duplicate can be confirmed from the customer's side. Stripe's side gives only summaries per window, never single events (L4).
- **core:** the shared money math, one place for every number.
- **pricing engine:** units (raw, derived with ratio and rounding, per-tenant), shapes (flat, per unit, package, graduated, volume, stair-step, included, overage, prepaid credits, commits and minimums, caps), the contract layer (overrides, terms, ramps, step-ups, arrears or advance, calendar or anniversary, proration), hierarchy (account to tenants); `explain()` in plain words; the what if math; the replay mapping and its `mapped` label where Stripe has no native shape (`priced_by: engine`); a mapped row never switches in this stack (section 2).
- **levers:** detectors and actions for the top 5 (section 2) behind their flags; money found with the attribution order, found and recovered, confirmed and estimate, "not checked" with reasons; `lever.found` events. The api+mcp layer registers its routes as `/v1/levers/...` with `/api/levers/...` aliases.
- **tenancy:** orgs, workspaces, the five roles, single-use invites, keys with scopes and test or live mode.
- **platform:** the flag system in 11.4, the audit log for every write, flag change and approval, role checks on every route.
- **api+mcp:** the `/v1` contract in section 10 with OpenAPI, errors, idempotency, pagination and `/api` aliases; outgoing webhooks; the MCP tools (read by default, flagged writes with propose and confirm, a real client transcript); MCP connector sign-in on the tenancy and platform layers; the CLI in `npm/cli.mjs`, run as `npx github:wicolian/pricelab <cmd>` until publish, with `found --demo` calling the hosted demo API before any download (`login`, `status`, `found`, `levers`, `margin`, `losers`, `gaps`, `coverage`, `cost set`, `map`, `contract add`, `whatif`, `replay`, `rehearse`, `switch request`, `switch status`, `switch resume`, `keep`, `export`, `keys create`, `test-record`, `tail`, `invite`, `orgs`, `digest --preview`), each printing the one number first and the next command last; the timed demo aha (fresh client to a labelled sandbox answer under 60 seconds, pasted in the PR); the switch request object with step receipts and resume; the refusal of `mapped` rows on switch (`mapped_shape_needs_push`); `explain_contract` and `draft_contract`; the per-customer rehearsal (sandbox only); the digest and alerts to test destinations; 402 quotes as in section 7.1 (test mode only, pinned spec versions, the anonymous agents bucket); the Stripe App plan in `docs/stripe-app.md`; a clean place for `/v1/levers`.
- **sdk:** `pricelab-sdk` (Rust) ships first. TypeScript (`@pricelab/sdk`: `wrap`, `withCustomer`, `createHarness`) and Python (`pricelab`), both planned names, are thin bindings over the Rust core (napi-rs, wasm-bindgen, PyO3) and call the pricelab API until a binding is ready; never their own math. The push log with meter event identifiers; the policy fetch with flags for caps and downgrades; `pricelab-402` (axum middleware, reuses x402-rs), with thin TS and Python wrappers last, or cut.
- **ui:** a thin client of the API. Four nav destinations (section 11) behind `nav_four_jobs`, redirects for old routes; See opens on money found; the slider calls `/v1/whatif` with a debounce; Act holds Switch, Rules and Invoices as tabs; every panel names its section 0 rule in a code comment. Copy rules from PRD 05 N9: verbs on buttons, no "AUDR", "meter" or "ontology" on first screens.
- **embed:** admin components (margin, ledger, ontology, pricing), read only by default; one end customer component scoped to one Stripe customer in one workspace: usage against included, "what changes for you" after an approved switch, next invoice, and questions through `question:create` only. Boundary tests: a customer token never reads another customer or workspace, never credits, and only creates questions on its own open invoices; a repeated question returns the first; the rehearsal renders the same component in preview mode.
- **sell:** plans as decided (Free, Growth 1% with $9 floor and $999 cap, Scale 0.8% with $999 floor, Enterprise). The code caps the Growth fee at $499 today (`SHARE_CAP_CENTS` in `server/src/outcome.rs`), pinned by an existing test (`share_fee(4_990_000)` and `share_fee(90_000_000)` return 49,900 cents); the sell layer changes neither until the owner answers Q9; the upgrade sheet at Run on Stripe with its return path; the fee email; the share preview.
- **landing:** the story in this order, with the demo numbers and their labels:
  1. "Find every dollar you lose on pricing. Ask Claude." The demo answer (the number: section 2, "The demo headline"), then three doors: add to Claude or ChatGPT, `npx github:wicolian/pricelab found --demo`, open the demo.
  2. Any pricing, not just tokens: usage, seats, tiers, credits, commits, sales contracts, tenants.
  3. Money found, and the levers under it: the X-ray of Uplander, a discount past its term. "Companies lose 1 to 9% of revenue to leakage, depending on whose study you read" (`margin-levers.md`), then "Try it on your own Stripe" (no calculator: a visitor has no workspace). One sourced founder line (P8).
  4. Every Monday, one decision: the digest.
  5. Prove it on Stripe's own math: the slider, then Stripe-priced previews.
  6. Change it safely: the rehearsal, the rules the server will not break, the switch at renewal.
  7. Fair to your customers: the end customer view.
  8. Built for agents: the API, MCP, SDK and CLI first; HTTP 402 quotes.
  9. Pricing: free to find, 1% to fix, the fee next to what it found.
  10. Recovered (*illustrative*, labelled as such).
  Sub pages (product, developers, embed, pricing, security) each follow one persona's journey from this file. Copy lines come from `research/messaging.md`.
- **docs:** the quickstart is D1 to D6, same order and words; read samples run against the demo, write samples against the reader's own test workspace. "Use pricelab from Claude, ChatGPT, Cursor" with the tools and real demo answers. CLI reference (in the `npx github:wicolian/pricelab` form until publish), API reference from the OpenAPI file, webhook guide, embed guide, security field list, money found and levers, contracts and units, month close export, ledger check. Each step shows what failure looks like and the fix, matching section 12.

## 14. Open decisions for the owner

Workers do not ask; these go to the orchestrator in one round. Each has a recommendation. Settled since the first version by the binding stack, the addenda or the PRDs: the CLI belongs to the api+mcp layer; the MCP `what_if` tool is in the api+mcp layer behind a flag; MCP sign-in is in the api+mcp layer on the tenancy and platform layers; Keep adds the customer to Never touch (PRD 02 A7); the top 5 levers come from `margin-levers.md`.

Q1. End customer component: a fifth embed component, scoped to one Stripe customer, beyond the four in addendum 1?

-> Yes. Without it the end customer journey does not exist, and M5 is what makes price changes stop being scary.

---

Q2. A small "usage by pricelab" link at the foot of the end customer embed on Free and Growth, removable on Scale?

-> Yes. It is the only way Jun's company learns pricelab exists.

---

Q3. Money found headline: found including estimates, with the confirmed share shown, or confirmed only?

-> Found including estimates, with the split on the same line. Confirmed alone reads $0 on most new workspaces and hides real leaks; the split keeps it honest.

---

Q4. Paywall: Stripe replay on live data needs Growth, while money found, what if and the digest stay free?

-> Yes. She pays to fix, not to see. Sandbox replays stay free so the demo and trials keep working.

---

Q5. Invoice items for a closed month (L4, L7): draft for approval, or only notify?

-> Draft for approval, behind `lever_invoice_items`, off by default. Billing a customer for a past month is the most sensitive action in the stack; notify only until the owner turns it on.

---

Q6. A referral reward?

-> None in v1. The result is the referral. Revisit if fewer than 5% of results are shared after a quarter.

---

Q7. Mapped shapes and Switch: build the recurring quantity push later, or never switch mapped shapes?

-> Later, as its own piece of work. It needs an owner layer (api+mcp with the sdk), a schedule that pushes before each period end, idempotent pushes keyed by customer, meter and period, a ledger check (L4) on pricelab's own pushes, an alert to the owner a set time before invoice finalization, and blocked and pending states. Until then, mapped rows replay (engine priced, labelled) and do not switch. Addendum 9 item 5 asks for switch on every shape; this is the gap it leaves.

---

Q8. Claim the package names `pricelab` (npm and PyPI), `@pricelab/sdk`, `@pricelab/embed`, and the crates `pricelab-sdk` and `pricelab-402`?

-> Yes, soon, with placeholder releases owned by the project; all six were free on 5 Dec 2026. Real releases wait for a later run; until then every doc uses `npx github:wicolian/pricelab`.

---

Q9. The fee cap: the code caps the Growth fee at $499 (`SHARE_CAP_CENTS`), and the test in `server/src/outcome.rs` that checks `share_fee(90_000_000)` and `share_fee(4_990_000)` return 49,900 cents pins it. The PRD README "Decided" item 2 says $999. Do you order that test changed, by name, and do live Growth subscribers on the $499-cap Stripe price keep it?

-> Yes to $999 for new subscriptions, with that test changed on your order; existing Growth subscribers keep the $499 cap. A raised cap is a price rise for the biggest customers, so it needs the same notice as any other price change.

## 15. How we will know the journey works

| Step | Event (no customer data) | Target |
|---|---|---|
| F1 | `first_answer` with surface (mcp, cli, web) and seconds, demo | p50 under 60 s, timed by the api+mcp layer |
| F2 to F5 | `own_money_found` with minutes from consent | p50 under 10 min (PRD 00) |
| F5 | `lever_action` (fix, keep, dev, notify) | 60% pick an action |
| F6 | `digest_action_clicked` | 25% of digests that carry a decision |
| F8 | `upgrade_done` | 30% of orgs with a first live replay within 30 days |
| F11 | `switch_approved` | 30% of tenants within 30 days (PRD 00) |
| F12, F13 | `result_shared` | 5% share rate |
| R3 | `ledger_gap_found` before invoice finalization | gaps flagged before finalization wherever coverage allows; missing coverage reported, never silent |
| L5 | `discount_past_term_found` | every expired discount found within one billing period |
| all levers | found vs recovered per lever | recovered over 30% of found within 90 days |
| D1 to D6 | `harness_first_record` with minutes from invite | p50 under 15 min |
| D7 | coverage | 90% within a day |
| J6 | disputes after a switch | under 1% of moved customers who renewed |
| all | share of answers served outside the app (MCP, CLI, Slack) | over 50% by week 8 |
