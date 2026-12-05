// @pricelab/harness: wrap each AI call, tag the Stripe customer, and send one
// AUDR record (https://openaudr.dev, spec 1.1.0) per call to pricelab.
// Sending never blocks or breaks the app: records are batched and sent in
// the background, and any failure is dropped with a warning.

import { AsyncLocalStorage } from 'node:async_hooks'

export const SPEC_VERSION = '1.1.0'

export type Environment = 'production' | 'staging' | 'development' | 'test' | 'evaluation'
export type Outcome = 'resolved' | 'escalated' | 'abandoned' | 'failed'
export type Decision = 'allow' | 'downgrade' | 'cap'

export interface Usage {
  input_tokens?: number
  output_tokens?: number
  cache_read_tokens?: number
  cache_write_tokens?: number
  reasoning_tokens?: number
  requests?: number
}

export interface CheckResult {
  decision: Decision
  model: string
  losing: boolean
  reason: string
  /** true when pricelab did not answer in time and the call went ahead */
  failedOpen?: boolean
}

export interface HarnessOptions {
  /** pricelab base url, for example https://pricelab.example.com */
  url: string
  /** PRICELAB_INGEST_TOKEN, when the server sets one */
  token?: string
  environment?: Environment
  /** emitter.name and emitter.version on each record */
  name?: string
  version?: string
  /** default feature_id when a call names none */
  feature?: string
  /** ask pricelab before each call (allow, downgrade or cap). Off by default */
  check?: boolean
  /** how long a check may take before the call goes ahead. Default 150 ms */
  checkTimeoutMs?: number
  /** records per POST. Default 50 */
  batchSize?: number
  /** longest a record waits before it is sent. Default 2000 ms */
  flushMs?: number
  /** records kept while pricelab is unreachable; older ones are dropped. Default 10000 */
  maxQueue?: number
  /** the cost of one call in USD, when the provider does not report it */
  price?: (model: string, usage: Usage) => number | undefined
  /** where warnings go. Default console.warn */
  warn?: (message: string) => void
  fetch?: typeof fetch
}

/** thrown when pricelab caps a customer and the workspace turned that rule on */
export class PricelabCapError extends Error {
  readonly customer: string
  readonly model: string
  constructor(customer: string, model: string, reason: string) {
    super(reason)
    this.name = 'PricelabCapError'
    this.customer = customer
    this.model = model
  }
}

