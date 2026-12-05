// the Vercel AI SDK middleware, through wrapLanguageModel, generateText and
// streamText on the SDK's own mock model
import { after, before, test } from 'node:test'
import assert from 'node:assert/strict'
import { generateText, streamText, wrapLanguageModel } from 'ai'
import { MockLanguageModelV4 } from 'ai/test'
import { CapError, createPricelab, type Pricelab } from '../src/index.ts'
import { fakePricelab, type FakePricelab } from './helpers.ts'

let sink: FakePricelab
let pl: Pricelab
before(async () => {
  sink = await fakePricelab()
  pl = createPricelab({ url: sink.url, warn: () => {}, check: true, checkCacheMs: 0 })
})
after(async () => {
  await sink.close()
})

const usage = { inputTokens: { total: 120, noCache: 100, cacheRead: 20, cacheWrite: 0 }, outputTokens: { total: 30, text: 20, reasoning: 10 } }
const mock = (modelId: string, seen: string[]) =>
  new MockLanguageModelV4({
    provider: 'openai.chat',
    modelId,
    doGenerate: async () => {
      seen.push(modelId)
      return { content: [{ type: 'text', text: 'the answer' }], finishReason: { unified: 'stop', raw: 'stop' }, usage, warnings: [], response: { modelId: `${modelId}-2026` } } as any
    },
    doStream: async () => {
      seen.push(modelId)
      return {
        stream: new ReadableStream({
          start(c) {
            c.enqueue({ type: 'stream-start', warnings: [] })
            c.enqueue({ type: 'response-metadata', modelId: `${modelId}-2026` })
            c.enqueue({ type: 'text-start', id: 't' })
            c.enqueue({ type: 'text-delta', id: 't', delta: 'the answer' })
            c.enqueue({ type: 'text-end', id: 't' })
            c.enqueue({ type: 'finish', finishReason: { unified: 'stop', raw: 'stop' }, usage })
            c.close()
          },
        }),
      } as any
    },
  })
const last = async () => {
  await pl.flush()
  return sink.records.at(-1)
}

test('generateText: the customer from providerOptions is charged, the usage is read, the answer is untouched', async () => {
  const seen: string[] = []
  const model = wrapLanguageModel({ model: mock('gpt-big', seen), middleware: pl.middleware() })
  const { text } = await generateText({ model, prompt: 'PROMPT-SECRET-5521', providerOptions: { pricelab: { customer: 'cus_ai', feature: 'summarize' } } })
  assert.equal(text, 'the answer')
  const r = await last()
  assert.equal(r.attribution.account_id, 'cus_ai')
  assert.equal(r.attribution.feature_id, 'summarize')
  assert.equal(r.resource.name, 'gpt-big-2026')
  assert.deepEqual(r.usage.llm, { input_tokens: 100, cache_read_tokens: 20, cache_write_tokens: 0, output_tokens: 20, reasoning_tokens: 10, requests: 1 })
  assert.ok(!JSON.stringify(sink.records).includes('PROMPT-SECRET-5521'))
})

test('streamText: usage is read from the finish part once the app has read the stream', async () => {
  const model = wrapLanguageModel({ model: mock('gpt-big', []), middleware: pl.middleware() })
  const n = sink.records.length
  const result = streamText({ model, prompt: 'x', providerOptions: { pricelab: { customer: 'cus_stream' } } })
  assert.equal(await result.text, 'the answer')
  const r = await last()
  assert.equal(sink.records.length - n, 1)
  assert.equal(r.attribution.account_id, 'cus_stream')
  assert.equal(r.usage.llm.input_tokens, 100)
})

test('the customer can also come from withCustomer, and a call with none goes ahead unreported', async () => {
  const model = wrapLanguageModel({ model: mock('gpt-big', []), middleware: pl.middleware() })
  const n = sink.records.length
  await pl.withCustomer('cus_ctx', () => generateText({ model, prompt: 'x' }))
  assert.equal((await last()).attribution.account_id, 'cus_ctx')
  const text = (await generateText({ model, prompt: 'x' })).text
  assert.equal(text, 'the answer')
  await pl.flush()
  assert.equal(sink.records.length - n, 1)
})

test('guard: a downgrade runs the mapped cheaper model, a cap throws, and an unmapped downgrade keeps the model', async () => {
  const bigSeen: string[] = []
  const smallSeen: string[] = []
  const small = mock('gpt-small', smallSeen)
  const model = wrapLanguageModel({ model: mock('gpt-big', bigSeen), middleware: pl.middleware({ models: { 'gpt-small': small } }) })
  const opts = { prompt: 'x', providerOptions: { pricelab: { customer: 'cus_g' } } }

  sink.check.body = { decision: 'downgrade', model: 'gpt-small', losing: true, reason: 'losing' }
  await generateText({ model, ...opts })
  assert.deepEqual([bigSeen.length, smallSeen.length], [0, 1])
  assert.equal((await last()).resource.name, 'gpt-small-2026')

  sink.check.body = { decision: 'downgrade', model: 'gpt-unmapped', losing: true, reason: 'losing' }
  await generateText({ model, ...opts })
  assert.deepEqual([bigSeen.length, smallSeen.length], [1, 1], 'no model was given for it: the call keeps the one it asked for')

  sink.check.body = { decision: 'cap', model: '', losing: true, reason: 'over the cap' }
  await assert.rejects(generateText({ model, ...opts }), (e: unknown) => e instanceof CapError)
  assert.deepEqual([bigSeen.length, smallSeen.length], [1, 1])
  sink.check.body = { decision: 'allow', model: '', losing: false, reason: 'ok' }
})

test('when the AI SDK omits the uncached count, cache reads and cache writes both leave the input', async () => {
  const model = wrapLanguageModel({
    model: new MockLanguageModelV4({
      provider: 'anthropic.messages',
      modelId: 'claude-big',
      doGenerate: async () =>
        ({ content: [{ type: 'text', text: 'ok' }], finishReason: { unified: 'stop', raw: 'stop' }, usage: { inputTokens: { total: 100, cacheRead: 20, cacheWrite: 30 }, outputTokens: { total: 5 } }, warnings: [] }) as any,
    }),
    middleware: pl.middleware(),
  })
  await generateText({ model, prompt: 'x', providerOptions: { pricelab: { customer: 'cus_cache' } } })
  const r = await last()
  assert.equal(r.usage.llm.input_tokens, 50)
  assert.equal(r.usage.llm.cache_read_tokens + r.usage.llm.cache_write_tokens + r.usage.llm.input_tokens, 100, 'each input token is counted once')
})
