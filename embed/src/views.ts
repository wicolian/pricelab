import { EmbedError, safeLink } from './client.js'
import type { CustomerData, EmbedConfig, InvoiceQuestion, MarginData, View, ViewData } from './types.js'

export function node<K extends keyof HTMLElementTagNameMap>(tag: K, style = '', text?: string) {
  const element = document.createElement(tag)
  if (style) element.className = style
  if (text !== undefined) element.textContent = text
  return element
}

type Display = Pick<EmbedConfig, 'locale' | 'appUrl' | 'supportUrl'>
type Ask = (invoice: string, line: string, text: string) => Promise<InvoiceQuestion>

const titles: Record<View, string> = {
  margin: 'Margin', ledger: 'Billing ledger', ontology: 'Business map',
  pricing: 'Pricing options', harness: 'Harness', customer: 'Usage and billing',
}

export function section(view: View) {
  const root = node('section', 'surface stack')
  root.setAttribute('aria-label', titles[view])
  root.append(node('h2', '', titles[view]))
  return root
}

function panel(title: string) {
  const element = node('section', 'panel stack')
  element.append(node('h3', '', title))
  return element
}

function row(label: string, value: string, caption?: string) {
  const element = node('div', 'row')
  const labelGroup = node('div')
  labelGroup.append(node('div', '', label))
  if (caption) labelGroup.append(node('small', '', caption))
  element.append(labelGroup, node('span', 'num', value))
  return element
}

function stats(values: [string, string][]) {
  const container = node('dl', 'stats')
  for (const [label, value] of values) {
    const cell = node('div', 'compact')
    cell.append(node('dt', 'label', label), node('dd', 'num', value))
    container.append(cell)
  }
  return container
}

function link(text: string, url?: string, allowEmail = false) {
  const href = safeLink(url, document.baseURI, allowEmail)
  if (!href) return null
  const a = node('a', 'align-start', text)
  a.href = href
  return a
}

function format(locale?: string) {
  const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 2 })
  const date = new Intl.DateTimeFormat(locale, { month: 'short', day: 'numeric', year: 'numeric', timeZone: 'UTC' })
  const time = new Intl.DateTimeFormat(locale, { hour: '2-digit', minute: '2-digit', hourCycle: 'h23', timeZone: 'UTC' })
  return {
    number: (v: number) => number.format(v),
    percent: (v: number) => `${number.format(v)}%`,
    date: (epoch: number) => date.format(epoch * 1000),
    utcTime: (epoch: number) => `${time.format(epoch * 1000)} UTC`,
    money: (v: number, currency: string) => {
      const formatter = new Intl.NumberFormat(locale, { style: 'currency', currency })
      const digits = ['isk', 'ugx'].includes(currency.toLowerCase())
        ? 2 : formatter.resolvedOptions().maximumFractionDigits ?? 2
      return formatter.format(v / 10 ** digits)
    },
  }
}
type Format = ReturnType<typeof format>
type Point = { label: string; value: number; color?: string }

function chart(points: Point[], display: (n: number) => string) {
  const root = node('div', 'plot')
  const min = Math.min(0, ...points.map(({ value }) => value))
  const max = Math.max(0, ...points.map(({ value }) => value))
  const domain = max - min || 1
  for (const { label, value, color } of points) {
    const line = node('div', 'plot-row')
    const track = node('div', 'track')
    track.setAttribute('aria-hidden', 'true')
    const bar = node('div', value === 0 ? 'bar bar-zero' : 'bar')
    bar.style.insetInlineStart = `${100 * (Math.min(0, value) - min) / domain}%`
    bar.style.inlineSize = `${100 * Math.abs(value) / domain}%`
    bar.style.setProperty('--_series', color ?? (value < 0 ? 'var(--_rose)' : 'var(--_accent)'))
    track.append(bar)
    line.append(node('span', '', label), track, node('span', value < 0 ? 'num negative' : 'num', display(value)))
    root.append(line)
  }
  return root
}

/** One bar: how much of the included amount is used, with the numbers in the row above it. */
function progress(label: string, used: number, included: number) {
  const bar = node('div', 'meter')
  bar.setAttribute('role', 'progressbar')
  bar.setAttribute('aria-label', `${label} used of included`)
  bar.setAttribute('aria-valuemin', '0')
  bar.setAttribute('aria-valuemax', String(included))
  bar.setAttribute('aria-valuenow', String(Math.min(used, included)))
  const fill = node('div', used > included ? 'meter-fill over' : 'meter-fill')
  fill.style.inlineSize = `${Math.min(100, 100 * used / included)}%`
  bar.append(fill)
  return bar
}

