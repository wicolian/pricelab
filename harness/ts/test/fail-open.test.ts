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
