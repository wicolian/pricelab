# pricelab inside the Stripe Dashboard: a Stripe App plan

Status: a plan. Nothing here is built or submitted yet. Checked against the Stripe Apps docs
(viewports reference, build-backend, review requirements) on 5 Dec 2026.

## Why

A founder already lives in the Stripe Dashboard. When they open a customer, they should see
"this customer costs more in AI than they pay" right there, with the fix one click away. The app
is a thin view: every number comes from the pricelab `/v1` api, which gets it from Stripe and the
AI cost records. The app computes nothing.

## Views

| Viewport | Where it shows | What it shows | /v1 call |
|---|---|---|---|
| `stripe.dashboard.customer.detail` | a customer's page | billed, AI cost, margin, loss a month, costliest feature, cost basis (records or estimate) | `GET /v1/customers/{id}` |
| `stripe.dashboard.subscription.detail` | a subscription's page | what the recommended draft would bill this customer, from the last Stripe-priced replay | `GET /v1/replays/latest` |
| `stripe.dashboard.customer.list` | the customers page | how many customers lose money and the money lost a month, with the worst three | `GET /v1/margin`, `GET /v1/customers?losing=true&limit=3` |
| `stripe.dashboard.home.overview` | the Dashboard home | one line: "N customers lose $X a month" and how sure that is (coverage) | `GET /v1/margin` |
| `stripe.dashboard.fullpage` | the app's own page | drafts side by side, the replay, and the switch: propose, then an owner or admin confirms | `GET /v1/drafts`, `POST /v1/switches`, `POST /v1/switches/{id}/confirm` |
| `settings` | app settings | connect the workspace, the digest (weekly email or Slack), webhooks | `GET/PUT /v1/digest`, `GET/POST /v1/webhooks` |
| `onboarding` | after install | the four setup steps and the next one | `GET /v1/onboarding` |

The switch in the full page keeps the two steps of the api: the proposal shows the exact diff
(customer, pays now, would pay), and the confirm button is only there for an owner or admin. If
the proposer is the only owner or admin, the confirm is recorded as self-approved in the audit log.

## How the app talks to pricelab

- The app's UI extension sends each call with a `Stripe-Signature` header from
  `fetchStripeSignature()`, and puts `user_id` and `account_id` in the body. pricelab checks it with
  the app secret (`absec_...`) the same way Stripe documents (`verifyHeader` on the raw body).
- pricelab maps the Stripe `account_id` to its workspace (the same mapping Continue with Stripe
  uses today) and the Stripe user to a member. The member's role decides, exactly like a
  `plm_` member token: viewers read, finance proposes, owners and admins confirm.
- Needed in pricelab before the app (not in this PR): one route family that accepts the Stripe
  signature as a credential (`Stripe-Signature` in, a gate `Caller` out), and the account to workspace
  lookup. The `/v1` handlers do not change: they already take a `Caller`.
- No cookies: the app sandbox cannot keep them. Sessions are keyed by the signed user and account.

## Stripe API access the app asks for

Read only, each with a purpose line in `stripe-app.json`: customers (`customer_read`),
subscriptions, invoices, products and prices, and billing meters. The exact permission ids are
taken from the permissions reference when the manifest is written. Write permissions (subscription
schedules, prices) are asked for only for the switch, and the install screen says why. pricelab's
own Continue with Stripe flow already splits read at sign-in and write at the switch; the app keeps that.

## Manifest outline

```json
{
  "id": "com.pricelab.margin",
  "name": "pricelab",
  "version": "0.1.0",
  "icon": "./icon.png",
  "distribution_type": "public",
  "sandbox_install_compatible": true,
  "permissions": [
    {"permission": "customer_read", "purpose": "Show each customer's AI margin on their page"}
  ],
  "ui_extension": {
    "views": [
      {"viewport": "stripe.dashboard.customer.detail", "component": "CustomerMargin"},
      {"viewport": "stripe.dashboard.subscription.detail", "component": "SubscriptionDraft"},
      {"viewport": "stripe.dashboard.customer.list", "component": "LosingCustomers"},
      {"viewport": "stripe.dashboard.home.overview", "component": "LossLine"},
      {"viewport": "stripe.dashboard.fullpage", "component": "Pricing"},
      {"viewport": "settings", "component": "Settings"},
      {"viewport": "onboarding", "component": "Onboarding"}
    ],
    "content_security_policy": {
      "connect-src": ["https://api.pricelab.example/v1/"],
      "purpose": "Read margin, drafts and replays from pricelab, and send a switch for confirmation"
    }
  }
}
```

The host in `connect-src` is a placeholder until the hosted api has its own name.

## What Stripe review needs

- Test credentials for a sandbox account that can run the install flow, with the demo business
  (pipwick) seeded, so a reviewer sees a losing customer on the first customer page they open.
- A privacy policy and a support contact; the app's listing says it reads billing data and AI
  cost, and never moves money without an owner or admin's confirmation.
- Every permission with a purpose that matches what a view shows.
- Real loading, empty and error states in each view (no data yet, sync running, not connected).
- Works in sandboxes (`sandbox_install_compatible`), so a founder tries it before live data.

## Order of work

1. The Stripe-signature credential and account mapping in the server, with boundary tests (a
   signature for another account is refused, a viewer cannot confirm).
2. The customer detail view, then the home line. Both are reads.
3. The full page with propose and confirm.
4. Listing, screenshots, test account, then submission. Submission is a separate decision.
