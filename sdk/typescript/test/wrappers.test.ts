// the OpenAI and Anthropic wrappers on the real client libraries, against a
// fake provider: the client keeps its type and return values, streams still
// stream, and usage is read from the answer (streamed or not)
import { after, before, test } from 'node:test'
import assert from 'node:assert/strict'
import OpenAI from 'openai'
import Anthropic from '@anthropic-ai/sdk'
import { CapError, createClient, createHarness, Harness, type Client, type ClientOptions } from '../src/index.ts'
import { fakeSink, fakeProvider, type FakeSink, type FakeProvider } from './helpers.ts'

let sink: FakeSink
let provider: FakeProvider
let pl: Client
before(async () => {
  sink = await fakeSink()
  provider = await fakeProvider()
  pl = createClient({ url: sink.url, warn: () => {}, retryBaseMs: 5, check: true, checkCacheMs: 0 })
})
after(async () => {
  await sink.close()
  await provider.close()
})
const oa = () => new OpenAI({ apiKey: 'k', baseURL: `${provider.url}/v1`, maxRetries: 0 })
const an = () => new Anthropic({ apiKey: 'k', baseURL: provider.url, maxRetries: 0 })
const last = async () => {
  await pl.flush()
  return sink.records.at(-1)
}

test('the wrapped OpenAI client is still an OpenAI client and answers exactly like the plain one', async () => {
  // the type check is the compiler's: this line does not build if wrap() changes the type
  const client: OpenAI = pl.wrap(oa())
  const plain = await oa().chat.completions.create({ model: 'm1', messages: [{ role: 'user', content: 'x' }] })
  const wrapped = await pl.withCustomer('cus_oa', () => client.chat.completions.create({ model: 'm1', messages: [{ role: 'user', content: 'x' }] }))
  assert.deepEqual(wrapped, plain)
  // .withResponse() and .asResponse() survive, with the guard on
  const { data, response } = await pl.withCustomer('cus_oa', () => client.chat.completions.create({ model: 'm1', messages: [{ role: 'user', content: 'x' }] }).withResponse())
  assert.equal(response.status, 200)
  assert.deepEqual(data, plain)
  assert.equal(typeof client.models.list, 'function', 'methods that are not watched pass through')
})

test('openai: a streamed chat reports its usage after the app has read it, and the chunks arrive unchanged', async () => {
  const client = pl.wrap(oa())
  const stream = await pl.withCustomer('cus_stream', () => client.chat.completions.create({ model: 'm1', stream: true, stream_options: { include_usage: true }, messages: [{ role: 'user', content: 'x' }] }))
  const chunks: any[] = []
  for await (const c of stream) chunks.push(c)
  assert.equal(chunks[0].choices[0].delta.content, 'hi')
  assert.equal(chunks.length, 2)
  const r = await last()
  assert.equal(r.attribution.account_id, 'cus_stream')
  assert.deepEqual(r.usage.llm, { input_tokens: 100, cache_read_tokens: 20, output_tokens: 20, reasoning_tokens: 10, requests: 1 })
})

test('openai: a stream the app stops reading early is still reported once', async () => {
  const client = pl.wrap(oa())
  const n = sink.records.length
  const stream = await pl.withCustomer('cus_break', () => client.chat.completions.create({ model: 'm1', stream: true, messages: [{ role: 'user', content: 'x' }] }))
  for await (const _ of stream) break
  await pl.flush()
  assert.equal(sink.records.length - n, 1)
})

test('openai: responses and embeddings report usage under the right operation', async () => {
  const client = pl.wrap(oa())
  await pl.withCustomer('cus_resp', () => client.responses.create({ model: 'r1', input: 'x' }))
  assert.deepEqual((await last()).usage.llm, { input_tokens: 150, cache_read_tokens: 50, output_tokens: 50, reasoning_tokens: 0, requests: 1 })

  const streamed = await pl.withCustomer('cus_resp', () => client.responses.create({ model: 'r1', input: 'x', stream: true }))
  for await (const _ of streamed) void _
  assert.deepEqual((await last()).usage.llm.input_tokens, 150)

  await pl.withCustomer('cus_emb', () => client.embeddings.create({ model: 'e1', input: 'x' }))
  const e = await last()
  assert.equal(e.resource.operation, 'embedding')
  assert.equal(e.usage.llm.input_tokens, 8)
})

