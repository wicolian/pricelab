/** Raw JSON entry points shared by the optional Node addon and initialized WebAssembly module. */
export interface OfflineBinding {
  priceContract(input: string): string
  priceBook(input: string): string
  customerMargin(input: string): string
  quotePrice(input: string): string
  validateAudr(input: string): string
}

export interface MeterUsage {
  day: string
  time?: string | null
  meter: string
  tenant?: string | null
  quantity: number
}

export interface PriceContractRequest {
  contract: Record<string, unknown>
  period: { usage: MeterUsage[]; to: string }
}

export interface CustomerMarginRequest extends PriceContractRequest {
  cost_cents: number
}

export interface PriceBookRequest {
  plan: Record<string, unknown>
  usage: MeterUsage[]
  from: string
  to: string
  rounding: 'up' | 'down' | 'half_up' | 'half_even'
}

export interface Invoice {
  issued_on: string
  lines: { amount: number; charge: string; quantity: string; [key: string]: unknown }[]
  notes?: string[]
  total: number
}

export interface Statement {
  contract: string
  currency: string
  invoices: Invoice[]
  total: number
}

export interface CustomerMargin {
  revenue_cents: number
  cost_cents: number
  margin_pct: number
  statement: Statement
}

export interface QuotePriceRequest {
  expected_cost_micros: number
  /** Decimal percentage from 0 up to (excluding) 100. */
  target_margin_pct: string
}

export interface QuotePrice {
  price_cents: number
  currency: 'usd'
}

export interface AudrValidationRequest {
  record: object
  /** Unix seconds at which to validate the record. */
  now: number
}

export type AudrValidation =
  | { status: 'keep'; record_id: string }
  | { status: 'ignore'; record_id: string; reason: string }

function safeNumbers(_key: string, value: unknown): unknown {
  if (typeof value === 'number' &&
      (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value)))) {
    throw new RangeError('use the raw JSON binding for numbers outside the JavaScript safe range')
  }
  return value
}

export function pricingJson(input: object): string {
  return JSON.stringify(input, safeNumbers)
}

export function readPricingJson<T>(output: string): T {
  return JSON.parse(output, safeNumbers) as T
}

/** Use the same typed adapter with an initialized Wasm module or the optional Node addon. */
export function createOfflinePricing(binding: OfflineBinding) {
  return {
    priceContract: (input: PriceContractRequest) =>
      readPricingJson<Statement>(binding.priceContract(pricingJson(input))),
    priceBook: (input: PriceBookRequest) =>
      readPricingJson<Invoice>(binding.priceBook(pricingJson(input))),
    customerMargin: (input: CustomerMarginRequest) =>
      readPricingJson<CustomerMargin>(binding.customerMargin(pricingJson(input))),
    quotePrice: (input: QuotePriceRequest) =>
      readPricingJson<QuotePrice>(binding.quotePrice(pricingJson(input))),
    validateAudr: (input: AudrValidationRequest) =>
      readPricingJson<AudrValidation>(binding.validateAudr(pricingJson(input))),
  }
}
