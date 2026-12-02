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

export type Billing = {
  enabled: boolean
  customer: string
  granted: number
  used_this_period: number
  available: number
  period_start: number
  period_end: number
  auto: { enabled: boolean; threshold: number; pack: number }
  has_card: boolean
  alert: string | null
  ledger: { at: number; kind: string; credits: number; label: string; object: string }[]
  recent_usage: [number, number, string][]
  price_per_credit_cents: number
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
  seeding?: string
  /** the public demo: view only, scoped to the tutorly data */
  demo?: boolean
  /** the demo's start-up step, empty when ready */
  warming?: string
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
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

export async function api<T>(path: string, init?: { method?: string; body?: unknown }): Promise<T> {
  const res = await fetch(path, {
    method: init?.method ?? 'GET',
    headers: init?.body ? { 'content-type': 'application/json' } : undefined,
    body: init?.body ? JSON.stringify(init.body) : undefined,
  })
  const text = await res.text()
  let data: unknown = null
  try {
    data = text ? JSON.parse(text) : null
  } catch {
    throw new ApiError(res.status, 'The pricelab server sent something that is not JSON. Is it running?')
  }
  if (!res.ok) {
    const msg = (data as { error?: string } | null)?.error ?? `request failed (${res.status})`
    throw new ApiError(res.status, msg)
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
