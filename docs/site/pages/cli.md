---
title: CLI
description: The pricelab command line. Each command prints the one number first and the next step last.
order: 41
section: Reference
---
# CLI

One file, `npm/cli.mjs`, no dependencies, Node 20 or newer. It does two jobs:

- with no command (or `init`, `seed`), it downloads the pricelab server for your machine from the GitHub release, checks its SHA-256 and runs it on `http://localhost:8080`;
- with an api command, it asks a running pricelab over `/v1` with an api key. No download.

Today, run it from a clone of this branch: `node npm/cli.mjs <command>`. The npx form, `npx github:wicolian/pricelab <command>`, serves v0.2.0, which has no api commands, so it works only after the next release.

## Help

```sh run=offline expect="switch request --model"
node npm/cli.mjs --help
```

The help, as the docs build read it from `npm/cli.mjs`:

{{cli_help}}

## Ask a running pricelab

Set `PRICELAB_URL` (default `http://localhost:8080`) and `PRICELAB_API_KEY`. Add `--json` to any command for the raw answer.

```sh run=local expect="Gross margin"
node npm/cli.mjs margin
```

```sh run=local expect="Nobody loses money|cus_"
node npm/cli.mjs losers --limit 5
```

```sh run=local expect="[x] stripe"
node npm/cli.mjs next
```

```sh run=local expect='"sync_complete": true'
node npm/cli.mjs margin --json | head -12
```

Every write the CLI sends carries an `Idempotency-Key`, so a retry after a dropped answer never runs twice. Set `PRICELAB_IDEMPOTENCY_KEY` to pick it yourself.

## Errors

The CLI prints `pricelab: <message> (<code>)` and exits 1. The codes are the API's: see [keys, errors and limits](auth.html#errors). Without a key it exits 2:

```sh run=offline expect="set PRICELAB_API_KEY"
PRICELAB_API_KEY= node npm/cli.mjs margin 2>&1 || true
```

## Coming

`login`, `keys create`, `test-record`, `tail`, `found`, `levers`, `whatif`, `rehearse`, `export` and `invite` are planned <span class="soon">coming</span>. Until then the quickstart shows the API call that does each job.
