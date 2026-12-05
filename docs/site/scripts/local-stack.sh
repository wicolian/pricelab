#!/usr/bin/env bash
# start a throwaway local pricelab for the docs samples, run them, stop it.
#
#   STRIPE_SECRET_KEY=sk_test_... bash docs/site/scripts/local-stack.sh [--only <page>]
#
# needs: a Stripe sandbox or test key in STRIPE_SECRET_KEY (live keys are refused by the server),
# a built server (PRICELAB_BIN, default server/target/debug/pricelab; build it with
# `cd server && cargo build -p pricelab`), node 20+, curl.
# what it does to your sandbox: reads it (syncs). it writes nothing there: no sample starts a replay,
# drafts prices or switches anyone.
# the data folder is a new temp folder, deleted at the end.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
bin="${PRICELAB_BIN:-$root/server/target/debug/pricelab}"
port="${PRICELAB_DOCS_PORT:-18790}"

if [[ -z "${STRIPE_SECRET_KEY:-}" ]]; then
  echo "local-stack: set STRIPE_SECRET_KEY to a Stripe sandbox or test key (sk_test_ or rk_test_)" >&2
  exit 2
fi
if [[ ! -x "$bin" ]]; then
  echo "local-stack: no server at $bin. Build it: cd server && cargo build -p pricelab (or set PRICELAB_BIN)" >&2
  exit 2
fi

data="$(mktemp -d)"
log="$data/server.log"
cleanup() {
  [[ -n "${pid:-}" ]] && kill "$pid" 2>/dev/null || true
  wait "${pid:-}" 2>/dev/null || true
  rm -rf "$data"
}
trap cleanup EXIT

# a fresh pepper for this run only: keys made here die with the folder.
# the server reads Stripe with STRIPE_SECRET_KEY; it never needs the CI secret under its own name.
env -u PRICELAB_DOCS_SANDBOX_KEY PRICELAB_DB="$data/pricelab.db" PORT="$port" HOST=127.0.0.1 PUBLIC_URL="http://127.0.0.1:$port" \
  PRICELAB_KEY_PEPPER="$(node -e 'process.stdout.write(require("crypto").randomBytes(24).toString("hex"))')" \
  STRIPE_WEBHOOK_SECRET='' OPENAI_API_KEY='' \
  "$bin" serve >"$log" 2>&1 &
pid=$!

url="http://127.0.0.1:$port"
for _ in $(seq 1 60); do
  curl -sf "$url/api/state" >/dev/null 2>&1 && break
  if ! kill -0 "$pid" 2>/dev/null; then echo "local-stack: the server stopped. Its log:" >&2; tail -20 "$log" >&2; exit 1; fi
  sleep 0.5
done
curl -sf "$url/api/state" >/dev/null || { echo "local-stack: the server did not answer on $url" >&2; exit 1; }

# the browser session of a local server is the workspace owner: turn on the flags the samples use
for f in webhooks_out mcp_tools_v2; do
  curl -sf -X PUT "$url/api/flags/$f" -H 'content-type: application/json' -d '{"on":true}' >/dev/null
done
# one test key for the samples, with the scopes they need
key=$(curl -sf -X POST "$url/v1/keys" -H 'content-type: application/json' \
  -d '{"name":"docs samples","environment":"test","scopes":["read","write","ingest:write","policy:read","ontology:read","webhooks:write"]}' |
  node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const j=JSON.parse(s);process.stdout.write(j.key||j.secret||"")})')
if [[ -z "$key" ]]; then echo "local-stack: could not make an api key. Server log:" >&2; tail -20 "$log" >&2; exit 1; fi

# read Stripe once, as quickstart step 3 does, so every page's samples find customers
curl -sf -X POST "$url/v1/sync" -H "authorization: Bearer $key" -H 'content-type: application/json' -d '{}' >/dev/null ||
  { echo "local-stack: the first sync failed. Server log:" >&2; tail -20 "$log" >&2; exit 1; }

# the samples only talk to pricelab: they get its url and the key made above, never a Stripe key
env -u STRIPE_SECRET_KEY -u PRICELAB_DOCS_SANDBOX_KEY PRICELAB_URL="$url" PRICELAB_API_KEY="$key" \
  node "$here/../run-samples.mjs" --local "$@"
