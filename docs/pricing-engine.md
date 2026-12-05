# the pricing engine

pricelab-pricing (`server/pricing`) is the one place where pricelab does pricing math. It reads a contract and a customer's usage, and it gives back the invoices, to the cent. It also explains the contract in plain words and says which parts Stripe prices on its own.

The engine is pure. It does no network, database or clock reads, and it never uses floats for money. Bad input returns an error, never a panic. Replay, margin, what-if, the ontology and the explanations all call it. No other code does pricing math.

## the blocks

A contract is built from four layers. Each layer is a plain serde type, so a contract is a JSON document.

### units: what a customer is billed for

| source | what one unit is | example |
|---|---|---|
| `meter` | one raw event | 1 api call, 1 task |
| `derived` | `per` raw events of a meter | 1 unit = 15,000 api requests |
| `seats` | the seat count on a day (`over_time: last` or `max`). A count carries forward: a month or a split with no new record bills the last count before it | 12 seats |
| `active_tenants` | the number of tenants with any usage of a meter in the period | 30 end tenants |
| `credits` | a weighted sum of several meters | 1 chat = 1 credit, 1 agent run = 25 |

A derived unit has three contract parameters:
- `rounding`:
  - `exact` (the default) keeps the fraction, to `decimals` places (0 to 6, default 6), rounded half up.
  - `up` counts every started unit.
  - `down` counts only whole units.
  - `nearest` rounds to the nearest whole unit.
- `decimals`: how many places `exact` keeps.
- `tenants`: `roll_up` (the default) adds all tenants' raw events first and rounds once. `per_tenant` rounds each tenant, then adds them.

`over_time` says how a period's records add up: `sum`, `max` or `last`.

### price shapes: what a quantity costs

| shape | what it does |
|---|---|
| `flat` | a fixed amount a period |
| `per_unit` | a rate for each unit |
| `package` | a price per started (or, with `round_down`, per whole) package of `size` units |
| `tiered` + `graduated` | each unit is billed at the rate of the tier it falls in |
| `tiered` + `volume` | every unit is billed at the rate of the tier the total reaches |
| `tiered` + `stair` | one flat amount for the tier the total reaches |

A tier's `up_to` is inclusive, and the last tier has no `up_to`. A tier can add a `flat` amount. With `select_by`, a tier is picked by another unit, for example "the number of active tenants picks the rate for usage units".

A charge puts a unit and a shape together. It can also have:
- `included`: an allowance per period or per contract year. It can scale with another unit, for example "1,000 tasks per seat".
- `cap`: the most a charge can bill in a period.
- `per_tenant`: one line per tenant.

### contracts: one customer's deal on a list price

- **Term:** `start`, an optional `end`, and an optional `initial_term_end`.
- **Overrides with date windows:**
  - `discount` in basis points, on one charge or on all of them.
  - `rate`: a fixed contract rate.
  - `price`: custom tiers for this deal.
  - `amount`: a fixed amount.
  - A discount that ends with the initial term, a ramp, and a step-up after the initial term are all overrides with a window.
  - A window can also have `from_time` and `until_time`: the time of day (UTC) at which it starts on `from` or ends on `until`, as a Stripe price swap happens at an instant. Only a contract that sets `billing.proration` reads them; every other rule counts the window from the start of its day.
- **Usage records** have a `day`, a `meter`, a `tenant` and a `quantity`, and an optional `time` (UTC). Only a contract that sets `billing.proration` reads `time`: it puts an event on the day of a price swap on the right side of the swap.
- **Billing:**
  - `every_months`: 1, 3, 6 or 12.
  - `anchor`: `calendar` (from the 1st) or `anniversary` (from the start day).
  - `fixed_fees`: `advance` or `arrears`. Usage is always billed in arrears.
  - `rounding`: how money is rounded to the cent.
  - `proration` (optional): what a usage charge bills when its price changes mid-period, as Stripe's `proration_behavior` on that change. `create_prorations` (Stripe's default) or `none` (also what classic billing mode does). Absent keeps pricelab's own gauge rule (see "Gauges" below). Fixed fees stay prorated by days whatever it says.
