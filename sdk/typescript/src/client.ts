// the pricelab client: queue AUDR records and send them in the background,
// ask the guard before a call, and keep every failure away from the app.
// The one rule: pricelab being down, slow or misconfigured never breaks a call.

import { AsyncLocalStorage } from 'node:async_hooks'
import {
  LIMITS,
  SPEC_VERSION,
  clean,
  guessProvider,
  providerSlug,
  reportedCostOf,
  usageOf,
  uuidv7,
  type AudrRecord,
  type CheckResult,
  type Environment,
  type IngestResult,
  type Operation,
  type Outcome,
  type RunType,
  type Usage,
} from './audr.ts'
import { wrapAnthropic } from './anthropic.ts'
import { wrapOpenAI } from './openai.ts'
import { middleware, type MiddlewareOptions } from './aisdk.ts'
import { endpoint, type RouteName } from './routes.ts'
import { nodeOffline } from './node-offline.ts'
import {
  createOfflinePricing, pricingJson, readPricingJson,
  type CustomerMargin, type CustomerMarginRequest, type OfflineBinding,
  type PriceContractRequest, type Statement,
} from './offline.ts'
import { PaymentApiError, type Quote, type QuoteRequest, type PaidReceipt, type PaidRequest } from './payments.ts'

export const SDK_NAME = '@pricelab/sdk'
export const SDK_VERSION = '0.1.0'
const DEFAULT_CHECK_CACHE_MS = 30_000

export interface ClientOptions {
  /** pricelab base url, for example https://pricelab.example.com. Default: PRICELAB_URL. Without one the sdk does nothing and says so once */
  url?: string
  /** a workspace api key (pl_live_..., pl_test_...) or the server's PRICELAB_INGEST_TOKEN. Sent as `Authorization: Bearer`. Default: PRICELAB_API_KEY, then PRICELAB_INGEST_TOKEN */
  apiKey?: string
  /** the same as apiKey (the name layer 0 used) */
  token?: string
  /** pl_test_ keys default to test, everything else to production. PRICELAB_ENV overrides */
  environment?: Environment
  /** emitter.name and emitter.version on each record */
  name?: string
  version?: string
  /** default feature_id when a call names none */
  feature?: string
  /** ask pricelab before each call (allow, downgrade or cap). Off by default. PRICELAB_CHECK=1 turns it on */
  check?: boolean
  /** how long a check may take before the call goes ahead. Default 150 ms */
  checkTimeoutMs?: number
  /** how long an answer for one customer and model is reused. Default 30000 ms, except awaited Harness checks ask every time */
  checkCacheMs?: number
  /** records per POST. Default 50 */
  batchSize?: number
  /** longest a record waits before it is sent. Default 2000 ms */
  flushMs?: number
  /** records kept while pricelab is unreachable; older ones are dropped. Default 10000 */
  maxQueue?: number
  /** how long one POST may take. Default 5000 ms */
  sendTimeoutMs?: number
  /** tries after the first for a POST that got a 429, a 5xx or no answer. Default 2 for Client, 0 for Harness.
   * Records carry their id, so a retry never counts twice. */
  retries?: number
  /** first wait before a retry; it grows four times each try. Default 200 ms */
  retryBaseMs?: number
  /** the cost of one call in USD, when the provider does not report it */
  price?: (model: string, usage: Usage) => number | undefined
  /** where warnings go. Default console.warn */
  warn?: (message: string) => void
  fetch?: typeof fetch
  /** An initialized Wasm module, or another pricelab offline binding. Default: try the Node addon. */
  offline?: OfflineBinding
}

export type HarnessOptions = ClientOptions

/** thrown when pricelab caps a customer and the workspace turned that rule on */
export class CapError extends Error {
  readonly customer: string
  readonly model: string
  constructor(customer: string, model: string, reason: string) {
    super(reason)
    this.name = 'CapError'
    this.customer = customer
    this.model = model
  }
}

interface Ctx {
  customer?: string
  feature?: string
  run?: Run
}
const context = new AsyncLocalStorage<Ctx>()

export interface CallInfo {
  model: string
  provider?: string
  feature?: string
  operation?: Operation
}

export interface RunOptions {
  feature?: string
  name?: string
  runId?: string
  runType?: RunType
}

const okId = (s: string | undefined): s is string => typeof s === 'string' && s.length >= 8 && s.length <= LIMITS.id

