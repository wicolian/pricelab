---
title: Import billing
description: Upload CSV files or push JSON to check margin in a workspace without Stripe.
order: 39
section: Guides
---
# Import billing

Import customer, price, invoice and usage records to check margin in a workspace without Stripe. Both import routes replace the full billing dataset and return a receipt after the new margin is saved.

## Set up the workspace

Set `PRICELAB_BILLING_SOURCE=csv` and point `PRICELAB_DB` at a fresh database. Leave `STRIPE_SECRET_KEY` empty and set `PRICELAB_INGEST_TOKEN` to a private value. Start the server in its normal read-write mode. Keep the same source setting and database when restarting.

Enable `csv_billing` with `PUT /api/flags/csv_billing` and `{"on":true}`. On the self-hosted default workspace, send the ingest token as the bearer for that request. For an API key on SQLite, set `PRICELAB_KEY_PEPPER`, then create a workspace key with `read` and `write` using `POST /v1/keys` and the ingest token. An owner, admin, finance or developer member token also works for import. Postgres uses member credentials for writes under the existing key-store rules.

## Upload files

Send `POST /v1/billing/csv` as a multipart form. Set `as_of` to a UTC date in `YYYY-MM-DD` format. Attach the four required UTF-8 files and the optional invoice lines file. Keep the exact header and column order for each file. Quote fields that contain commas and double any quote inside a quoted field. Header-only files are valid when a table has no rows.

```sh run=none why="Requires a private workspace with csv_billing enabled"
curl --fail-with-body "$PRICELAB_URL/v1/billing/csv" \
  -H "Authorization: Bearer $PRICELAB_WRITE_TOKEN" \
  -F "as_of=2026-10-01" \
  -F "customers=@customers.csv" \
  -F "prices=@prices.csv" \
  -F "invoices=@invoices.csv" \
  -F "usage=@usage.csv" \
  -F "invoice_lines=@invoice_lines.csv"
```

| File field | Header |
| --- | --- |
| `customers` | `id,name,price_id,subscription_id,quantity,status` |
| `prices` | `id,plan,name,monthly_cents,meter,meter_formula,meter_rate_cents` |
| `invoices` | `id,customer_id,created,status,total_cents,paid_cents,due,remaining_cents` |
| `usage` | `customer_id,meter,day,quantity` |
| `invoice_lines` (optional) | `id,invoice_id,price_id,period_start,period_end,quantity` |

- **Customers.** Use stable customer IDs that match your AI cost records. IDs can use ASCII letters, digits, dots, underscores and hyphens (up to 96 characters). Quantities are whole numbers from 1 to 1,000,000. The status is `active`, `trialing`, `past_due`, `unpaid` or `none`. A subscription requires a unique ID and a price from `prices`. Leave the subscription ID blank for `none`.
- **Prices.** Use one row per price. Give its monthly list price in integer USD cents per unit. For a meter, supply its event name and formula together. Use `count`, `sum` (one unit per operation), `sum_value` or `last`. Supply a flat rate in cents per unit if you want invoice-line gaps valued at that rate. Leave optional fields blank when they are absent.
- **Invoices.** Use one unique ID per invoice. Provide the as-issued total in signed USD cents, the amount paid in nonnegative cents, and a status of `paid`, `open`, `uncollectible`, `draft` or `void`. An open invoice requires a due time and remaining cents. Use UTC Unix seconds for timestamps. Open invoices from before the window can still supply overdue evidence.
- **Usage.** Use one row per customer, meter and UTC day. Supply `day` in Unix seconds at UTC midnight and a nonnegative quantity with up to six decimal places. The range is from 90 days before `as_of` through the day before `as_of`.
- **Invoice lines.** Use a unique line ID, a known invoice ID and a metered price ID. Give the billed quantity and its UTC Unix-second period, with an exclusive end. Within-window lines are evidence for the usage billing check. Draft and void invoices are excluded from margin and lever evidence.

Amounts are USD. A cents field can hold up to 10,000,000,000 cents in magnitude. Meter quantities and rates are limited to 1,000,000, with six decimal places. Example input files and a fictional JSON payload are in `server/app/tests/fixtures/csv_billing/` in the source tree.

## Push JSON

Send the same tables as arrays at `POST /v1/billing/push` with `Content-Type: application/json`. Include `as_of`, `customers`, `prices`, `invoices` and `usage`. The `invoice_lines` array is optional. Keys match the CSV headers. Send cents, timestamps and customer quantities as JSON integers. Send metered quantities and rates as decimal strings. Optional row fields can be omitted or set to `null`.

```sh run=none why="Requires a private workspace with csv_billing enabled"
curl --fail-with-body "$PRICELAB_URL/v1/billing/push" \
  -H "Authorization: Bearer $PRICELAB_WRITE_TOKEN" \
  -H "Content-Type: application/json" \
  --data-binary @push.json
```

## Read the results

Read `GET /v1/margin` after the receipt. Enable `money_levers` to see `GET /v1/levers` with a finance, admin or owner member credential, or a read key delegated by one. Import matching AI costs separately and run `POST /v1/sync` to refresh margin when costs change. Stripe-specific actions, Stripe previews, and coupon and trial term checks need Stripe evidence. Review any billing adjustment in your own billing system.

A bad CSV row returns HTTP 422 with `error.issues` containing `file`, `row`, `column` and `reason`. CSV record numbers count the header as 1. JSON row validation starts at 1 within each table. Correct the row and resend the full import. Validation failures leave the previous data available. The request limit is 2 MiB, or 1 MiB when using an `Idempotency-Key` on SQLite. Disabling the flag pauses imports and sync. Previously published margin stays available.
