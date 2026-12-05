import { lazy, Suspense } from 'react'
import { api } from '../api'
import { useApp } from '../App'
import { Empty, Skeleton, pct, usd, useLoad } from '../ui'
import Margin from '../pages/Margin'
import { type FlagsResponse, flagOn } from './flags'
import { ConnectFirst, JobHeader, JobLink, JobTabs, ReadState, unavailable } from './Parts'

const Ledger = lazy(() => import('./Ledger'))
const SpendChart = lazy(() => import('./Chart'))

type MarginOverview = {
  meta: { window: string; basis: string; as_of: string | null; sync_complete: boolean }
  customers: number
  billed_cents: number
  ai_cost_cents: number
  gross_margin_pct: number
  customers_losing_money: number
  loss_per_month_cents: number
  worst_customer: { name: string; explanation?: string } | null
  by_plan: { plan: string; billed_cents: number; ai_cost_cents: number; margin_pct: number }[]
  by_feature: { feature: string; ai_cost_cents: number; cost_on_losing_customers_cents: number }[]
}

type Levers = {
  money_found: { headline: string; monthly_cents: number | null; recovered_cents: number }
  levers: { lever: string; name: string; checked: 'found' | 'clean' | 'no_data' | 'off'; reason: string; fix: string | null; monthly_cents: number | null }[]
}

const leverNames: Record<string, string> = {
  margin: 'Customers below margin target',
  unbilled: 'Usage missing from invoices',
  discounts: 'Discounts past their term',
  unpaid: 'Unpaid customers still using AI',
  model_savings: 'Lower-cost models',
}
const checkLabels = { found: 'Found', clean: 'Checked', no_data: 'Needs data', off: 'Off' }
const spendColors = {
  billed: { label: 'Stripe invoices', color: 'var(--blue)' },
  cost: { label: 'AI cost', color: 'var(--bar-cost)' },
}
const costColors = {
  cost: { label: 'AI cost', color: 'var(--blue)' },
  loss: { label: 'Cost on losing customers', color: 'var(--bar-loss)' },
}

export default function See({ path, flags }: { path: string; flags: FlagsResponse | null }) {
  const tabs: [string, string][] = [
    ['/', 'Money found'], ['/see/customers', 'Customers'], ['/see/plans', 'Plans'], ['/see/features', 'Features'],
  ]
  const showLedger = flagOn(flags, 'ledger_check')
  if (showLedger) tabs.push(['/see/ledger', 'Ledger'])

  return <>
    <JobTabs label="See" path={path === '/see/ledger' && !showLedger ? '/' : path} tabs={tabs} />
    {path === '/see/ledger' && showLedger ? <Suspense fallback={<div className="page"><Skeleton /></div>}><Ledger showInvoiceChecks={flagOn(flags, 'money_levers')} /></Suspense>
      : path === '/see/customers' ? <Margin />
      : <Overview path={path} showLevers={flagOn(flags, 'money_levers')} />}
  </>
}

