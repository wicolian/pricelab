---
title: Webhooks
description: Signed events when a customer starts losing money or a price switch needs approval or finishes. Events, signatures, retries.
order: 42
section: Reference
---
# Webhooks

pricelab sends a signed `POST` to your endpoint when something you should act on happens. Webhooks are behind the `webhooks_out` flag; an owner or admin turns it on, and a key with `webhooks:write` (or an owner or admin in the app) adds endpoints. These are separate from the inbound Stripe webhook pricelab itself listens to.

## Events

The event names, read from the server code when the docs build: {{webhook_events}}.

| event | when |
|---|---|
| `customer.went_negative` | at a sync, a customer's AI cost passed what they were billed |
| `switch.approval_requested` | someone proposed a price switch; an owner or admin must confirm it |
| `price_switch.done` | a confirmed switch finished in Stripe |
| `price_switch.failed` | a confirmed switch stopped; the receipt says at which step |
| `webhook.test` | you asked for a test send |

`ledger.gap_found` and `lever.found` come with the levers layer <span class="soon">coming</span>.

Each delivery body is one event:

```json
{
  "id": "evt_efad562c69894edfaa79f03c602db5f1",
  "type": "webhook.test",
  "created": 1796484535,
  "livemode": false,
  "workspace": "default",
  "data": { "message": "A test from pricelab. If you can read this, your endpoint works." }
}
```

with the headers `pricelab-signature` and `pricelab-event-type`.

## Check the signature

`pricelab-signature: t=<unix seconds>,v1=<hex HMAC-SHA256(secret, "<t>.<raw body>")>`. Check the HMAC over the raw body bytes, compare in constant time, and refuse a `t` more than 5 minutes old. The secret (`whsec_...`) is shown once, when you add the endpoint.

```js run=offline expect="valid: true, tampered: false, old: false"
import { createHmac, timingSafeEqual } from 'node:crypto'

function verify(secret, header, rawBody, now = Math.floor(Date.now() / 1000)) {
  const parts = Object.fromEntries(header.split(',').map((p) => p.split('=')))
  const t = Number(parts.t)
  if (!Number.isFinite(t) || Math.abs(now - t) > 300) return false
  const want = createHmac('sha256', secret).update(`${t}.${rawBody}`).digest()
  const got = Buffer.from(parts.v1 || '', 'hex')
  return got.length === want.length && timingSafeEqual(got, want)
}

// a delivery, signed the way pricelab signs it
const secret = 'whsec_example_only'
const body = '{"type":"webhook.test"}'
const t = Math.floor(Date.now() / 1000)
const header = `t=${t},v1=${createHmac('sha256', secret).update(`${t}.${body}`).digest('hex')}`

console.log(`valid: ${verify(secret, header, body)}, tampered: ${verify(secret, header, body.replace('test', 'tesT'))}, old: ${verify(secret, header, body, t + 301)}`)
```

## Retries

A delivery that does not get a `2xx` in time is tried again after 30 seconds, 2 minutes, 10 minutes, 1 hour and 6 hours, then marked `failed`. Every try is in the delivery log (`GET /v1/webhooks/{id}/deliveries`). pricelab never follows a redirect: a `30x` counts as a failure. Answer `2xx` fast and do the work after.

## Add an endpoint and send a test

On your local pricelab, start a tiny receiver, add it, send a test, and read what it got:

```sh run=local expect='"status":"delivered"'
node -e "require('http').createServer((q,s)=>{let b='';q.on('data',d=>b+=d).on('end',()=>{console.error('got '+q.headers['pricelab-event-type']);s.end('ok')})}).listen(8799,'127.0.0.1')" &
RECEIVER=$!
sleep 0.5
ENDPOINT=$(curl -s -X POST "$PRICELAB_URL/v1/webhooks" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' \
  -d '{"url":"http://127.0.0.1:8799/hook","events":["*"],"description":"docs test"}' \
  | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>process.stdout.write(JSON.parse(s).id))')
curl -s -X POST "$PRICELAB_URL/v1/webhooks/$ENDPOINT/test" -H "authorization: Bearer $PRICELAB_API_KEY" \
  -H 'content-type: application/json' -d '{}'; echo
curl -s -X DELETE "$PRICELAB_URL/v1/webhooks/$ENDPOINT" -H "authorization: Bearer $PRICELAB_API_KEY" > /dev/null
kill $RECEIVER
```

A receiver on `127.0.0.1` works only when the pricelab server itself runs on this machine (its `PUBLIC_URL` is localhost). A hosted pricelab refuses loopback and private addresses with `destination_not_allowed`, and it resolves the host once and sends to that address, so DNS cannot point it somewhere else later.

## Limits

At most 10 endpoints a workspace. An endpoint asks for event names or `["*"]`. Removing an endpoint drops the deliveries not sent yet.