export class Run {
  readonly runId: string
  readonly customer: string
  readonly feature: string | undefined
  readonly name: string | undefined
  readonly runType: RunType
  private span = 0
  private closed = false
  /** the caller chose the run id, so another run may share it: spans then get a random tail, or two calls would merge into one */
  private readonly shared: boolean
  private h: Client
  constructor(h: Client, customer: string, opts: RunOptions = {}) {
    this.h = h
    this.customer = customer
    this.feature = opts.feature
    this.name = opts.name
    this.runType = opts.runType ?? 'agent_run'
    // an id the server would refuse (too short or long) would sink its whole batch
    this.shared = okId(opts.runId)
    this.runId = okId(opts.runId) ? opts.runId : uuidv7()
  }

  nextSpan(): string {
    this.span += 1
    return this.shared ? `model-call-${this.span}-${uuidv7().slice(-8)}` : `model-call-${this.span}`
  }

  /**
   * wrap one model call. `fn` gets the model to use: the one asked for, or a
   * cheaper one when pricelab says so. A cap throws CapError.
   */
  async call<T>(info: CallInfo, fn: (model: string) => Promise<T>): Promise<T> {
    const model = await this.h.decide(this.customer, info.model)
    const started = Date.now()
    const res = await fn(model)
    this.h.recordCall(this, { ...info, model: (res as any)?.model ?? model }, res, started)
    return res
  }

  /** run `fn` with this run as the current one: wrapped clients and the AI SDK middleware then find it */
  with<T>(fn: () => T): T {
    return context.run({ customer: this.customer, feature: this.feature, run: this }, fn)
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

const env = (name: string): string | undefined => (typeof process !== 'undefined' ? process.env?.[name] : undefined)
/** a fixed word for an error: logs never carry the text of an exception or a response, which can hold request content */
const category = (e: unknown): string => {
  const name = (e as Error)?.name
  return name === 'TimeoutError' || name === 'AbortError' ? 'timeout' : 'network error'
}
const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms))
const addUp = (a: IngestResult, b: IngestResult): IngestResult => ({
  stored: a.stored + b.stored,
  duplicates: a.duplicates + b.duplicates,
  unpriced: a.unpriced + b.unpriced,
  ignored: [...a.ignored, ...b.ignored],
  tasks: { resolved: Math.max(a.tasks.resolved, b.tasks.resolved), total: Math.max(a.tasks.total, b.tasks.total) },
})

export class Client {
  private queue: AudrRecord[] = []
  private timer: ReturnType<typeof setTimeout> | undefined
  private sending: Promise<void> = Promise.resolve()
  private warned = new Map<string, number>()
  private answers = new Map<string, { at: number; answer: CheckResult }>()
  private readonly o: Required<Pick<ClientOptions, 'name' | 'version' | 'checkTimeoutMs' | 'batchSize' | 'flushMs' | 'maxQueue' | 'sendTimeoutMs' | 'retries' | 'retryBaseMs'>> & ClientOptions
  protected readonly defaultAwaitedCheckCacheMs: number = DEFAULT_CHECK_CACHE_MS
  readonly url: string | undefined
  readonly environment: Environment
  /** false when no url is set: every method then does nothing */
  readonly enabled: boolean
  private readonly key: string | undefined

  constructor(opts: ClientOptions = {}) {
    const url = (opts.url ?? env('PRICELAB_URL'))?.trim()
    this.key = opts.apiKey ?? opts.token ?? env('PRICELAB_API_KEY') ?? env('PRICELAB_INGEST_TOKEN')
    const fromEnv = env('PRICELAB_ENV') as Environment | undefined
    this.environment = opts.environment ?? fromEnv ?? (this.key?.startsWith('pl_test_') ? 'test' : 'production')
    this.o = {
      name: SDK_NAME,
      version: SDK_VERSION,
      checkTimeoutMs: 150,
      batchSize: 50,
      flushMs: 2000,
      maxQueue: 10_000,
      sendTimeoutMs: 5000,
      retries: 2,
      retryBaseMs: 200,
      ...opts,
      check: opts.check ?? (env('PRICELAB_CHECK') === '1' || env('PRICELAB_CHECK') === 'true'),
    }
    this.url = url ? url.replace(/\/+$/, '') : undefined
    this.enabled = !!this.url
    if (!this.enabled) this.warn('url', 'PRICELAB_URL is not set and no url was given: nothing is reported and every call goes ahead')
  }

