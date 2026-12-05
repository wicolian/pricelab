# behaviour changes

What a self-hoster or an app calling pricelab sees change, newest first.

## money levers (levers layer)

New, off by default:

- `GET /api/levers`: money found for the workspace, a line per lever, and every finding with its state. On only when the server runs with `PRICELAB_MONEY_LEVERS=on`. With the switch off the route answers `404` and nothing else changes. Before a margin check it answers `409 Check margin first`. `?refresh=1` runs the levers again; otherwise the last run is reused while it read the current snapshot at the same target.
- It reads Stripe with GETs on a read only client (subscriptions with discounts, coupons, trials, open invoices of past due customers, meters, invoice lines of usage prices, daily meter totals) plus invoice previews with and without a discount, which change nothing. Nothing writes to Stripe.
- Five levers: L1 below target margin, L4+L7 usage recorded but not billed, L5+L11 discounts, coupons and trials past their term, L10 unpaid customers still burning AI cost, L12 a cheaper model for losing customers. A lever with no data says `no_data` and what fixes it; it never shows $0 as if it had looked.
- L1 counts only the loss below zero (cost minus billed over the window); short of target is shown under L1, never added. A month is each lever and customer's window total divided by the months, rounded down to the cent.
- It stores the last run under the `levers` key and the marks people set (open, actioned, recovered, dismissed) under `lever_marks` in the workspace database.

Changed:

- **The seed** writes one fictional customer per lever: a coupon with `pricelab_term_end` 30 days after the start, a 120 day trial, a card declined a month early, an agent runs add-on whose meter gets 90% of the runs, and agent runs as one AUDR record per run on two models (no longer as cost events for those customers). The catalog gets one usage price, the agent runs add-on. The seed was not run against Stripe in this change.
