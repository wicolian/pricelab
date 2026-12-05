import { useState } from 'react'
import { api } from '../api'
import { useApp } from '../App'
import { Empty, pct, usd, useLoad } from '../ui'
import SpendChart from './Chart'
import { ConnectFirst, JobHeader, JobLink, ReadState, unavailable } from './Parts'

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

export default function Ledger() {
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
    </>}
  </div>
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
    <SpendChart title="Recorded AI cost over time" description="Priced AUDR operations in each margin window." rows={data.trend} config={audr} trend />
    <section className="card pad job-section">
      <div className="job-row">
        <div><h2>Customer comparison</h2><p className="sub">Recorded margin uses the AI costs received for each customer. Missing records can leave costs incomplete.</p></div>
        {data.customers.length > 0 && <label className="job-search"><span>Find a customer</span>
          <input type="search" value={search} onChange={(event) => { setSearch(event.target.value); setPage(0) }} />
        </label>}
      </div>
      <p className="sub">Open a customer to see Stripe meter totals in units. The cost difference compares recorded AI cost with the last margin check.</p>
      {shown.length ? <>
        <div className="table-wrap" tabIndex={0} aria-label="Customer cost comparison">
          <table className="ledger job-ledger">
            <thead><tr>{['Customer', 'AUDR cost', 'Cost in margin', 'Cost difference', 'Checked margin', 'Margin using AUDR'].map((label, index) =>
              <th key={label} scope="col" className={index ? 'r' : ''}>{label}</th>)}</tr></thead>
            <tbody>{shown.map((row) => <tr key={row.id}>
              <th scope="row"><details><summary>{row.name}</summary>
                <dl className="job-meter-list">{Object.entries(row.stripe_usage).map(([meter, units]) =>
                  <div key={meter}><dt>{meter}</dt><dd>{units.toLocaleString()} units</dd></div>)}</dl>
                {!Object.keys(row.stripe_usage).length && <small className="sub">No meter totals in this window.</small>}
              </details></th>
              <td className="r num">{amount(row.recorded_cost_cents)}</td><td className="r num">{usd(row.margin_cost_cents)}</td>
              <td className={'r num' + (row.cost_difference_cents !== null && row.cost_difference_cents > 0 ? ' loss-t' : '')}>{amount(row.cost_difference_cents)}</td>
              <td className="r num">{ratio(row.margin_pct)}</td><td className="r num">{ratio(row.recorded_margin_pct)}</td>
            </tr>)}</tbody>
          </table>
        </div>
        {filtered.length > pageSize && <div className="job-row job-pagination" aria-label="Customer pages">
          <span className="sub" role="status">{start + 1} to {start + shown.length} of {filtered.length}</span>
          <div><button className="btn" disabled={!start} onClick={() => setPage(currentPage - 1)}>Previous</button>{' '}
            <button className="btn" disabled={start + shown.length === filtered.length} onClick={() => setPage(currentPage + 1)}>Next</button></div>
        </div>}
      </> : <p className="job-chart-empty">{query ? 'No customers match. Try another name or clear the search.' : 'No customers in the last margin check.'}</p>}
    </section>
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
