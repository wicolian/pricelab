// @pricelab/sdk: report what each AI call costs per Stripe customer, and ask
// pricelab before a call runs. Never breaks the app: when pricelab is down,
// slow or misconfigured the call goes ahead and the sdk says so once.

import { Client, type Run, type RunOptions, type WrapOptions } from './client.ts'
import type { CheckResult } from './audr.ts'

export { CapError, Harness, Client, Run, SDK_NAME, SDK_VERSION, createHarness, createClient } from './client.ts'
export type { CallInfo, HarnessOptions, ClientOptions, RunOptions, WrapOptions } from './client.ts'
export { SPEC_VERSION, providerSlug, reportedCostOf, usageOf, uuidv7 } from './audr.ts'
export type { AudrRecord, CheckResult, Decision, Environment, IngestResult, Operation, Outcome, RunType, Usage } from './audr.ts'
export type { MiddlewareOptions } from './aisdk.ts'
export { createOfflinePricing } from './offline.ts'
export type {
  AudrValidation, AudrValidationRequest, CustomerMargin, CustomerMarginRequest, Invoice,
  MeterUsage, OfflineBinding, PriceBookRequest, PriceContractRequest, QuotePrice,
  QuotePriceRequest, Statement,
} from './offline.ts'
export { PaymentApiError } from './payments.ts'
export type { Quote, QuoteRequest, QuotedPrice, PaidReceipt, PaidRequest } from './payments.ts'

let shared: Client | undefined

/** the client the shortcuts below use. Built on first use from PRICELAB_URL, PRICELAB_API_KEY, PRICELAB_ENV and PRICELAB_CHECK */
export function pricelab(): Client {
  return (shared ??= new Client())
}

/** wrap an OpenAI or Anthropic client. Returns the same type */
export function wrap<T extends object>(client: T, opts?: WrapOptions): T {
  return pricelab().wrap(client, opts)
}

/** charge everything inside `fn` to this Stripe customer */
export function withCustomer<T>(customer: string, fn: () => T, opts?: { feature?: string }): T {
  return pricelab().withCustomer(customer, fn, opts)
}

/** start a run for one customer: one task, many calls, one outcome */
export function run(customer: string, opts?: RunOptions): Run {
  return pricelab().run(customer, opts)
}

/** ask pricelab: should this call go ahead for this customer? Any failure means allow */
export function check(customer: string, model: string): Promise<CheckResult> {
  return pricelab().check(customer, model)
}

/** report one AI call no wrapper saw */
export function reportCost(...a: Parameters<Client['reportCost']>): void {
  pricelab().reportCost(...a)
}

/** send what is queued. In a serverless handler: waitUntil(flush()) */
export function flush(): Promise<void> {
  return pricelab().flush()
}

/** Vercel AI SDK middleware for wrapLanguageModel */
export function middleware(...a: Parameters<Client['middleware']>) {
  return pricelab().middleware(...a)
}
