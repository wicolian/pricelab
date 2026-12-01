# pricelab: the 3 minute demo

Setup before you walk on stage: `docker compose up`, the tutorly demo seeded (`docker compose run --rm pricelab seed`), one margin check, models suggested, one replay done. Open the browser on Margin, light theme, "Under the hood" open. Keep a second tab on the Stripe dashboard (Billing, Subscriptions) in the same sandbox.

The live parts in the demo are real calls: the replay runs about 25 seconds and the switch about 90 (most of it is Stripe counting usage and advancing a test clock), so start them while you talk. To reset to a clean sandbox: `docker compose run --rm pricelab seed` (about 7 minutes).

## 0:00 to 0:25, the problem

> "Every AI company prices like SaaS and pays like a utility. tutorly is an AI tutoring app with 45 customers on flat plans and unlimited AI. pricelab read their Stripe account: 90 days of invoices, four billing meters, and the AI cost each customer burned."

Point at the black card: **7 customers cost more in AI than they pay, $1,488 a month leaking.** Point at the gross margin: **46.6%**, against 70 to 80% for normal software.

## 0:25 to 0:50, where it leaks

Scroll to "Where the margin goes". Voice minutes and tutor sessions, red is spend on loss-makers. The plan table: School is at 15%.

> "Metronome holds the token-level cost ledger. This card is read straight back from Metronome, by model."

Point at the customer list: the cost bar running past the tick on Yewbridge School.

## 0:50 to 1:20, three models, by AI

Click **Fix the pricing**. The AI card says which model to start with and why, in plain words, citing the numbers. Generate it before going on stage; the wording differs a little between runs.

> "Seat plus overage, unified credits, and pay per output. Stripe's own pricing post argues credits and outputs beat token passthrough. pricelab tests that claim on this business."

## 1:20 to 1:55, replay with Stripe's math

Click **Replay on real customers**, then **Replay the last 90 days**. Watch the counter and the side panel fill with `create_preview` calls.

> "For every customer, every month and every model, Stripe prices the real bill. 405 invoice previews. None of these numbers is pricelab's math."

When it lands, click **Unified credits**: **46.6% to 65.2% margin. 7 loss-makers to 0. 23 of 45 bills do not change.** Point at seat plus overage: a bit more margin, but it raises 33 of 45 bills. That trade is why credits wins.

## 1:55 to 2:40, the safe switch

Click **Switch customers**. The 7 loss-makers are already picked. The "First bill" column shows the cap.

> "They finish the month they paid for. The new price starts at renewal through a subscription schedule. And where a bill would jump, a credit grant keeps the first new one near one and a half times the old one, never below what they cost. Nobody gets a $7,000 surprise."

Click **Switch 7 customers**, then **Go live in Stripe**. Talk over the log: meter, products, prices, schedules, credit grants, Metronome rate card.

> "To prove the first bill, a twin of the worst customer, with last month's real usage, jumps a month ahead on a Stripe test clock."

## 2:40 to 3:00, the win

The receipt prints: the real paid invoice from Stripe ($2,266 for usage that cost $1,983 and used to bill $899). The black card: **live in Stripe, margin 46.6% to 63.7%, losing money 7 to 0.** Under it: the one meter event the app sends from renewal.

Switch to the Stripe tab and refresh Subscriptions: the schedules are there.

> "pricelab bills itself the same way: one credit per customer checked, on Billing Meters and Credit Grants, with Checkout top-ups and auto top-up. This demo used about 190 of them."

## If something fails on stage

- No network: everything already run is cached, so Margin, Pricing and Replay still show. Skip the live switch and show the last run on the Switch page.
- Replay errors on a rate limit: press Replay again, previews retry with backoff.
- The test clock is slow: keep talking about the schedule and the cap; the receipt appears when Stripe finishes.
