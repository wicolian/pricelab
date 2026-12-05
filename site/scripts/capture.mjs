// captures the read-only answers of the public demo's MCP endpoint into content/demo.json.
// the site build reads that file, so every demo number on the site is what the demo answered.
// it speaks MCP over streamable HTTP: initialize, initialized, tools/list, then tools/call.
// run: node scripts/capture.mjs [url]   (default: the public demo)
import { writeFile } from 'node:fs/promises'

const url = process.argv[2] ?? 'https://pricelab.kelashik.workers.dev/mcp/demo'
const headers = { 'content-type': 'application/json', accept: 'application/json, text/event-stream' }
let id = 0
let session

async function rpc(method, params, notify = false) {
  const body = { jsonrpc: '2.0', method, ...(params ? { params } : {}), ...(notify ? {} : { id: ++id }) }
  const res = await fetch(url, {
    method: 'POST',
    headers: { ...headers, ...(session ? { 'mcp-session-id': session } : {}) },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(60_000),
  })
  session = res.headers.get('mcp-session-id') ?? session
  if (notify) return null
  if (!res.ok) throw new Error(`${method}: HTTP ${res.status}`)
  const text = await res.text()
  // a streamable HTTP server may answer as one JSON body or as server-sent events
  const json = text.trimStart().startsWith('{')
    ? JSON.parse(text)
    : JSON.parse(text.split('\n').filter((l) => l.startsWith('data:')).map((l) => l.slice(5)).join(''))
  if (json.error) throw new Error(`${method}: ${json.error.message}`)
  return json.result
}

const tool = async (name, args = {}) => {
  const r = await rpc('tools/call', { name, arguments: args })
  if (r.isError) throw new Error(`${name}: ${r.content?.[0]?.text}`)
  return JSON.parse(r.content[0].text)
}

async function httpReplay() {
  const res = await fetch(new URL('/api/replay', url), { signal: AbortSignal.timeout(30_000) })
  if (!res.ok) throw new Error(`/api/replay: HTTP ${res.status}`)
  const r = await res.json()
  return {
    status: r.status,
    done: r.done,
    total: r.total,
    baseline: { name: r.baseline.name, margin_pct: r.baseline.margin_pct, loss_customers: r.baseline.loss_customers },
  }
}

// the demo's own pricing page example: its paid Stripe revenue for the last month and the fee on it.
// the site shows this number as the demo does; it never works the fee out itself
async function httpPricing() {
  const res = await fetch(new URL('/api/pricing', url), { signal: AbortSignal.timeout(30_000) })
  if (!res.ok) throw new Error(`/api/pricing: HTTP ${res.status}`)
  const e = (await res.json()).example
  if (!e) throw new Error('/api/pricing: no example for the demo business')
  const { business, label, revenue_cents, invoices, fee_cents, on_floor, at_cap } = e
  return { business, label, revenue_cents, invoices, fee_cents, on_floor, at_cap }
}

const init = await rpc('initialize', {
  protocolVersion: '2025-06-18',
  capabilities: {},
  clientInfo: { name: 'pricelab-site-capture', version: '1' },
})
await rpc('notifications/initialized', undefined, true)
const { tools } = await rpc('tools/list')

const out = {
  captured_at: new Date().toISOString(),
  endpoint: url,
  server: init.serverInfo,
  protocol: init.protocolVersion,
  tools: tools.map((t) => ({
    name: t.name,
    title: t.title,
    // the first sentence of the server's own description
    about: (t.description ?? '').split(/(?<=\.)\s/)[0],
    read_only: t.annotations?.readOnlyHint === true,
  })),
  // the hero shows the worst customer only: the same tool, asked for one
  losing_top: await tool('losing_customers', { limit: 1 }),
  losing_customers: await tool('losing_customers', { limit: 3 }),
  margin_summary: await tool('margin_summary'),
  replay_results: await tool('replay_results'),
  data_sources_coverage: await tool('data_sources_coverage'),
  // the plain HTTP API the app reads, for the developer page: the same replay, as JSON
  api_replay: await httpReplay(),
  // the fee the demo's pricing page shows, with its window
  pricing_example: await httpPricing(),
}
if (!out.margin_summary.demo_data) throw new Error('the endpoint did not say demo_data: true; refusing to put it on the site')
await writeFile(new URL('../content/demo.json', import.meta.url), JSON.stringify(out, null, 2) + '\n')
console.log(`captured ${out.tools.length} tools from ${url} at ${out.captured_at}`)
console.log(`${out.margin_summary.customers_losing_money} of ${out.margin_summary.customers} lose money, leak ${out.margin_summary.alarm.leak_per_month} a month`)