  /** the same warning goes out at most once a minute, so a down pricelab does not flood a log; a different reason is a new warning */
  private warn(kind: string, message: string) {
    const now = Date.now()
    const key = `${kind}|${message}`
    const last = this.warned.get(key)
    if (last !== undefined && now - last < 60_000) return
    this.warned.set(key, now)
    if (this.warned.size > 200) this.warned.delete(this.warned.keys().next().value as string)
    try {
      ;(this.o.warn ?? console.warn)(`pricelab: ${message}`)
    } catch {
      // a broken logger must not break the app either
    }
  }

  private headers(): Record<string, string> {
    return { 'content-type': 'application/json', ...(this.key ? { authorization: `Bearer ${this.key}` } : {}) }
  }

  private get fetcher(): typeof fetch {
    return this.o.fetch ?? fetch
  }

  // ---- who is calling ----

  /** a run for one customer: one task, many calls, one outcome */
  run(customer: string, opts?: RunOptions): Run {
    return new Run(this, customer, opts)
  }

  /** the run started by Run.with or withRun, if any */
  current(): Run | undefined {
    return context.getStore()?.run
  }

  /** everything inside `fn` is charged to this customer: wrapped clients and the AI SDK middleware read it */
  withCustomer<T>(customer: string, fn: () => T, opts: { feature?: string } = {}): T {
    return context.run({ customer, feature: opts.feature }, fn)
  }

  /** start a run, run `fn` inside it, mark it failed if `fn` throws. Close it yourself with run.resolve() and the like */
  async withRun<T>(customer: string, opts: RunOptions, fn: (run: Run) => Promise<T> | T): Promise<T> {
    const run = this.run(customer, opts)
    try {
      return await run.with(() => fn(run))
    } catch (e) {
      run.fail((e as Error)?.name || 'error')
      throw e
    }
  }

  /** the run to charge a wrapped call to: the current run, else one call on its own. undefined when no customer is known */
  runFor(customer?: string | (() => string | undefined), feature?: string): Run | undefined {
    const ctx = context.getStore()
    if (ctx?.run && (customer === undefined || ctx.run.customer === resolveCustomer(customer))) return ctx.run
    const who = resolveCustomer(customer) ?? ctx?.customer
    if (!who) {
      this.warn('customer', 'a call with no customer was not reported: use withCustomer(), run.with() or the customer option')
      return undefined
    }
    return new Run(this, who, { feature: feature ?? ctx?.feature, runType: 'single_call' })
  }

  /** Price an inline contract locally when a binding is installed, otherwise through the API. */
  async priceContract(input: PriceContractRequest): Promise<Statement> {
    const binding = this.o.offline ?? nodeOffline()
    if (binding) return createOfflinePricing(binding).priceContract(input)
    return (await this.pricingPost<{ statement: Statement }>('contracts', input)).statement
  }

  /** Calculate margin from caller-provided usage and cost in the price book's currency. */
  async customerMargin(input: CustomerMarginRequest): Promise<CustomerMargin> {
    const binding = this.o.offline ?? nodeOffline()
    if (binding) return createOfflinePricing(binding).customerMargin(input)
    const { contract, period, cost_cents } = input
    const { current } = await this.pricingPost<{ current: CustomerMargin }>('whatIf', {
      current: contract, proposed: contract, period, cost_cents,
    })
    return {
      revenue_cents: current.revenue_cents,
      cost_cents: current.cost_cents,
      margin_pct: current.margin_pct,
      statement: current.statement,
    }
  }

  private async pricingPost<T>(route: 'contracts' | 'whatIf', input: object): Promise<T> {
    const res = await this.postJson(route, pricingJson(input))
    if (!res.ok) throw new Error(`pricelab answered HTTP ${res.status}`)
    return readPricingJson<T>(await res.text())
  }

  /** Issue a sandbox quote. Reuse the same idempotency key when retrying this request. */
  async quote(input: QuoteRequest, key: string): Promise<Quote> {
    if (!Number.isSafeInteger(input.expected_cost_micros)) throw new RangeError('expected_cost_micros must be a safe integer')
    return this.paymentPost<Quote>('quote', input, key)
  }

