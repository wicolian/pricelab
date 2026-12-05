# pricelab hosted: the cloud plan

Status: a plan for the owner to approve. Nothing here was run. No fly.io app, no AWS,
GCP or Render resource, and no Neon setting was created or changed. `setup.sh` and
`neon-backups.sh` only print what they would do unless the owner sets
`PRICELAB_DEPLOY_APPROVED=yes` and passes `--apply`.

Prices were read on 2026-12-05 from the pages linked under each row. They change, so
check them again before buying.

## what is hosted

One container (the repo's `Dockerfile`: the rust server plus the built web app), stateless
when `PRICELAB_DATABASE_URL` is set. All data is in Postgres on Neon, with row level
security per workspace. Any server can answer any request: a pasted-key workspace is
sealed under the master key and restored on the server that gets the next request.

Two things shape the choice:

- **background jobs run between requests.** the purge job (every 10 minutes) and the
  weekly job need CPU when no request is open, so a host that only gives CPU during a
  request does not fit without extra work.
- **the database is Neon on AWS.** a host near a Neon region (AWS us-east-1 here) keeps
  each query fast and the traffic cheap.

## sizes the costs assume

Assumed, not measured. Measure the replay and weekly jobs before buying more.

| | 10 tenants | 1,000 tenants |
|---|---|---|
| app servers | 2, each about 0.5 CPU, 512 MB | 4, each 1 CPU, 2 GB |
| data out per month | 10 GB | 200 GB |
| Neon | Launch, 0.25 CU always on, 2 GB data, 1 GB history | Scale, 1 CU average, 50 GB data, 10 GB history, snapshots |

Two servers at the small size, so one host failure or one deploy does not take the app down.
Neon stays awake in both: the server's pool and the purge job keep a connection busy.

## cost per month (USD, 730 hours)

| | 10 tenants: app | 1,000 tenants: app |
|---|---|---|
| **Fly.io** (iad) | 2 x shared-cpu-2x 512 MB at $4.39 = $8.78, data out 10 GB at $0.02 = $0.20. **about $9** | 4 x performance-1x 2 GB at $33.00 = $132, data out 200 GB at $0.02 = $4, one IPv4 $2. **about $138** |
| **Render** (Virginia) | 2 x 0.5c-512mb at $7 = $14, Pro workspace $25 (Hobby is for personal projects). **about $39** | 4 x 1c-2g at $25 = $100, Pro $25, data out 175 GB over the 25 GB included at $0.15 = $26. **about $151** |
| **GCP Cloud Run** (Tier 1 region) | instance-based billing (CPU between requests), 2 x 1 vCPU 0.5 GiB: 5,016,000 vCPU-s over the free tier at $0.000018 = $90.29, 2,178,000 GiB-s at $0.000002 = $4.36. **about $95**, plus internet egress to Neon on AWS | 4 x 1 vCPU 2 GiB: 10,272,000 vCPU-s = $184.90, 20,574,000 GiB-s = $41.15. **about $226**, plus egress to Neon |
| **AWS ECS Fargate** (us-east-1, Linux/ARM) | 2 tasks of 0.5 vCPU 1 GB: $28.84; load balancer $0.0225/h = $16.43 + about 1 LCU $5.84; public IPv4 4 x $3.65 = $14.60. **about $66** | 4 tasks of 1 vCPU 2 GB: $115.34; load balancer $16.43 + about 3 LCU $17.52; IPv4 6 x $3.65 = $21.90. **about $171** |

Neon is the same under every host:

| | 10 tenants | 1,000 tenants |
|---|---|---|
| **Neon** | Launch: 0.25 CU x 730 h x $0.106 = $19.35, data 2 GB x $0.35 = $0.70, history 1 GB x $0.20 = $0.20. **about $20** | Scale: 1 CU x 730 h x $0.222 = $162.06, data 50 GB x $0.35 = $17.50, history 10 GB x $0.20 = $2, snapshots 50 GB x $0.09 = $4.50. **about $186** |

Totals, app plus Neon:

| | 10 tenants | 1,000 tenants | per tenant at 1,000 |
|---|---|---|---|
| Fly.io | about $29 | about $324 | $0.32 |
| Render | about $59 | about $337 | $0.34 |
| AWS ECS Fargate | about $86 | about $357 | $0.36 |
| GCP Cloud Run | about $115 | about $412 + egress | $0.41 + egress |

Sources (read 2026-12-05):

- Fly.io: [resource pricing](https://fly.io/docs/about/pricing/) (page dated 2026-12-02: data out $0.02/GB in North America and Europe, IPv4 $2/month), [2026 pricing update](https://fly.io/pricing-update/) (shared-cpu-2x 512 MB $4.39, performance-1x 2 GB $33.00, extra RAM $6.00/GB, from 2026-10-01), [regions](https://fly.io/docs/reference/regions/).
- Render: [pricing](https://render.com/pricing) (0.5c-512mb $7, 1c-2g $25, Pro $25/month + compute, Pro bandwidth 25 GB then $0.15/GB), [regions](https://render.com/docs/regions).
- Cloud Run: [pricing](https://cloud.google.com/run/pricing) (instance-based Tier 1: $0.000018 per vCPU-second, $0.000002 per GiB-second; free tier 240,000 vCPU-s and 450,000 GiB-s per month).
- Fargate: [pricing](https://aws.amazon.com/fargate/pricing/) (Linux/ARM us-east-1: $0.0000089944 per vCPU-second, $0.0000009889 per GB-second), [load balancer pricing](https://aws.amazon.com/elasticloadbalancing/pricing/) ($0.0225 per ALB-hour in the US East example), [VPC pricing](https://aws.amazon.com/vpc/pricing/) (public IPv4 $0.005 per hour).
- Neon: [pricing](https://neon.com/pricing) (Launch $0.106 and Scale $0.222 per CU-hour, storage $0.35/GB-month, history $0.20/GB-month, snapshots $0.09/GB-month), [history window](https://neon.com/docs/introduction/history-window) (Launch up to 7 days, Scale up to 30 days), [backup and restore](https://neon.com/docs/guides/backup-restore), [regions](https://neon.com/docs/introduction/regions).

## regions

| | regions | near Neon aws-us-east-1 |
|---|---|---|
| Fly.io | 17 listed on the regions page | `iad` (Ashburn) |
| Render | 5 (Oregon, Ohio, Virginia, Frankfurt, Singapore) | Virginia |
| Cloud Run | most Google Cloud regions | none: a different cloud, so every query crosses the internet |
| Fargate | every AWS region | same region, same network |

Neon's AWS regions: us-east-1, us-east-2, us-west-2, eu-central-1, eu-west-2,
ap-southeast-1, ap-southeast-2, sa-east-1. Neon Azure regions take no new projects.

## work to run it (ops load)

| | what we keep | migrations | health and metrics | infra as code |
|---|---|---|---|---|
| **Fly.io** | one `fly.toml`, secrets via `fly secrets` | `release_command = "migrate"` runs before machines update; a failure stops the deploy | checks on `/healthz` gate bluegreen deploys; fly scrapes `/metrics` into its own Prometheus | `fly.toml` + `setup.sh`. the Fly Terraform provider was archived in 2023, so not Terraform |
| **Render** | one `render.yaml` blueprint | `preDeployCommand` | health check path; no built-in Prometheus scrape | `render.yaml` |
| **Cloud Run** | service, Secret Manager, a domain mapping | a Cloud Run job per deploy | startup and liveness probes; metrics need Managed Prometheus or an exporter | Terraform |
| **Fargate** | VPC, subnets, load balancer, target group, cluster, service, task definition, IAM roles, Secrets Manager, log groups, certificate | a one-off task per deploy | target group check on `/healthz`; metrics need an exporter or Managed Prometheus | Terraform, about 10 resources |

## the pick: Fly.io

1. **cheapest at both sizes**: about $29 a month at 10 tenants, about $324 at 1,000,
   Neon included. At 10 tenants Fly is a third of Render and a quarter of Fargate.
2. **least to run**: one file and one script. The deploy runs `pricelab migrate` first,
   starts new machines next to the old ones, and moves traffic only when `/healthz` answers 200.
3. **next to the database**: `iad` is in Ashburn, the same place as Neon aws-us-east-1.
4. **metrics with no extra service**: the `[metrics]` block scrapes the server's own `/metrics`.
5. **regions to grow into**: 17 regions; a second region is one `fly scale count` line.

What Fly costs us, said plainly:

- **no Terraform.** The infra as code is `fly.toml` plus `setup.sh`.
- **no key management service.** The master key is a Fly secret. A cloud KMS (AWS KMS
  next to Neon) is the follow-up, behind the `Kek` trait that is already in the code.
- **per-server rate limits.** The per-key limits are counted in each server's memory, so
  with N servers a key can get up to N times the limit. Fine at 2 servers; move the
  counters to Postgres before running many.

When to look again: if the owner needs AWS-only compliance or a KMS-held master key now,
Fargate is the next choice (about $357 a month at 1,000 tenants, same region as Neon).

## backups (Neon)

`neon-backups.sh` sets this with the Neon API. It was not run.

- **restore window (point in time):** 7 days on Launch (the Launch maximum), 14 days on Scale.
  Any moment in the window can be restored or opened as a branch.
- **scheduled snapshots of the production branch:** daily at 02:00 UTC kept 7 days, and
  weekly on Monday at 03:00 UTC kept 35 days (the most a scheduled snapshot keeps).
- **branches:**
  - `main` is production. Only `pricelab migrate` (the owner login) changes its schema.
    Mark it protected on Scale.
  - one branch per test run or per pull request, made from `main`, deleted when the run ends.
    CI uses its own Postgres container, not Neon.
  - before each migration on production: take a manual snapshot named `pre-migrate-<version>`
    with an expiry of 30 days, so a bad migration can go back without waiting for the window.
  - restore drill once a month: restore the latest snapshot to a new branch, point a
    staging server at it, check `/healthz` and one workspace export, then delete the branch.
- **what a backup holds:** workspace secrets are sealed with per-workspace data keys under the
  master key. A backup without the master key cannot open them. Keep the master key in a
  password manager the owner controls, apart from the backups. A purged workspace's data key
  is gone, so its sealed secrets stay unreadable even in older backups.

## first deploy, once approved

1. Neon: make the project in aws-us-east-1. Make the owner login and the app login (the
   migration grants `pricelab_app` to the owner; give the app login `pricelab_app` too).
2. `NEON_PLAN=launch bash deploy/fly/neon-backups.sh --apply` (with the approval variable).
3. `bash deploy/fly/setup.sh --apply` (with the approval variable and the secrets in the shell).
   Use Neon's **direct** endpoint, not the `-pooler` one: the server sets its role once per
   connection, and a transaction pooler does not keep that.
4. Check: `curl https://pricelab.fly.dev/healthz` answers `{"ok":true,"store":"postgres"}`.
5. Rollback: `fly releases` then `fly deploy --image <previous image>`. Migrations only go
   forward, so a rollback runs the old code on the new schema. Each migration must keep the
   previous release working.