function Overview({ path, showLevers }: { path: string; showLevers: boolean }) {
  const { state } = useApp()
  const margin = useLoad(async () => {
    try { return await api<MarginOverview>('/v1/margin') } catch (error) {
      if (unavailable(error)) return null
      throw error
    }
  }, [state?.synced_at])
  const data = margin.data
  return <div className="page enter job-page">
    <JobHeader title={path === '/see/plans' ? 'Margin by plan' : path === '/see/features' ? 'AI cost by feature' : 'Money found'}
      description="Compare what Stripe billed with the cost of serving your customers."
      action={data && <JobLink to={data.ai_cost_cents > 0 ? '/decide' : '/setup/cost'} primary>{data.ai_cost_cents > 0 ? 'Review pricing drafts' : 'Set up AI cost'}</JobLink>} />
    {data?.meta.as_of && <p className="job-meta sub">Billed basis · {data.meta.window} · Checked {new Date(data.meta.as_of).toLocaleDateString()}</p>}
    {!state?.connected ? <ConnectFirst /> : <>
      <ReadState error={margin.error} loading={margin.loading && !data} retry={margin.reload} />
      {!margin.loading && !margin.error && !data && <Empty title="Check margin to start" action={<JobLink to="/see/customers" primary>Check margin</JobLink>}>
        Read your Stripe invoices to see where you can improve margin.
      </Empty>}
      {data && path === '/see/plans' && <Suspense fallback={<Skeleton />}>
        <SpendChart title="Billed and spent by plan" description="Up to eight plans from the last margin check."
          rows={data.by_plan.map((row) => ({ name: row.plan, billed: row.billed_cents, cost: row.ai_cost_cents }))}
          config={spendColors} />
        <div className="card table-wrap" tabIndex={0} aria-label="Plan margins">
          <table className="ledger"><thead><tr><th scope="col">Plan</th><th scope="col" className="r">Billed</th><th scope="col" className="r">Margin</th></tr></thead>
            <tbody>{data.by_plan.map((row, index) => <tr key={row.plan + index}><th scope="row">{row.plan}</th><td className="r num">{usd(row.billed_cents)}</td>
              <td className="r num">{row.billed_cents > 0 && data.ai_cost_cents > 0 ? pct(row.margin_pct) : 'Unavailable'}</td></tr>)}</tbody></table>
        </div>
      </Suspense>}
      {data && path === '/see/features' && <Suspense fallback={<Skeleton />}>
        <SpendChart title="Cost by feature" description="Up to eight features from the last margin check."
          rows={data.by_feature.map((row) => ({ name: row.feature, cost: row.ai_cost_cents, loss: row.cost_on_losing_customers_cents }))}
          config={costColors} />
      </Suspense>}
      {data && path !== '/see/plans' && path !== '/see/features' && <>
        {showLevers ? <MoneyLevers margin={data} /> : <MarginSummary margin={data} />}
        <div className="figures three">
          <Figure label="Billed" value={usd(data.billed_cents)} />
          <Figure label="AI cost" value={data.ai_cost_cents > 0 ? usd(data.ai_cost_cents) : 'Needs AI cost'} />
          <Figure label="Gross margin" value={data.ai_cost_cents > 0 && data.billed_cents > 0 ? pct(data.gross_margin_pct) : 'Unavailable'} />
        </div>
        {data.worst_customer && <section className="card pad job-row">
          <div><h2>{data.worst_customer.name}</h2><p className="sub">Largest loss in the last margin check</p></div>
          <JobLink to="/see/customers">See customers</JobLink>
        </section>}
      </>}
    </>}
  </div>
}

function Figure({ label, value }: { label: string; value: string }) {
  return <div className="card figure"><div className="label">{label}</div><div className="value">{value}</div></div>
}

function MarginSummary({ margin }: { margin: MarginOverview }) {
  return <section className="card pad job-row">
    <div><p className="sub">Loss below zero margin</p>
      <h2 className="job-number">{margin.ai_cost_cents > 0 ? usd(margin.loss_per_month_cents) : 'Needs AI cost'}</h2>
      {margin.ai_cost_cents > 0 && <p className="sub">Per month · {margin.customers_losing_money} customers losing money</p>}
    </div>
  </section>
}

function MoneyLevers({ margin }: { margin: MarginOverview }) {
  const { state } = useApp()
  const found = useLoad(() => api<Levers>('/v1/levers'), [state?.synced_at])
  const data = found.data
  return <>
    <ReadState error={found.error} loading={found.loading && !data} retry={found.reload} />
    {!data ? <MarginSummary margin={margin} /> : <>
      <section className="card pad job-row">
        <div><p className="sub">Monthly opportunity</p>
          <h2 className="job-number">{data.money_found.monthly_cents === null ? 'Still checking' : usd(data.money_found.monthly_cents)}</h2>
          <p className="sub">{data.money_found.headline}</p>
        </div>
        <div><p className="sub">Recovered so far</p><strong className="num">{usd(data.money_found.recovered_cents)}</strong></div>
      </section>
      <details className="card pad job-details"><summary>Pricing checks</summary>
        <ul className="job-list">
          {data.levers.map((row) => <li key={row.lever} className="job-row">
            <div><strong>{leverNames[row.lever] ?? row.name}</strong>
              <p className="sub">{row.reason}</p>{row.fix && <p>{row.fix}</p>}
            </div>
            <div>{row.monthly_cents === null ? <span className="tag">{checkLabels[row.checked]}</span> : <strong className="num">{usd(row.monthly_cents)}</strong>}</div>
          </li>)}
        </ul>
      </details>
    </>}
  </>
}
