// the contract between the sdk and pricelab, through the real OpenAI client:
// what a customer's call reports, what the guard changes, and that nothing
// pricelab does can break the call
import { after, before, test } from 'node:test'
import assert from 'node:assert/strict'
import OpenAI from 'openai'
import { CapError, Harness, createClient, createHarness, type ClientOptions } from '../src/index.ts'
import { fakeSink, fakeProvider, type FakeSink, type FakeProvider } from './helpers.ts'

let sink: FakeSink
let provider: FakeProvider
before(async () => {
  sink = await fakeSink()
  provider = await fakeProvider()
})
after(async () => {
  await sink.close()
  await provider.close()
})
const openai = () => new OpenAI({ apiKey: 'sk-test', baseURL: `${provider.url}/v1`, maxRetries: 0 })
const ask = (client: OpenAI, model = 'gpt-6-luna', content = 'hello') => client.chat.completions.create({ model, messages: [{ role: 'user', content }] })
const fresh = (o: ClientOptions = {}) => {
  const warnings: string[] = []
  const pl = createClient({ url: sink.url, apiKey: 'pl_live_abc', warn: (m) => warnings.push(m), retryBaseMs: 5, ...o })
  return { pl, warnings }
}

test('legacy harness checks fail open after a cap unless caching is enabled', async () => {
  const cases = [
    { make: (opts: ClientOptions) => new Harness(opts), cached: false },
    { make: (opts: ClientOptions) => createHarness(opts), cached: false },
    { make: (opts: ClientOptions) => new Harness({ ...opts, checkCacheMs: 30_000 }), cached: true },
    { make: createClient, cached: true },
  ]
  for (const { make, cached } of cases) {
    const model = 'gpt-6-luna'
    let available = true
    const client = make({
      url: 'https://example.invalid',
      check: true,
      warn: () => {},
      fetch: async () => available
        ? Response.json({ decision: 'cap', model, losing: true, reason: 'capped' })
        : new Response(null, { status: 503 }),
    })
    await assert.rejects(client.decide('cus_fixture', model), CapError)
    available = false
    if (cached) {
      await assert.rejects(client.decide('cus_fixture', model), CapError)
    } else {
      assert.equal(await client.decide('cus_fixture', model), model)
    }
  }
})

test('a wrapped call reports the customer, the usage and the model the provider answered, and never the text', async () => {
  const { pl } = fresh()
  const before = sink.records.length
  const res = await pl.withCustomer('cus_report', () => ask(pl.wrap(openai()), 'gpt-6-luna', 'PROMPT-SECRET-7731'))
  assert.equal(res.choices[0].message.content, 'the answer')
  await pl.flush()
  const sent = sink.records.slice(before)
  assert.equal(sent.length, 1)
  const r = sent[0]
  assert.equal(r.attribution.account_id, 'cus_report')
  assert.equal(r.attribution.environment, 'production')
  assert.equal(r.resource.name, 'gpt-6-luna-2026') // the model the provider answered with
  assert.equal(r.resource.provider, 'openai')
  // 120 prompt tokens with 20 cached, 30 completion tokens with 10 reasoning: counted once each
  assert.deepEqual(r.usage.llm, { input_tokens: 100, cache_read_tokens: 20, output_tokens: 20, reasoning_tokens: 10, requests: 1 })
  const wire = JSON.stringify(sent)
  assert.ok(!wire.includes('PROMPT-SECRET-7731') && !wire.includes('the answer'), 'no prompt or completion text leaves the app')
})

test('the api key goes as a bearer token, and a pl_test_ key reports as test', async () => {
  const { pl } = fresh({ apiKey: 'pl_test_abc' })
  const n = sink.auths.length
  await pl.withCustomer('cus_key', () => ask(pl.wrap(openai())))
  await pl.flush()
  assert.equal(sink.auths[n], 'Bearer pl_test_abc')
  assert.equal(sink.records.at(-1).attribution.environment, 'test')
})

