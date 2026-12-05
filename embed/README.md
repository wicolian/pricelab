# @pricelab/embed

Offer billing and AI usage inside your application. The React and web component entry points render the same isolated views. The web component entry point has no runtime dependencies.

## Connect your host

1. Generate a base64-encoded 32-byte secret with `openssl rand -base64 32`. Set `PRICELAB_EMBED_SIGNING_KEY` in the pricelab server's environment. Give each server behind the same API origin the same key. Rotating it expires all issued embed tokens.
2. An owner or admin enables the workspace's `embed` flag. The customer view also needs `embed_end_customer`. The saved ledger check also needs `ledger_check`, `money_levers` and a key made by an active owner, admin, or finance member. Enable `approvals` to show customer changes with a confirmed switch and a saved schedule. All flags start off.
3. Make a workspace API key with the `embed` scope and keep it on your application server. The `embed` scope only mints embed tokens for the read-only views. It opens no other route, and pricelab refuses a key that holds `embed` together with `switch:write`, `switch:approve` or `quote:write`, so an embed key never moves money.
4. Authenticate the visitor on your server and authorize their access. For a customer token, look up their Stripe customer ID in your own data. For an admin token, verify their access to the workspace's billing views. Use your configured web origin for the audience. Send the returned embed token to that browser session.

Your backend calls `POST /v1/embed/tokens` with `Authorization: Bearer <workspace-key>` and a JSON body.

```json
{ "audience": "https://app.example.com", "customer": "cus_example", "ttl_minutes": 5 }
```

Omit `customer` to issue a workspace view token. The API returns HTTP 201 with `token`, `expires_at` (Unix seconds), `workspace` (a public handle), `audience`, and `customer`. The default is 5 minutes, with a range of 1 to 15. Use an exact HTTPS origin, including any non-default port. HTTP loopback is available for local development. Send `Cache-Control: no-store` on your token proxy as well.

For a customer to ask about their own editable draft invoice, the host must opt in with `"question:create": true` and a key with `embed` and `write` made by an active owner, admin, or finance member. A question is a note for your finance team. It moves no money: it never issues a credit or changes a price. This option uses the SQLite key maker store and is unavailable in the public demo. Stripe invoice previews display as estimates. The question control appears on an actual draft invoice. The first question per invoice line is kept, including when a submission is retried. The host's finance team can see and act on questions in pricelab.

## React

```tsx
import { CustomerUsage, type EmbedConfig } from '@pricelab/embed'

const config: EmbedConfig = {
  apiBase: 'https://billing-api.example.com',
  supportUrl: 'mailto:billing@example.com',
  async getToken({ signal }) {
    const response = await fetch('/billing/session', { method: 'POST', signal })
    if (!response.ok) throw new Error('Could not open billing')
    return response.json()
  },
}

export function Usage() {
  return <CustomerUsage config={config} theme="light" />
}
```

The other exports are `Margin`, `Ledger`, `Ontology`, `Pricing` and `Harness`. Pass the `appUrl` prop inside `config` to add an “Open in pricelab” link. Keep the config reference stable. For a review of a proposed change, `CustomerRehearsal` takes a typed `preview` from your authorized host preview operation and renders the same customer card with questions disabled. The server side of a rehearsal sits behind the `switch_rehearsal` flag, which starts off.

When the approved switch's replay has no row for the customer, “What changes for you” names the new plan and its start date and says that a bill comparison isn’t available, instead of showing amounts.

## Web components

```html
<pricelab-customer id="billing" theme="light"></pricelab-customer>
<script type="module">
  import '@pricelab/embed/elements'

  document.querySelector('#billing').config = {
    apiBase: 'https://billing-api.example.com',
    supportUrl: 'https://app.example.com/support',
    async getToken({ signal }) {
      const response = await fetch('/billing/session', { method: 'POST', signal })
      if (!response.ok) throw new Error('Could not open billing')
      return response.json()
    },
  }
</script>
```

