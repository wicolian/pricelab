#!/usr/bin/env node
// npx pricelab: downloads the pricelab server for this machine from the GitHub release,
// checks its SHA-256, and runs it on http://localhost:8080. Stripe keys come from the
// connect sheet in the browser, or from STRIPE_SECRET_KEY in the environment or a .env file.
import { createHash, randomUUID } from 'node:crypto'
import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = 'wicolian/pricelab'
const here = dirname(fileURLToPath(import.meta.url))
const pkg = JSON.parse(readFileSync(join(here, '..', 'package.json'), 'utf8'))
const args = process.argv.slice(2)

// ---- api commands: talk to a running pricelab over /v1 with an api key. no download ----
const API = new Set(['margin', 'losers', 'customer', 'coverage', 'gaps', 'next', 'sync', 'drafts', 'replay', 'switch', 'openapi'])
if (API.has(args[0]) && !args.includes('--help') && !args.includes('-h')) {
  process.exit(await api(args))
}

function usd(cents) {
  const n = Math.abs(Number(cents) || 0) / 100
  return `${cents < 0 ? '-' : ''}$${n.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`
}

function flag(list, name) {
  const i = list.indexOf(name)
  return i >= 0 ? list[i + 1] : undefined
}

async function api(list) {
  const base = (process.env.PRICELAB_URL || 'http://localhost:8080').replace(/\/+$/, '')
  const key = process.env.PRICELAB_API_KEY
  const asJson = list.includes('--json')
  if (!key) {
    console.error('pricelab: set PRICELAB_API_KEY to a workspace api key (pricelab app, Settings, API keys).')
    return 2
  }
  const call = async (method, path, body) => {
    const headers = { authorization: `Bearer ${key}`, accept: 'application/json', 'user-agent': `pricelab-cli/${pkg.version}` }
    if (body !== undefined) headers['content-type'] = 'application/json'
    // a write sends an Idempotency-Key, so a retry after a dropped answer never runs twice
    if (method !== 'GET') headers['idempotency-key'] = process.env.PRICELAB_IDEMPOTENCY_KEY || randomUUID()
    let res
    try {
      res = await fetch(`${base}${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
    } catch {
      throw new Error(`no pricelab at ${base}. Start it (npx github:${REPO}) or set PRICELAB_URL`)
    }
    const text = await res.text()
    let data
    try { data = JSON.parse(text) } catch { data = text }
    if (!res.ok) {
      const e = data?.error
      throw new Error(e?.message ? `${e.message} (${e.code})` : `${res.status} ${text.slice(0, 200)}`)
    }
    return data
  }
  const out = (data, words) => console.log(asJson ? JSON.stringify(data, null, 2) : words(data))
  const [cmd, sub, ...rest] = list.filter((a) => a !== '--json')
  try {
    switch (cmd) {
      case 'margin':
        out(await call('GET', '/v1/margin'), (m) => {
          const lines = []
          const w = m.worst_customer
          if (w) lines.push(`Your worst customer is ${w.name}, losing ${usd(w.loss_per_month_cents)} a month.`)
          lines.push(m.customers_losing_money ? `${m.customers_losing_money} of ${m.customers} customers lose money: ${usd(m.loss_per_month_cents)} a month in all.` : `No customer loses money. ${m.customers} customers.`)
          lines.push(`Gross margin ${m.gross_margin_pct.toFixed(1)}%: billed ${usd(m.billed_cents)}, AI cost ${usd(m.ai_cost_cents)}, ${m.meta.window}.`)
          lines.push(`Next: ${m.next}`)
          return lines.join('\n')
        })
        return 0
      case 'losers': {
        const limit = flag(list, '--limit') || '10'
        out(await call('GET', `/v1/customers?losing=true&limit=${encodeURIComponent(limit)}`), (r) =>
          r.data.length ? r.data.map((c) => `${c.id}  ${c.name}  ${c.plan}  billed ${usd(c.billed_cents)}  AI ${usd(c.ai_cost_cents)}  loses ${usd(c.loss_per_month_cents)}/month  (${c.certainty})`).join('\n') : 'Nobody loses money.')
        return 0
      }
      case 'customer':
        if (!sub) throw new Error('name a customer: pricelab customer cus_...')
        out(await call('GET', `/v1/customers/${encodeURIComponent(sub)}`), ({ customer: c }) =>
          `${c.name} (${c.plan}): billed ${usd(c.billed_cents)}, AI cost ${usd(c.ai_cost_cents)}, margin ${c.margin_pct.toFixed(1)}%${c.losing_money ? `, loses ${usd(c.loss_per_month_cents)} a month` : ''}. Costliest feature: ${c.costliest_feature}. Cost basis: ${c.cost_basis}.`)
        return 0
      case 'coverage':
      case 'gaps':
        out(await call('GET', '/v1/coverage'), (c) => {
          const head = `AI cost ${usd(c.total_ai_cost_cents)}, ${c.window}: ${c.matched_exactly_pct}% matched exactly, ${c.matched_by_name_pct}% by name, ${c.split_by_usage_pct}% split by usage, ${c.not_matched_pct}% not matched.`
          return cmd === 'gaps' ? [head, ...(c.gaps.length ? c.gaps.map((g) => `- ${g}`) : ['No coverage gaps.'])].join('\n') : [head, ...c.sources.map((s) => `${s.name}: ${s.state}. ${s.detail}`)].join('\n')
        })
        return 0
      case 'next':
        out(await call('GET', '/v1/onboarding'), (o) => [...o.steps.map((s) => `${s.done ? '[x]' : '[ ]'} ${s.id}: ${s.detail}`), o.next ? `Next: ${o.next}` : 'All set.'].join('\n'))
        return 0
      case 'sync':
        out(await call('POST', '/v1/sync', {}), (r) => `Read Stripe in ${r.took_ms} ms. ${r.margin.customers_losing_money} customers lose ${usd(r.margin.loss_per_month_cents)} a month.`)
        return 0
      case 'drafts': {
        const d = list.includes('--new') ? await call('POST', '/v1/drafts', {}) : await call('GET', '/v1/drafts')
        out(d, (p) => [...p.drafts.map((m) => `${m.id === p.recommended ? '*' : ' '} ${m.id}  ${m.name}: ${m.headline}`), `Recommended: ${p.recommended}. ${p.why}`].join('\n'))
        return 0
      }
      case 'replay': {
        let r = list.includes('--new') ? await call('POST', '/v1/replays', {}) : await call('GET', '/v1/replays/latest')
        while (list.includes('--wait') && r.status === 'running') {
          await new Promise((ok) => setTimeout(ok, 2000))
          r = await call('GET', `/v1/replays/${r.id}`)
        }
        out(r, (x) => x.status !== 'done' ? `Replay ${x.id}: ${x.status} (${x.done}/${x.total}).${x.error ? ' ' + x.error : ''}` : [
          `Replay ${x.id}, ${x.stripe_previews} Stripe invoice previews${x.drafts_current ? '' : ' (the drafts changed since: replay again before a switch)'}:`,
          ...[x.today, ...x.drafts].map((m) => `  ${m.id.padEnd(14)} revenue ${usd(m.revenue_cents)}  margin ${m.margin_pct.toFixed(1)}%  losing ${m.customers_losing_money}  pay more ${m.pay_more}, less ${m.pay_less}`),
          x.note,
        ].join('\n'))
        return 0
      }
      case 'switch': {
        if (sub === 'request') {
          const model = flag(rest, '--model')
          const customers = (flag(rest, '--customers') || '').split(',').map((c) => c.trim()).filter(Boolean)
          if (!model || !customers.length) throw new Error('pricelab switch request --model <draft id> --customers cus_a,cus_b')
          out(await call('POST', '/v1/switches', { model, customers }), (s) => [
            `Proposed ${s.id}: move ${s.diff.customers.length} customers to ${s.diff.model_name}. Nothing changed in Stripe.`,
            ...s.diff.rows.map((r) => `  ${r.name || r.customer}: pays ${usd(r.pays_now_cents)}, would pay ${usd(r.would_pay_cents)}`),
            `Confirmation id (works once, until ${s.expires_at}): ${s.confirmation_id}`,
            `An owner or admin runs it: pricelab switch confirm ${s.id} --confirmation ${s.confirmation_id}`,
          ].join('\n'))
          return 0
        }
        if (sub === 'confirm') {
          const id = rest.find((a) => a.startsWith('sw_'))
          const confirmation = flag(rest, '--confirmation')
          if (!id || !confirmation) throw new Error('pricelab switch confirm sw_... --confirmation swc_...')
          out(await call('POST', `/v1/switches/${encodeURIComponent(id)}/confirm`, { confirmation_id: confirmation }), (s) => `Confirmed ${s.id}: ${s.status}. ${s.next}`)
          return 0
        }
        if (sub === 'status' || !sub) {
          const id = rest.find((a) => a.startsWith('sw_'))
          const d = id ? await call('GET', `/v1/switches/${encodeURIComponent(id)}`) : await call('GET', '/v1/switches?limit=5')
          const one = (s) => `${s.id}  ${s.status}  ${s.diff.model_name}, ${s.diff.customers.length} customers, by ${s.proposed_by}${s.confirmed_by ? `, confirmed by ${s.confirmed_by}` : ''}`
          out(d, (x) => (x.data ? x.data.map(one).join('\n') || 'No switches yet.' : [one(x), ...(x.receipt?.steps || []).map((st) => `  ${st.ok ? 'ok ' : 'NO '} ${st.label}: ${st.detail}`)].join('\n')))
          return 0
        }
        throw new Error('pricelab switch request | confirm | status')
      }
      case 'openapi':
        console.log(JSON.stringify(await call('GET', '/v1/openapi.json'), null, 2))
        return 0
    }
  } catch (e) {
    console.error(`pricelab: ${e.message}`)
    return 1
  }
  return 2
}

if (args.includes('--help') || args.includes('-h')) {
  console.log(`pricelab ${pkg.version}: a pricing guard for AI products, on your Stripe sandbox.

Usage:
  npx github:${REPO}                 start on http://localhost:8080 and open the browser
  npx github:${REPO} init            connect your billing and AI providers, read only
  npx github:${REPO} init --help     what init reads, and its options
  npx github:${REPO} seed            build the fictional demo business in your sandbox
  npx github:${REPO} --no-open       start without opening the browser

Ask a running pricelab (needs PRICELAB_API_KEY; PRICELAB_URL, default http://localhost:8080):
  margin                             the loss a month and your worst customer
  losers [--limit N]                 customers who lose money, worst first
  customer cus_...                   one customer's margin
  coverage | gaps                    where AI cost comes from, and what is not matched
  next                               the next setup step
  sync                               read Stripe again
  drafts [--new]                     pricing drafts (--new drafts again)
  replay [--new] [--wait]            Stripe-priced replay of the last 90 days
  switch request --model M --customers cus_a,cus_b
  switch confirm sw_... --confirmation swc_...   (an owner or admin)
  switch status [sw_...]
  openapi                            the /v1 OpenAPI document
  add --json to any of these for the raw answer

Environment (or a .env file in this folder):
  STRIPE_SECRET_KEY   a sandbox or test key (sk_test_ or rk_test_). Live keys are refused.
  OPENAI_API_KEY      optional, tunes the pricing models with AI
  METRONOME_API_KEY   optional, the AI cost ledger
  PORT                default 8080
  PRICELAB_VERSION    a release tag to run instead of v${pkg.version}`)
  process.exit(0)
}

const targets = {
  'linux-x64': 'x86_64-unknown-linux-gnu',
  'linux-arm64': 'aarch64-unknown-linux-gnu',
  'darwin-x64': 'x86_64-apple-darwin',
  'darwin-arm64': 'aarch64-apple-darwin',
  'win32-x64': 'x86_64-pc-windows-msvc',
}
const target = targets[`${process.platform}-${process.arch}`]
if (!target) {
  console.error(`pricelab has no build for ${process.platform} ${process.arch} yet. Run it with Docker instead: see the README.`)
  process.exit(1)
}

const tag = process.env.PRICELAB_VERSION || `v${pkg.version}`
const cacheRoot = process.platform === 'win32' ? join(process.env.LOCALAPPDATA || homedir(), 'pricelab') : join(process.env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'pricelab')
const dir = join(cacheRoot, tag, target)
const exe = join(dir, process.platform === 'win32' ? 'pricelab.exe' : 'pricelab')

async function get(url) {
  const res = await fetch(url, { redirect: 'follow', headers: { 'user-agent': 'pricelab-npx' } })
  if (!res.ok) throw new Error(`${res.status} for ${url}`)
  return Buffer.from(await res.arrayBuffer())
}

async function install() {
  const base = process.env.PRICELAB_DOWNLOAD_URL || `https://github.com/${REPO}/releases/download/${tag}`
  const asset = `pricelab-${target}.tar.gz`
  process.stderr.write(`pricelab: downloading ${tag} for ${target}\n`)
  const [archive, sums] = await Promise.all([get(`${base}/${asset}`), get(`${base}/SHA256SUMS`)])
  const want = sums.toString().split('\n').find((l) => l.trim().endsWith(asset))?.split(/\s+/)[0]
  const got = createHash('sha256').update(archive).digest('hex')
  if (!want || want !== got) throw new Error(`the download does not match its SHA-256 in SHA256SUMS (${asset}). Nothing was run.`)
  mkdirSync(dir, { recursive: true })
  const tmp = join(tmpdir(), `pricelab-${process.pid}.tar.gz`)
  writeFileSync(tmp, archive)
  const r = spawnSync('tar', ['-xzf', tmp, '-C', dir], { stdio: 'inherit' })
  rmSync(tmp, { force: true })
  if (r.status !== 0 || !existsSync(exe)) {
    rmSync(dir, { recursive: true, force: true })
    throw new Error('could not unpack the download with tar')
  }
}

function open(url) {
  const cmd = process.platform === 'darwin' ? 'open' : process.platform === 'win32' ? 'cmd' : 'xdg-open'
  const a = process.platform === 'win32' ? ['/c', 'start', '', url] : [url]
  try {
    spawn(cmd, a, { stdio: 'ignore', detached: true }).unref()
  } catch {
    /* no browser here: the URL is printed */
  }
}

try {
  if (!existsSync(exe)) await install()
} catch (e) {
  console.error(`pricelab: ${e.message}`)
  process.exit(1)
}

const noOpen = args.includes('--no-open')
const passArgs = args.filter((a) => a !== '--no-open')
const command = passArgs[0] ?? 'serve'
const port = process.env.PORT || '8080'
const dataDir = join(homedir(), '.pricelab')
const env = {
  ...process.env,
  PRICELAB_WEB_DIR: join(dir, 'web'),
  PRICELAB_DB: process.env.PRICELAB_DB || join(dataDir, 'pricelab.db'),
  PORT: port,
  HOST: process.env.HOST || '127.0.0.1',
  PUBLIC_URL: process.env.PUBLIC_URL || `http://localhost:${port}`,
}
const child = spawn(exe, passArgs.length ? passArgs : ['serve'], { stdio: 'inherit', env })
if (command === 'serve') {
  const url = `http://localhost:${port}`
  process.stderr.write(`pricelab: open ${url} (Ctrl+C to stop)\n`)
  if (!noOpen) setTimeout(() => open(url), 1200)
}
for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => child.kill(sig))
child.on('exit', (code) => process.exit(code ?? 0))
