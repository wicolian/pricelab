// Playground data: businesses to try, the flat CSV format, and the prompt for an AI agent.
// Every business here is made up. Names come from word lists, not from real companies.

export type CustomerRow = { id: string; name: string; plan: string; seats: number }
export type BillRow = { customer: string; month: number; billed_usd: number; paid_usd: number | null }
export type UsageRow = { customer: string; month: number; meter: string; units: number; ai_cost_usd: number }
export type Tables = { customers: CustomerRow[]; bills: BillRow[]; usage: UsageRow[]; meters?: Record<string, string> }

export type Business = {
  id: string
  label: string
  /** one line on what makes this business hard to price */
  story: string
  /** a first query that shows the problem */
  sql: string
  make?: () => Tables
}

/** small seeded random numbers, so a business looks the same every time */
function rng(seed: number) {
  let s = seed >>> 0
  return () => {
    s = (s + 0x6d2b79f5) >>> 0
    let t = s
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

const FIRST = ['Quiet', 'Copper', 'Little', 'North', 'Bright', 'Paper', 'Silver', 'Hollow', 'Maple', 'Lantern', 'Tidal', 'Amber', 'Velvet', 'Ember', 'Cobble', 'Willow', 'Granite', 'Saffron', 'Harbor', 'Juniper']
const SECOND = ['Fern', 'Otter', 'Kite', 'Pine', 'Heron', 'Moss', 'Wren', 'Brook', 'Lark', 'Cedar', 'Finch', 'Quill', 'Reed', 'Thistle', 'Marten', 'Clover']
const KIND = ['Labs', 'Studio', 'Works', 'Health', 'Legal', 'Retail', 'Logistics', 'Bank', 'Travel', 'Media']

function names(n: number, r: () => number) {
  const out: string[] = []
  const seen = new Set<string>()
  while (out.length < n) {
    const v = `${FIRST[Math.floor(r() * FIRST.length)]} ${SECOND[Math.floor(r() * SECOND.length)]} ${KIND[Math.floor(r() * KIND.length)]}`
    if (!seen.has(v)) {
      seen.add(v)
      out.push(v)
    }
  }
  return out
}

const round = (v: number, d = 2) => Math.round(v * 10 ** d) / 10 ** d
const id = (i: number) => `c${String(i + 1).padStart(3, '0')}`

type Spec = {
  seed: number
  meters: Record<string, string>
  /** per customer: plan, seats, monthly bill, and usage per meter per month (units, cost) */
  customers: (i: number, r: () => number) => {
    plan: string
    seats: number
    bill: (month: number) => number
    paid?: (month: number, bill: number) => number
    usage: (month: number) => Record<string, [number, number]>
  }
  count: number
}

function build(s: Spec): Tables {
  const r = rng(s.seed)
  const ns = names(s.count, r)
  const t: Tables = { customers: [], bills: [], usage: [], meters: s.meters }
  for (let i = 0; i < s.count; i++) {
    const c = s.customers(i, r)
    t.customers.push({ id: id(i), name: ns[i], plan: c.plan, seats: c.seats })
    for (let m = 1; m <= 3; m++) {
      const bill = round(c.bill(m))
      t.bills.push({ customer: id(i), month: m, billed_usd: bill, paid_usd: c.paid ? round(c.paid(m, bill)) : bill })
      for (const [meter, [units, cost]] of Object.entries(c.usage(m))) {
        if (units > 0) t.usage.push({ customer: id(i), month: m, meter, units: Math.round(units), ai_cost_usd: round(cost) })
      }
    }
  }
  return t
}

const jitter = (r: () => number, x = 0.15) => 1 + (r() * 2 - 1) * x

export const BUSINESSES: Business[] = [
  {
    id: 'live',
    label: 'AI coding assistant, live in Stripe',
    story: 'The data the rest of pricelab reads from Stripe: flat plans with unlimited AI, and a few heavy users.',
    sql: `-- Who costs the most to serve? Sum AI cost and bills per customer.
select c.name, c.plan,
       round(sum(u.ai_cost_usd), 2) as ai_cost,
       (select round(sum(billed_usd), 2) from bills b where b.customer = c.id) as billed
from customers c join usage u on u.customer = c.id
group by c.id order by ai_cost desc limit 10;`,
  },
  {
    id: 'events',
    label: 'AI call logger, billed per event',
    story:
      'A free tier that is never cut off, a $79 plan with 100k events and no overage price, and voice events that cost 200 times more than a plain log line.',
    sql: `-- Free users pay nothing, but nothing stops them either. What do they cost?
select c.name, sum(u.units) as events, round(sum(u.ai_cost_usd), 2) as ai_cost
from customers c join usage u on u.customer = c.id
where c.plan = 'Free'
group by c.id order by ai_cost desc;`,
    make: () =>
      build({
        seed: 11,
        count: 32,
        meters: { sdk_events: 'SDK events', voice_events: 'Voice events', browser_events: 'Browser events' },
        customers: (i, r) => {
          const plan = i < 14 ? 'Free' : i < 28 ? 'Pro' : 'Business'
          const price = plan === 'Free' ? 0 : plan === 'Pro' ? 79 : 499
          // a few accounts on each plan send far more than the plan was built for
          const heavy = [2, 5, 16, 21, 29].includes(i)
          const base = plan === 'Free' ? 6000 : plan === 'Pro' ? 60000 : 400000
          const voiceShare = heavy ? 0.06 : i % 5 === 0 ? 0.01 : 0
          return {
            plan,
            seats: 1,
            bill: () => price,
            usage: (m) => {
              const events = base * (heavy ? 7 : 1) * jitter(r) * (1 + (heavy ? 0.15 : 0.03) * m)
              const voice = events * voiceShare
              const browser = events * 0.1
              const sdk = events - voice - browser
              return {
                sdk_events: [sdk, sdk * 0.00002],
                voice_events: [voice, voice * 0.004],
                browser_events: [browser, browser * 0.0002],
              }
            },
          }
        },
      }),
  },
  {
    id: 'seats',
    label: 'Agent platform on per-seat plans',
    story: 'Priced per seat, but agents run around the clock. One small team can cost more than a large one.',
    sql: `-- AI cost per seat, per customer. Seats say nothing about agent runs.
select c.name, c.seats,
       round(sum(u.ai_cost_usd) / c.seats / 3, 2) as ai_cost_per_seat_month
from customers c join usage u on u.customer = c.id
group by c.id order by ai_cost_per_seat_month desc limit 10;`,
    make: () =>
      build({
        seed: 23,
        count: 28,
        meters: { agent_runs: 'Agent runs', chat_messages: 'Chat messages' },
        customers: (i, r) => {
          const roundTheClock = [4, 13, 22].includes(i)
          const seats = roundTheClock ? [3, 5, 4][[4, 13, 22].indexOf(i)] : [3, 5, 8, 12, 20, 40][Math.floor(r() * 6)]
          return {
            plan: 'Team',
            seats,
            bill: () => seats * 40,
            usage: () => {
              const runs = roundTheClock ? 9000 * jitter(r) : seats * 45 * jitter(r, 0.3)
              const chats = seats * 300 * jitter(r)
              return { agent_runs: [runs, runs * 0.08], chat_messages: [chats, chats * 0.002] }
            },
          }
        },
      }),
  },
  {
    id: 'models',
    label: 'AI writer that moved to a bigger model',
    story: 'Same plans, same usage. In month 2 the writer moved its best customers to a larger model, and the cost per word went up ten times for them.',
    sql: `-- Same words, new cost. Compare month 1 and month 3 per customer.
select c.name,
       sum(case when u.month = 1 then u.units end) as words_m1,
       sum(case when u.month = 3 then u.units end) as words_m3,
       round(sum(case when u.month = 1 then u.ai_cost_usd end), 2) as cost_m1,
       round(sum(case when u.month = 3 then u.ai_cost_usd end), 2) as cost_m3
from customers c join usage u on u.customer = c.id
group by c.id order by cost_m3 - cost_m1 desc limit 10;`,
    make: () =>
      build({
        seed: 37,
        count: 40,
        meters: { words_written: 'Words written' },
        customers: (i, r) => {
          const plan = i < 26 ? 'Starter' : 'Pro'
          const price = plan === 'Starter' ? 12 : 29
          const moved = i % 5 < 2
          const words = (plan === 'Starter' ? 60000 : 180000) * jitter(r, 0.5)
          return {
            plan,
            seats: 1,
            bill: () => price,
            usage: (m) => {
              const w = words * jitter(r, 0.1)
              const perWord = moved && m >= 2 ? 0.0003 : 0.00003
              return { words_written: [w, w * perWord] }
            },
          }
        },
      }),
  },
  {
    id: 'season',
    label: 'Exam prep with a busy season',
    story: 'A flat $15 a month all year. Month 3 is exam season, and usage jumps five times while the price stays put.',
    sql: `-- Margin per month. Watch month 3.
select b.month, round(sum(b.billed_usd), 2) as billed,
       (select round(sum(ai_cost_usd), 2) from usage u where u.month = b.month) as ai_cost
from bills b group by b.month;`,
    make: () =>
      build({
        seed: 41,
        count: 60,
        meters: { practice_tests: 'Practice tests', tutor_chats: 'Tutor chats' },
        customers: (_i, r) => {
          const keen = r() < 0.3
          return {
            plan: 'Student',
            seats: 1,
            bill: () => 15,
            usage: (m) => {
              const season = m === 3 ? 5 : 1
              const tests = (keen ? 40 : 12) * season * jitter(r, 0.3)
              const chats = (keen ? 120 : 30) * season * jitter(r, 0.3)
              return { practice_tests: [tests, tests * 0.12], tutor_chats: [chats, chats * 0.02] }
            },
          }
        },
      }),
  },
  {
    id: 'discounts',
    label: 'Image generator on discounted annual deals',
    story:
      'List price $30 a month, but half the customers signed an annual deal at 50% off, and they make the most images. Three cards also failed in month 3.',
    sql: `-- Discount against usage: who got the deal, and how many images do they make?
select c.plan, count(distinct c.id) as customers,
       round(avg(b.billed_usd), 2) as avg_bill,
       round(sum(u.units) / count(distinct c.id) / 3) as images_a_month
from customers c join bills b on b.customer = c.id join usage u on u.customer = c.id and u.month = b.month
group by c.plan;`,
    make: () =>
      build({
        seed: 53,
        count: 36,
        meters: { images: 'Images', upscales: 'Upscales' },
        customers: (i, r) => {
          const annual = i % 2 === 0
          const failed = [7, 19, 30].includes(i)
          return {
            plan: annual ? 'Annual, 50% off' : 'Monthly',
            seats: 1,
            bill: () => (annual ? 15 : 30),
            paid: (m, bill) => (failed && m === 3 ? 0 : bill),
            usage: () => {
              const imgs = (annual ? 520 : 350) * jitter(r, 0.4)
              const ups = imgs * 0.2
              return { images: [imgs, imgs * 0.025], upscales: [ups, ups * 0.01] }
            },
          }
        },
      }),
  },
]

// ---------- the flat CSV: one row per customer, month and meter ----------

export const CSV_COLUMNS = ['customer_id', 'customer_name', 'plan', 'seats', 'month', 'billed_usd', 'paid_usd', 'meter', 'units', 'ai_cost_usd'] as const

const esc = (v: unknown) => {
  const s = v == null ? '' : String(v)
  return /[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s
}

export function toCsv(t: Tables): string {
  const lines = [CSV_COLUMNS.join(',')]
  for (const c of t.customers) {
    for (let m = 1; m <= 3; m++) {
      const b = t.bills.find((x) => x.customer === c.id && x.month === m)
      const us = t.usage.filter((u) => u.customer === c.id && u.month === m)
      const rows = us.length ? us : [null]
      for (const u of rows) {
        lines.push([c.id, c.name, c.plan, c.seats, m, b?.billed_usd ?? 0, b?.paid_usd ?? '', u?.meter ?? '', u?.units ?? '', u?.ai_cost_usd ?? ''].map(esc).join(','))
      }
    }
  }
  return lines.join('\n') + '\n'
}

function parseLine(line: string): string[] {
  const out: string[] = []
  let cur = ''
  let q = false
  for (let i = 0; i < line.length; i++) {
    const ch = line[i]
    if (q) {
      if (ch === '"' && line[i + 1] === '"') {
        cur += '"'
        i++
      } else if (ch === '"') q = false
      else cur += ch
    } else if (ch === '"') q = true
    else if (ch === ',') {
      out.push(cur)
      cur = ''
    } else cur += ch
  }
  out.push(cur)
  return out.map((s) => s.trim())
}

/** reads the flat CSV. Throws a plain-words error that names the line. */
export function fromCsv(text: string): Tables {
  const lines = text.replace(/\r/g, '').split('\n').filter((l) => l.trim() && !l.trim().startsWith('#'))
  if (lines.length < 2) throw new Error('The CSV needs a header line and at least one row.')
  const head = parseLine(lines[0]).map((h) => h.toLowerCase())
  const missing = CSV_COLUMNS.filter((c) => !['paid_usd', 'customer_name', 'seats'].includes(c) && !head.includes(c))
  if (missing.length) throw new Error(`The CSV is missing these columns: ${missing.join(', ')}.`)
  const col = (row: string[], name: string) => row[head.indexOf(name)] ?? ''
  const num = (v: string, line: number, name: string) => {
    if (v === '') return null
    const n = Number(v.replace(/[$,]/g, ''))
    if (!Number.isFinite(n) || n < 0) throw new Error(`Line ${line}: ${name} must be a number of 0 or more, not "${v}".`)
    return n
  }
  const t: Tables = { customers: [], bills: [], usage: [] }
  const seen = new Map<string, CustomerRow>()
  const billed = new Set<string>()
  lines.slice(1).forEach((l, k) => {
    const line = k + 2
    const row = parseLine(l)
    const cid = col(row, 'customer_id')
    if (!cid) throw new Error(`Line ${line}: customer_id is empty.`)
    const month = num(col(row, 'month'), line, 'month')
    if (month === null || ![1, 2, 3].includes(month)) throw new Error(`Line ${line}: month must be 1, 2 or 3 (3 is the latest).`)
    if (!seen.has(cid)) {
      const c = { id: cid, name: col(row, 'customer_name') || cid, plan: col(row, 'plan') || 'Default', seats: Math.max(1, Math.round(num(col(row, 'seats'), line, 'seats') ?? 1)) }
      seen.set(cid, c)
      t.customers.push(c)
    }
    const key = `${cid}:${month}`
    if (!billed.has(key)) {
      billed.add(key)
      t.bills.push({ customer: cid, month, billed_usd: num(col(row, 'billed_usd'), line, 'billed_usd') ?? 0, paid_usd: num(col(row, 'paid_usd'), line, 'paid_usd') })
    }
    const meter = col(row, 'meter')
    if (meter) {
      t.usage.push({ customer: cid, month, meter, units: num(col(row, 'units'), line, 'units') ?? 0, ai_cost_usd: num(col(row, 'ai_cost_usd'), line, 'ai_cost_usd') ?? 0 })
    }
  })
  return t
}

export const AGENT_PROMPT = `Write a CSV file of made-up billing data for an AI product, so I can test its pricing in pricelab.

Columns, in this order:
${CSV_COLUMNS.join(',')}

Rules:
- One row per customer, month and meter. month is 1, 2 or 3 (3 is the latest month).
- billed_usd is what the customer was invoiced that month. Repeat it on each meter row of that month.
- paid_usd is what was collected. Leave it empty when it equals billed_usd, use 0 for a failed payment.
- meter is a short snake_case name for one usage metric (for example api_calls, voice_minutes, images).
- units is how much of that meter the customer used that month. ai_cost_usd is what that usage cost in AI (model and infrastructure), in dollars.
- seats is the number of seats on the plan. Use 1 for plans that are not per seat.
- Make up 20 to 60 customers with fictional company names, 2 to 4 plans and 2 to 4 meters.

Make the data realistic and include the hard cases:
- a free plan whose users cost money and pay nothing,
- a plan with an included allowance and no overage price, and a few customers far above it,
- one meter that costs much more per unit than the others,
- a customer whose cost jumps in month 3 (a bigger model, or a busy season),
- a discounted deal on a heavy user, and one or two failed payments.

Reply with the CSV only, no commentary.`