function margin(container: HTMLElement, data: MarginData, f: Format) {
  const money = (value: number) => f.money(value, data.currency)
  const { billed_cents, cost_cents, loss_customers, margin_pct } = data.totals
  const summary = node('div', 'compact')
  summary.append(
    node('p', 'label', 'Gross margin'),
    node('strong', margin_pct < 0 ? 'number negative' : 'number', billed_cents > 0 && cost_cents > 0 ? f.percent(margin_pct) : 'Unavailable'),
  )
  if (cost_cents === 0) summary.append(node('p', 'muted', 'Margin needs reported AI costs.'))
  else if (billed_cents <= 0) summary.append(node('p', 'muted', 'Margin needs billed revenue.'))
  container.append(summary, stats([
    ['Billed', money(billed_cents)], ['AI cost', money(cost_cents)],
    ['Customers at a loss', f.number(loss_customers)], ['Monthly loss', money(data.loss_per_month_cents)],
  ]))
  if (data.series.length) {
    const trend = panel('Billed and AI cost by month')
    const legend = node('div', 'legend')
    const marks = node('div')
    const fields = [
      { key: 'billed', label: 'Billed', color: 'var(--_accent)' },
      { key: 'cost', label: 'AI cost', color: 'var(--_rose)' },
    ] as const
    const active = new Set<string>(fields.map(({ key }) => key))
    function update() {
      marks.replaceChildren(chart(data.series.flatMap(month => fields
        .filter(({ key }) => active.has(key))
        .map(({ key, label, color }) => ({ label: `${month.label}, ${label}`, value: month[key], color }))), money))
      for (const button of legend.querySelectorAll('button')) {
        button.setAttribute('aria-pressed', String(active.has(button.value)))
        button.setAttribute('aria-disabled', String(active.size === 1 && active.has(button.value)))
      }
    }
    for (const { key, label, color } of fields) {
      const toggle = node('button', '', label)
      toggle.value = key
      toggle.type = 'button'
      const swatch = node('span', 'swatch')
      swatch.style.setProperty('--_series', color)
      toggle.prepend(swatch)
      toggle.onclick = () => {
        if (active.has(key)) {
          if (active.size === 1) return
          active.delete(key)
        } else active.add(key)
        update()
      }
      legend.append(toggle)
    }
    update()
    trend.append(legend, marks)
    container.append(trend)
  }
  const groups: [string, Point[], string][] = [
    ['AI cost by feature', data.features.map(p => ({ label: p.name, value: p.cost_cents })), 'No feature costs are recorded.'],
    ['AI cost by model', data.models.map(([label, value]) => ({ label, value })), 'No model costs are recorded.'],
  ]
  const split = node('div', 'split')
  for (const [title, points, empty] of groups) {
    const block = panel(title)
    block.append(points.length ? chart(points, money) : node('p', 'muted', empty))
    split.append(block)
  }
  container.append(split)
  const customers = panel('Lowest customer margins')
  customers.append(data.customers.length
    ? chart(data.customers.map(c => ({ label: c.name, value: c.margin_cents })), money)
    : node('p', 'muted', 'Customer margins appear after a billing sync.'))
  container.append(customers)
}

function ledger(root: HTMLElement, d: ViewData['ledger'], f: Format) {
  const headings = { found: 'Billing gaps found', clean: 'No billing gaps found', no_data: 'No usage to check', off: 'Ledger check is off' }
  root.append(node('p', '', headings[d.status.checked]), node('p', 'muted', d.status.reason))
  if (d.status.checked === 'found' || d.status.checked === 'clean') {
    root.append(stats([['Billing gaps', f.number(d.gap_count)], ['Possible overcharges', f.number(d.over_billed_count)]]))
  }
  for (const finding of d.findings) root.append(row(finding.name, finding.period, finding.explanation))
  if (d.status.fix) root.append(node('p', 'muted', d.status.fix))
  if (d.checked_at) root.append(node('p', 'meta', `Checked ${f.date(d.checked_at)}`))
}

function ontology(root: HTMLElement, d: ViewData['ontology'], f: Format) {
  const status = { approved: 'Approved', draft: 'Saved draft', preview: 'Preview' }
  root.append(node('p', 'muted', d.version ? `${status[d.status]}, version ${d.version}` : status[d.status]))
  const split = node('div', 'split')
  const plans = panel('Plans')
  for (const plan of d.plans) plans.append(row(plan.name, f.number(plan.customers), 'Customers'))
  if (!d.plans.length) plans.append(node('p', 'muted', 'Plans appear after a Stripe sync.'))
  const features = panel('Metered features')
  for (const feature of d.features) features.append(row(feature.name, feature.unit, feature.event))
  if (!d.features.length) features.append(node('p', 'muted', 'No metered features are mapped.'))
  split.append(plans, features)
  root.append(split)
}

