# pricelab (python sdk)

Report what each AI call costs, per Stripe customer, to [pricelab](https://github.com/wicolian/pricelab). Ask pricelab before a call runs whether it should go ahead for that customer. Wraps the OpenAI and Anthropic clients, sync and async.

The model guard fails open. If pricelab is down, slow, refuses the key or is unconfigured, the call goes ahead on the requested model.

No dependencies of its own. Not published yet. Until it is, build it from this repo: `cd sdk/python && uv build`, then `pip install dist/pricelab-0.1.0-py3-none-any.whl`. Python 3.10 or newer.

## Quickstart

```python
import pricelab
from openai import OpenAI

client = pricelab.wrap(OpenAI())           # or Anthropic(); reads PRICELAB_URL and PRICELAB_API_KEY

with pricelab.customer("cus_123"):
    client.chat.completions.create(model="gpt-6-luna", messages=[{"role": "user", "content": "hello"}])
pricelab.flush()                           # a short script sends before it exits; a server does this in the background
```

`cus_123` is the Stripe customer to charge the call to. `wrap` returns the same client object, patched, so `isinstance(client, OpenAI)` still holds and nothing else in your code changes. Each call now sends one [AUDR](https://openaudr.dev) record: the customer, the model the provider answered with, and the token counts.

Set two environment variables:

```
PRICELAB_URL=http://localhost:8080      # your pricelab server: cargo run -- serve, or npx pricelab
PRICELAB_API_KEY=...                    # the server's PRICELAB_INGEST_TOKEN, or a workspace key (pl_live_..., pl_test_...)
```

Without `PRICELAB_URL` the sdk does nothing and logs one line.

### What works against the public demo today

The public demo (https://pricelab.kelashik.workers.dev) runs `main`, which does not have the AUDR intake or the guard yet (they ship in the pull request that adds `/api/audr` and `/api/harness/check`). Against the demo the sdk gets a refusal (a 405 today), the call goes ahead, and you see one warning. To send records, run a server from the branch that has the routes:

```
cd server && cargo run -- serve            # needs STRIPE_SECRET_KEY, a sandbox key, in .env
```

The demo is also view only. Even when the routes ship, it takes no records unless it is started with an ingest token.

## Guard: should this call go ahead?

```python
import pricelab
from openai import OpenAI

pl = pricelab.Client(check=True)         # PRICELAB_CHECK=1 does the same
client = pl.wrap(OpenAI())

try:
    with pl.customer("cus_123"):
        client.chat.completions.create(model="gpt-6-luna", messages=messages)
except pricelab.CapError:
    ...                                    # this customer is capped: show your own message
```

Before each call the sdk asks `POST /api/harness/check`. The answer is one of:

| answer | what the sdk does |
|---|---|
| `allow` | calls the model you asked for |
| `downgrade` | calls the cheaper model your workspace rule names, and books the cost on it |
| `cap` | raises `CapError` before the provider is called |
| no answer in 150 ms, a 5xx, a page that is not JSON, anything it does not know | calls the model you asked for (fail open) |

The rule lives on the server and is off by default (every answer is `allow`). An answer is reused for 30 seconds per customer and model (`check_cache`). `anthropic.messages.stream()` returns at once, so it uses the last answer and fetches one in the background for next time.

You can ask directly: `pl.check("cus_123", "gpt-6-luna")` returns `{"decision": ..., "model": ..., "losing": ...}`.

## Sandbox quotes and receipts

```python
import pricelab

sandbox = pricelab.Client(server_url, api_key=scoped_key)
quote = sandbox.quote({"feature": "app_events", "expected_cost_micros": 20_001}, quote_key)
receipt = sandbox.record_paid(
    {
        "quote_id": quote["id"],
        "payment_reference": test_reference,
        "amount_cents": quote["price"]["price_cents"],
        "currency": quote["price"]["currency"],
    },
    receipt_key,
)
```

Use a sandbox workspace with `agent_quote` enabled, SQLite storage and a `quote:write` API key or an authorized workspace member. Supply an event from that workspace's pricing ontology and the expected cost in USD millionths. The API returns the price. Use a unique reference starting with `test_` and keep each key and the receipt reference stable if you retry the same request. Non-success responses raise `pricelab.PaymentApiError` with an HTTP status. These methods record simulated receipts.

Quote and receipt methods use the `/v1` API. AUDR ingest and the guard continue to use `/api/audr` and `/api/harness/check`.

## Async

```python
pl = pricelab.AsyncClient(check=True)
client = pl.wrap(AsyncOpenAI())            # or AsyncAnthropic()

with pl.customer("cus_123"):               # works in asyncio and in threads (contextvars)
    await client.chat.completions.create(model="gpt-6-luna", messages=messages)
await pl.flush()
```

`AsyncClient` has `check`, `decide`, `flush`, `send_records`, `quote` and `record_paid` as coroutines. Network requests run in a thread. A sync `Client` can wrap an async client too.

## One task, many calls

```python
with pl.run("cus_123", name="support_ticket", feature="support") as run:
    client.chat.completions.create(...)    # every call inside is part of the run
    other.messages.create(...)
    run.resolve()                          # or run.escalate(), run.abandon(), run.fail("timeout")
```

Client counts a resolved run as a resolved task, so it can show cost per resolved task. If the block raises, the run is marked failed with the exception's class name (never its message).

## A call no wrapper sees

```python
pricelab.report_cost("cus_123", "my-model", usage={"input_tokens": 900, "output_tokens": 300}, cost=0.0042)
```

`cost` is in US dollars. Leave it out and pricelab stores the usage but adds no cost, because it has no token price table. You can pass `price=lambda model, usage: dollars` to `Client` instead.

For your own AUDR records: `pl.record(record)` queues one; `pl.send_records([...])` sends now and returns what pricelab stored; `pl.flush()` sends the queue.

## What it sends, and what it never does

- Only ids and numbers: the customer, the model name, token counts, a cost, run and span ids. The sdk has no code that reads `messages`, `input` or the completion text.
- Logs carry an operation, an HTTP status, a record count and a fixed word (`timeout`, `network error`). Never the text of a response or an exception.
- A record the server would refuse (a run id over 64 characters, a cost over 100 USD for one call, no customer on a production call) is fixed or left out before it is sent. If pricelab still refuses a batch with a 400, the sdk splits it so one bad record cannot sink the rest.
- A 429, a 5xx or no answer is retried twice (0.2 s, then 0.8 s). Every record has an id, so a retry never counts twice.
- A call with no customer is not reported and the sdk says so once. Use `pricelab.customer(...)` or pass `customer=` to `wrap`.
- Sending runs on a background thread every 2 seconds or 50 records, and once more at exit. The queue holds 10,000 records; over that, the oldest are dropped.

## Options

`pricelab.Client(url=None, *, ...)`, every one optional:

| option | default | |
|---|---|---|
| `url` | `PRICELAB_URL` | pricelab base url |
| `api_key` | `PRICELAB_API_KEY`, then `PRICELAB_INGEST_TOKEN` | sent as `Authorization: Bearer` |
| `environment` | `test` for `pl_test_` keys, else `production`; `PRICELAB_ENV` overrides | only `production` counts in margin |
| `check` | off; `PRICELAB_CHECK=1` | ask before each call |
| `check_timeout`, `check_cache` | 0.15, 30.0 (seconds) | longest a check may take, how long an answer is reused |
| `feature` | none | default `feature_id` |
| `price` | none | `(model, usage) -> dollars`, when the provider does not report a cost |
| `batch_size`, `flush_interval`, `max_queue` | 50, 2.0, 10000 | background sending |
| `retries`, `retry_base`, `send_timeout` | 2, 0.2, 5.0 | delivery |
| `warn` | `logging.getLogger("pricelab").warning` | where warnings go |

`wrap(client, customer=..., feature=...)` takes a customer as a string or a function, for apps that know it per client.

## Limits today

- `wrap` watches `chat.completions.create`, `responses.create`, `embeddings.create` (OpenAI) and `messages.create`, `messages.stream` (Anthropic, and the `beta` ones). Calls through `client.with_options(...)`, `.with_raw_response` or other methods are not seen.
- OpenAI chat streams only carry usage when you ask for it (`stream_options={"include_usage": True}`); without it the call is reported with no token counts.
- Streams are patched in place (the stream's class is swapped for a subclass that reports as it is read). A stream you stop reading is reported when you close it or it is garbage collected; one you never start reading is not reported.

Source available under the [pricelab License](LICENSE).

## Offline pricing

The usual Python wheel works with the API. To build a native wheel from the repo:

```sh
cd sdk/python
uv tool install maturin==1.16.0
maturin build --locked --release --compatibility linux --out dist/native
```

Install the generated wheel in your application's virtual environment. It keeps the same `pricelab` package name. `Client.price_contract({"contract": contract, "period": period})` and `Client.customer_margin({"contract": contract, "period": period, "cost_cents": cost_cents})` use the extension when available, or call `POST /v1/contracts` and `POST /v1/whatif` with the workspace's `what_if` flag and `ontology:read` scope. `AsyncClient` has the same methods as coroutines.

Use `from pricelab import offline` for the native JSON entry points, including standalone price books, 402 unit prices and AUDR validation. See the [request examples](../bindings/README.md).
