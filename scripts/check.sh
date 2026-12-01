#!/usr/bin/env bash
# runs before every push and in ci: no secrets, no forbidden words, no em dashes.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
fail=0
if command -v gitleaks >/dev/null; then
  # committed history, then whatever is staged right now (never the ignored .env)
  gitleaks git --redact --no-banner . || fail=1
  gitleaks git --pre-commit --staged --redact --no-banner . || fail=1
else
  echo "gitleaks not installed, skipping secret scan (ci still runs it)"
fi
files=$(git ls-files)
# tracked env files are never ok
if echo "$files" | grep -E '(^|/)\.env($|\.)' | grep -v '\.env\.example$'; then echo "an env file is tracked"; fail=1; fi
# no em dashes anywhere (pattern written as a code point so this file passes too)
if git grep -nP '\x{2014}' -- . ':!web/pnpm-lock.yaml' ':!server/Cargo.lock'; then echo "em dash found"; fail=1; fi
# the name is always lowercase
if git grep -nE 'Price[Ll]ab' -- . ':!scripts/check.sh' ':!AGENTS.md'; then echo "write pricelab in lowercase"; fail=1; fi
# keep the old employer out of this repo
if git grep -niE 'd[a]ta ?b[r]ain' -- .; then echo "forbidden word found"; fail=1; fi
exit $fail