/** UUIDv7: a time-ordered id the AUDR spec accepts for record_id and run_id */
export function uuidv7(now = Date.now()): string {
  const b = crypto.getRandomValues(new Uint8Array(16))
  for (let i = 0; i < 6; i++) b[i] = Math.floor(now / 2 ** (8 * (5 - i))) & 0xff
  b[6] = (b[6] & 0x0f) | 0x70
  b[8] = (b[8] & 0x3f) | 0x80
  const h = [...b].map((x) => x.toString(16).padStart(2, '0')).join('')
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`
}

const n = (v: unknown): number | undefined => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : undefined)
const sub = (a: number | undefined, b: number | undefined) => (a === undefined ? undefined : Math.max(0, a - (b ?? 0)))

/** read token usage from an OpenAI, Anthropic or AI SDK result into AUDR counters */
export function usageOf(res: any): Usage | undefined {
  const u = res?.usage
  if (!u || typeof u !== 'object') return undefined
  // AI SDK provider result: { inputTokens: { total, noCache, cacheRead, cacheWrite }, outputTokens: { total, text, reasoning } }
  if (u.inputTokens && typeof u.inputTokens === 'object') {
    const i = u.inputTokens
    const o = u.outputTokens ?? {}
    return {
      input_tokens: n(i.noCache) ?? sub(n(i.total), n(i.cacheRead)),
      cache_read_tokens: n(i.cacheRead),
      cache_write_tokens: n(i.cacheWrite),
      output_tokens: n(o.text) ?? sub(n(o.total), n(o.reasoning)),
      reasoning_tokens: n(o.reasoning),
      requests: 1,
    }
  }
  // older AI SDK: flat numbers, inputTokens includes cached input
  if (n(u.inputTokens) !== undefined || n(u.outputTokens) !== undefined) {
    return {
      input_tokens: sub(n(u.inputTokens), n(u.cachedInputTokens)),
      cache_read_tokens: n(u.cachedInputTokens),
      output_tokens: sub(n(u.outputTokens), n(u.reasoningTokens)),
      reasoning_tokens: n(u.reasoningTokens),
      requests: 1,
    }
  }
  // Anthropic messages: input_tokens already excludes the cache
  if ('cache_read_input_tokens' in u || res?.type === 'message') {
    return {
      input_tokens: n(u.input_tokens),
      cache_read_tokens: n(u.cache_read_input_tokens),
      cache_write_tokens: n(u.cache_creation_input_tokens),
      output_tokens: n(u.output_tokens),
      requests: 1,
    }
  }
  // OpenAI responses: input_tokens includes cached tokens, output includes reasoning
  if (n(u.input_tokens) !== undefined) {
    const cached = n(u.input_tokens_details?.cached_tokens)
    const reasoning = n(u.output_tokens_details?.reasoning_tokens)
    return {
      input_tokens: sub(n(u.input_tokens), cached),
      cache_read_tokens: cached,
      output_tokens: sub(n(u.output_tokens), reasoning),
      reasoning_tokens: reasoning,
      requests: 1,
    }
  }
  // OpenAI chat completions
  if (n(u.prompt_tokens) !== undefined) {
    const cached = n(u.prompt_tokens_details?.cached_tokens)
    const reasoning = n(u.completion_tokens_details?.reasoning_tokens)
    return {
      input_tokens: sub(n(u.prompt_tokens), cached),
      cache_read_tokens: cached,
      output_tokens: sub(n(u.completion_tokens), reasoning),
      reasoning_tokens: reasoning,
      requests: 1,
    }
  }
  return undefined
}

/** cost the provider reported itself: OpenRouter usage.cost, AI Gateway providerMetadata.gateway.cost */
export function reportedCostOf(res: any): number | undefined {
  const c = res?.usage?.cost ?? res?.providerMetadata?.gateway?.cost
  const v = typeof c === 'string' ? Number(c) : c
  return n(v)
}

const clean = <T extends object>(o: T): T => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined)) as T

/** a provider slug as AUDR wants it: lowercase, from "anthropic.messages" or "openai.chat" */
export function providerSlug(p: string | undefined): string {
  const s = (p ?? 'unknown').split('.')[0].toLowerCase().replace(/[^a-z0-9-]/g, '-')
  return s || 'unknown'
}

interface CallInfo {
  model: string
  provider?: string
  feature?: string
}

export class Run {
  readonly runId: string
  readonly customer: string
  readonly feature: string | undefined
  readonly name: string | undefined
  private span = 0
  private closed = false
  private h: Harness
  constructor(h: Harness, customer: string, opts: { feature?: string; name?: string; runId?: string } = {}) {
    this.h = h
    this.customer = customer
    this.feature = opts.feature
    this.name = opts.name
    this.runId = opts.runId ?? uuidv7()
  }

  nextSpan(): string {
    this.span += 1
    return `model-call-${this.span}`
  }

  /**
   * wrap one model call. `fn` gets the model to use: the one asked for, or a
   * cheaper one when pricelab says so. A cap throws PricelabCapError.
   */
  async call<T>(info: CallInfo, fn: (model: string) => Promise<T>): Promise<T> {
    const model = await this.h.decide(this.customer, info.model)
    const started = Date.now()
    const res = await fn(model)
    this.h.recordCall(this, { ...info, model: (res as any)?.model ?? model }, res, started)
    return res
  }

  /** run `fn` with this run as the current one, so the AI SDK middleware finds it */
  with<T>(fn: () => T): T {
    return current.run(this, fn)
  }

  /** close the run with an outcome; pricelab counts a resolved run as a resolved task */
  end(outcome: Outcome, error?: { code?: string; reason?: string }): void {
    if (this.closed) return
    this.closed = true
    this.h.recordOutcome(this, outcome, error)
  }
  resolve() {
    this.end('resolved')
  }
  escalate() {
    this.end('escalated')
  }
  abandon() {
    this.end('abandoned')
  }
  fail(code = 'error', reason?: string) {
    this.end('failed', { code, reason })
  }
}

const current = new AsyncLocalStorage<Run>()

export class Harness {
  private queue: object[] = []
  private timer: ReturnType<typeof setTimeout> | undefined
  private sending: Promise<void> = Promise.resolve()
  private readonly o: Required<Pick<HarnessOptions, 'environment' | 'name' | 'version' | 'checkTimeoutMs' | 'batchSize' | 'flushMs' | 'maxQueue'>> & HarnessOptions
  constructor(opts: HarnessOptions) {
    this.o = {
      environment: 'production',
      name: '@pricelab/harness',
      version: '0.1.0',
      checkTimeoutMs: 150,
      batchSize: 50,
      flushMs: 2000,
      maxQueue: 10_000,
      ...opts,
      url: opts.url.replace(/\/+$/, ''),
    }
  }

  private warn(m: string) {
    try {
      ;(this.o.warn ?? console.warn)(`pricelab harness: ${m}`)
    } catch {
      // a broken logger must not break the app either
    }
  }

  private headers(): Record<string, string> {
    return { 'content-type': 'application/json', ...(this.o.token ? { authorization: `Bearer ${this.o.token}` } : {}) }
  }

  run(customer: string, opts?: { feature?: string; name?: string; runId?: string }): Run {
    return new Run(this, customer, opts)
  }

  /** the run started by Run.with, if any */
  current(): Run | undefined {
    return current.getStore()
  }

  /** ask pricelab what to do. Any error or a slow answer means allow */
  async check(customer: string, model: string): Promise<CheckResult> {
    const open = (why: string): CheckResult => ({ decision: 'allow', model, losing: false, reason: why, failedOpen: true })
    try {
      const res = await (this.o.fetch ?? fetch)(`${this.o.url}/api/harness/check`, {
        method: 'POST',
        headers: this.headers(),
        body: JSON.stringify({ customer, model }),
        signal: AbortSignal.timeout(this.o.checkTimeoutMs),
      })
      if (!res.ok) return open(`pricelab answered ${res.status}`)
      const d = (await res.json()) as CheckResult
      if (!['allow', 'downgrade', 'cap'].includes(d?.decision) || typeof d.model !== 'string' || !d.model) return open('pricelab sent an answer the harness does not know')
      return d
    } catch (e) {
      return open(`no answer from pricelab (${(e as Error)?.name ?? 'error'})`)
    }
  }

  /** the model to call. Throws PricelabCapError only on a cap */
  async decide(customer: string, model: string): Promise<string> {
    if (!this.o.check) return model
    const d = await this.check(customer, model)
    if (d.failedOpen) this.warn(`check skipped, calling ${model}: ${d.reason}`)
    if (d.decision === 'cap') throw new PricelabCapError(customer, model, d.reason)
    return d.decision === 'downgrade' ? d.model : model
  }

  /** queue one AUDR record. Never throws */
  record(rec: object): void {
    try {
      this.queue.push(rec)
      if (this.queue.length > this.o.maxQueue) {
        const drop = this.queue.length - this.o.maxQueue
        this.queue.splice(0, drop)
        this.warn(`dropped ${drop} old records: pricelab is not taking them`)
      }
      if (this.queue.length >= this.o.batchSize) void this.flush()
      else if (!this.timer) {
        this.timer = setTimeout(() => void this.flush(), this.o.flushMs)
        this.timer.unref?.()
      }
    } catch (e) {
      this.warn(`could not queue a record: ${(e as Error)?.message}`)
    }
  }

  /** send what is queued now. Resolves when sent or dropped; never rejects */
  flush(): Promise<void> {
    if (this.timer) {
      clearTimeout(this.timer)
      this.timer = undefined
    }
    this.sending = this.sending.then(async () => {
      while (this.queue.length > 0) {
        const batch = this.queue.splice(0, this.o.batchSize)
        try {
          const res = await (this.o.fetch ?? fetch)(`${this.o.url}/api/audr`, {
            method: 'POST',
            headers: { ...this.headers(), 'content-type': 'application/x-ndjson' },
            body: batch.map((r) => JSON.stringify(r)).join('\n'),
            signal: AbortSignal.timeout(5000),
          })
          if (!res.ok) this.warn(`dropped ${batch.length} records: pricelab answered ${res.status} ${(await res.text().catch(() => '')).slice(0, 200)}`)
        } catch (e) {
          this.warn(`dropped ${batch.length} records: ${(e as Error)?.message ?? 'send failed'}`)
        }
      }
    })
    return this.sending
  }

  private base(run: Run, span: string, ts: number) {
    return {
      spec_version: SPEC_VERSION,
      record_id: uuidv7(),
      emitter: { component: 'harness', name: this.o.name, version: this.o.version },
      timing: { event_time: new Date().toISOString(), duration_ms: Math.max(0, Date.now() - ts) },
      run: clean({ run_id: run.runId, span_id: span, name: run.name, run_type: 'agent_run' }),
    }
  }

  private attribution(run: Run, feature?: string) {
    return clean({
      environment: this.o.environment,
      account_id: run.customer,
      feature_id: feature ?? run.feature ?? this.o.feature,
    })
  }

  /** @internal */
  recordCall(run: Run, info: CallInfo, res: unknown, started: number): void {
    try {
      const usage = clean(usageOf(res) ?? { requests: 1 })
      const cost = reportedCostOf(res) ?? this.o.price?.(info.model, usage)
      this.record(
        clean({
          ...this.base(run, run.nextSpan(), started),
          resource: { provider: providerSlug(info.provider ?? guessProvider(res)), type: 'model', name: info.model, operation: 'generation', modality: 'text' },
          attribution: this.attribution(run, info.feature),
          usage: { llm: usage },
          cost: n(cost) === undefined ? undefined : { total_cost: cost, currency: 'USD' },
        }),
      )
    } catch (e) {
      this.warn(`could not build a record: ${(e as Error)?.message}`)
    }
  }

  /** @internal: the outcome record, shaped like the spec's harness outcome example */
  recordOutcome(run: Run, outcome: Outcome, error?: { code?: string; reason?: string }): void {
    try {
      const rec = this.base(run, 'run-summary', Date.now())
      this.record({
        ...rec,
        run: clean({ ...rec.run, outcome, error_code: error?.code, error_reason: error?.reason?.slice(0, 32) }),
        resource: { provider: 'self-hosted', type: 'tool', name: 'agent_loop', operation: 'tool_execution' },
        attribution: this.attribution(run),
        usage: { tool: { type: 'invocation', call_count: 1 } },
      })
    } catch (e) {
      this.warn(`could not build an outcome record: ${(e as Error)?.message}`)
    }
  }

  /**
   * AI SDK language model middleware. Use with wrapLanguageModel. The customer
   * comes from providerOptions.pricelab.customer, or from the run started with
   * Run.with. `models` maps a cheaper model id to a model to use on a downgrade.
   */
  middleware(opts: { specificationVersion?: 'v2' | 'v3' | 'v4'; models?: Record<string, any> } = {}) {
    const h = this
    const who = (params: any): Run | undefined => {
      const p = params?.providerOptions?.pricelab
      if (p?.customer) return h.run(String(p.customer), { feature: p.feature, runId: p.runId })
      return h.current()
    }
    const pick = async (run: Run | undefined, model: any) => {
      if (!run) return model
      const want = await h.decide(run.customer, model.modelId)
      if (want === model.modelId) return model
      const cheaper = opts.models?.[want]
      if (!cheaper) {
        h.warn(`pricelab asked for ${want}, but no model was given for it in middleware({ models }); calling ${model.modelId}`)
        return model
      }
      return cheaper
    }
    return {
      specificationVersion: opts.specificationVersion ?? 'v4',
      wrapGenerate: async ({ doGenerate, params, model }: any) => {
        const run = who(params)
        const use = await pick(run, model)
        const started = Date.now()
        const res = use === model ? await doGenerate() : await use.doGenerate(params)
        if (run) h.recordCall(run, { model: use.modelId, provider: use.provider }, res, started)
        else h.warn(`no customer on a call to ${use.modelId}: pass providerOptions.pricelab.customer or use run.with()`)
        return res
      },
      wrapStream: async ({ doStream, params, model }: any) => {
        const run = who(params)
        const use = await pick(run, model)
        const started = Date.now()
        const out = use === model ? await doStream() : await use.doStream(params)
        if (!run) {
          h.warn(`no customer on a call to ${use.modelId}: pass providerOptions.pricelab.customer or use run.with()`)
          return out
        }
        let finish: any
        const stream = out.stream.pipeThrough(
          new TransformStream({
            transform(part: any, c) {
              if (part?.type === 'finish') finish = part
              c.enqueue(part)
            },
            flush() {
              h.recordCall(run, { model: use.modelId, provider: use.provider }, finish ?? {}, started)
            },
          }),
        )
        return { ...out, stream }
      },
    }
  }
}

function guessProvider(res: any): string {
  if (res?.type === 'message') return 'anthropic'
  if (res?.object === 'chat.completion' || res?.object === 'response') return 'openai'
  return 'unknown'
}

export function createHarness(opts: HarnessOptions): Harness {
  return new Harness(opts)
}
