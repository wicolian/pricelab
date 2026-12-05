# behaviour changes

What a self-hoster or an app calling pricelab sees change, newest first.

## workspace api keys (layer 3, tenancy)

New, off by default:

- `GET /api/keys`, `POST /api/keys`, `DELETE /api/keys/{id}`: per-workspace api keys. A key is `pl_live_` or `pl_test_` plus 43 base62 characters (32 random bytes). pricelab stores the first 12 characters and `HMAC-SHA256(PRICELAB_KEY_PEPPER, key)`, and shows the full key once, in the create answer. A key is found by its first 12 characters and checked with a constant-time HMAC compare.
- Scopes: `ingest:write`, `policy:read`, `ontology:read`, `read`. No scopes given means `ingest:write policy:read ontology:read`.
- Keys are on only when `PRICELAB_KEY_PEPPER` is set (32 or more characters). Without it the server starts as before, `POST /api/keys` answers `503 keys_off`, and a key-shaped bearer on a key route answers `503 keys_off` too (the legacy token works as before). A pepper shorter than 32 characters stops the server at start with a clear message; only a server that sets this new variable can see that.
- A key's workspace always comes from the key. These routes take a key as `Authorization: Bearer <key>`: `POST /api/audr`, `POST /api/cost-events` (`ingest:write`); `GET|POST /api/harness/check`, `GET /api/harness/rule` (`policy:read`); `GET /api/ontology` (`ontology:read`); `GET /api/analysis`, `GET /api/sources` (`read`).
- Answers for a key: unknown `401 invalid_key`, revoked `401 key_revoked`, another workspace named in the request (the `pl_ws` cookie or an `x-pricelab-workspace` header) `404 not_found`, a `pl_test_` key on a live workspace or a `pl_live_` key on a test one `403 environment_mismatch`, scope missing `403 missing_scope`. Writes with a key on the look-only demo get the same `403` as before.
- A key is bound to the Stripe account and the mode (live or test) its workspace ran on when the key was made. If the workspace later runs on another Stripe account (for example the server's own workspace restarted with another `STRIPE_SECRET_KEY`), the key answers `401 invalid_key` ("made for another Stripe account"). A key's revoke and binding are read again after a signed-in workspace is restored, before the request is let in.
- `GET /api/workspace` has a new field `api_keys` (true when keys are on).

Changed:

- **`PRICELAB_INGEST_TOKEN` reaches the server's own workspace only.** With no workspace named (every SDK and curl call), nothing changes. Before, a caller with the token who also sent a visitor's `pl_ws` cookie wrote into, and read from, that visitor's workspace. Now that request gets `404 not_found` and nothing is written. The token is read once at start instead of at each request (same value, since the environment does not change while the server runs). The server logs one line at start saying the token is the legacy path.
- **A bearer that starts with `pl_live_` or `pl_test_` is always read as an api key** on the routes above, unless it is exactly the configured `PRICELAB_INGEST_TOKEN`. Before keys existed, a server with no ingest token ignored any bearer. Now an unknown or revoked key is refused with `401`, never let through as an anonymous call.
- **With `PRICELAB_INGEST_TOKEN` set, managing the server's own workspace's keys needs that token as the bearer**, so a key never opens more than the token did. With no ingest token the server's own workspace stays open for key management, like every other write on it (the self-host rule), and the server logs one warning at start when keys are on and no token is set. A key made in that open state stops working once `PRICELAB_INGEST_TOKEN` is set: `401 invalid_key`, "This key was made before an ingest token was set; make a new one with the token". A browser manages its own visitor workspace's keys with its session cookie. An api key cannot manage keys (`403`). The look-only demo makes no keys (`403`).
- **An api key is refused (`403`) on every route that is not a key route**: the browser routes that act on the cookie's workspace or the server's own (`/api/state`, `/api/connect`, `/api/disconnect`, `/api/auth`, harness rule and ontology writes, source runs, the MCP token, and every other `/api/...` route of the app), and the Stripe sign-in callback. A browser sends no bearer, so the app is not touched; the legacy token and any other bearer pass as before.
- **The `Bearer` scheme is read in any letter case** (`bearer`, `BEARER`), the same way for keys, key management and the legacy token. For a key, spaces around it are dropped. The legacy token is compared byte for byte as before keys existed (`Bearer` plus one space plus the exact `PRICELAB_INGEST_TOKEN`, a leading space in the token included); only the scheme's letter case is new. So every legacy token that worked before still works, and it is accepted in more spellings than before, never fewer. A key typed in capitals (`PL_TEST_...`) is still read as a key and refused, never as another login.
- **An `Authorization` header the server cannot read with certainty is refused with `400`** before any workspace is picked: two or more `Authorization` fields in one request, or a field with bytes that are not text. Before, the server read only the first field (or, for bytes that are not text, read no credential at all) and went on to the cookie's workspace or the server's own. This holds on the key routes and on every browser route. A request with no `Authorization` header is unchanged (no credential), and so is a single readable field.
- **Disconnect closes a workspace for good**, also one signed in with Stripe: its api keys and its sign-in session record are deleted with its database, so no key can bring it back. Connecting another workspace in the same browser closes the old one the same way.
- **Idle eviction (6 hours) keeps a signed-in workspace's database and keys.** It only leaves memory and comes back from its session when the browser or a key returns. A workspace made from pasted Stripe keys cannot come back, so an idle one is still closed for good, keys and all.
- **Signing in with Stripe to the same account in the other mode (test after live, or live after test) gets its own workspace and database.** Before, it reused the first mode's workspace, so live and test data mixed. A session restores a workspace only while the account's sign-in still points at it.
- **Visitor workspaces no longer inherit the server owner's `pricelab.config.json`.** A visitor's source run uses the default customer mapping (no rules, allocate shared cost by metered usage) instead of the owner's mapping rules and allocation, and the pricing context form no longer suggests the owner's pricing page and competitors to a visitor. The server's own workspace reads the file as before. Nobody is refused by this.

Unchanged:

- Requests with no bearer: same workspace (cookie, else the server's own) and the same checks as before, including `401 Bad ingest token` when the ingest token is set.
- Requests with the legacy token or any non-key bearer on the browser routes: as before.
- The MCP token, the owner token, the demo rules and the database file for cost.

## money levers (levers layer)

New, off by default:

- `GET /api/levers`: money found for the workspace, a line per lever, and every finding with its state. On only when the server runs with `PRICELAB_MONEY_LEVERS=on`. With the switch off the route answers `404` and nothing else changes. Before a margin check it answers `409 Check margin first`. `?refresh=1` runs the levers again; otherwise the last run is reused while it read the current snapshot at the same target.
- It reads Stripe with GETs on a read only client (subscriptions with discounts, coupons, trials, open invoices of past due customers, meters, invoice lines of usage prices, daily meter totals) plus invoice previews with and without a discount, which change nothing. Nothing writes to Stripe.
- Five levers: L1 below target margin, L4+L7 usage recorded but not billed, L5+L11 discounts, coupons and trials past their term, L10 unpaid customers still burning AI cost, L12 a cheaper model for losing customers. A lever with no data says `no_data` and what fixes it; it never shows $0 as if it had looked.
- L1 counts only the loss below zero (cost minus billed over the window); short of target is shown under L1, never added. A month is each lever and customer's window total divided by the months, rounded down to the cent.
- It stores the last run under the `levers` key and the marks people set (open, actioned, recovered, dismissed) under `lever_marks` in the workspace database.

Review fixes (each dollar is right or not counted):

- L4+L7: records and meter totals are kept per UTC day, but a billing period starts at the subscription's anchor time. A gap is now found only when the days wholly inside the period hold more than was billed, and it is valued at that least amount. When the period is not whole days the finding is an `estimate` and says why. Before, the bucket moved up to a day later and could show billed usage as not billed, labelled `confirmed`.
- L4+L7: a Stripe `sum` meter (it adds a value per event: tokens, minutes, credits) is no longer compared with record counts; the lever notes "different unit". `count` meters are compared, and a `sum` meter only when its event name is in the new optional `PRICELAB_COUNT_METERS` (comma separated), which says its value is a count of operations. The seed's agent runs meter sends one event per batch with the run count as its value, so to see L4+L7 on a seeded workspace set `PRICELAB_COUNT_METERS=pipwick_agent_run`.
- L4+L7: a usage price billed per package of units (`transform_quantity`, for example $5 per 100 runs) has no per unit rate, so its gaps are not priced. Before, each unit was valued at the package price.
- L4+L7: when gaps are found but none has a price, the lever is `no_data` with a fix step, not `clean` at $0.
- L5+L11: a discount past its term counts only from the later of the term end and the discount's start, and stops at the discount's end.
- L5+L11: a 100% coupon counts what it takes off (Stripe's preview without it minus with it), not the whole bill, so a paid add-on is not counted. With no preview it is not priced and is listed in the notes. Only a `forever` coupon counts; a `once` coupon is used up on its first invoice.
- L5+L11: the next invoice preview is used for past months only when the invoices since the term (or the coupon) took off the same amount (one more invoice list read per customer with such a discount). Otherwise the months fall back to an `estimate`.
- L5+L11: the preview stands for a month only when every item of the subscription bills every month (`interval=month`, `interval_count=1`). On a quarterly, yearly or weekly plan the preview is a whole period, so no preview is asked for: a discount past its term or a 100% coupon there is not counted and is listed in the notes ("billed every 12 months; not counted yet"); with nothing else found the lever is `no_data`. Before, a yearly plan's whole year of discount was counted as one month and labelled `confirmed`.
- L5+L11: the `no_data` reason and fix step say the real causes (a discount that changes with usage, tax on the invoice, a plan not billed every month) instead of "run the levers again". Wording only.
- Money found headline: when customers are below target but none loses money, it says "No money lost found. N customers are below your X% target: $Y a month to reach it, not counted." instead of "Every checked lever is clean".

Changed:

- **The seed** writes one fictional customer per lever: a coupon with `pricelab_term_end` 30 days after the start, a 120 day trial, a card declined a month early, an agent runs add-on whose meter gets 90% of the runs, and agent runs as one AUDR record per run on two models (no longer as cost events for those customers). The catalog gets one usage price, the agent runs add-on. The seed was not run against Stripe in this change.
