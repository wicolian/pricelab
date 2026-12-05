// types mirror the rust server. money is always integer cents.

export type Window = { start: number; end: number; label: string }

export type CustomerMargin = {
  id: string
  name: string
  plan: string
  plan_name: string
  country: string
  seats: number
  sub_status: string
  billed_cents: number
  paid_cents: number
  cost_cents: number
  margin_cents: number
  margin_pct: number
  loss: boolean
  failed_payment: boolean
  week_cost_cents: number
  week_revenue_cents: number
  cost_by_window: number[]
  billed_by_window: number[]
  top_feature: string
  usage: Record<string, number>
  test_clock: string | null
  schedule_id: string | null
}

export type FeatureLeak = {
  event: string
  name: string
  units: number
  cost_cents: number
  cost_share: number
  unit_cost_cents: number
  cost_on_loss_cents: number
}

export type PlanLeak = {
  plan: string
  plan_name: string
  customers: number
  billed_cents: number
  cost_cents: number
  margin_pct: number
  loss_customers: number
}

export type Alarm = {
  level: 'red' | 'amber' | 'ok'
  headline: string
  detail: string
  week_start: number
  week_end: number
  flagged: string[]
  leak_per_month_cents: number
  checked_at: number
}

export type Analysis = {
  as_of: number
  windows: Window[]
  totals: {
    customers: number
    mrr_cents: number
    billed_cents: number
    paid_cents: number
    cost_cents: number
    margin_pct: number
    loss_customers: number
    failed_payments: number
    tokens: number
  }
  customers: CustomerMargin[]
  by_feature: FeatureLeak[]
  by_plan: PlanLeak[]
  by_model: [string, number][]
  cost_by_window: number[]
  billed_by_window: number[]
  alarm: Alarm
}

export type AnalysisResponse = {
  analysis: Analysis
  alarms: Alarm[]
  meters: { id: string; event_name: string; display_name: string }[]
  stripe_calls: number
  took_ms: number
  synced_at: number
}

export type Kind = 'flat' | 'per_seat' | 'usage'
export type Component = {
  key: string
  label: string
  kind: Kind
  source: string | null
  unit_label: string
  amount_cents: number
  included: number
  unit_cents: number
}
export type Tier = { plan: string; name: string; components: Component[] }
export type PricingModel = {
  id: string
  name: string
  headline: string
  reasoning: string[]
  risks: string[]
  credit_rates: Record<string, number>
  credit_cents: number
  tiers: Tier[]
  explain?: Claim[]
}
export type Claim = { text: string; sources: string[] }
export type AiSource = { id: string; kind: string; label: string; url?: string | null; fictional?: boolean }
export type Fact = { source: string; text: string }
export type Proposals = {
  generated_at: number
  source: string
  recommended: string
  recommendation: string
  models: PricingModel[]
  hash: string
  sources?: AiSource[]
  facts?: Fact[]
  dropped?: number
  with_context?: boolean
  /** the gross margin on ai usage these models were drafted for */
  target_margin_pct?: number
}

export type TargetMargin = {
  target_margin_pct: number
  markup: string
  min: number
  max: number
  default: number
  drafted_at_pct: number | null
  stale: boolean
  demo: boolean
}

export type PagePlan = {
  name: string
  price: number | null
  currency: string
  period: string
  unit: string
  included: string[]
  limits: string[]
  overage: string
  price_text: string
  verified: boolean
}
export type PageInfo = {
  id: string
  url: string
  name: string
  title: string
  positioning: string
  target_customer: string
  free_tier: string
  plans: PagePlan[]
  source: string
  read_at: number
  fictional: boolean
  edited: boolean
}
export type PricingContext = { page: PageInfo | null; competitors: PageInfo[] }
export type ContextResponse = { context: PricingContext | null; suggested: { page_url: string; competitors: string[] } | null }

export type ModelResult = {
  id: string
  name: string
  revenue_cents: number
  cost_cents: number
  margin_pct: number
  loss_customers: number
  pay_more: number
  pay_less: number
  same: number
  median_change_pct: number
  biggest_rise: [string, number] | null
  revenue_by_window: number[]
}
export type ReplayRow = {
  customer: string
  name: string
  plan: string
  actual_cents: number[]
  cost_cents: number[]
  /** the customer's billing currency; paid and replayed amounts are in it */
  currency?: string
  /** the customer's country, two letters, from their Stripe address */
  country?: string
  /** an amount in that currency's smallest unit times this is us cents */
  to_usd?: number
  models: Record<string, number[]>
  previews: Record<string, string[]>
}
export type Replay = {
  status: '' | 'running' | 'done' | 'error'
  done: number
  total: number
  started_at: number
  finished_at: number
  proposals_hash: string
  baseline: ModelResult
  results: ModelResult[]
  rows: ReplayRow[]
  stripe_previews: number
  error: string | null
  took_ms: number
}

