# pricelab

read this before you touch anything.

pricelab is a pricing guard for ai products. you connect a stripe account, it reads customers, subscriptions, invoices, meter usage and the ai cost each customer burns. then it tells you who costs more than they pay, proposes 3 pricing models, replays the last 90 days of real customers under each one with stripes own invoice preview, and switches the ones you pick in one click.

always lowercase: pricelab. in code, docs, ui, commits. never "PriceLab" or "Pricelab".

## run it
```
cp .env.example .env      # add a stripe sandbox secret key + an llm key
docker compose up --build # app on http://localhost:8080
docker compose run --rm pricelab seed   # fake ai coding assistant, 45 customers, 90 days, local data only (--stripe: in the sandbox)
```
no docker: `cargo run -- serve` in `server/` and `pnpm dev` in `web/`.

## whats where
| folder | what |
|---|---|
| `server/` | rust (axum). api, stripe client, replay engine, seed |
| `web/` | react + vite + ts. the ui |
| `docs/` | writeup, demo script |

## rules
- no secrets in git. no `.env`, no keys, not even test keys. gitleaks runs in ci and on push
- sandbox / test keys only. if a key starts with `sk_live` or `rk_live` the server refuses to start, keep it that way
- every number that says "stripe" has to come from stripe. dont fake invoice math in the frontend
- demo data is made up. fictional names only, no real people or companies
- keep it simple. one binary, one compose service. dont add a db server or a queue unless theres no other way
- small prs, squash merge, short lowercase commit msgs
- no em dashes anywhere. plain words over clever ones
- design: tokens only, 1px borders, real empty/loading/error states, light and dark both have to look right