  /** Record a simulated receipt. Reuse both the same reference and key when retrying. */
  async recordPaid(input: PaidRequest, key: string): Promise<PaidReceipt> {
    if (!Number.isSafeInteger(input.amount_cents)) throw new RangeError('amount_cents must be a safe integer')
    return this.paymentPost<PaidReceipt>('paid', input, key)
  }

  private async paymentPost<T extends Quote | PaidReceipt>(route: 'quote' | 'paid', input: object, key: string): Promise<T> {
    const res = await this.postJson(route, JSON.stringify(input), key)
    if (!res.ok) throw new PaymentApiError(res.status)
    const out = (await res.json()) as T
    if (!Number.isSafeInteger(out?.price?.price_cents) || !Number.isSafeInteger(out?.price?.expected_cost_micros)) {
      throw new RangeError('pricelab returned an invalid price or a price outside the safe integer range')
    }
    return out
  }

  private async postJson(route: RouteName, body: string, key?: string): Promise<Response> {
    if (!this.url) throw new Error('PRICELAB_URL is not set')
    return this.fetcher(endpoint(this.url, route), {
      method: 'POST',
      headers: { ...this.headers(), ...(key === undefined ? {} : { 'idempotency-key': key }) },
      body,
      redirect: 'error',
      signal: AbortSignal.timeout(this.o.sendTimeoutMs),
    })
  }

  // ---- the guard ----

  private get streamCheckCacheMs(): number {
    return this.o.checkCacheMs ?? DEFAULT_CHECK_CACHE_MS
  }

  /** ask pricelab what to do. Any error or a slow answer means allow */
  async check(customer: string, model: string): Promise<CheckResult> {
    const open = (why: string): CheckResult => ({ decision: 'allow', model, losing: false, reason: why, failedOpen: true })
    if (!this.enabled) return open('pricelab is not configured')
    const key = `${customer}\u0000${model}`
    const hit = this.answers.get(key)
    const cacheMs = this.o.checkCacheMs ?? this.defaultAwaitedCheckCacheMs
    if (cacheMs > 0 && hit && Date.now() - hit.at < cacheMs) return hit.answer
    try {
      const res = await this.fetcher(endpoint(this.url!, 'check'), {
        method: 'POST',
        headers: this.headers(),
        body: JSON.stringify({ customer, model }),
        signal: AbortSignal.timeout(this.o.checkTimeoutMs),
      })
      if (!res.ok) return open(`pricelab answered ${res.status}`)
      const d = (await res.json()) as CheckResult
      if (!['allow', 'downgrade', 'cap'].includes(d?.decision) || typeof d.model !== 'string' || !d.model) return open('pricelab sent an answer the sdk does not know')
      if (this.streamCheckCacheMs > 0) {
        this.answers.set(key, { at: Date.now(), answer: d })
        if (this.answers.size > 1000) this.answers.delete(this.answers.keys().next().value as string)
      }
      return d
    } catch (e) {
      return open(`no answer from pricelab (${category(e)})`)
    }
  }

  /** true when calls are asked about first (check is on and pricelab is configured) */
  get guarding(): boolean {
    return !!this.o.check && this.enabled
  }

  /** the model to call. Throws CapError only on a cap */
  async decide(customer: string, model: string): Promise<string> {
    if (!this.o.check || !this.enabled) return model
    const d = await this.check(customer, model)
    if (d.failedOpen) this.warn('check', `check skipped, calling ${model}: ${d.reason}`)
    if (d.decision === 'cap') throw new CapError(customer, model, d.reason)
    return d.decision === 'downgrade' ? d.model : model
  }

  /**
   * the model to call, from the last answer for this customer and model, for code that cannot wait
   * (a method that returns at once). With no answer yet the call goes ahead and one is fetched for next time. Throws CapError only on a cap
   */
  decideNow(customer: string, model: string): string {
    if (!this.guarding) return model
    const hit = this.answers.get(`${customer}\u0000${model}`)
    if (!hit || Date.now() - hit.at >= this.streamCheckCacheMs) {
      void this.check(customer, model).then((d) => {
        if (d.failedOpen) this.warn('check', `check skipped, calling ${model}: ${d.reason}`)
      })
      return model
    }
    if (hit.answer.decision === 'cap') throw new CapError(customer, model, hit.answer.reason)
    return hit.answer.decision === 'downgrade' ? hit.answer.model : model
  }

  // ---- reporting ----

