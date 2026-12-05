export type Theme = 'light' | 'dark' | 'auto'
export type View = 'margin' | 'ledger' | 'ontology' | 'pricing' | 'harness' | 'customer'

export interface EmbedToken {
  token: string
  expires_at: number
  workspace: string
  audience: string
  customer: string | null
}

export interface TokenRequest {
  reason: 'initial' | 'expired'
  signal: AbortSignal
}

export interface EmbedConfig {
  apiBase: string
  getToken: (request: TokenRequest) => EmbedToken | Promise<EmbedToken>
  appUrl?: string
  supportUrl?: string
  locale?: string
}

interface Meta {
  as_of: string | null
  window: string
  sync_complete: boolean
}

export interface MarginData {
  meta: Meta
  currency: string
  totals: {
    customers: number
    billed_cents: number
    cost_cents: number
    margin_pct: number
    loss_customers: number
  }
  loss_per_month_cents: number
  series: { label: string; billed: number; cost: number }[]
  customers: {
    name: string
    plan: string
    billed_cents: number
    cost_cents: number
    margin_cents: number
    margin_pct: number
  }[]
  features: { name: string; cost_cents: number }[]
  models: [string, number][]
}

export interface LedgerData {
  meta: Meta
  checked_at: number
  synced_at: number
  status: { checked: 'found' | 'clean' | 'no_data' | 'off'; reason: string; fix?: string }
  gap_count: number
  over_billed_count: number
  findings: { name: string; explanation: string; period: string }[]
}

export interface OntologyData {
  meta: Meta
  version: number
  status: 'approved' | 'draft' | 'preview'
  plans: { id: string; name: string; customers: number }[]
  features: { name: string; event: string; unit: string }[]
}

export interface PricingData {
  meta: Meta
  recommended: string
  drafts: { id: string; name: string; headline: string; prices: { name: string; parts: string[] }[] }[]
  results: { id: string; name: string; margin_pct: number; loss_customers: number; priced_by: 'stripe' | 'pricelab' | 'mixed' | 'unknown' }[] | null
}

export interface HarnessData {
  meta: Meta
  rule: { action: 'allow' | 'downgrade' | 'cap'; cheaper_model?: string } | null
  enforcing: boolean
  runs: number
  with_outcome: number
}

export interface InvoiceQuestion {
  id: string
  at: number
  status: string
  reply: string | null
  invoice_id: string
  line_id: string
  line: string
  text: string
}

export interface CustomerData {
  customer: string
  name: string
  plan: string
  as_of: number
  usage: { label: string; used: number; included: number | null; from: number; through: number }[]
  history: { label: string; points: { label: string; units: number }[] }[]
  usage_error: boolean
  invoice_error: boolean
  invoice: {
    id: string | null
    currency: string
    total: number
    finalizes_at: number | null
    lines: { id: string; description: string; amount: number; note: string }[]
  } | null
  questions: InvoiceQuestion[]
  question_create: boolean
  change: {
    new_plan: string
    starts_at: number
    currency: string
    /** null when the replay behind the switch has no row for this customer */
    previous: number | null
    projected: number | null
    comparison: { previous: number; projected: number }[]
  } | null
}

/** An authorized host rehearsal can render the customer view from its own preview response. */
export interface CustomerPreview {
  data: CustomerData
  locale?: string
  supportUrl?: string
}

export interface ViewData {
  margin: MarginData
  ledger: LedgerData
  ontology: OntologyData
  pricing: PricingData
  harness: HarnessData
  customer: CustomerData
}
