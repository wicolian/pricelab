#!/usr/bin/env bash
# the docs samples that need something outside the repo, as CI runs them. neither blocks a pull request:
# a demo restart or a Stripe hiccup is not a reason to fail one, so a failure shows as a warning on the run
# and in the job summary instead. the offline samples are the blocking ones (run-samples.mjs --offline).
#
#   bash docs/site/scripts/ci-samples.sh demo           the live demo samples, retried once
#   bash docs/site/scripts/ci-samples.sh sandbox-gate   decides if the sandbox samples run (writes run=true|false
#                                                       to $GITHUB_OUTPUT); no key: skip, the wrong kind of key: refuse
#   bash docs/site/scripts/ci-samples.sh sandbox        the local samples, against a throwaway server that reads
#                                                       the sandbox with that key (scripts/local-stack.sh)
#
# the key comes from the GitHub Actions secret PRICELAB_DOCS_SANDBOX_KEY. it must be a Stripe restricted key
# made in a sandbox (rk_test_...) with read permissions only; docs/site/README.md lists them. this script never
# prints it.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
summary="${GITHUB_STEP_SUMMARY:-/dev/null}"
output="${GITHUB_OUTPUT:-/dev/null}"

warn() {
  # $1: the warning title (no colon or comma: GitHub reads those as syntax), $2: what to do about it
  echo "::warning title=$1::$2"
  printf '### %s\n\n%s\n\n' "$1" "$2" >>"$summary"
}

case "${1:-}" in
  demo)
    if node "$here/../run-samples.mjs" --demo || { echo "retrying the demo samples once"; node "$here/../run-samples.mjs" --demo; }; then
      printf 'docs: the live demo samples passed.\n\n' >>"$summary"
      exit 0
    fi
    warn "docs demo samples failed (not blocking)" \
      "The samples that call the public demo failed twice. The demo may be restarting, or a sample no longer matches what the demo answers. The log of this step names each failed sample. The offline samples and the docs build passed, so this pull request is not blocked."
    exit 1
    ;;
  sandbox-gate)
    key="${PRICELAB_DOCS_SANDBOX_KEY:-}"
    if [[ -z "$key" ]]; then
      echo "run=false" >>"$output"
      echo "docs: the sandbox samples are skipped: no PRICELAB_DOCS_SANDBOX_KEY secret (forks never get it). Add a restricted read-only sandbox key under that name to run them; docs/site/README.md lists the permissions."
      printf 'docs: the sandbox samples were **skipped**: the `PRICELAB_DOCS_SANDBOX_KEY` secret is not set for this run.\n\n' >>"$summary"
      exit 0
    fi
    case "$key" in
      rk_test_*)
        echo "run=true" >>"$output"
        echo "docs: PRICELAB_DOCS_SANDBOX_KEY is a restricted test key; the sandbox samples run."
        exit 0
        ;;
    esac
    echo "run=false" >>"$output"
    case "$key" in
      sk_live*|rk_live*|*_live_*) why="it is a live key. pricelab only ever reads a sandbox here. Delete the secret and revoke that key in Stripe." ;;
      sk_test*) why="it is a full secret key, which can write. Make a restricted key (rk_test_) with read permissions only." ;;
      *) why="it does not look like a Stripe restricted test key (rk_test_)." ;;
    esac
    echo "::error title=PRICELAB_DOCS_SANDBOX_KEY refused::The secret was not used: $why"
    printf 'docs: the sandbox samples did **not** run. `PRICELAB_DOCS_SANDBOX_KEY` was refused: %s\n\n' "$why" >>"$summary"
    exit 1
    ;;
  sandbox)
    if STRIPE_SECRET_KEY="${PRICELAB_DOCS_SANDBOX_KEY:-}" bash "$here/local-stack.sh"; then
      printf 'docs: the sandbox samples passed.\n\n' >>"$summary"
      exit 0
    fi
    warn "docs sandbox samples failed (not blocking)" \
      "The local samples ran against a throwaway pricelab that reads the sandbox with PRICELAB_DOCS_SANDBOX_KEY, and one or more failed. Stripe may be slow, the key may miss a read permission (docs/site/README.md lists them), or a sample no longer matches. The log of this step names each failed sample."
    exit 1
    ;;
  *)
    echo "usage: ci-samples.sh demo | sandbox-gate | sandbox" >&2
    exit 2
    ;;
esac