  /** queue one AUDR record. Never throws */
  record(rec: object): void {
    if (!this.enabled) return
    try {
      this.queue.push(rec as AudrRecord)
      if (this.queue.length > this.o.maxQueue) {
        const drop = this.queue.length - this.o.maxQueue
        this.queue.splice(0, drop)
        this.warn('queue', `dropped ${drop} old records: pricelab is not taking them`)
      }
      if (this.queue.length >= this.o.batchSize) void this.flush()
      else if (!this.timer) {
        this.timer = setTimeout(() => void this.flush(), this.o.flushMs)
        this.timer.unref?.()
      }
    } catch (e) {
      this.warn('queue', 'could not queue a record')
    }
  }

  /** send what is queued now. Resolves when sent or dropped; never rejects. In a serverless handler: waitUntil(pricelab.flush()) */
  flush(): Promise<void> {
    if (this.timer) {
      clearTimeout(this.timer)
      this.timer = undefined
    }
    this.sending = this.sending.then(async () => {
      while (this.queue.length > 0) await this.post(this.queue.splice(0, this.o.batchSize))
    })
    return this.sending
  }

  /** send these records now, in one go, without the queue. Resolves with what pricelab stored, or undefined if they were dropped. Never rejects */
  async sendRecords(records: object[]): Promise<IngestResult | undefined> {
    if (!this.enabled || records.length === 0) return undefined
    const parts: AudrRecord[][] = []
    for (let i = 0; i < records.length; i += 5000) parts.push(records.slice(i, i + 5000) as AudrRecord[])
    let total: IngestResult | undefined
    for (const part of parts) {
      const r = await this.post(part)
      if (r) total = total ? addUp(total, r) : r
    }
    return total
  }

  /** POST one batch. A 429, a 5xx or no answer is tried again; a 400 or 422 on many records is split, so one bad record cannot sink the rest */
  private async post(batch: AudrRecord[]): Promise<IngestResult | undefined> {
    let why = 'send failed'
    for (let attempt = 0; attempt <= this.o.retries; attempt++) {
      if (attempt > 0) await sleep(this.o.retryBaseMs * 4 ** (attempt - 1))
      try {
        const res = await this.fetcher(endpoint(this.url!, 'records'), {
          method: 'POST',
          headers: { ...this.headers(), 'content-type': 'application/x-ndjson' },
          body: batch.map((r) => JSON.stringify(r)).join('\n'),
          signal: AbortSignal.timeout(this.o.sendTimeoutMs),
        })
        if (res.ok) return (await res.json().catch(() => undefined)) as IngestResult | undefined
        why = `pricelab answered ${res.status}`
        if ((res.status === 400 || res.status === 422) && batch.length > 1) {
          const mid = Math.ceil(batch.length / 2)
          const [a, b] = [await this.post(batch.slice(0, mid)), await this.post(batch.slice(mid))]
          return a && b ? addUp(a, b) : (a ?? b)
        }
        if (res.status !== 429 && res.status < 500) break
      } catch (e) {
        why = category(e)
      }
    }
    this.warn('send', `dropped ${batch.length} records: ${why}`)
    return undefined
  }

  /** report one AI call that no wrapper saw: the customer, the model and the usage or the cost. Never throws */
  reportCost(c: {
    customer: string
    model: string
    provider?: string
    usage?: Usage
    /** the cost in USD, when you know it. Else price() is asked, else pricelab rates nothing */
    cost?: number
    feature?: string
    operation?: Operation
    durationMs?: number
    runId?: string
  }): void {
    try {
      const run = new Run(this, c.customer, { feature: c.feature, runType: 'single_call', runId: c.runId })
      const started = Date.now() - Math.max(0, c.durationMs ?? 0)
      this.recordUsage(run, { model: c.model, provider: c.provider, feature: c.feature, operation: c.operation }, clean(c.usage ?? { requests: 1 }), c.cost, started)
    } catch (e) {
      this.warn('build', 'could not build a record (a price() function that throws?)')
    }
  }

  private base(run: Run, span: string, started: number) {
    return {
      spec_version: SPEC_VERSION,
      record_id: uuidv7(),
      emitter: { component: 'harness' as const, name: this.o.name, version: this.o.version },
      timing: { event_time: new Date().toISOString(), duration_ms: Math.max(0, Math.round(Date.now() - started)) },
      run: clean({ run_id: run.runId, span_id: span, name: run.name, run_type: run.runType }),
    }
  }

