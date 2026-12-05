// AUDR (https://openaudr.dev, spec 1.1.0) records: the types, the id, and the
// readers that turn a provider response into usage counters. Only numbers and
// ids are read from a response. No prompt, message or completion text is ever
// touched here.

export const SPEC_VERSION = '1.1.0'

export type Environment = 'production' | 'staging' | 'development' | 'test' | 'evaluation'
export type Outcome = 'resolved' | 'escalated' | 'abandoned' | 'failed'
export type Decision = 'allow' | 'downgrade' | 'cap'
export type RunType = 'agent_run' | 'workflow' | 'single_call'
export type Operation = 'generation' | 'embedding'

/** the counters pricelab reads from usage.llm */
export interface Usage {
  input_tokens?: number
  output_tokens?: number
  cache_read_tokens?: number
  cache_write_tokens?: number
  reasoning_tokens?: number
  requests?: number
}

/** one AUDR record, as far as pricelab reads it */
export interface AudrRecord {
  spec_version: string
  record_id: string
  emitter: { component: 'harness' | 'router' | 'provider'; name: string; version: string }
  timing: { event_time: string; duration_ms?: number }
  resource: { provider: string; type: 'model' | 'tool'; name: string; operation: string; modality?: string }
  usage: { llm?: Usage; tool?: { type: string; call_count: number } }
  run: { run_id: string; span_id: string; name?: string; run_type?: RunType; outcome?: Outcome; error_code?: string; error_reason?: string }
  attribution: { environment?: Environment; account_id?: string; feature_id?: string }
  cost?: { total_cost: number; currency: string }
}

/** what POST /api/audr answers */
export interface IngestResult {
  stored: number
  duplicates: number
  unpriced: number
  ignored: { record_id: string; reason: string }[]
  tasks: { resolved: number; total: number }
}

/** what POST /api/harness/check answers */
export interface CheckResult {
  decision: Decision
  /** the model to call: the one asked for, or the cheaper one */
  model: string
  losing: boolean
  reason: string
  tasks?: { resolved: number; total: number }
  /** true when pricelab did not answer in time and the call goes ahead */
  failedOpen?: boolean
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

/** a token count: a whole number, 0 or more (the schema says integer) */
const n = (v: unknown): number | undefined => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.floor(v) : undefined)
const sub = (a: number | undefined, b: number | undefined) => (a === undefined ? undefined : Math.max(0, a - (b ?? 0)))

export const clean = <T extends object>(o: T): T => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined)) as T

/** read token usage from an OpenAI, Anthropic or AI SDK result into AUDR counters */
export function usageOf(res: any): Usage | undefined {
  const u = res?.usage
  if (!u || typeof u !== 'object') return undefined
  // AI SDK provider result: { inputTokens: { total, noCache, cacheRead, cacheWrite }, outputTokens: { total, text, reasoning } }
  if (u.inputTokens && typeof u.inputTokens === 'object') {
    const i = u.inputTokens
    const o = u.outputTokens ?? {}
    return clean({
      // when noCache is missing, take both cache buckets out of the total
      input_tokens: n(i.noCache) ?? sub(n(i.total), (n(i.cacheRead) ?? 0) + (n(i.cacheWrite) ?? 0)),
      cache_read_tokens: n(i.cacheRead),
      cache_write_tokens: n(i.cacheWrite),
      output_tokens: n(o.text) ?? sub(n(o.total), n(o.reasoning)),
      reasoning_tokens: n(o.reasoning),
      requests: 1,
    })
  }
  // older AI SDK: flat numbers, inputTokens includes cached input
  if (n(u.inputTokens) !== undefined || n(u.outputTokens) !== undefined) {
    return clean({
      input_tokens: sub(n(u.inputTokens), n(u.cachedInputTokens)),
      cache_read_tokens: n(u.cachedInputTokens),
      output_tokens: sub(n(u.outputTokens), n(u.reasoningTokens)),
      reasoning_tokens: n(u.reasoningTokens),
      requests: 1,
    })
  }
  // Anthropic messages: input_tokens already excludes the cache
  if ('cache_read_input_tokens' in u || 'cache_creation_input_tokens' in u || res?.type === 'message') {
    return clean({
      input_tokens: n(u.input_tokens),
      cache_read_tokens: n(u.cache_read_input_tokens),
      cache_write_tokens: n(u.cache_creation_input_tokens),
      output_tokens: n(u.output_tokens),
      requests: 1,
    })
  }
  // OpenAI responses: input_tokens includes cached tokens, output includes reasoning
  if (n(u.input_tokens) !== undefined) {
    const cached = n(u.input_tokens_details?.cached_tokens)
    const reasoning = n(u.output_tokens_details?.reasoning_tokens)
    return clean({
      input_tokens: sub(n(u.input_tokens), cached),
      cache_read_tokens: cached,
      output_tokens: sub(n(u.output_tokens), reasoning),
      reasoning_tokens: reasoning,
      requests: 1,
    })
  }
  // OpenAI chat completions and embeddings
  if (n(u.prompt_tokens) !== undefined) {
    const cached = n(u.prompt_tokens_details?.cached_tokens)
    const reasoning = n(u.completion_tokens_details?.reasoning_tokens)
    return clean({
      input_tokens: sub(n(u.prompt_tokens), cached),
      cache_read_tokens: cached,
      output_tokens: sub(n(u.completion_tokens), reasoning),
      reasoning_tokens: reasoning,
      requests: 1,
    })
  }
  return undefined
}

/** cost the provider reported itself: OpenRouter usage.cost, AI Gateway providerMetadata.gateway.cost */
export function reportedCostOf(res: any): number | undefined {
  const c = res?.usage?.cost ?? res?.providerMetadata?.gateway?.cost
  const v = typeof c === 'string' ? Number(c) : c
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : undefined
}

/** a provider slug as AUDR wants it: lowercase, from "anthropic.messages" or "openai.chat" */
export function providerSlug(p: string | undefined): string {
  const s = (p ?? 'unknown').split('.')[0].toLowerCase().replace(/[^a-z0-9-]/g, '-')
  return s || 'unknown'
}

export function guessProvider(res: any): string {
  if (res?.type === 'message') return 'anthropic'
  if (res?.object === 'chat.completion' || res?.object === 'response' || res?.object === 'list') return 'openai'
  return 'unknown'
}

/** the longest costs and ids the server takes (server/src/audr.rs); a record over them would get its whole batch refused */
export const LIMITS = { id: 64, account: 200, model: 200, span: 128, maxCostUsd: 100 }
