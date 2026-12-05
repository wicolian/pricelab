---
title: Self-host
description: Run pricelab with npx, Docker or cargo. Every environment variable, SQLite and Postgres, and how the doc samples are checked.
order: 70
section: Run it
---
# Self-host

pricelab is one binary with the web app inside and its data in SQLite files. No database server and no queue. It needs a Stripe sandbox or test key; it refuses to start with a live key (`sk_live_` or `rk_live_`).

## npx

<span class="soon">after the next release</span> The release on GitHub today is v0.2.0, which has no `/v1` API and no api commands. Until the next release, run from a clone of the branch that has `/v1` (see [Quickstart](quickstart.html) step 2 for the checkout and the `.env` setup; a default clone checks out `main`, which has no `/v1`), then `cargo run -p pricelab -- serve` in `server/`, or Docker below. The npx line is for the release that carries `/v1`.

Downloads the release build for your machine (Linux and macOS on x64 and arm64, Windows x64), checks its SHA-256 against `SHA256SUMS`, and runs it on `http://localhost:8080`. Data goes to `~/.pricelab`.

```sh run=none why="downloads a release and starts a server that keeps running"
STRIPE_SECRET_KEY=sk_test_your_sandbox_key npx github:wicolian/pricelab
```

`npx github:wicolian/pricelab seed` builds the made-up demo business in your sandbox (it writes customers, prices and subscriptions there, so use an empty sandbox).

## Docker

```sh run=none why="builds an image and starts a server that keeps running"
cp .env.example .env       # add your Stripe sandbox key
docker compose up --build  # http://localhost:8080
```

The compose file binds to `127.0.0.1:8080` only and keeps data in the `pricelab-data` volume (`/data` in the container).

## From source

```sh run=none why="a full Rust build and a server that keeps running"
cd server && cargo run -p pricelab -- serve
cd web && pnpm install && pnpm dev    # the app, in another terminal
```

`cargo run -p pricelab -- openapi` prints the `/v1` OpenAPI document; CI checks it equals `openapi/v1.json`.

## Environment

| variable | what | default |
|---|---|---|
| `STRIPE_SECRET_KEY` | a Stripe sandbox or test key. Live keys stop the server | none: people connect a sandbox in the app |
| `STRIPE_ACCOUNT` | read a connected account | none |
| `PRICELAB_SCOPE` | read only customers with this metadata, `key=value` | everything |
| `PRICELAB_KEY_PEPPER` | 32 or more random characters; turns workspace api keys on | keys off |
| `PORT`, `HOST` | where to listen | `8080`, `127.0.0.1` with npx, `0.0.0.0` in Docker |
| `PUBLIC_URL` | the address people open; also decides whether webhooks may reach this machine | `http://localhost:PORT` |
| `PRICELAB_DB` | the SQLite file; workspace and account files sit next to it | `~/.pricelab/pricelab.db` with npx, `/data/pricelab.db` in Docker |
| `PRICELAB_WEB_DIR` | the built web app | set by npx and Docker |
| `OPENAI_API_KEY` or `LLM_API_KEY`, `LLM_BASE_URL`, `LLM_MODEL` | drafts pricing models with AI; any OpenAI compatible API | drafts without AI |
| `METRONOME_API_KEY` | read AI cost from a Metronome ledger | none |
| `STRIPE_WEBHOOK_SECRET` | check Stripe's own webhooks to pricelab | none |
| `PRICELAB_INGEST_TOKEN` | the old shared ingest token; reaches the server's own workspace only. Use api keys | none |
| `PRICELAB_KEY_READS_PER_MIN`, `PRICELAB_KEY_INGEST_PER_SEC` | per key rate limits | built in |
| `PRICELAB_DEFAULT_READONLY` | `on` makes the server's own workspace a look-only demo | off |
| `PRICELAB_SELF_BILLING`, `PRICELAB_SHARED_LLM`, `PRICELAB_OWNER_TOKEN` | for the hosted demo | off |
| `PRICELAB_TOKEN_KEY`, `PRICELAB_STRIPE_READER_APP_URL`, `PRICELAB_STRIPE_SWITCH_APP_URL` | "Continue with Stripe" sign-in | off |
| `PRICELAB_SLACK_CLIENT_ID`, `PRICELAB_SLACK_CLIENT_SECRET`, `PRICELAB_SMTP_URL` | Slack and email for alerts | off |
| `PRICELAB_CONFIG` | a `pricelab.config.json` with AI provider sources | `./pricelab.config.json` |

## SQLite and Postgres

**SQLite** is what runs today, for self-hosted servers and the live demo alike: `pricelab.db` for the server's own workspace, `accounts.db` for keys, members, flags and the audit log, and one file per connected workspace. Back up the folder.

**Postgres** <span class="soon">coming</span> for the hosted service: the store, its forward-only migrations (`server/migrations/postgres`), forced row level security per workspace and an app role without bypass are built and tested in CI on Postgres 18, but `serve` does not use them yet.

## Check the samples

Every code sample in these docs carries a `run=` mark, and `docs/site/run-samples.mjs` runs them:

```sh run=none why="this runs the runner itself"
node docs/site/run-samples.mjs              # demo and offline samples (CI: --offline blocks, --demo does not)
STRIPE_SECRET_KEY=sk_test_... bash docs/site/scripts/local-stack.sh   # starts a throwaway pricelab, runs the local samples
```

`local-stack.sh` needs a built server (`cd server && cargo build -p pricelab`, or `PRICELAB_BIN`), reads your sandbox (one sync) and writes nothing to it. Its data folder is deleted at the end. A sample fails the run when it exits non-zero or its output misses the text the page promises; a code block with no `run=` mark fails the build.
