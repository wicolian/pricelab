// two fake servers for the tests: a pricelab (records what it is sent, answers
// the way server/src/api.rs does) and a model provider (OpenAI and Anthropic
// shaped answers, plain and streamed)
import { createServer, type IncomingMessage, type Server } from 'node:http'

export interface Fake {
  url: string
  server: Server
  close(): Promise<void>
}

const listen = async (handler: Parameters<typeof createServer>[1]): Promise<Fake> => {
  const server = createServer(handler)
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()))
  const url = `http://127.0.0.1:${(server.address() as { port: number }).port}`
  return {
    url,
    server,
    close: () =>
      new Promise<void>((r) => {
        server.closeAllConnections()
        server.close(() => r())
      }),
  }
}

const body = (req: IncomingMessage) =>
  new Promise<string>((res) => {
    let s = ''
    req.on('data', (c) => (s += c))
    req.on('end', () => res(s))
  })

export interface FakePricelab extends Fake {
  /** every record the sink took, parsed */
  records: any[]
  /** the Authorization header of each request */
  auths: (string | undefined)[]
  /** how many POST /api/audr requests came in */
  posts: number
  check: { status: number; body: unknown; asks: any[] }
}

export async function fakePricelab(opts: { auditStatus?: () => number } = {}): Promise<FakePricelab> {
  const state = { records: [] as any[], auths: [] as (string | undefined)[], posts: 0, check: { status: 200, body: { decision: 'allow', model: '', losing: false, reason: 'ok' } as unknown, asks: [] as any[] } }
  const fake = await listen(async (req, res) => {
    const text = await body(req)
    state.auths.push(req.headers.authorization)
    if (req.url === '/api/harness/check') {
      const ask = JSON.parse(text)
      state.check.asks.push(ask)
      res.writeHead(state.check.status, { 'content-type': typeof state.check.body === 'string' ? 'text/html' : 'application/json' })
      const b: any = state.check.body
      res.end(typeof b === 'string' ? b : JSON.stringify({ ...b, model: b.model || ask.model }))
      return
    }
    if (req.url === '/api/audr') {
      state.posts++
      const status = opts.auditStatus?.() ?? 200
      if (status !== 200) {
        res.writeHead(status).end('refused')
        return
      }
      const recs = text.split('\n').filter(Boolean).map((l) => JSON.parse(l))
      // like the real sink: one bad record refuses the whole batch
      if (recs.some((r) => r.poison)) {
        res.writeHead(400).end('record is bad')
        return
      }
      state.records.push(...recs)
      res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ stored: recs.length, duplicates: 0, unpriced: recs.length, ignored: [], tasks: { resolved: 0, total: 0 } }))
      return
    }
    res.writeHead(404).end()
  })
  return Object.defineProperties(fake, {
    records: { get: () => state.records },
    auths: { get: () => state.auths },
    posts: { get: () => state.posts },
    check: { get: () => state.check },
  }) as FakePricelab
}

export interface FakeProvider extends Fake {
  /** the model each request asked for, in order */
  models: string[]
}

const sse = (events: { event?: string; data: unknown }[]) => events.map((e) => `${e.event ? `event: ${e.event}\n` : ''}data: ${typeof e.data === 'string' ? e.data : JSON.stringify(e.data)}\n\n`).join('')

/** answers like OpenAI (/v1/chat/completions, /v1/responses, /v1/embeddings) and Anthropic (/v1/messages) */
export async function fakeProvider(): Promise<FakeProvider> {
  const models: string[] = []
  const fake = await listen(async (req, res) => {
    const text = await body(req)
    const b = text ? JSON.parse(text) : {}
    if (b.model) models.push(b.model)
    const json = (o: unknown) => res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(o))
    const stream = (s: string) => res.writeHead(200, { 'content-type': 'text/event-stream' }).end(s)
    if (req.url === '/v1/chat/completions') {
      if (b.model === 'boom') return void res.writeHead(500, { 'content-type': 'application/json' }).end('{"error":{"message":"boom"}}')
      const usage = { prompt_tokens: 120, completion_tokens: 30, total_tokens: 150, prompt_tokens_details: { cached_tokens: 20 }, completion_tokens_details: { reasoning_tokens: 10 } }
      if (b.stream) {
        const chunk = (extra: object) => ({ id: 'c1', object: 'chat.completion.chunk', created: 1, model: `${b.model}-2026`, ...extra })
        return stream(sse([{ data: chunk({ choices: [{ index: 0, delta: { content: 'hi' } }] }) }, { data: chunk({ choices: [], usage }) }, { data: '[DONE]' }]))
      }
      return json({ id: 'c1', object: 'chat.completion', created: 1, model: `${b.model}-2026`, choices: [{ index: 0, message: { role: 'assistant', content: 'the answer' }, finish_reason: 'stop' }], usage })
    }
    if (req.url === '/v1/responses') {
      const response = { id: 'r1', object: 'response', created_at: 1, model: `${b.model}-2026`, status: 'completed', output: [], usage: { input_tokens: 200, output_tokens: 50, total_tokens: 250, input_tokens_details: { cached_tokens: 50 }, output_tokens_details: { reasoning_tokens: 0 } } }
      if (b.stream) return stream(sse([{ event: 'response.completed', data: { type: 'response.completed', sequence_number: 1, response } }]))
      return json(response)
    }
    if (req.url === '/v1/embeddings') return json({ object: 'list', model: b.model, data: [{ object: 'embedding', index: 0, embedding: [0.1, 0.2] }], usage: { prompt_tokens: 8, total_tokens: 8 } })
    if (req.url === '/v1/messages') {
      const usage = { input_tokens: 90, output_tokens: 40, cache_read_input_tokens: 10, cache_creation_input_tokens: 5 }
      const message = { id: 'm1', type: 'message', role: 'assistant', model: `${b.model}-2026`, content: [{ type: 'text', text: 'the answer' }], stop_reason: 'end_turn', stop_sequence: null, usage }
      if (b.stream) {
        return stream(
          sse([
            { event: 'message_start', data: { type: 'message_start', message: { ...message, content: [], usage: { ...usage, output_tokens: 1 } } } },
            { event: 'content_block_start', data: { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } } },
            { event: 'content_block_delta', data: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: 'the answer' } } },
            { event: 'content_block_stop', data: { type: 'content_block_stop', index: 0 } },
            { event: 'message_delta', data: { type: 'message_delta', delta: { stop_reason: 'end_turn', stop_sequence: null }, usage: { output_tokens: 40 } } },
            { event: 'message_stop', data: { type: 'message_stop' } },
          ]),
        )
      }
      return json(message)
    }
    res.writeHead(404).end()
  })
  return Object.assign(fake, { models }) as FakeProvider
}

export const until = async (cond: () => boolean, ms = 3000) => {
  const end = Date.now() + ms
  while (!cond() && Date.now() < end) await new Promise((r) => setTimeout(r, 10))
  if (!cond()) throw new Error('timed out waiting')
}