export type Step = { at: number; label: string; detail: string; object: string | null; url: string | null; ok: boolean }
export type FirstBill = {
  source_customer: string
  source_name: string
  twin_customer: string
  test_clock: string
  invoice_id: string
  hosted_invoice_url: string | null
  total_cents: number
  status: string
  lines: [string, number, number][]
  old_bill_cents: number
  cost_cents: number
  uncapped_cents: number
  ramp_credit_cents: number
  period_start: number
  period_end: number
}
export type SwitchRun = {
  id: string
  status: '' | 'running' | 'done' | 'error'
  model_id: string
  model_name: string
  customers: string[]
  started_at: number
  finished_at: number
  steps: Step[]
  prices: [string, string][]
  schedules: [string, string, number][]
  meters: string[]
  first_bill: FirstBill | null
  ramps: [string, string, number, number, number, string][]
  metronome: { rate_card_id: string; name: string } | null
  projection: [number, number, number, number] | null
  baseline: [number, number, number, number] | null
  error: string | null
}

/** one stripe invoice behind a recovered-revenue number */
export type BillInvoice = { id: string; url: string; cents: number }
export type BillLine = {
  customer: string
  name: string
  baseline_cents: number
  new_cents: number
  recovered_cents: number
  invoices: BillInvoice[]
  simulated: boolean
}
export type BillMonth = { month: string; lines: BillLine[]; recovered_cents: number; counted_cents: number; fee_cents: number; capped: boolean; reported: boolean }
export type Moved = { customer: string; name: string; baseline_cents: number; currency: string; moved_at: number; run_id: string; simulated: boolean }
export type OwnInvoice = {
  id: string
  number: string | null
  status: string
  total: number
  currency: string
  period_start: number
  period_end: number
  url: string | null
  pdf: string | null
  tax: number | null
  lines: { description: string; amount: number; quantity: number | null }[] | null
}
export type Bill = {
  demo: boolean
  live: boolean
  sandbox: boolean
  billed_by: string
  fee_pct: number
  cap_cents: number
  months_covered: number
  moved: Moved[]
  months: BillMonth[]
  state: {
    has_card: boolean
    card: string | null
    currency: string | null
    status: string | null
    test_clock: boolean
    reported: [string, number, string, number][]
    customer_url: string
    subscription_url: string | null
    meter_url: string
    paid?: [string, number, string, number][]
  } | null
  share: ShareTerms
  revenue: { cents: number; invoices: number; label: string; fee_cents: number; on_floor: boolean; at_cap: boolean } | null
  invoices: OwnInvoice[]
  next: { total: number; currency: string; period_end: number } | null
  local: { currency: string; per_usd: number; label: string }[]
  tax: boolean
}

export type AuthStatus = {
  stripe_sign_in: boolean
  switch_app: boolean
  signed_in: { account: string; email: string | null; name: string | null; livemode: boolean; app: string } | null
  consent: { title: string; detail: string }[]
  licence: { ok: boolean; licensee?: string; expires_at?: number; error?: string } | null
}

export type ShareTerms = { pct: number; floor_cents: number; cap_cents: number; floor_revenue_cents: number; cap_revenue_cents: number }

export type PublicPricing = {
  share: ShareTerms
  example: { business: string; revenue_cents: number; fee_cents: number; label: string } | null
  fee_pct: number
  cap_cents: number
  months: number
  enterprise: { monthly_cents: number; annual_cents: number; monthly?: string; annual?: string } | null
  test_mode?: boolean
  stripe_sign_in: boolean
}

export type FinanceNote = {
  id: string
  kind: string
  customer_id: string | null
  customer: string
  summary: string
  until: string | null
  channel: string
  link: string | null
  fictional: boolean
  edited: boolean
}
export type FinanceData = {
  demo: boolean
  live: boolean
  slack_ready: boolean
  connected: { team: string; channels: [string, string][]; read_at: number | null } | null
  notes: FinanceNote[]
  has_ai: boolean
  scopes: string
}

export type AppState = {
  connected: boolean
  visitor?: boolean
  has_default?: boolean
  llm_shared?: boolean
  account?: { id: string; name: string; country: string; currency: string }
  mode?: string
  scope?: string | null
  llm?: { model: string; base_url: string } | null
  metronome?: boolean
  self_billing?: boolean
  synced_at?: number | null
  customers?: number | null
  cost_events?: number
  has_proposals?: boolean
  has_sources?: boolean
  replay_status?: string
  switch_status?: string
  crash_status?: string
  seeding?: string
  /** the public demo: view only, scoped to the pipwick data */
  demo?: boolean
  /** the demo's start-up step, empty when ready */
  warming?: string
  /** the gross margin on ai usage the pricing drafts aim for, and the markup it means */
  target_margin_pct?: number
  markup?: string
}

export type ActivityItem = {
  id: number
  at_ms: number
  service: string
  method: string
  path: string
  what: string
  why: string
  status: number
  ms: number
  object: string | null
}

