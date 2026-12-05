#!/usr/bin/env bash
# pricelab on fly.io, first-time setup. NOT run. it prints the plan by default.
#
#   bash deploy/fly/setup.sh            # prints every command, changes nothing
#   PRICELAB_DEPLOY_APPROVED=yes bash deploy/fly/setup.sh --apply
#
# --apply creates a fly app and sets its secrets. it needs the owner's approval
# (the cloud plan in deploy/fly/README.md) and flyctl signed in to the right org.
# secret values are read from the environment of the person who runs it; this file
# holds names only.
set -euo pipefail

APP="${FLY_APP:-pricelab}"
ORG="${FLY_ORG:-personal}"
REGION="${FLY_REGION:-iad}"

apply=false
if [[ "${1:-}" == "--apply" ]]; then
  if [[ "${PRICELAB_DEPLOY_APPROVED:-}" != "yes" ]]; then
    echo "refused: --apply needs PRICELAB_DEPLOY_APPROVED=yes (the owner approves the plan first)" >&2
    exit 2
  fi
  apply=true
fi

run() {
  if $apply; then
    "$@"
  else
    printf 'would run:'
    printf ' %q' "$@"
    printf '\n'
  fi
}

# secrets the hosted server needs. the values never go in git.
#   PRICELAB_DATABASE_URL  neon DIRECT endpoint (not the -pooler host: the server runs
#                          `set role pricelab_app` per connection, which a transaction
#                          pooler does not keep), as a login that may set role pricelab_app
#   PRICELAB_MIGRATE_URL   neon direct endpoint as the schema owner, for release_command
#   PRICELAB_MASTER_KEY    32 random bytes, base64 (openssl rand -base64 32). wraps every
#                          workspace data key. losing it makes every sealed secret unreadable
#   PRICELAB_KEY_PEPPER    32+ random characters, for api key hashes
#   PRICELAB_TOKEN_KEY     key for the stripe sign-in token vault
#   PRICELAB_OWNER_TOKEN   the operator token for server-wide routes
required=(PRICELAB_DATABASE_URL PRICELAB_MIGRATE_URL PRICELAB_MASTER_KEY PRICELAB_KEY_PEPPER PRICELAB_TOKEN_KEY PRICELAB_OWNER_TOKEN)
# set only if the hosted app uses them
optional=(PRICELAB_STRIPE_READER_APP_URL PRICELAB_STRIPE_SWITCH_APP_URL PRICELAB_STRIPE_APP_OWNER_KEY PRICELAB_SLACK_CLIENT_ID PRICELAB_SLACK_CLIENT_SECRET)

if $apply; then
  for name in "${required[@]}"; do
    if [[ -z "${!name:-}" ]]; then
      echo "refused: $name is not set in this shell" >&2
      exit 2
    fi
  done
  # the server refuses live stripe keys at start; refuse them here too
  for name in "${required[@]}" "${optional[@]}"; do
    case "${!name:-}" in
      *sk_live*|*rk_live*) echo "refused: $name holds a live stripe key" >&2; exit 2 ;;
    esac
  done
fi

run fly apps create "$APP" --org "$ORG"

pairs=()
for name in "${required[@]}" "${optional[@]}"; do
  if $apply; then
    if [[ -n "${!name:-}" ]]; then pairs+=("$name=${!name}"); fi
  else
    pairs+=("$name=<value>")
  fi
done
# --stage: the values land with the first deploy, not as a restart of nothing
run fly secrets set --app "$APP" --stage "${pairs[@]}"

run fly deploy . --config deploy/fly/fly.toml --dockerfile Dockerfile --app "$APP" --primary-region "$REGION"
run fly scale count 2 --app "$APP" --region "$REGION" --yes

if ! $apply; then
  echo "nothing was changed. this was the plan."
fi
