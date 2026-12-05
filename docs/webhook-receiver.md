# Receive pricelab webhooks

Each delivery is a POST with a JSON event. Keep the raw body for verification.
Check `pricelab-signature` before parsing or storing the event. Verify
`HMAC-SHA256(secret, "<t>.<raw body>")` with a constant-time comparison. Reject a
timestamp more than 300 seconds from the receiver clock in either direction. Use
unsigned distance or checked arithmetic for the comparison.

After verification, read the signed `id`. Open a transaction in the receiver's
database and insert that ID into a table with a unique key for the consumer.
Apply the local business change in the same transaction, then commit before
returning 2xx. If the ID already exists, return 2xx without applying the event
again. If processing fails, roll back both the action and the ID and return a
non-2xx response. Each attempt can have a new signature while carrying the same
event ID. Keep the ID for as long as a delivery can be retried or paused.

For work in another system, commit an outbox entry with the receipt and use the
event ID as the downstream idempotency key. The Rust reference is `receive` in
`server/app/src/api/v1/webhooks.rs`.

The `workspace` field holds a public workspace handle. Switching off
`webhooks_out` pauses queued attempts. The queue resumes when the flag is on
again.