  private attribution(run: Run, feature?: string) {
    return clean({ environment: this.environment, account_id: run.customer, feature_id: feature ?? run.feature ?? this.o.feature })
  }

  /** @internal: a call finished with a provider response in hand */
  recordCall(run: Run, info: CallInfo, res: unknown, started: number): void {
    try {
      this.recordUsage(run, { ...info, provider: info.provider ?? guessProvider(res) }, clean(usageOf(res) ?? { requests: 1 }), reportedCostOf(res), started)
    } catch (e) {
      this.warn('build', 'could not build a record (a price() function that throws?)')
    }
  }

  /** @internal */
  recordUsage(run: Run, info: CallInfo, usage: Usage, reported: number | undefined, started: number): void {
    if (!run.customer || run.customer.length > LIMITS.account) {
      this.warn('customer', `a call was not reported: the customer must be 1 to ${LIMITS.account} characters`)
      return
    }
    let cost = reported ?? this.o.price?.(info.model, usage)
    if (cost !== undefined && !(Number.isFinite(cost) && cost >= 0)) cost = undefined
    if (cost !== undefined && cost > LIMITS.maxCostUsd) {
      this.warn('cost', `a cost of ${cost} USD is over what pricelab takes for one call (${LIMITS.maxCostUsd}); it was sent without a cost`)
      cost = undefined
    }
    const model = (info.model || 'unknown').slice(0, LIMITS.model)
    const rec: AudrRecord = clean({
      ...this.base(run, run.nextSpan(), started),
      resource: {
        provider: providerSlug(info.provider),
        type: 'model' as const,
        name: model,
        operation: info.operation ?? 'generation',
        modality: 'text',
      },
      attribution: this.attribution(run, info.feature),
      usage: { llm: usage },
      cost: cost === undefined ? undefined : { total_cost: cost, currency: 'USD' },
    })
    this.record(rec)
  }

  /** @internal: the outcome record, shaped like the spec's harness outcome example */
  recordOutcome(run: Run, outcome: Outcome, error?: { code?: string; reason?: string }): void {
    try {
      const rec = this.base(run, 'run-summary', Date.now())
      this.record({
        ...rec,
        run: clean({ ...rec.run, outcome, error_code: error?.code?.slice(0, 32), error_reason: error?.reason?.slice(0, 32) }),
        resource: { provider: 'self-hosted', type: 'tool', name: 'agent_loop', operation: 'tool_execution' },
        attribution: this.attribution(run),
        usage: { tool: { type: 'invocation', call_count: 1 } },
      })
    } catch (e) {
      this.warn('build', 'could not build an outcome record')
    }
  }

  // ---- wrappers ----

  /** wrap an OpenAI or Anthropic client. Returns the same type */
  wrap<T extends object>(client: T, opts: WrapOptions = {}): T {
    const c = client as any
    if (c?.messages && typeof c.messages.create === 'function' && !c.chat) return wrapAnthropic(this, client, opts)
    if (c?.chat?.completions || c?.responses || c?.embeddings) return wrapOpenAI(this, client, opts)
    this.warn('wrap', 'wrap() did not recognise this client (OpenAI and Anthropic are supported); it is returned as it is')
    return client
  }
  wrapOpenAI<T extends object>(client: T, opts: WrapOptions = {}): T {
    return wrapOpenAI(this, client, opts)
  }
  wrapAnthropic<T extends object>(client: T, opts: WrapOptions = {}): T {
    return wrapAnthropic(this, client, opts)
  }

  /** Vercel AI SDK language model middleware. Use with wrapLanguageModel */
  middleware(opts: MiddlewareOptions = {}) {
    return middleware(this, opts)
  }
}

export interface WrapOptions {
  /** the customer to charge. Else the one from withCustomer() or run.with() */
  customer?: string | (() => string | undefined)
  feature?: string
}

export function resolveCustomer(c: string | (() => string | undefined) | undefined): string | undefined {
  try {
    return typeof c === 'function' ? c() : c
  } catch {
    return undefined
  }
}

export function createClient(opts: ClientOptions = {}): Client {
  return new Client(opts)
}

export class Harness extends Client {
  protected override readonly defaultAwaitedCheckCacheMs = 0

  constructor(opts: HarnessOptions = {}) {
    super({ ...opts, retries: opts.retries ?? 0 })
  }
}

export function createHarness(opts: HarnessOptions = {}): Harness {
  return new Harness(opts)
}
