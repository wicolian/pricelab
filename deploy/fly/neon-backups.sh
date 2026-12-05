#!/usr/bin/env bash
# neon backup policy for pricelab: restore window + scheduled snapshots. NOT run.
#
#   bash deploy/fly/neon-backups.sh            # prints the two api calls, changes nothing
#   PRICELAB_DEPLOY_APPROVED=yes NEON_API_KEY=... NEON_PROJECT_ID=... NEON_BRANCH_ID=... \
#     bash deploy/fly/neon-backups.sh --apply
#
# api shapes from https://neon.com/docs/introduction/history-window and
# https://neon.com/docs/guides/backup-restore (read 2026-12-05).
#
# policy (deploy/fly/README.md, "backups"):
#   - restore window: 7 days on Launch (the Launch maximum), 14 days on Scale
#   - scheduled snapshots of the production branch: daily at 02:00 UTC kept 7 days,
#     weekly on monday at 03:00 UTC kept 35 days (the maximum for scheduled snapshots)
set -euo pipefail

PLAN="${NEON_PLAN:-launch}"
case "$PLAN" in
  launch) WINDOW=604800 ;;    # 7 days
  scale)  WINDOW=1209600 ;;   # 14 days
  *) echo "NEON_PLAN is launch or scale" >&2; exit 2 ;;
esac

apply=false
if [[ "${1:-}" == "--apply" ]]; then
  if [[ "${PRICELAB_DEPLOY_APPROVED:-}" != "yes" ]]; then
    echo "refused: --apply needs PRICELAB_DEPLOY_APPROVED=yes (the owner approves the plan first)" >&2
    exit 2
  fi
  for v in NEON_API_KEY NEON_PROJECT_ID NEON_BRANCH_ID; do
    [[ -n "${!v:-}" ]] || { echo "refused: $v is not set" >&2; exit 2; }
  done
  apply=true
fi

API="https://console.neon.tech/api/v2"
project="${NEON_PROJECT_ID:-<project_id>}"
branch="${NEON_BRANCH_ID:-<production_branch_id>}"

window_body=$(printf '{"project":{"history_retention_seconds":%d}}' "$WINDOW")
schedule_body='{"schedule":[{"frequency":"daily","hour":2,"retention_seconds":604800},{"frequency":"weekly","day":1,"hour":3,"retention_seconds":3024000}]}'

call() {
  local method=$1 url=$2 body=$3
  if $apply; then
    # the key goes in a header from the environment; it is never echoed
    curl -fsS -X "$method" "$url" \
      -H "Authorization: Bearer $NEON_API_KEY" \
      -H 'Content-Type: application/json' \
      -d "$body" > /dev/null
    echo "done: $method $url"
  else
    echo "would run: $method $url"
    echo "  body: $body"
  fi
}

call PATCH "$API/projects/$project" "$window_body"
call PUT "$API/projects/$project/branches/$branch/backup_schedule" "$schedule_body"

if ! $apply; then
  echo "nothing was changed. this was the plan."
fi