- **Minimum:** a minimum spend for each billing period, of usage or of everything. A shortfall is a "Minimum top-up" line. When the term cuts a period short, the minimum is prorated by days. The top-up does not count toward a yearly commit.
- **Commit:** a minimum spend for each contract year (a ramp, when the years differ). The shortfall is a true-up at the year end. "No minimum" is a contract with no minimum and no commit.
- **Prepaid credits:**
  - A pack each period, sold at a price.
  - Used first, oldest first.
  - Kept for `rollover` more periods.
  - Held up to `max_balance`. Past that, the part of a grant that does not fit is forfeited.
- **Bands:** yearly volume bands, for example 500, 2,000, 5,000 and 10,000+ units a year. `pricing` is a contract parameter:
  - `illustrative` (the default): the bands are a guide for people and never change the price.
  - `priced`: the band the contract year has reached by a period's end sets that period's rate.
  - A band is never a minimum.

### hierarchy: an account and its tenants

`account` lists the end tenants a customer serves. Usage records carry a tenant. Units roll up across tenants or round per tenant. Tiers can be picked by the active tenant count. Charges can bill one line per tenant.

## money and rounding

- **Amounts** are integer cents (`i64`).
- **Rates** are integer millionths of a cent. In JSON they are dollar strings with up to 8 decimals, for example `"0.81"` or `"0.000054"`.
- **Quantities** are integer millionths of a unit. In JSON they are strings, for example `"500.823"`. JSON numbers are also read.
- **Exact amounts:** a line's amount is first worked out with no loss (an i128 at a trillionth of a cent). It is then rounded **once per invoice line** with the contract's `rounding`: `half_up` (the default, half away from zero), `half_even`, `up` or `down`.
- **Discounts** come off the exact line amount, not the rate. 15% off $0.15 per 1M tokens on 1,000,000,000 tokens is $127.50. A rounded discounted rate shows only in the words.
- **Stacked discounts** stay exact however many there are: each is kept as a reduced fraction, the line is multiplied out in a whole number with no size limit, and rounded once. Seven 0.01% discounts on a one-cent line bill 1 cent. `Error::Overflow` only when the rounded line does not fit in 64 bits of cents.
- **Bad input is an error, never a panic or a wrong bill:** negative rates, amounts, caps and usage are refused (`Error::Invalid`). A sum or a quantity too large for 64 bits is `Error::Overflow`. Nothing is cut to the largest number.

## how a contract is billed

`statement(contract, usage, to)` bills every period that has ended by `to`.

