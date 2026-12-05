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

`dist/` is not committed. nothing deploys it yet; it is plain files for any static host.
