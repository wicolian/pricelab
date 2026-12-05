/** Thin request and response types for the sandbox payment API. */
export interface QuoteRequest {
  feature: string
  expected_cost_micros: number
  customer?: string | null
}

export interface QuotedPrice {
  feature: string
  unit: string
  price_cents: number
  expected_cost_micros: number
  target_margin_bps: number
  customer?: string | null
  currency: string
}

export interface Quote {
  id: string
  expires_at: string
  mode: string
  price: QuotedPrice
  x402: Record<string, unknown>
  payment_required: string
  mpp: Record<string, unknown>
  www_authenticate: string
}

export interface PaidRequest {
  quote_id: string
  payment_reference: string
  amount_cents: number
  currency: string
}

export interface PaidReceipt {
  quote_id: string
  payment_reference: string
  recorded_at: number
  mode: string
  price: QuotedPrice
}

export class PaymentApiError extends Error {
  readonly status: number

  constructor(status: number) {
    super(`pricelab answered HTTP ${status}`)
    this.name = 'PaymentApiError'
    this.status = status
  }
}
