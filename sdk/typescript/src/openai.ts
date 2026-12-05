// wrap an OpenAI client: chat.completions.create, responses.create and
// embeddings.create report usage and honour the guard. The returned client is
// the same type, so streaming, .withResponse() and the rest keep working.

import type { Pricelab, WrapOptions } from './client.ts'
import { callThrough, intercept, isAsyncIterable, once, watchStream, type Observe } from './wrap.ts'

const watchOpenAI = (h: Pricelab, operation: 'generation' | 'embedding'): Observe => (res, w) => {
  const done = once((r: any) => h.recordCall(w.run, { model: r?.model ?? w.model, provider: 'openai', operation }, r, w.started))
  Promise.resolve(res).then(
    (r) => {
      if (!isAsyncIterable(r)) return done(r)
      // a stream: the last chunk with usage (chat, when include_usage is set) or the response.completed event (responses)
      let last: any = { model: w.model }
      watchStream(
        r,
        (c) => {
          if (c?.usage) last = { model: c.model ?? last.model, usage: c.usage }
          else if (c?.type === 'response.completed' && c.response) last = { model: c.response.model ?? last.model, usage: c.response.usage }
          else if (c?.model && !last.usage) last = { ...last, model: c.model }
        },
        () => done(last),
      )
    },
    () => {
      // the call failed: nothing was billed that pricelab can see
    },
  )
}

export function wrapOpenAI<T extends object>(h: Pricelab, client: T, opts: WrapOptions = {}): T {
  const handler = (operation: 'generation' | 'embedding') => (orig: any, self: any) => (...args: any[]) => callThrough(h, opts, orig, self, args, watchOpenAI(h, operation))
  return intercept(client, {
    'chat.completions.create': handler('generation'),
    'responses.create': handler('generation'),
    'embeddings.create': handler('embedding'),
  })
}
