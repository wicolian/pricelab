import { useState } from 'react'
import { api } from '../api'
import { useApp } from '../App'
import { Empty, pct, usd, useLoad } from '../ui'
import SpendChart from './Chart'
import { ConnectFirst, JobHeader, JobLink, ReadState, shortDate, unavailable } from './Parts'

type Spend = { name: string; cost_cents: number | null }
type Customer = {
  id: string
  name: string
  billed_cents: number
  margin_pct: number | null
  recorded_margin_pct: number | null
  recorded_cost_cents: number | null
  margin_cost_cents: number
  cost_difference_cents: number | null
  stripe_usage: Record<string, number>
}
type LedgerData = {
  meta: { as_of: string | null; window: string; sync_complete: boolean }
  customers: Customer[]
  trend: Spend[]
  by_model: Spend[]
  by_feature: Spend[]
  metronome: { status: 'disconnected' | 'not_configured' | 'unavailable' } | { status: 'read'; by_model: Spend[] }
}
type InvoiceChecks = {
  synced_at: number
  levers: { lever: string; checked: 'found' | 'clean' | 'no_data' | 'off'; reason: string; fix: string | null; notes: string[] }[]
  findings: { id: string; lever: string; customer_name: string; found_cents: number; basis: 'confirmed' | 'estimate'; explanation: string }[]
  over_billed: { customer: string; meter: string; from: number; to: number; cents: number | null }[]
}
const audr = { cost_cents: { label: 'Recorded AI cost', color: 'var(--blue)' } }
const comparison = {
  recorded: { label: 'Recorded AI cost', color: 'var(--blue)' },
  margin: { label: 'AI cost in margin check', color: 'var(--bar-cost)' },
}
const amount = (value: number | null) => value === null ? 'No record' : usd(value)
const ratio = (value: number | null) => value === null ? 'Unavailable' : pct(value)
const pageSize = 25
const metronomeColors = { cost_cents: { label: 'Metronome cost', color: 'var(--bar-cost)' } }
const metronomeStatus = {
  disconnected: 'Connect Metronome to check its model totals.',
  not_configured: 'Metronome is connected. Its cost ledger has yet to be set up.',
  unavailable: 'Metronome totals could not be read. Try refreshing the ledger.',
  read: 'Metronome totals are available by model.',
}

export default function Ledger({ showInvoiceChecks }: { showInvoiceChecks: boolean }) {
  const { state } = useApp()
  const result = useLoad(async () => {
    try { return await api<LedgerData>('/api/ledger') } catch (error) {
      if (unavailable(error)) return null
      throw error
    }
  }, [state?.synced_at])
  const { data } = result
  return <div className="page enter job-page">
    <JobHeader title="Ledger check" description="Compare recorded AI costs with the costs used in your last margin check."
      action={<JobLink to="/setup/cost" primary>Review cost sources</JobLink>} />
    {!state?.connected ? <ConnectFirst /> : <>
      <ReadState error={result.error} loading={result.loading && !data} retry={result.reload} />
      {!result.loading && !result.error && !data && <Empty title="No margin check yet" action={<JobLink to="/see/customers" primary>Check margin</JobLink>}>
        Read Stripe to set the period for comparing cost records.
      </Empty>}
      {data && <LedgerContent data={data} />}
      {data && showInvoiceChecks && <InvoiceUsageChecks customers={data.customers} syncedAt={state.synced_at} />}
    </>}
  </div>
}