export type WorkspaceInfo = {
  account: { id: string; name: string; country: string; currency: string; visitor: boolean }
  catalogue: {
    id: string
    name: string
    description: string | null
    by_pricelab: boolean
    prices: {
      id: string
      unit_amount: number | null
      unit_amount_decimal: string | null
      currency: string
      interval: string | null
      usage_type: string | null
      meter: string | null
      billing_scheme: string
      nickname: string | null
    }[]
  }[]
  meters: { id: string; event_name: string; name: string; formula: string }[]
  unit_costs: Record<string, number>
  cost_events: number
  customers: number | null
  synced_at: number | null
  metronome: boolean
  llm: { model: string; base_url: string } | null
  scope: string | null
  ingest_token: boolean
}

export class ApiError extends Error {
  status: number
  /** not_connected, needs_write (ask for write access), needs_card (add a card on your bill), error */
  code: string
  constructor(status: number, message: string, code = 'error') {
    super(message)
    this.status = status
    this.code = code
  }
}

export async function api<T>(path: string, init?: { method?: string; body?: unknown; headers?: Record<string, string>; signal?: AbortSignal }): Promise<T> {
  const res = await fetch(path, {
    method: init?.method ?? 'GET',
    headers: init?.body || init?.headers ? { ...(init.body ? { 'content-type': 'application/json' } : {}), ...init.headers } : undefined,
    body: init?.body ? JSON.stringify(init.body) : undefined,
    signal: init?.signal,
  })
  const text = await res.text()
  let data: unknown = null
  try {
    data = text ? JSON.parse(text) : null
  } catch {
    throw new ApiError(res.status, 'The pricelab server sent something that is not JSON. Is it running?')
  }
  if (!res.ok) {
    const body = data as { error?: string | { message?: string; code?: string }; code?: string } | null
    const detail = body?.error
    const message = typeof detail === 'string' ? detail : detail?.message
    const code = typeof detail === 'string' ? body?.code : detail?.code ?? body?.code
    throw new ApiError(res.status, message ?? `Request failed (${res.status})`, code)
  }
  return data as T
}

/** one connection on the data sources screen */
export type SourceView = {
  id: string
  name: string
  /** connected, not_set, denied, error, not_supported, demo */
  state: string
  detail: string
  next: string
  attribution: string[]
  cost_micros: number
  lines: number
}

export type Coverage = {
  from: number
  to: number
  total_micros: number
  exact_micros: number
  name_micros: number
  allocated_micros: number
  unallocated_micros: number
  customers_with_cost: number
}

export type MappingRule = {
  provider: string
  kind: 'user' | 'api_key' | 'project' | 'workspace'
  id: string
  name: string
  customer: string
  customer_name: string
  how: string
}

export type SourcesReport = {
  demo: boolean
  generated_at: number
  from: number
  to: number
  stripe: SourceView
  metronome: SourceView
  providers: SourceView[]
  coverage: Coverage
  coverage_all: Coverage
  by_how: Record<string, number>
  by_how_all: Record<string, number>
  rules: { rule: MappingRule; cost_micros: number; how_label: string }[]
  tag_customers: number
  unmatched: { provider: string; kind: MappingRule['kind'] | null; id: string; name: string; cost_micros: number }[]
  suggestions: { rule: MappingRule; reason: string }[]
  gaps: string[]
  snippets: { stack: string; title: string; code: string; note: string }[]
  events: number
  schedule: string
  config: string | null
  note: string
}

export type SourcesData = {
  report: SourcesReport | null
  providers: { id: string; name: string; key_env: string | null; hint: string; unsupported: string | null }[]
}

export type CrashCheck = { label: string; expected_cents: number; actual_cents: number | null; ok: boolean; invoice: string | null; status: string | null }
export type CrashCase = { id: string; title: string; action: string; risk: string; checks: CrashCheck[]; ok: boolean; finding: string }
export type Crash = {
  status: '' | 'running' | 'done' | 'error'
  step: string
  started_at: number
  finished_at: number
  plans: [string, number][]
  cases: CrashCase[]
  clocks: number
  customers: number
  flagged: number
  metered: string | null
  error: string | null
}

export type InvLine = { key: string; description: string; amount: number; quantity: number; period_start: number; period_end: number; kind: string; explain: string }
export type InvQuestion = { id: string; customer: string; line_key: string; line: string; text: string; at: number; status: 'open' | 'credited'; credit_cents: number; credit_id: string | null; reply: string | null }
export type InvPreview = {
  customer: string
  name: string
  plan: string
  currency: string
  period_start: number
  period_end: number
  bills_at: number
  lines: InvLine[]
  subtotal: number
  discount: number
  tax: number
  total: number
  explain_source: string
  questions: InvQuestion[]
  link: string | null
}
export type InvCustomer = { id: string; name: string; plan: string; mrr_cents: number; currency: string; period_end: number; open_questions: number }
export type PublicInvoice = Omit<InvPreview, 'customer' | 'questions' | 'link'> & {
  company: string
  questions: { line: string; text: string; at: number; status: string; reply: string | null }[]
}
