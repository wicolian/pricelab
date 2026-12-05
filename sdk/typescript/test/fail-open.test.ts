// the harness must never block or break the app: a pricelab that hangs,
// refuses or is down means the call goes ahead and records are dropped
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { createHarness } from '../src/index.ts'

test('a pricelab that hangs or is down never blocks or breaks the call', async () => {
  // a server that accepts the request and never answers
  const hang = createServer(() => {})
  await new Promise<void>((r) => hang.listen(0, '127.0.0.1', () => r()))
  const port = (hang.address() as { port: number }).port
  const warnings: string[] = []
  const h = createHarness({ url: `http://127.0.0.1:${port}`, check: true, checkTimeoutMs: 100, warn: (m) => warnings.push(m) })

  const run = h.run('cus_123', { feature: 'chat' })
  const started = Date.now()
  const res = await run.call({ model: 'claude-opus-5-5', provider: 'anthropic' }, async (model) => ({
    type: 'message',
    model,
    usage: { input_tokens: 10, output_tokens: 5 },
  }))
  // the call ran on the model it asked for, and the check gave up quickly
  assert.equal(res.model, 'claude-opus-5-5')
  assert.ok(Date.now() - started < 1000, 'the check must time out fast')
  assert.ok(warnings.some((w) => w.includes('check skipped')))

  // sending to a closed port drops the batch with a warning and never rejects
  hang.closeAllConnections()
  await new Promise<void>((r) => hang.close(() => r()))
  run.resolve()
  await h.flush()
  assert.ok(warnings.some((w) => w.includes('dropped 2 records')), warnings.join('\n'))
})

test('middleware records a distinct span for each call in a shared run', async () => {
  const records: { run: { run_id: string; span_id: string }; cost: { total_cost: number } }[] = []
  const h = createHarness({
    url: 'https://example.invalid',
    fetch: async (_url, init) => {
      records.push(...String(init?.body).split('\n').map((line) => JSON.parse(line)))
      return new Response(null, { status: 204 })
    },
  })
  const runId = '01K4N8B0M2C5F7H9J1L3N6P8QR'
  const params = { providerOptions: { pricelab: { customer: 'cus_fixture', runId } } }
  const model = { modelId: 'fixture-model', provider: 'fixture' }
  const m = h.middleware()
  for (const cost of [0.012, 0.027]) {
    await m.wrapGenerate({ params, model, doGenerate: async () => ({ usage: { cost } }) })
  }
  await h.flush()
  assert.deepEqual(records.map((r) => [r.run.run_id, r.cost.total_cost]), [[runId, 0.012], [runId, 0.027]])
  assert.equal(new Set(records.map((r) => r.run.span_id)).size, 2)
})

test('harness warnings omit callback and network diagnostics', async () => {
  const warnings: string[] = []
  let attempt = 0
  const h = createHarness({
    url: 'https://example.invalid',
    // layer 0 had no retries; here a failed POST is tried again by default, so this test turns that off to see each failure once
    retries: 0,
    price: () => { throw new Error('private pricing detail') },
    warn: (warning) => warnings.push(warning),
    fetch: async () => {
      if (attempt++ === 0) return new Response('private response detail', { status: 502 })
      throw new Error('private transport detail')
    },
  })
  await h.run('cus_fixture').call({ model: 'fixture-model' }, async () => ({ usage: {} }))
  for (let i = 0; i < 2; i++) {
    h.run('cus_fixture').resolve()
    await h.flush()
  }
  assert.equal(warnings.length, 3)
  assert.ok(warnings.every((warning) => !warning.includes('private')), warnings.join('\n'))
  assert.ok(warnings.some((warning) => warning.includes('502') && warning.includes('1 records')))
})

test('price callback receives exclusive cached token buckets', async () => {
  const input: number[] = []
  const h = createHarness({
    url: 'https://example.invalid',
    price: (_model, usage) => {
      input.push(usage.input_tokens ?? 0, usage.cache_read_tokens ?? 0, usage.cache_write_tokens ?? 0)
      return 0.01
    },
    fetch: async () => new Response(null, { status: 204 }),
  })
  await h.run('cus_fixture').call({ model: 'fixture-model' }, async () => ({
    usage: { inputTokens: { total: 100, cacheRead: 20, cacheWrite: 30 }, outputTokens: { total: 10 } },
  }))
  await h.flush()
  assert.deepEqual(input, [50, 20, 30])
})