test('openai: an error from the provider reaches the app as it is, and nothing is reported', async () => {
  const client = pl.wrap(oa())
  const n = sink.records.length
  await assert.rejects(pl.withCustomer('cus_err', () => client.chat.completions.create({ model: 'boom', messages: [{ role: 'user', content: 'x' }] })), (e: any) => e instanceof OpenAI.APIError && e.status === 500)
  await pl.flush()
  assert.equal(sink.records.length, n)
})

test('anthropic: create, a raw stream and messages.stream all report usage, and the client keeps its type', async () => {
  const client: Anthropic = pl.wrap(an())
  const params = { model: 'c1', max_tokens: 50, messages: [{ role: 'user' as const, content: 'x' }] }
  const expected = { input_tokens: 90, cache_read_tokens: 10, cache_write_tokens: 5, output_tokens: 40, requests: 1 }

  const plain = await an().messages.create(params)
  const wrapped = await pl.withCustomer('cus_an', () => client.messages.create(params))
  assert.deepEqual(wrapped, plain)
  assert.deepEqual((await last()).usage.llm, expected)

  const raw = await pl.withCustomer('cus_an', () => client.messages.create({ ...params, stream: true }))
  let events = 0
  for await (const _ of raw) events++
  assert.equal(events, 6)
  assert.deepEqual((await last()).usage.llm, expected)

  const n = sink.records.length
  const s = await pl.withCustomer('cus_an', async () => client.messages.stream(params))
  const msg = await s.finalMessage()
  assert.equal(msg.content[0].type, 'text')
  await pl.flush()
  assert.equal(sink.records.length - n, 1)
  assert.deepEqual(sink.records.at(-1).usage.llm, expected)
  assert.equal(sink.records.at(-1).resource.provider, 'anthropic')
})

test('anthropic: the guard downgrades messages.create, and messages.stream uses the last answer', async () => {
  const client = pl.wrap(an())
  const params = { model: 'big', max_tokens: 50, messages: [{ role: 'user' as const, content: 'x' }] }
  sink.check.body = { decision: 'downgrade', model: 'small', losing: true, reason: 'losing' }
  const n = provider.models.length
  await pl.withCustomer('cus_g', () => client.messages.create(params))
  assert.deepEqual(provider.models.slice(n), ['small'])

  // messages.stream returns at once: the first call has no answer yet and goes ahead; once pricelab has answered, the next one is downgraded
  const fast = createClient({ url: sink.url, warn: () => {}, check: true })
  const c2 = fast.wrap(an())
  const m = provider.models.length
  await fast.withCustomer('cus_g2', async () => c2.messages.stream(params).finalMessage())
  await new Promise((r) => setTimeout(r, 100))
  await fast.withCustomer('cus_g2', async () => c2.messages.stream(params).finalMessage())
  assert.deepEqual(provider.models.slice(m), ['big', 'small'])
  sink.check.body = { decision: 'allow', model: '', losing: false, reason: 'ok' }
})

test('anthropic: legacy harness streams use recent downgrades and caps until they expire', async (t) => {
  const originalAnswer = sink.check.body
  t.after(() => { sink.check.body = originalAnswer })
  let now = Date.now()
  t.mock.method(Date, 'now', () => now)
  const params = { model: 'big', max_tokens: 50, messages: [{ role: 'user' as const, content: 'x' }] }

  for (const make of [(opts: ClientOptions) => new Harness(opts), createHarness]) {
    const harness = make({ url: sink.url, warn: () => {}, check: true })
    const client = harness.wrap(an())
    const stream = () => harness.withCustomer('cus_legacy_stream', () => client.messages.stream(params))
    const n = provider.models.length

    sink.check.body = { decision: 'downgrade', model: 'small', losing: true, reason: 'losing' }
    await harness.withCustomer('cus_legacy_stream', () => client.messages.create(params))
    await stream().finalMessage()
    assert.deepEqual(provider.models.slice(n), ['small', 'small'])

    sink.check.body = { decision: 'cap', model: 'big', losing: true, reason: 'capped' }
    await assert.rejects(harness.withCustomer('cus_legacy_stream', () => client.messages.create(params)), CapError)
    assert.throws(stream, { name: 'CapError', message: 'capped' })
    assert.deepEqual(provider.models.slice(n), ['small', 'small'])

    now += 30_000
    sink.check.body = { decision: 'allow', model: 'big', losing: false, reason: 'ok' }
    await stream().finalMessage()
    assert.deepEqual(provider.models.slice(n), ['small', 'small', 'big'])
    await harness.flush()
  }
})
