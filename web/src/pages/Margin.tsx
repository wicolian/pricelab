import { ArrowRight, Bell, Cpu, MessageSquare, Percent, Receipt, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { api, ApiError, type AnalysisResponse } from '../api'
import { useApp } from '../App'
import AlertSheet from '../Alert'
import McpSheet from '../Mcp'
import { ago, Count, DemoLock, Empty, ErrorBox, flag, Fold, Logo, MarginBar, MenuItem, More, pct, plural, Skeleton, Spin, SubNav, targetMargin, unitPrice, usd, usdK, useLoad } from '../ui'
import { MonthBars } from '../charts'

/** lower-case the first word for use mid-sentence, but keep acronyms like AI */
const lowerFirst = (t: string) => (/^[A-Z][a-z]/.test(t) ? t[0].toLowerCase() + t.slice(1) : t)

type Filter = 'all' | 'loss' | 'failed' | 'week'
type Ledger = { enabled: boolean; by_model?: { model: string; cost_cents: number }[] }

export default function Margin() {
  const { go, refresh, toast, state, connect } = useApp()
  const target = targetMargin(state)
  const { data, setData, error, loading, reload } = useLoad(async () => {
    try {
      return await api<AnalysisResponse & { cost_estimated?: boolean }>('/api/analysis')
    } catch (e) {
      if (e instanceof ApiError && (e.status === 404 || e.status === 428)) return null
      throw e
    }
  }, [state?.account?.id, state?.synced_at])
  const ledger = useLoad(() => api<Ledger>('/api/metronome').catch(() => ({ enabled: false }) as Ledger), [state?.account?.id, data?.synced_at])
  const [syncing, setSyncing] = useState(false)
  const [syncErr, setSyncErr] = useState<string | null>(null)
  const [filter, setFilter] = useState<Filter>('all')
  const [mcp, setMcp] = useState(false)
  const [alertOpen, setAlertOpen] = useState(false)

  const check = async () => {
    setSyncing(true)
    setSyncErr(null)
    try {
      const r = await api<{ analysis: AnalysisResponse['analysis']; stripe_calls: number; took_ms: number }>('/api/sync', { method: 'POST' })
      setData(await api<AnalysisResponse>('/api/analysis'))
      refresh()
      toast(`${r.analysis.totals.customers} customers checked in ${(r.took_ms / 1000).toFixed(1)}s, ${r.stripe_calls} Stripe calls`)
    } catch (e) {
      setSyncErr((e as Error).message)
    } finally {
      setSyncing(false)
    }
  }

  const a = data?.analysis
  const rows = useMemo(() => {
    if (!a) return []
    return a.customers.filter((c) =>
      filter === 'loss' ? c.loss : filter === 'failed' ? c.failed_payment : filter === 'week' ? c.week_cost_cents > c.week_revenue_cents : true,
    )
  }, [a, filter])

  const nav = (
    <SubNav title="Margin">
      {data && <span className="sub">Checked {ago(data.synced_at)}</span>}
      {state?.connected && !state.demo && (
        <button className={'btn' + (a ? '' : ' primary')} onClick={check} disabled={syncing}>
          {syncing ? <Spin /> : <RefreshCw size={14} strokeWidth={1.8} />}
          {syncing ? 'Reading Stripe' : a ? 'Check again' : 'Check margin'}
        </button>
      )}
      {state?.connected && (
        <More>
          <MenuItem icon={Bell} onClick={() => setAlertOpen(true)}>
            Weekly alert
          </MenuItem>
          <MenuItem icon={MessageSquare} onClick={() => setMcp(true)}>
            Ask in Claude or ChatGPT
          </MenuItem>
        </More>
      )}
      {mcp && <McpSheet onClose={() => setMcp(false)} toast={toast} />}
      {alertOpen && (
        <AlertSheet
          onClose={() => setAlertOpen(false)}
          toast={toast}
          onConnect={() => {
            setAlertOpen(false)
            connect()
          }}
        />
      )}
    </SubNav>
  )

  if (!state?.connected)
    return (
      <>
        {nav}
        <div className="page enter">
          <Empty title="Connect Stripe first" action={<button className="btn primary big" onClick={connect}>Connect Stripe</button>}>
            pricelab needs a sandbox key to read your customers and invoices.
          </Empty>
        </div>
      </>
    )
  if (loading)
    return (
      <>
        {nav}
        <div className="page">
          <Skeleton rows={8} />
        </div>
      </>
    )
  if (error)
    return (
      <>
        {nav}
        <div className="page">
          <ErrorBox error={error} retry={reload} />
        </div>
      </>
    )
  if (!a)
    return (
      <>
        {nav}
        <div className="page enter">
          {syncErr && <ErrorBox error={syncErr} />}
          <Empty
            title={state.warming ? 'Loading the demo data' : 'Who costs more than they pay?'}
            action={
              state.warming ? (
                <span className="sub"><Spin /> Reading the pipwick customers, invoices and meters from Stripe</span>
              ) : state.demo ? (
                <DemoLock what="check margin" onConnect={connect} />
              ) : (
              <button className="btn primary big" onClick={check} disabled={syncing}>
                {syncing ? <Spin /> : null}
                {syncing ? 'Reading customers, invoices and meters' : 'Check margin'}
              </button>
              )
            }
          >
            pricelab lines up 90 days of Stripe invoices and meter usage against the AI cost of every customer. It takes about 15 seconds. Your prices and subscriptions stay as they are.
          </Empty>
        </div>
      </>
    )

  const t = a.totals
  const lossCount = a.customers.filter((c) => c.loss).length
  const failedCount = a.customers.filter((c) => c.failed_payment).length
  const weekCount = a.customers.filter((c) => c.week_cost_cents > c.week_revenue_cents).length
  const maxFeature = Math.max(...a.by_feature.map((x) => x.cost_cents), 1)
  const ledgerTotal = (ledger.data?.by_model ?? []).reduce((s, m) => s + m.cost_cents, 0)

  return (
    <>
      {nav}
      <div className="page enter">
        {syncErr && <ErrorBox error={syncErr} />}

        {t.cost_cents === 0 ? (
          <div className="card pad hero">
            <div>
              <h2>No AI cost yet for this workspace.</h2>
              <p className="muted">pricelab has your revenue from Stripe. Tell it what each unit costs you, or send cost events from your app.</p>
            </div>
            <button className="btn primary big" onClick={() => go('/workspace')}>
              Set costs
            </button>
          </div>
        ) : lossCount > 0 ? (
          <div className="tile hero">
            <div>
              <h2>
                {plural(lossCount, 'customer')} {lossCount === 1 ? 'costs' : 'cost'} more in AI than {lossCount === 1 ? 'it pays' : 'they pay'}.
              </h2>
              <p>
                <span className="loss-t">{usd(a.alarm.leak_per_month_cents, 0)} a month</span> leaks out.
                {a.by_feature[0]?.name ? ` Most of it is ${lowerFirst(a.by_feature[0].name)}.` : ''}
              </p>
            </div>
            <button className="btn primary big on-tile" onClick={() => go('/models')}>
              Fix the pricing
              <ArrowRight size={17} strokeWidth={1.8} />
            </button>
          </div>
        ) : (
          <div className="card pad hero">
            <div>
              <h2>Every customer pays more than they cost.</h2>
              <p className="muted">pricelab checks again every week and flags anyone who crosses the line.</p>
            </div>
          </div>
        )}

        <div className="figures three">
          <div className="card figure">
            <div className="label"><Receipt size={14} strokeWidth={1.7} /> Billed, 90 days</div>
            <div className="value">
              <Count value={t.billed_cents} format={usdK} />
            </div>
            <div className="note">Stripe invoices</div>
          </div>
          <div className="card figure">
            <div className="label"><Cpu size={14} strokeWidth={1.7} /> AI cost, 90 days</div>
            <div className="value">
              <Count value={t.cost_cents} format={usdK} />
            </div>
            <div className="note">{data.cost_estimated ? 'Estimated from your unit costs' : 'Reported cost events'}</div>
          </div>
          <div className="card figure">
            <div className="label"><Percent size={14} strokeWidth={1.7} /> Gross margin</div>
            <div className={'value' + (t.margin_pct < target ? ' loss' : '')}>
              <Count value={t.margin_pct} format={(v) => pct(v)} />
            </div>
            <div className="note">
              Your target is{' '}
              <a className="link" href="/models" onClick={(e) => { e.preventDefault(); go('/models') }}>
                {target}%
              </a>
              . Software usually runs 70 to 80%.
            </div>
          </div>
        </div>

        {a.windows?.length > 1 && (a.billed_by_window?.length ?? 0) === a.windows.length && (
          <div className="card pad" style={{ marginTop: 24 }}>
            <MonthBars labels={a.windows.map((w) => w.label)} billed={a.billed_by_window} cost={a.cost_by_window ?? []} />
          </div>
        )}

        <div className="section">
          <div className="section-h">
            <div>
              <h2>Customers</h2>
              <p>Biggest loss first. When the cost bar runs past the tick, you pay to serve them.</p>
            </div>
            <div className="chips" role="group" aria-label="Filter customers">
              {([
                ['all', 'All', a.customers.length],
                ['loss', 'Losing money', lossCount],
                ['week', 'Over this week', weekCount],
                ['failed', 'Payment failed', failedCount],
              ] as [Filter, string, number][]).map(([k, label, count]) => (
                <button key={k} className={'chip' + (filter === k ? ' on' : '')} onClick={() => setFilter(k)}>
                  {label}
                  <span className="n">{count}</span>
                </button>
              ))}
            </div>
          </div>
          <div className={'card table-wrap' + (rows.length > 8 ? ' scrolls' : '')}>
            <table className="ledger">
              <thead>
                <tr>
                  <th>Customer</th>
                  <th className="r">Paid, 90 days</th>
                  <th className="r hide-sm">AI cost</th>
                  <th className="hide-sm">Pay against cost</th>
                  <th className="r">Margin</th>
                  <th className="hide-sm" />
                </tr>
              </thead>
              <tbody>
                {rows.length === 0 && (
                  <tr>
                    <td colSpan={6} className="muted" style={{ padding: 32 }}>
                      Nobody here. That is good news.
                    </td>
                  </tr>
                )}
                {rows.map((c) => {
                  const tags = (
                    <>
                      {c.loss && <span className="tag loss">Losing {usd(c.cost_cents - c.billed_cents, 0)}</span>}
                      {c.failed_payment && <span className="tag warn">Payment failed</span>}
                      {c.schedule_id && <span className="tag blue">Moves at renewal</span>}
                    </>
                  )
                  return (
                    <tr key={c.id}>
                      <td className="name">
                        {c.name}
                        <span className="meta">
                          {flag(c.country)} {c.plan_name || c.plan}, {c.seats} {c.seats === 1 ? 'seat' : 'seats'}
                        </span>
                        <span className="row-tags show-sm">{tags}</span>
                      </td>
                      <td className="r num">{usd(c.billed_cents, 0)}</td>
                      <td className="r num muted hide-sm">{usd(c.cost_cents, 0)}</td>
                      <td className="hide-sm">
                        <MarginBar paid={c.billed_cents} cost={c.cost_cents} scale={Math.max(1, c.billed_cents, c.cost_cents)} />
                      </td>
                      <td className={'r num ' + (c.loss ? 'loss-t' : c.margin_pct >= target ? 'gain-t' : '')}>{c.billed_cents === 0 ? 'Free' : pct(c.margin_pct)}</td>
                      <td className="hide-sm">
                        <div style={{ display: 'flex', gap: 6, justifyContent: 'flex-end', flexWrap: 'wrap' }}>{tags}</div>
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
        </div>
        <Fold title="Where the AI cost goes" hint="By feature, plan and model. Red is AI spent on customers who lose you money.">
          <div className="grid-2">
            <div className="card rows">
              {a.by_feature.map((f, i) => (
                <div className="row-item" key={f.event}>
                  <div>
                    <div style={{ display: 'flex', justifyContent: 'space-between', gap: 12 }}>
                      <span style={{ fontWeight: 600 }}>{f.name}</span>
                      <span className="num">{f.cost_cents ? usdK(f.cost_cents) : 'Free'}</span>
                    </div>
                    <div className="track">
                      <div style={{ width: `${(f.cost_on_loss_cents / maxFeature) * 100}%`, background: 'var(--bar-loss)', animationDelay: `${i * 40}ms` }} />
                      <div style={{ width: `${((f.cost_cents - f.cost_on_loss_cents) / maxFeature) * 100}%`, background: 'var(--bar-cost)', animationDelay: `${i * 40 + 60}ms` }} />
                    </div>
                  </div>
                  <div className="sub" style={{ textAlign: 'right', minWidth: 90 }}>
                    {f.cost_cents ? `${unitPrice(f.unit_cost_cents)} a unit` : `${Math.round(f.units).toLocaleString()} counted`}
                  </div>
                </div>
              ))}
            </div>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 24 }}>
              <div className="card table-wrap">
                <table className="ledger">
                  <thead>
                    <tr>
                      <th>Plan</th>
                      <th className="r">Customers</th>
                      <th className="r">Margin</th>
                      <th className="r">Losing</th>
                    </tr>
                  </thead>
                  <tbody>
                    {a.by_plan.map((p) => (
                      <tr key={p.plan}>
                        <td className="name">{p.plan_name || p.plan}</td>
                        <td className="r num">{p.customers}</td>
                        <td className={'r num ' + (p.margin_pct < target ? 'loss-t' : 'gain-t')}>{pct(p.margin_pct)}</td>
                        <td className={'r num ' + (p.loss_customers ? 'loss-t' : 'muted')}>{p.loss_customers}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {ledger.data?.enabled && (ledger.data.by_model?.length ?? 0) > 0 && (
                <div className="card pad">
                  <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 16 }}>
                    <Logo kind="metronome" />
                    <div>
                      <div style={{ fontWeight: 600 }}>AI cost by model</div>
                      <div className="sub">Last 30 days, read back from the Metronome cost ledger</div>
                    </div>
                  </div>
                  {ledger.data.by_model!.sort((x, y) => y.cost_cents - x.cost_cents).map((m, i) => (
                    <div key={m.model} style={{ marginBottom: 12 }}>
                      <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 14 }}>
                        <span className="mono">{m.model}</span>
                        <span className="num">{usd(m.cost_cents, 0)}</span>
                      </div>
                      <div className="track">
                        <div style={{ width: `${(m.cost_cents / Math.max(1, ledgerTotal)) * 100}%`, background: 'var(--bar-cost)', animationDelay: `${i * 50}ms` }} />
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </div>
        </Fold>

      </div>
    </>
  )
}