1. **Periods** follow the anchor and `every_months`, cut to the term.
2. **Splits:** a period is split where an override window starts or ends, and at a contract-year boundary. For example, a discount that ends on 16 March bills 1 to 15 March at the contract rate and the rest of March at list price.
3. **Fixed fees** are prorated by days of the nominal period. A contract that starts on 15 January pays 17/31 of January.
4. **Usage**, per charge, in this order:
   1. The allowance comes off first.
   2. Then credits, oldest grant first.
   3. Then the price.
   - Tiers count every unit billed in the whole period, across its splits.
   - **Gauges** across a price change follow the contract's `billing.proration`:
     - **Absent** (pricelab's own rule, and every contract written before the field): a gauge bills one count per period at one price. A `last` gauge bills its final count at the price in effect at the period end. A `max` gauge bills its peak at the price of the split where the peak was reached (the earliest split if tied). The allowance and credits come off that one count, so a gauge that falls never bills a line below zero. This is **not** what Stripe bills by default: it matches Stripe only for `none` (or classic billing) when a value is reported after the change.
     - **Price segments.** With `proration` set, the period is cut at the instant the charge's Stripe Price changes: where an override that sets its price (`rate`, `price`, `amount`) starts or ends, at its `from_time` or `until_time` when it has one. A discount is a coupon on the same Price, so a discount that starts or ends is not a cut. Two overrides with equal terms are two Prices, so the cut stays: $1.00 then a second $1.00 Price, with 7 then 3 agents, bills 7 x $1.00 + 3 x $1.00 = **$10.00**. Each event goes to the segment its day and `time` fall in. An event with no `time` on the day of a swap at a time of day could be on either side, so the statement is refused with an error that names the day. A counter (`sum`) is cut by day, so two swaps of its Price on one day, or one at a time of day on a period's first day, are refused too.
     - **`create_prorations`** (Stripe's default, flexible billing mode): the period is cut where the charge's Price changes. Each price segment of a `last` gauge bills the last value reported inside it, at its own price, priced alone (its own tiers; the period's allowance comes off its own count). A segment with no value bills 0: Stripe carries nothing forward. So a gauge re-reported after a change bills in both segments. Example: 10 and 7 agents at $1.00, swap to $5.00, then 3: 7 x $1.00 + 3 x $5.00 = **$22.00**. With nothing reported after the swap: 7 x $1.00 + 0 = **$7.00**.
     - **`none`** (Stripe's `none`, and classic billing mode): only usage after the period's last Price change is billed, at the new price. The new Price aggregates only the events after the swap, before any unit rounding: with 10 calls to a unit rounded up, 1 call before and 1 after the swap bill 1 unit at the new price, not ceil(2/10) - ceil(1/10) = 0. The same gauge bills 3 x $5.00 = **$15.00**; with nothing reported after the change it bills $0.00. Counters (`sum`) also drop their usage before the change.
     - **`max`** is a legacy Stripe shape (Billing Meters offer only `sum`, `count` and `last`), so it keeps the absent rule whatever `proration` says.
     - A split with no Price change (a contract-year cut, or a discount that starts or ends) is not a segment. A `last` gauge segment takes the discount in effect at its start. That, and the allowance per segment, are not checked in a Stripe sandbox.
     - The same run as Stripe saw it, all on one day: 10 at 10:00 and 7 at 10:05 UTC, the swap at 10:10, 3 at 10:15. `create_prorations` bills **$22.00**, `none` **$15.00**; with nothing after the swap **$7.00** and **$0.00**.
     - Sources, read 5 December 2026: [update prices mid-cycle](https://docs.stripe.com/billing/subscriptions/usage-based/manage-billing-setup.md) ("Pre-swap usage is rated at the old price"; with `none` "the pre-swap amount isn't charged"; on classic billing "pre-swap usage is ignored entirely"), [meter aggregation](https://docs.stripe.com/billing/subscriptions/usage-based/meters/configure.md) (sum, count, last), [the default `proration_behavior`](https://docs.stripe.com/api/subscriptions/update.md) (`create_prorations`), [billing modes](https://docs.stripe.com/billing/subscriptions/billing-mode.md) (flexible is the default from API version 2025-09-30.clover). The docs show `sum` only; the `last` per-segment rule and "no carry-forward" come from a Stripe sandbox run of a `last` meter across a price swap the same day. That tiers and the allowance apply per segment is read from "rated at the old price" and the allowance mapping (a first graduated tier at 0 on each price); it was not run in the sandbox.
     - Nothing in this layer reads Stripe subscriptions into contracts yet: `billing.proration`, the window times and the usage times are set by whoever writes the contract and the usage. `Proration::from_stripe(proration_behavior, billing_mode)` is the mapping such a reader must use (the API layer will): `classic` mode or `none` is `none`; anything else, or nothing said, is Stripe's default `create_prorations`. `price_window`, which replay and what-if use today, sets no proration.
5. **Caps** add a negative line. A **minimum** adds a top-up line when the period's spend is under it.
6. **Commit true-up:** at a contract-year end, the shortfall is billed. When the term ends mid-year, the commit is prorated by days.
7. **Fixed fees in advance:** the invoice on a period's first day has that period's fixed fees and the previous period's usage. The last period's usage is billed on the day that period ends, also when the contract runs on past `to`. If it bills nothing, there is no invoice for it yet.

`price_window(plan, usage, from, to, rounding)` prices one window with no proration. Replay and what-if use it.

`explain(contract, usage, to)` gives the contract and its invoices in plain words, with the customer's numbers.

## Stripe mapping

Replay asks Stripe's invoice preview for the amount when Stripe has a native object for every block ("priced by Stripe"). When it does not, pricelab works out the amount and names the Stripe objects that would bill it ("computed by pricelab, mapped to Stripe"). `stripe::map(contract)` gives this table for one contract. `priced_by` gives the verdict.

| block | native | Stripe objects | note |
|---|---|---|---|
| flat fee | yes | a licensed price with `unit_amount` | quantity 1 |
| seats, per unit or tiers | yes | a licensed price, quantity = seats | stair tiers map to volume tiers with `flat_amount` and `unit_amount` 0 |
| raw meter, `sum`: per unit, package, graduated, volume | yes | a billing meter (sum) and a metered price | package uses `transform_quantity` |
| raw meter, `last` | no | a licensed price whose quantity pricelab sets each period | Stripe's `last` meter bills each price segment's last value, with no carry-forward; pricelab bills the same when the contract sets `billing.proration` |
| raw meter, `max` | no | a licensed price whose quantity pricelab sets each period | Stripe Billing Meters have no `max` (legacy usage records only) |
| derived unit, `exact` at 6 decimals, per unit, rolled up | yes, when the per-event rate is exact | a billing meter on the raw events and a metered price with `unit_amount_decimal` | $0.81 per 15,000 = $0.000054 per event |
| derived unit, `exact` at fewer decimals | no | a metered price on a meter pricelab feeds with units | Stripe does not round units to 4 decimals |
| derived unit, `up` or `down`, rolled up, per unit or package | yes | a metered price with `transform_quantity` (divide_by, round) | Stripe divides the period's total and rounds once |
| derived unit, `nearest`, per tenant, or with tiers | no | a metered price on a meter pricelab feeds with whole units | |
| active tenants | no | a licensed price whose quantity pricelab sets | Stripe has no count of distinct tenants |
| credits (weighted meters) | no | a billing meter fed with credit-burn events by pricelab | |
| tier picked by another unit (`select_by`) | no | subscription schedule phases, one per band change | |
| allowance per period, per unit or graduated | yes | a first graduated tier at 0 | |
| allowance per seat | no | a first tier at 0, its edge set by pricelab each period | |
| allowance per contract year | no | a credit grant worth the allowance, expiring at the year end | Stripe tiers reset each period |
| cap | no | a negative invoice item | Stripe has no cap on a metered price |
| per tenant lines | no | one invoice item per tenant | |
| discount for part of the term | yes, when it starts and ends on period boundaries | a coupon with duration `repeating`, or schedule phases | mid-period: pricelab splits at the day, Stripe would prorate |
| contract rate, custom tiers, ramp, step-up | yes, on period boundaries | subscription schedule phases | as above |
| minimum per period | no | a one-off invoice item for the top-up each period | Stripe has no minimum spend on a subscription period |
| commit and true-up | no | a one-off invoice item at each contract year end | Stripe Billing has no yearly usage minimum |
| prepaid credits with rollover and a cap | no | billing credit grants with `expires_at`, and a licensed price for the pack | Stripe grants hold money, not units, and have no balance cap |
| bands, illustrative | yes | subscription metadata only | nothing is billed for a band |
| billing rhythm | yes | `billing_cycle_anchor`; licensed prices in advance, metered in arrears | Stripe prorates by the second and pricelab by the day, so a prorated line can differ by a cent |

## in replay

- A model's tier made of components (all of pricelab's own drafts) stays on Stripe's invoice preview, exactly as before.
- A tier with an engine price book (`tier.engine`) is priced by the engine for each customer-month. Its model result says `"priced_by": "pricelab"`. When the field is left out, the model was priced by Stripe.
- Engine amounts are in US dollars. A customer who pays in another currency is converted at Stripe's rate, with no local price level.
- Switch refuses a model with an engine tier and changes nothing. Building Stripe prices from an engine price book is not done yet.

## in the ontology

The ontology has a `pricing` book: `units`, `plans` (price books) and `contracts`.
- The draft holds one raw unit per Stripe meter, as Stripe shows it.
- When approving, a person adds derived units, price books and contracts.
- An edit to a raw unit that Stripe shows is ignored.
- Every unit must read a meter the ontology knows (a feature, or `seats`).
- Every price book and contract must pass the engine's checks.
- `pricing_words` puts the book in plain words.

## the fixtures

`pricelab_pricing::fixtures` has seven contracts. The customers are made up. Each one is billed to the cent in `server/pricing/tests/fixtures.rs` and kept line by line in `server/pricing/tests/golden/`.

| fixture | the deal | checked to the cent |
|---|---|---|
| 1 enterprise | 1 unit = 15,000 api requests (about 750 dashboard views), monthly in arrears on actual units at calendar month end, $0.81 (10% off the $0.90 list) for the initial term only, illustrative bands 500 / 2,000 / 5,000 / 10,000+ a year, no minimum, 3 tenants | 7,512,345 requests = 500.823 units = $405.67; no usage = $0.00; 500 units after the term at list = $450.00; exactly at a band edge; the term ends mid-month; the discount ends mid-month ($81.00 + $90.00); each rounding mode (exact 4 decimals $405.38, up $405.81, down and nearest $405.00); priced bands |
| 1b tenant tiers | the same deal with custom volume tiers by active tenants: up to 25 at $0.81, up to 100 at $0.75, then $0.70 | 30 tenants, 100 units = $75.00; 25 tenants = $81.00 |
| 2 seat + overage | $500 platform and $40 a seat in advance, 1,000 tasks included per seat, $0.02 a task in arrears, starts mid-month | first bill prorated 17/31 = $493.54; $946.90 with January's overage; at the allowance = $0.00 overage |
| 3 volume | 0 to 10,000 calls at $0.010, to 100,000 at $0.008, past that $0.006 | at the edge $100.00; one past it $80.01; 250,000 = $1,500.00; with a $1,000 cap; with a $150 monthly minimum (top-ups of $50.00 and $69.99, $75.00 for a half month) |
| 4 prepaid credits | 1,000 credits a month for $100, one month rollover, 1,500 most held, $0.12 past them | rollover used first; 400 over = $48.00; 500 forfeited at the cap; 800 expired |
| 5 ramped commit | $0.05 a job, $12,000 then $18,000 a year committed, $0.045 from year 2 | $3,000 true-up in year 1; $720 in year 2; a term that ends mid-year prorates the commit by days ($1,292.47) |
| 6 gauges | running agents billed two ways on one meter: the month-end count (`last`, 5 included) and the peak (`max`), $2.00 an agent, $3.00 from 16 January to 16 February | January rises 4 to 9: $12.00 (4 past the allowance at the month-end $3.00) and $27.00 (peak 9 at $3.00); February falls 12 to 6: $2.00 (1 at the month-end $2.00, no negative line) and $36.00 (peak 12 reached at $3.00). No `proration` set, so pricelab's own gauge rule; with Stripe's default `create_prorations` February's `last` line would be 7 x $3.00 + 1 x $2.00 = $23.00 |

`fixtures::stripe_gauge_cases()` adds seven contracts of a `last` gauge across a swap from $1.00 to $5.00, each with `billing.proration` set. The first three spread the run over days, with the swap on 16 January: `create_prorations` with 10, 7, swap, 3 = $22.00; `none` with the same usage = $15.00 (and $0.00 in a February whose swap back on the 16th has no value after it); `create_prorations` with nothing after the swap = $7.00. The last four are the run as Stripe saw it, on 5 January with the swap at 10:10 UTC: $22.00 and $15.00, and with nothing after the swap $7.00 and $0.00. Their golden files are `stripe-gauge-*.json`.

To change a golden file after an intended change, run the command below and review the diff:

```
PRICELAB_UPDATE_GOLDEN=1 cargo test -p pricelab-pricing --test golden
```

Property tests (`tests/props.rs`, proptest) check these rules for random input:
- A derived unit bills raw × rate / per, rounded once.
- Splitting usage across days never changes a bill.
- Graduated tiers never bill less for more.
- Volume tiers bill every unit at one rate.
- A discount never raises a bill.
- Any stack of up to 10 discounts on any line up to $10M is the exact amount rounded once, half up (checked against a decimal-digit reference).
- An allowance takes exactly its units off the top.
- Rates and quantities survive JSON.