function pricing(root: HTMLElement, d: ViewData['pricing'], f: Format) {
  const split = node('div', 'split')
  for (const draft of d.drafts) {
    const card = panel(draft.name)
    if (d.recommended === draft.id) card.append(node('p', 'pill align-start', 'Recommended'))
    card.append(node('p', 'muted', draft.headline))
    for (const price of draft.prices) {
      const info = node('div', 'compact')
      info.append(node('strong', '', price.name))
      for (const part of price.parts) info.append(node('p', 'muted', part))
      card.append(info)
    }
    split.append(card)
  }
  if (d.drafts.length) root.append(split)
  else root.append(node('p', 'muted', 'Bring over a saved pricing draft from pricelab.'))
  const replay = panel('Historical replay')
  const source = { stripe: 'Stripe', pricelab: 'pricelab', mixed: 'Stripe and pricelab', unknown: 'Unrecorded source' }
  for (const result of d.results ?? []) {
    replay.append(row(result.name, f.percent(result.margin_pct), `${result.loss_customers} at a loss. Priced by ${source[result.priced_by]}`))
  }
  if (!d.results?.length) replay.append(node('p', 'muted', 'Run a replay in pricelab to compare these drafts.'))
  root.append(replay)
}

function harness(root: HTMLElement, d: ViewData['harness'], f: Format) {
  const actions = { allow: 'Allow requests', downgrade: 'Use a cheaper model', cap: 'Cap requests' }
  root.append(
    node('p', '', d.rule ? actions[d.rule.action] : 'No policy configured'),
    node('p', 'muted', d.enforcing ? 'Policy enforcement enabled' : 'Log only'),
    stats([['Recorded runs', f.number(d.runs)], ['Runs with an outcome', f.number(d.with_outcome)]]),
  )
  if (d.rule?.cheaper_model) root.append(row('Replacement model', d.rule.cheaper_model))
}

function questionStatus(question: InvoiceQuestion) {
  const message = node('div', 'compact')
  message.setAttribute('role', 'status')
  const status = question.status === 'credited' ? 'Credit applied' : question.reply ? 'Answered' : 'Question sent'
  message.append(node('strong', '', status), node('p', 'muted', question.text))
  if (question.reply) message.append(node('p', '', question.reply))
  return message
}

function questionForm(invoice: string, line: string, ask: Ask) {
  const form = node('form', 'compact')
  const label = node('label', 'compact', 'Your question about this line')
  const textarea = node('textarea')
  textarea.required = true
  textarea.maxLength = 500
  label.append(textarea)
  const submit = node('button', 'primary align-start', 'Send question')
  submit.type = 'submit'
  const error = node('p')
  error.setAttribute('role', 'alert')
  form.append(label, submit, error)
  form.onsubmit = async event => {
    event.preventDefault()
    const text = textarea.value.trim()
    if (!text || submit.disabled) return
    error.textContent = ''
    submit.disabled = true
    submit.textContent = 'Sending…'
    try {
      const result = questionStatus(await ask(invoice, line, text))
      result.tabIndex = -1
      form.replaceWith(result)
      result.focus()
    } catch (failure) {
      error.textContent = failure instanceof EmbedError && failure.status === 404
        ? 'This invoice is no longer editable. Contact your billing team for help.'
        : 'We couldn’t send your question. Try again.'
      submit.disabled = false
      submit.textContent = 'Send question'
    }
  }
  return form
}

