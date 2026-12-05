# docs/site

the pricelab developer docs. static html, built by one node script with no dependencies.

```
node docs/site/build.mjs          # writes docs/site/dist, fails on a broken link, an em dash, a key-shaped string
node docs/site/run-samples.mjs    # runs the demo and offline samples (CI does both)
STRIPE_SECRET_KEY=sk_test_... bash docs/site/scripts/local-stack.sh   # starts a throwaway pricelab, runs the local samples
python3 -m http.server -d docs/site/dist 8000                         # look at it
```

- pages are `pages/*.md` with front matter (`title`, `description`, `order`, `section`). the nav follows `order`.
- the api reference is made at build time from `openapi/v1.json`, the mcp tool table from the server source, the cli
  help from `npm/cli.mjs`, the error codes, scopes and webhook events from the code. none of them can drift.
- every `sh`, `bash`, `js`, `ts` and `python` block needs a run mark: `run=demo` (the live demo, read only),
  `run=local` (a local stack), `run=offline` (no server) or `run=none why="..."`. `expect="text"` is text the output
  must hold (`a|b` for either). the runner fails on a block with no mark.
- write samples run against your own pricelab, never the demo. no keys in pages: the build fails on a key-shaped string.
- not built yet (sdk, embed, engine, levers): the page says `<span class="soon">coming</span>` and has no code sample.

`dist/` is not committed. it is plain files for any static host.

## hosted with the landing site, at /docs

the docs live on the landing site's host, under `/docs`. the landing build runs this after its own build:

```
node docs/site/build.mjs --out site/dist/docs
```

every link in the docs is relative, so the folder name is the only thing that sets the path. `--out` replaces the
folder only if an earlier docs build made it (it holds a `.pricelab-docs` file) or it is empty; any other folder is
refused and left as it is, so a wrong path cannot wipe the landing build. the host should send `/docs` to `/docs/`.

## ci

| step | blocks a pull request |
|---|---|
| build the docs | yes |
| `node --test docs/site/ci.test.mjs` (the `--out` rule, the sandbox key gate, no Stripe key in a sample shell) | yes |
| offline samples | yes |
| live demo samples, retried once | no: a failure is a warning on the run and in the job summary |
| sandbox samples (the `run=local` ones, through `scripts/local-stack.sh`) | no: same warning. they run only when the secret below is set |
| the rust toolchain, cache and server build for the sandbox samples | no: a failure is a warning, and the sandbox samples do not run. a real compile error fails the `server` job |

`scripts/ci-samples.sh` holds the two steps that do not block.

### the sandbox key secret: PRICELAB_DOCS_SANDBOX_KEY

an optional GitHub Actions secret. not set (and in pull requests from forks, which never get secrets): the sandbox
samples are skipped with a message. set: it must be a Stripe **restricted** key made in a **sandbox** (`rk_test_`).
a live key or a full secret key (`sk_test_`) is refused, never used, and the step fails so someone fixes the secret.

give the key these permissions, all **Read**, and every other permission **None**:

| Stripe permission | what pricelab reads with it |
|---|---|
| Customers | customers, and customers on test clocks |
| Subscriptions | subscriptions with their items and discounts |
| Invoices | invoices of the last 90 days |
| Products | products, to keep the read to the workspace's own business |
| Meters (billing meters) | active meters and their event summaries |
| Test clocks | the sandbox clocks, so a customer on a clock is read at the clock's time |
| Coupons | the coupons inside a subscription's discounts |

pricelab also asks for the account name (`GET /v1/account`); a restricted key may be refused that, and pricelab goes on
without it. no sample writes to Stripe: none starts a replay (which makes shadow prices and invoice previews), drafts
prices or switches anyone. if Stripe answers that a permission is missing, the failed sample's log names it.

only the throwaway server gets the key (as `STRIPE_SECRET_KEY`). the samples get the server's url and a pricelab key
made for the run, never a Stripe key: `run-samples.mjs` drops `STRIPE_SECRET_KEY` and `PRICELAB_DOCS_SANDBOX_KEY` from
every sample's environment.
