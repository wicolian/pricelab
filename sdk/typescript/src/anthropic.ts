// wrap an Anthropic client: messages.create and messages.stream (and the beta
// ones) report usage and honour the guard. The returned client is the same type.

import type { Pricelab, WrapOptions } from './client.ts'
import { callThrough, intercept, isAsyncIterable, once, watchStream, type Observe } from './wrap.ts'

const watchAnthropic = (h: Pricelab, kind: 'create' | 'stream'): Observe => (res, w) => {
  const done = once((r: any) => h.recordCall(w.run, { model: r?.model ?? w.model, provider: 'anthropic' }, r, w.started))
  if (kind === 'stream') {
    // messages.stream returns a MessageStream that is not a promise: its finalMessage event carries the usage
    if (typeof res?.on === 'function') res.on('finalMessage', (m: any) => done(m))
    return
  }
  Promise.resolve(res).then(
    (r) => {
      if (!isAsyncIterable(r)) return done(r)
      // a raw stream: message_start has the input and cache counts, message_delta the output count so far
      let message: any = { type: 'message', model: w.model, usage: {} }
      watchStream(
        r,
        (e) => {
          if (e?.type === 'message_start' && e.message) message = { type: 'message', model: e.message.model ?? w.model, usage: { ...e.message.usage } }
          else if (e?.type === 'message_delta' && e.usage) {
            for (const [k, v] of Object.entries(e.usage)) if (typeof v === 'number') message.usage[k] = v
          }
        },
        () => done(message),
      )
    },
    () => {
      // the call failed: nothing was billed that pricelab can see
    },
  )
}

export function wrapAnthropic<T extends object>(h: Pricelab, client: T, opts: WrapOptions = {}): T {
  const create = (orig: any, self: any) => (...args: any[]) => callThrough(h, opts, orig, self, args, watchAnthropic(h, 'create'))
  const stream = (orig: any, self: any) => (...args: any[]) => callThrough(h, opts, orig, self, args, watchAnthropic(h, 'stream'), true)
  return intercept(client, {
    'messages.create': create,
    'messages.stream': stream,
    'beta.messages.create': create,
    'beta.messages.stream': stream,
  })
}