test('guard: allow keeps the model, downgrade calls the cheaper one, cap throws before the provider is called', async () => {
  const { pl } = fresh({ check: true, checkCacheMs: 0 })
  const client = pl.wrap(openai())
  const at = () => provider.models.length

  sink.check.body = { decision: 'allow', model: '', losing: true, reason: 'losing' }
  let n = at()
  await pl.withCustomer('cus_guard', () => ask(client, 'big-model'))
  assert.deepEqual(provider.models.slice(n), ['big-model'])

  sink.check.body = { decision: 'downgrade', model: 'small-model', losing: true, reason: 'losing' }
  n = at()
  const res = await pl.withCustomer('cus_guard', () => ask(client, 'big-model'))
  assert.deepEqual(provider.models.slice(n), ['small-model'], 'the provider got the cheaper model')
  assert.equal(res.model, 'small-model-2026')
  await pl.flush()
  assert.equal(sink.records.at(-1).resource.name, 'small-model-2026', 'the cost is booked on the model that ran')

  sink.check.body = { decision: 'cap', model: '', losing: true, reason: 'over the cap' }
  n = at()
  await assert.rejects(pl.withCustomer('cus_guard', () => ask(client, 'big-model')), (e: unknown) => e instanceof CapError && e.customer === 'cus_guard' && e.message === 'over the cap')
  assert.equal(at(), n, 'a capped call never reaches the provider')
  assert.deepEqual(sink.check.asks.at(-1), { customer: 'cus_guard', model: 'big-model' })
})

test('guard: a 5xx, a page that is not json and an answer it does not know all let the call go ahead', async () => {
  const { pl, warnings } = fresh({ check: true, checkCacheMs: 0 })
  const client = pl.wrap(openai())
  for (const [status, body] of [[500, { decision: 'cap' }], [200, '<html>spa</html>'], [200, { decision: 'explode', model: 'x' }]] as const) {
    sink.check.status = status
    sink.check.body = body
    const n = provider.models.length
    const res = await pl.withCustomer('cus_open', () => ask(client, 'big-model'))
    assert.equal(res.choices[0].message.content, 'the answer')
    assert.deepEqual(provider.models.slice(n), ['big-model'])
  }
  const said = warnings.filter((w) => w.includes('check skipped')).length
  assert.equal(said, 3, 'one warning per reason')
  sink.check.status = 500
  await pl.withCustomer('cus_open', () => ask(client, 'big-model'))
  assert.equal(warnings.filter((w) => w.includes('check skipped')).length, said, 'the same reason is not said again on every call')
  sink.check.status = 200
})

test('guard: an answer is reused for a while, so a busy customer does not add a request per call', async () => {
  const { pl } = fresh({ check: true, checkCacheMs: 60_000 })
  const client = pl.wrap(openai())
  sink.check.body = { decision: 'allow', model: '', losing: false, reason: 'ok' }
  const n = sink.check.asks.length
  for (let i = 0; i < 3; i++) await pl.withCustomer('cus_cache', () => ask(client))
  assert.equal(sink.check.asks.length - n, 1)
})

test('a 5xx from the sink is retried with the same record id, then dropped, and the call is never affected', async () => {
  let fails = 2
  const flaky = await fakeSink({ auditStatus: () => (fails-- > 0 ? 503 : 200) })
  const warnings: string[] = []
  const pl = createClient({ url: flaky.url, warn: (m) => warnings.push(m), retryBaseMs: 5 })
  const res = await pl.withCustomer('cus_retry', () => ask(pl.wrap(openai())))
  assert.equal(res.choices[0].message.content, 'the answer')
  await pl.flush()
  assert.equal(flaky.posts, 3, 'two refusals, then it went through')
  assert.equal(flaky.records.length, 1)

  fails = 99
  await pl.withCustomer('cus_retry', () => ask(pl.wrap(openai())))
  await pl.flush()
  assert.ok(warnings.some((w) => w.includes('dropped 1 records') && w.includes('503')), warnings.join('\n'))
  await flaky.close()
})

test('one record the sink refuses does not sink the good ones in its batch', async () => {
  const { pl, warnings } = fresh({ batchSize: 100 })
  const n = sink.records.length
  const good = (i: number) => ({ spec_version: '1.1.0', record_id: `good-record-${i}` })
  pl.record(good(1))
  pl.record(good(2))
  pl.record({ ...good(3), poison: true })
  pl.record(good(4))
  await pl.flush()
  assert.deepEqual(sink.records.slice(n).map((r) => r.record_id), ['good-record-1', 'good-record-2', 'good-record-4'])
  assert.ok(warnings.some((w) => w.includes('dropped 1 records')))
})

test('a call with no customer goes ahead, sends nothing, and says so once', async () => {
  const { pl, warnings } = fresh()
  const n = sink.records.length
  const client = pl.wrap(openai())
  await ask(client)
  await ask(client)
  await pl.flush()
  assert.equal(sink.records.length, n, 'a production record with no customer would get its whole batch refused')
  assert.equal(warnings.filter((w) => w.includes('no customer')).length, 1)
})