// The existing money levers endpoint owns meter and invoice comparisons and confidence.
function InvoiceUsageChecks({ customers, syncedAt }: { customers: Customer[]; syncedAt: number | null | undefined }) {
  const [open, setOpen] = useState(false)
  const report = useLoad(async () => {
    if (!open) return null
    return api<InvoiceChecks>('/v1/levers')
  }, [open, syncedAt])
  const data = report.data
  const status = data?.levers.find((row) => row.lever === 'unbilled')
  const matches = data?.findings.filter((row) => row.lever === 'unbilled') ?? []
  const names = new Map(customers.map((row) => [row.id, row.name]))
  return <details className="card pad job-details" onToggle={(event) => setOpen(event.currentTarget.open)}>
    <summary>Stripe usage and invoice findings</summary>
    {open && <div className="job-section">
      <ReadState error={report.error} loading={report.loading && !data} retry={report.reload} />
      {data && data.synced_at === syncedAt && <>
        {status && <p className="sub">{status.reason} {status.fix}</p>}
        <ul className="job-list">
          {matches.map((row) => <li className="job-row" key={row.id}>
            <div><strong>{row.customer_name}</strong><p>{row.explanation}</p></div>
            <div><strong className="num">{usd(row.found_cents)}</strong><p className="sub">{row.basis === 'estimate' ? 'Estimate' : 'Confirmed gap'}</p></div>
          </li>)}
          {data.over_billed.map((row) => <li className="job-row" key={`${row.customer}:${row.meter}:${row.from}:${row.to}`}>
            <div><strong>{names.get(row.customer) ?? row.customer}</strong><p>Invoiced usage above recorded usage · {row.meter}</p><p className="sub">{shortDate(row.from)} to {shortDate(row.to)}</p></div>
            <div className="num">{row.cents === null ? 'Amount unavailable' : usd(row.cents)}</div>
          </li>)}
        </ul>
        {status?.notes.map((note) => <p className="sub" key={note}>{note}</p>)}
      </>}
      {data && data.synced_at !== syncedAt && <p className="note-bar">This check used an earlier Stripe read. Refresh the ledger to get current findings.</p>}
    </div>}
  </details>
}