function customer(root: HTMLElement, d: CustomerData, f: Format, display: Display, ask?: Ask, preview = false) {
  const who = node('div', 'compact tight')
  who.append(node('p', '', d.name))
  if (d.plan) who.append(node('p', 'muted', `${d.plan} plan`))
  root.append(who)
  if (preview) root.append(node('div', 'pill align-start', 'Rehearsal'))
  const usage = panel('Current period')
  if (d.usage_error) usage.append(node('p', 'muted', 'Current usage is temporarily unavailable.'))
  else if (!d.usage.length) usage.append(node('p', 'muted', 'There is no metered usage for this period yet.'))
  for (const meter of d.usage) {
    const line = row(meter.label, meter.included === null ? f.number(meter.used) :
      `${f.number(meter.used)} of ${f.number(meter.included)} included`, `Through ${f.date(meter.through)}`)
    if (meter.included && meter.used >= 0) line.append(progress(meter.label, meter.used, meter.included))
    usage.append(line)
  }
  root.append(usage)
  if (d.change) {
    const c = d.change
    const change = panel('What changes for you')
    change.append(node('p', '', `${c.new_plan} begins ${f.date(c.starts_at)}.`))
    if (c.previous === null || c.projected === null) {
      change.append(node('p', 'muted', 'A bill comparison isn’t available for your account yet.'))
    } else {
      change.append(stats([['Last bill', f.money(c.previous, c.currency)], ['Same usage on new plan', f.money(c.projected, c.currency)]]))
    }
    if (c.comparison.length > 1) {
      const comparison = node('details')
      comparison.append(node('summary', '', 'Compare past bills'))
      for (const [index, bill] of c.comparison.entries()) {
        comparison.append(row(`Period ${index + 1}`, f.money(bill.projected, c.currency),
          `Previously billed ${f.money(bill.previous, c.currency)}`))
      }
      change.append(comparison)
    }
    root.append(change)
  }
  const invoice = panel('Next invoice')
  if (d.invoice_error) invoice.append(node('p', 'muted', 'Invoice details are temporarily unavailable.'))
  else if (!d.invoice) invoice.append(node('p', 'muted', 'Your draft invoice will appear when Stripe creates it.'))
  else {
    const draft = d.invoice
    const kind = draft.id ? 'Draft from Stripe' : 'Estimate from Stripe'
    const total = node('div', 'compact tight')
    total.append(node('strong', 'number', f.money(draft.total, draft.currency)), node('p', 'meta', kind))
    if (draft.finalizes_at) {
      const when = `${f.date(draft.finalizes_at)}, ${f.utcTime(draft.finalizes_at)}`
      total.append(node('p', 'meta', `${draft.id ? 'Expected to finalize' : 'Estimated billing date'} ${when}`))
    }
    invoice.append(total)
    for (const line of draft.lines) {
      const details = node('details')
      const summary = node('summary')
      const text = node('span', 'line')
      text.append(node('span', '', line.description), node('span', 'num', f.money(line.amount, draft.currency)))
      summary.append(text)
      details.append(summary, node('p', 'muted', line.note))
      const existing = d.questions.find(q => q.invoice_id === draft.id && q.line_id === line.id)
      if (existing) details.append(questionStatus(existing))
      else if (!preview && ask && d.question_create && draft.id && line.id) details.append(questionForm(draft.id, line.id, ask))
      invoice.append(details)
    }
  }
  root.append(invoice)
  const past = d.questions.filter(q => q.invoice_id !== d.invoice?.id)
  if (past.length) {
    const questions = panel('Previous invoice questions')
    for (const question of past) {
      questions.append(node('h3', '', question.line), questionStatus(question))
    }
    root.append(questions)
  }
  if (d.history.length) {
    const history = panel('Past usage')
    for (const feature of d.history) {
      history.append(node('p', 'label', feature.label))
      history.append(chart(feature.points.map(p => ({ label: p.label, value: p.units })), f.number))
    }
    root.append(history)
  }
  const support = link('Contact billing support', display.supportUrl, true)
  if (support) root.append(support)
}

export function show<K extends View>(view: K, data: ViewData[K], display: Display, ask?: Ask, preview = false) {
  const root = section(view)
  const f = format(display.locale)
  if (view === 'customer') {
    customer(root, data as CustomerData, f, display, ask, preview)
    return root
  }
  switch (view) {
    case 'margin': margin(root, data as MarginData, f); break
    case 'ledger': ledger(root, data as ViewData['ledger'], f); break
    case 'ontology': ontology(root, data as ViewData['ontology'], f); break
    case 'pricing': pricing(root, data as ViewData['pricing'], f); break
    case 'harness': harness(root, data as ViewData['harness'], f); break
  }
  const { meta } = data as MarginData
  const footer = node('div', 'tail compact')
  if (meta.as_of) {
    const date = Date.parse(meta.as_of)
    footer.append(node('p', 'meta', Number.isFinite(date)
      ? `Billing data as of ${f.date(date / 1000)}` : 'Billing date unavailable'))
  }
  if (meta.as_of && !meta.sync_complete) footer.append(node('p', 'meta', 'Billing sync is incomplete.'))
  const app = link('Open in pricelab', display.appUrl)
  if (app) footer.append(app)
  if (footer.childElementCount) root.append(footer)
  return root
}
