---
title: Keys, errors and limits
description: Api keys and scopes, roles, idempotency, cursor pages, the error shape and every error code, rate limits.
order: 43
section: Reference
---
# Keys, errors and limits

## Api keys

A workspace api key looks like `pl_test_...` or `pl_live_...`. Keys belong to the workspace, not to a person. A test key works only in a test workspace and a live key only in a live one (`environment_mismatch`). pricelab stores a prefix and a peppered hash, never the key: the answer that makes a key shows it once.

Make one with `POST /v1/keys` from a signed-in browser session. On your own local pricelab that session is the workspace owner, so the call needs no key. When the server has `PRICELAB_INGEST_TOKEN` set, send that token as the bearer instead. Keys are off until the server has `PRICELAB_KEY_PEPPER` (`keys_off`). An api key cannot make keys. A keys screen in the app is <span class="soon">coming</span>. A key never opens more than its maker's role does: a developer cannot make a key that moves money.

The scopes, read from the server code when the docs build: {{scopes}}.

Owners, admins and developers make keys. A key's scopes are capped by its maker's role:

| scope | lets the key | a key with it can be made by |
|---|---|---|
| `read` | read margin, customers, coverage, drafts, replays, switches, webhooks | owner, admin, developer |
| `ingest:write` | send AUDR records and cost events | owner, admin, developer |
| `policy:read` | ask the guard (allow, downgrade, cap) | owner, admin, developer |
| `ontology:read` | read the pricing ontology | owner, admin, developer |
| `write` | sync, draft prices, draft the ontology, digest settings | owner, admin, developer |
| `switch:write` | start a replay, propose a price switch | owner, admin |
| `switch:approve` | confirm a price switch | owner, admin |
| `webhooks:write` | add, remove and test webhook endpoints | owner, admin |
| `quote:write` | agent price quotes <span class="soon">coming</span> | owner, admin |

Routes marked "app session" in the [API reference](api.html) refuse api keys with `key_not_allowed`: making keys, approving the ontology, reading AI provider sources and setting unit costs happen in the app or with a member token (`plm_...`).

```sh run=local expect="missing_scope"
# a key without switch:write cannot start a replay
curl -s -X POST "$PRICELAB_URL/v1/replays" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' -d '{}'; echo
```

## Roles

Owner, admin, finance, developer and viewer. Finance can move money in the app but does not make keys. The gate checks every route against a role rule, for the app, member tokens and keys alike. A key acts with its scopes, capped by its maker's role.

## Idempotency

Every write takes an `Idempotency-Key` header. The same key and the same body give the same answer (the first answer is stored, for the caller that made it). The same key and another body give `idempotency_key_reused`. A second call while the first still runs gets `idempotency_in_progress`. Confirming a switch needs one (`idempotency_key_required`).

```sh run=local expect="idempotency_key_reused"
K=docs-$(date +%s%N)
curl -s -o /dev/null -X POST "$PRICELAB_URL/v1/sync" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H "idempotency-key: $K" -H 'content-type: application/json' -d '{}'
curl -s -X POST "$PRICELAB_URL/v1/sync" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H "idempotency-key: $K" -H 'content-type: application/json' -d '{"again":true}'; echo
```

## Pages

Lists take `limit` and `cursor` and answer `{"data": [...], "has_more": ..., "next_cursor": ...}`. Pass `next_cursor` back as `cursor` until `has_more` is false. A cursor from another list is `invalid_cursor`.

```sh run=local expect='"has_more":'
curl -s "$PRICELAB_URL/v1/customers?limit=2" -H "authorization: Bearer $PRICELAB_API_KEY" \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const p=JSON.parse(s);console.log(JSON.stringify({rows:p.data.length,has_more:p.has_more,next_cursor:p.next_cursor}))})'
```

## Errors

One shape for every `/v1` error:

```json
{ "error": { "code": "not_ready", "message": "No margin check yet. Run POST /v1/sync (or Check margin in the app), then ask again" }, "code": "not_ready" }
```

The message says what to do next. The code is stable; match on it, never on the message. Every code a `/v1` route can answer with, read from the OpenAPI document when the docs build:

{{error_codes}}

## Every answer says how sure it is

Answers carry `meta`: `as_of` (the last Stripe read), `window`, `basis` (`billed`), `sync_complete`, `coverage` (how much AI cost is tied to a customer exactly, by name, split by usage, or not at all) and `demo_data`. A customer's `certainty` says whether their cost comes from records or an estimate. Nothing calls a customer definitely losing or healthy when their cost is not tied to them.

## Rate limits

Each api key has its own token bucket: reads per minute (`PRICELAB_KEY_READS_PER_MIN`) and ingest records per second (`PRICELAB_KEY_INGEST_PER_SEC`). Over the limit the answer is `429` with `rate_limited` and a `Retry-After` header. The TypeScript harness backs off and keeps records in a queue.