Use a bundler or an import map to resolve the package import. Available tags are `pricelab-margin`, `pricelab-ledger`, `pricelab-ontology`, `pricelab-pricing`, `pricelab-harness` and `pricelab-customer`. Assign `config` as a JavaScript property. To rehearse in a native host, assign `preview = { data, locale, supportUrl }` to the customer element. Never put a credential in markup or a URL.

The component calls `getToken` at first use. On expiry or a 401 it dispatches `pricelab-token-expired` and calls `getToken({ reason: 'expired', signal })` once for the request. The event carries no credential. When renewal fails the view shows a retry and the configured support link. Changing the config or removing the element aborts outstanding component requests. The host must recheck authorization each time it issues a token.

Use the `light`, `dark` or `auto` theme. The default is `light`. `auto` follows the visitor's operating system setting (`prefers-color-scheme`), not your page, so set `light` or `dark` to match a page with a fixed theme. Use the CSS variables `--pricelab-surface`, `--pricelab-subtle`, `--pricelab-text`, `--pricelab-muted`, `--pricelab-border`, `--pricelab-accent`, `--pricelab-accent-soft`, `--pricelab-on-accent`, `--pricelab-cost`, `--pricelab-font`, `--pricelab-space` and `--pricelab-radius` on a host ancestor or element. Use a foreground and background pair with sufficient contrast. Shadow DOM isolates ordinary host selectors. CSS variables are the styling interface.

## HTTP contract

Treat the embed token as a bearer secret, like a session cookie: anyone who holds it can read that view until it expires. The audience stops other browser origins from using it, not servers, because a non-browser client can send any `Origin`. Keep the lifetime short and send the token only to the visitor it was issued for.

Embedded requests use the embed bearer, `x-pricelab-embed-audience` with the exact host origin and, optionally, `x-pricelab-workspace` with the returned handle. The browser sends its own `Origin` on cross-origin requests. Requests use no cookies. Session cookies carry no authority on these endpoints.

| Method and path | Response |
| --- | --- |
| `GET /v1/embed/{workspace}/{view}` | A typed workspace view, where `view` is `margin`, `ledger`, `ontology`, `pricing` or `harness`. |
| `GET /v1/embed/{workspace}/customers/{customer}` | The matching customer's current usage, history, approved price change if available, Stripe invoice estimate or editable draft, and their invoice questions. |
| `POST /v1/invoices/{id}/questions` | Send `{ "line_id": "il_example", "text": "What does this line cover?" }`. HTTP 201 returns the new question receipt. HTTP 200 returns the first receipt on a repeat. |

Failure statuses include 401 for invalid, expired and revoked tokens, 403 for denied scope, audience, workspace or flag, 404 for a missing customer, view or editable line, 409 for a view whose source data is unavailable, 429 when a rate limit is reached, and 503 when signing is off. Each issuing key and end customer has its own rate limit bucket, and questions use a separate, smaller write bucket. The customer view reuses its Stripe reads for up to 60 seconds per workspace and customer. Errors use the standard `/v1` error envelope. All embed responses are marked `no-store`.

Margin compares USD billing with USD AI cost. Portfolio breakdowns list the eight largest cost entries or lowest customer margins. Current period usage uses complete minutes from Stripe, with the last synchronized 90 days shown separately. The usage and invoice sections indicate upstream errors separately.

## Local demo and packaging

From the package directory, run `pnpm install --frozen-lockfile`, `pnpm build`, and `pnpm demo`. Supply `EMBED_DEMO_API_BASE`, `EMBED_DEMO_API_KEY`, and `EMBED_DEMO_CUSTOMER` through the demo process environment. The local demo middleware exchanges the key on the server. It accepts a loopback API only and is absent from the built assets. Enable demo question submission only for a test workspace with `EMBED_DEMO_QUESTIONS=1`.

The demo has plain HTML and React hosts, a theme control, and a host CSS stress test. The customer toggle opens the customer-scoped view. Run `pnpm test`, `pnpm build:demo`, and `pnpm pack` to verify the import contracts and package contents.
