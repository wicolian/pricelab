// shared parts of the OpenAI and Anthropic wrappers. A wrapper is a Proxy: the
// client keeps its own type and every method it does not know passes through
// untouched. Only the create and stream methods are watched, and only the
// model name, the stream flag and the response's usage numbers are read.

import type { Pricelab, Run, WrapOptions } from './client.ts'

type Fn = (...args: any[]) => any

export interface Watch {
  run: Run
  /** the model the call went out with (after a downgrade) */
  model: string
  started: number
}

/** a Proxy over `client` where the methods named in `handlers` (dotted paths) are replaced */
export function intercept<T extends object>(client: T, handlers: Record<string, (orig: Fn, self: any) => Fn>, path = ''): T {
  return new Proxy(client, {
    get(target, prop) {
      const value: any = Reflect.get(target, prop, target)
      if (typeof prop !== 'string') return typeof value === 'function' ? value.bind(target) : value
      const here = path ? `${path}.${prop}` : prop
      if (handlers[here] && typeof value === 'function') return handlers[here](value, target)
      if (value && typeof value === 'object' && Object.keys(handlers).some((k) => k.startsWith(`${here}.`))) return intercept(value, handlers, here)
      return typeof value === 'function' ? value.bind(target) : value
    },
  }) as T
}

export const once = <A extends unknown[]>(fn: (...a: A) => void) => {
  let done = false
  return (...a: A) => {
    if (done) return
    done = true
    try {
      fn(...a)
    } catch {
      // watching a response must never break it
    }
  }
}

export const isAsyncIterable = (v: any): v is AsyncIterable<unknown> => !!v && typeof v === 'object' && typeof v[Symbol.asyncIterator] === 'function'

/** make `stream` report every chunk to `onChunk` as the app reads it, and `onEnd` when the app stops reading. Patched in place, so the stream keeps its type and identity */
export function watchStream(stream: any, onChunk: (chunk: any) => void, onEnd: () => void): void {
  const original = stream[Symbol.asyncIterator]
  Object.defineProperty(stream, Symbol.asyncIterator, {
    configurable: true,
    writable: true,
    value: function () {
      const source = original.call(stream) as AsyncIterable<unknown>
      return (async function* () {
        try {
          for await (const chunk of source) {
            try {
              onChunk(chunk)
            } catch {
              // watching must never break the stream
            }
            yield chunk
          }
        } finally {
          onEnd()
        }
      })()
    },
  })
}

export interface Observe {
  /** called once the call has gone out. `res` is whatever the client method returned */
  (res: any, w: Watch): void
}

/**
 * run one client method with the guard in front and the report behind.
 * With the guard off the client's own return value (its APIPromise) comes
 * back as it is. With the guard on the answer is a promise that still has
 * withResponse() and asResponse(). `sync` is for methods that return at once:
 * they use the last answer pricelab gave for that customer and model.
 */
export function callThrough(h: Pricelab, opts: WrapOptions, orig: Fn, self: any, args: any[], observe: Observe, sync = false): any {
  const body = args[0]
  const asked = typeof body?.model === 'string' ? (body.model as string) : undefined
  const run = h.runFor(opts.customer, opts.feature)
  const go = (use: string | undefined) => {
    const a = use && use !== asked ? [{ ...body, model: use }, ...args.slice(1)] : args
    const started = Date.now()
    const res = orig.apply(self, a)
    if (run) {
      try {
        observe(res, { run, model: use ?? asked ?? 'unknown', started })
      } catch {
        // watching must never break the call
      }
    }
    return res
  }
  if (!run || !asked || !h.guarding) return go(undefined)
  // a method that returns its stream at once (anthropic messages.stream) cannot wait for an answer: it uses the last one
  if (sync) return go(h.decideNow(run.customer, asked))
  let api: any
  const result: any = h.decide(run.customer, asked).then((use) => (api = go(use)))
  result.withResponse = () => result.then(() => api.withResponse())
  result.asResponse = () => result.then(() => api.asResponse())
  return result
}