test('with no url the sdk does nothing and the call still works', async () => {
  const warnings: string[] = []
  const pl = createClient({ warn: (m) => warnings.push(m), check: true, fetch: (() => assert.fail('no request may go out')) as typeof fetch })
  const res = await pl.withCustomer('cus_x', () => ask(pl.wrap(openai())))
  assert.equal(res.choices[0].message.content, 'the answer')
  await pl.flush()
  assert.equal(pl.enabled, false)
  assert.equal(warnings.length, 1)
})

test('a record the server would refuse is never built: a long run id is replaced, a cost over 100 USD is sent without a cost', async () => {
  const { pl, warnings } = fresh()
  const n = sink.records.length
  const run = pl.run('cus_limits', { runId: 'x'.repeat(100) })
  assert.notEqual(run.runId, 'x'.repeat(100))
  assert.ok(run.runId.length >= 8 && run.runId.length <= 64)
  pl.reportCost({ customer: 'cus_limits', model: 'm', usage: { input_tokens: 1 }, cost: 250 })
  pl.reportCost({ customer: 'cus_limits', model: 'm', usage: { input_tokens: 1 }, cost: 0.0042 })
  await pl.flush()
  const [huge, fine] = sink.records.slice(n)
  assert.equal(huge.cost, undefined)
  assert.deepEqual(fine.cost, { total_cost: 0.0042, currency: 'USD' })
  assert.ok(warnings.some((w) => w.includes('over what pricelab takes')))
})

test('reportCost sends a call no wrapper saw, with the cost from price() when you give none', async () => {
  const { pl } = fresh({ price: (_m, u) => (u.input_tokens ?? 0) * 0.000001 })
  const n = sink.records.length
  pl.reportCost({ customer: 'cus_manual', model: 'my-model', provider: 'self-hosted', usage: { input_tokens: 2000, output_tokens: 10 }, feature: 'search' })
  await pl.flush()
  assert.equal(sink.records.length, n + 1)
  const r = sink.records.at(-1)
  assert.equal(r.attribution.feature_id, 'search')
  assert.equal(r.cost.total_cost, 0.002)
  assert.equal(r.run.run_type, 'single_call')
})

test('a run reports its calls and its outcome under one run id, and a throw marks it failed', async () => {
  const { pl } = fresh()
  const n = sink.records.length
  const run = pl.run('cus_run', { name: 'ticket' })
  await run.with(() => ask(pl.wrap(openai())))
  await run.with(() => ask(pl.wrap(openai())))
  run.resolve()
  run.fail() // already closed: ignored
  await assert.rejects(pl.withRun('cus_run', { name: 'second' }, async () => { throw new TypeError('bad input') }), TypeError)
  await pl.flush()
  const recs = sink.records.slice(n)
  const first = recs.filter((r) => r.run.name === 'ticket')
  assert.equal(new Set(first.map((r) => r.run.run_id)).size, 1)
  assert.deepEqual(first.map((r) => r.run.span_id), ['model-call-1', 'model-call-2', 'run-summary'])
  assert.equal(first.at(-1).run.outcome, 'resolved')
  assert.equal(recs.find((r) => r.run.name === 'second').run.outcome, 'failed')
})

test('logs carry a status and a fixed word, never the text of a response or an exception', async () => {
  const leaky = await fakeSink({ auditStatus: () => 503 })
  const warnings: string[] = []
  const pl = createClient({ url: leaky.url, warn: (m) => warnings.push(m), retries: 0, price: () => { throw new Error('SECRET-FROM-PRICE') } })
  pl.reportCost({ customer: 'cus_log', model: 'm', usage: { input_tokens: 1 } })
  pl.record({ spec_version: '1.1.0', record_id: 'record-for-log' })
  await pl.flush()
  assert.ok(warnings.some((w) => w.includes('dropped 1 records') && w.includes('503')), warnings.join('\n'))
  assert.ok(warnings.length >= 2, 'the throwing price() is reported too')
  assert.ok(!warnings.join('\n').includes('SECRET'), warnings.join('\n'))
  await leaky.close()
})

test('two calls that share a run id get different span ids, so the sink counts both', async () => {
  const { pl } = fresh()
  const n = sink.records.length
  pl.reportCost({ customer: 'cus_span', model: 'm', usage: { input_tokens: 1 }, runId: 'shared-run-id-1' })
  pl.reportCost({ customer: 'cus_span', model: 'm', usage: { input_tokens: 1 }, runId: 'shared-run-id-1' })
  await pl.flush()
  const [a, b] = sink.records.slice(n)
  assert.equal(a.run.run_id, b.run.run_id)
  assert.notEqual(a.run.span_id, b.run.span_id)
})