function LedgerContent({ data }: { data: LedgerData }) {
  const [search, setSearch] = useState('')
  const [page, setPage] = useState(0)
  const query = search.trim().toLowerCase()
  const filtered = data.customers.filter((row) => row.name.toLowerCase().includes(query) || row.id.toLowerCase().includes(query))
  const currentPage = Math.min(page, Math.max(0, Math.ceil(filtered.length / pageSize) - 1))
  const start = currentPage * pageSize
  const shown = filtered.slice(start, start + pageSize)
  const matched = data.customers.filter((row) => row.recorded_cost_cents !== null)
  return <>
    <p className="job-meta sub">{data.meta.window} · Billed basis{data.meta.as_of ? ' · Stripe checked ' + new Date(data.meta.as_of).toLocaleDateString() : ''}</p>
    {!matched.length && <Empty title="No customer costs matched yet" action={<JobLink to="/setup/keys" primary>Connect your SDK</JobLink>}>
      Send cost records with the Stripe customer ID to compare AI spend and margin.
    </Empty>}
    <section className="card pad job-section">
      <div className="job-row">
        <div><h2>Customer comparison</h2><p className="sub">Recorded margin uses the AI costs received for each customer. Missing records can leave costs incomplete.</p></div>
        {data.customers.length > 0 && <label className="job-search"><span>Find a customer</span>
          <input type="search" value={search} onChange={(event) => { setSearch(event.target.value); setPage(0) }} />
        </label>}
      </div>
      <p className="sub">Open a customer to see Stripe meter totals in units. The cost difference compares recorded AI cost with the last margin check.</p>
      {shown.length ? <>
        <div className="table-wrap job-ledger-table" tabIndex={0} aria-label="Customer cost comparison">
          <table className="ledger job-ledger">
            <thead><tr>{['Customer', 'Billed', 'Recorded cost', 'Cost in margin', 'Cost difference', 'Checked margin', 'Margin using records'].map((label, index) =>
              <th key={label} scope="col" className={index ? 'r' : ''}>{label}</th>)}</tr></thead>
            <tbody>{shown.map((row) => <tr key={row.id}>
              <th scope="row"><details><summary>{row.name}</summary>
                <MeterTotals usage={row.stripe_usage} />
              </details></th>
              <td className="r num">{usd(row.billed_cents)}</td>
              <td className="r num">{amount(row.recorded_cost_cents)}</td><td className="r num">{usd(row.margin_cost_cents)}</td>
              <td className={'r num' + (row.cost_difference_cents !== null && row.cost_difference_cents > 0 ? ' loss-t' : '')}>{amount(row.cost_difference_cents)}</td>
              <td className="r num">{ratio(row.margin_pct)}</td><td className="r num">{ratio(row.recorded_margin_pct)}</td>
            </tr>)}</tbody>
          </table>
        </div>
        <ul className="job-list job-ledger-cards" aria-label="Customer cost comparison">{shown.map((row) => <li key={row.id}>
          <h3>{row.name}</h3>
          <dl className="job-estimate">
            <div><dt>Billed</dt><dd>{usd(row.billed_cents)}</dd></div>
            <div><dt>Cost difference</dt><dd className={row.cost_difference_cents !== null && row.cost_difference_cents > 0 ? 'loss-t' : undefined}>{amount(row.cost_difference_cents)}</dd></div>
            <div><dt>Recorded cost</dt><dd>{amount(row.recorded_cost_cents)}</dd></div>
            <div><dt>Cost in margin</dt><dd>{usd(row.margin_cost_cents)}</dd></div>
            <div><dt>Checked margin</dt><dd>{ratio(row.margin_pct)}</dd></div>
            <div><dt>Margin using records</dt><dd>{ratio(row.recorded_margin_pct)}</dd></div>
          </dl>
          <details className="job-chart-data"><summary>Stripe meter totals</summary><MeterTotals usage={row.stripe_usage} /></details>
        </li>)}</ul>
        {filtered.length > pageSize && <div className="job-row job-pagination" aria-label="Customer pages">
          <span className="sub" role="status">{start + 1} to {start + shown.length} of {filtered.length}</span>
          <div><button className="btn" disabled={!start} onClick={() => setPage(currentPage - 1)}>Previous</button>{' '}
            <button className="btn" disabled={start + shown.length === filtered.length} onClick={() => setPage(currentPage + 1)}>Next</button></div>
        </div>}
      </> : <p className="job-chart-empty">{query ? 'No customers match. Try another name or clear the search.' : 'No customers in the last margin check.'}</p>}
    </section>
    <SpendChart title="Recorded AI cost over time" description="Priced operations in each margin window." rows={data.trend} config={audr} trend />
    <div className="grid-2 job-grid">
      <SpendChart title="By model" description="Eight models with the highest recorded cost." rows={data.by_model} config={audr} />
      <SpendChart title="By feature" description="Eight features with the highest recorded cost." rows={data.by_feature} config={audr} />
    </div>
    <SpendChart title="By customer" description="Recorded and checked cost for the first eight matched customers, in margin-check order."
      rows={matched.slice(0, 8).map((row) => ({ name: row.name, recorded: row.recorded_cost_cents, margin: row.margin_cost_cents }))}
      config={comparison} />
    {data.metronome.status === 'read'
      ? <SpendChart title="Metronome by model" description="Model totals for the margin period across the Metronome cost ledger."
        rows={data.metronome.by_model} config={metronomeColors} />
      : <div className="note-bar">{metronomeStatus[data.metronome.status]}</div>}
    <JobLink to="/">Back to Money found</JobLink>
  </>
}

function MeterTotals({ usage }: { usage: Customer['stripe_usage'] }) {
  const meters = Object.entries(usage)
  if (!meters.length) return <small className="sub">No meter totals in this window.</small>
  return <dl className="job-meter-list">{meters.map(([meter, units]) =>
    <div key={meter}><dt>{meter}</dt><dd>{units.toLocaleString()} units</dd></div>)}</dl>
}
