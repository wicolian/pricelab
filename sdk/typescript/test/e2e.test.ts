// the sdk against a real pricelab server: what the wrappers send is what
// server/src/audr.rs accepts. Runs only when PRICELAB_E2E_URL points at one
// (a local `cargo run -- serve` with PRICELAB_INGEST_TOKEN set to PRICELAB_E2E_TOKEN):
//   PRICELAB_E2E_URL=http://127.0.0.1:8080 PRICELAB_E2E_TOKEN=... pnpm test
import { test } from 'node:test'
import assert from 'node:assert/strict'
import OpenAI from 'openai'
import Anthropic from '@anthropic-ai/sdk'
import { createPricelab, type IngestResult } from '../src/index.ts'
import { fakeProvider } from './helpers.ts'

const url = process.env.PRICELAB_E2E_URL
const token = process.env.PRICELAB_E2E_TOKEN
const skip = url ? false : 'set PRICELAB_E2E_URL to run against a real server'

const recording = () => {
  const answers: { status: number; body: any }[] = []
  const f: typeof fetch = async (input, init) => {
    const res = await fetch(input, init)
    if (String(input).endsWith('/api/audr')) answers.push({ status: res.status, body: await res.clone().json().catch(() => undefined) })
    return res
  }
  return { answers, f }
}

test('every record a wrapped call, a run outcome and reportCost send is accepted by the real server', { skip }, async () => {
  const provider = await fakeProvider()
  const { answers, f } = recording()
  const warnings: string[] = []
  const pl = createPricelab({ url, apiKey: token, fetch: f, warn: (m) => warnings.push(m), environment: 'test' })
  try {
    const openai = pl.wrap(new OpenAI({ apiKey: 'k', baseURL: `${provider.url}/v1`, maxRetries: 0 }))
    const claude = pl.wrap(new Anthropic({ apiKey: 'k', baseURL: provider.url, maxRetries: 0 }))
    const customer = `cus_e2e_${Date.now()}`
    const run = pl.run(customer, { name: 'e2e' })
    await run.with(async () => {
      await openai.chat.completions.create({ model: 'gpt-6-luna', messages: [{ role: 'user', content: 'x' }] })
      await claude.messages.create({ model: 'claude-sonnet-5-5', max_tokens: 10, messages: [{ role: 'user', content: 'x' }] })
      await openai.embeddings.create({ model: 'text-embedding-4', input: 'x' })
    })
    run.resolve()
    pl.reportCost({ customer, model: 'my-model', usage: { input_tokens: 5 }, cost: 0.001 })
    await pl.flush()

    assert.deepEqual(warnings, [])
    const result = answers.flatMap((a) => (a.status === 200 ? [a.body as IngestResult] : []))
    assert.equal(answers.length, result.length, 'every post got a 200')
    assert.equal(result.reduce((n, r) => n + r.stored, 0), 5, '3 calls + the outcome + the manual report')
    assert.deepEqual(result.flatMap((r) => r.ignored), [])
    assert.equal(result.at(-1)!.tasks.total >= 1, true)

    const guard = await pl.check(customer, 'gpt-6-luna')
    assert.equal(guard.decision, 'allow')
    assert.equal(guard.failedOpen, undefined, 'a real answer, not a fail open')
  } finally {
    await provider.close()
  }
})

test('a wrong key is refused by the server, the sdk drops the batch, and the app is not told', { skip }, async () => {
  const { answers, f } = recording()
  const warnings: string[] = []
  const pl = createPricelab({ url, apiKey: 'pl_test_wrong', fetch: f, warn: (m) => warnings.push(m), retries: 0 })
  pl.reportCost({ customer: 'cus_e2e_bad', model: 'm', usage: { input_tokens: 1 } })
  await pl.flush()
  assert.equal(answers[0].status, 401)
  assert.ok(warnings.some((w) => w.includes('dropped 1 records') && w.includes('401')))
})
