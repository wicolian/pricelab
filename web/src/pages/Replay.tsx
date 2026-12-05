import { ArrowRight, Play, RotateCcw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { api, ApiError, type Proposals, type Replay as ReplayT } from '../api'
import { useApp } from '../App'
import { Count, DemoLock, Empty, ErrorBox, Fold, Logo, MenuItem, More, pct, Skeleton, SubNav, targetMargin, usd, usdK, useLoad, usePoll } from '../ui'

const sum = (v: number[] = []) => v.reduce((a, b) => a + b, 0)
const ZERO = new Set(['bif', 'clp', 'djf', 'gnf', 'jpy', 'kmf', 'krw', 'mga', 'pyg', 'rwf', 'ugx', 'vnd', 'vuv', 'xaf', 'xof', 'xpf'])
/** a country's flag from its two letters (regional indicator symbols) */
const flag = (cc: string) => (/^[A-Z]{2}$/.test(cc) ? String.fromCodePoint(...[...cc].map((ch) => 0x1f1e6 + ch.charCodeAt(0) - 65)) : '')

/** an amount in the customer's own currency, from stripe's smallest unit */
const money = (v: number, cur?: string) =>
  !cur || cur === 'usd'
    ? usd(v, 0)
    : new Intl.NumberFormat('en-US', { style: 'currency', currency: cur.toUpperCase(), maximumFractionDigits: 0 }).format(ZERO.has(cur) ? v : v / 100)

export default function Replay() {
  const { go, refresh, toast, state, connect } = useApp()
  const target = targetMargin(state)
  const { data, setData, error, loading, reload } = useLoad(async () => {
    const [r, p] = await Promise.all([
      api<ReplayT>('/api/replay'),
      api<Proposals>('/api/proposals').catch((e) => {
        if (e instanceof ApiError && (e.status === 404 || e.status === 428)) return null
        throw e
      }),
    ])
    return { r, p }
  }, [state?.account?.id, state?.has_proposals])
  const [err, setErr] = useState<string | null>(null)
  const [pick, setPick] = useState<string | null>(null)
  const r = data?.r
  const p = data?.p

  usePoll(
    () => api<ReplayT>('/api/replay'),
    (v) => {
      setData((d) => (d ? { ...d, r: v } : d))
      if (v.status === 'done') {
        refresh()
        toast(`${v.stripe_previews} Stripe invoice previews in ${(v.took_ms / 1000).toFixed(0)}s`)
      }
    },
    r?.status === 'running',
    500,
  )

  const start = async () => {
    setErr(null)
    try {
      const v = await api<ReplayT>('/api/replay', { method: 'POST' })
      setData((d) => (d ? { ...d, r: v } : d))
    } catch (e) {
      setErr((e as Error).message)
    }
  }

  const model = pick ?? p?.recommended ?? r?.results[0]?.id ?? ''
  const stale = r?.status === 'done' && p && r.proposals_hash !== p.hash
  const rows = useMemo(() => {
    if (!r?.rows) return []
    return r.rows
      .map((row) => {
        const actual = sum(row.actual_cents)
        const next = sum(row.models[model])
        const cost = sum(row.cost_cents)
        // margin compares the bill with ai cost, which is in us dollars
        const k = row.to_usd || 1
        return {
          ...row,
          actual,
          next,
          cost,
          change: actual ? ((next - actual) / actual) * 100 : 0,
          before: actual ? ((actual * k - cost) / (actual * k)) * 100 : 0,
          after: next ? ((next * k - cost) / (next * k)) * 100 : 0,
        }
      })
      .sort((a, b) => b.change - a.change)
  }, [r, model])

  const nav = (
    <SubNav title="Replay">
      {r?.status === 'done' && !state?.demo && (
        <More>
          <MenuItem icon={RotateCcw} onClick={start}>
            Replay again
          </MenuItem>
        </More>
      )}
      {r?.status === 'done' && (
        <button className="btn primary" onClick={() => go(`/switch?model=${model}`)}>
          Preview the switch
          <ArrowRight size={15} strokeWidth={1.8} />
        </button>
      )}
    </SubNav>
  )

  if (loading)
    return (
      <>
        {nav}
        <div className="page">
          <Skeleton rows={10} />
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
  if (!p)
    return (
      <>
        {nav}
        <div className="page enter">
          <Empty title="Nothing to replay yet" action={<button className="btn primary big" onClick={() => go('/models')}>Go to pricing</button>}>
            Replay needs the three pricing models first.
          </Empty>
        </div>
      </>
    )

  if (!r || r.status === '' || r.status === 'error' || r.status === 'running') {
    return (
      <>
        {nav}
        <div className="page enter">
          {(err || r?.error) && <ErrorBox error={err ?? r?.error ?? ''} retry={start} />}
          {r?.status === 'running' ? (
            <div className="card pad" aria-live="polite" style={{ display: 'grid', gap: 24 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 16 }}>
                <Logo kind="stripe" />
                <div>
                  <div style={{ font: '600 28px/1.2 var(--display)', letterSpacing: '-0.025em' }}>
                    {r.total === 0 ? 'Creating replay prices in Stripe' : (
                      <>
                        Stripe priced <Count value={r.done} format={(v) => String(Math.round(v))} ms={400} /> of {r.total} bills
                      </>
                    )}
                  </div>
                  <div className="sub mono" style={{ marginTop: 4 }}>POST /v1/invoices/create_preview, one per customer, month and model</div>
                </div>
              </div>
              <div className="progress">
                <div style={{ width: `${r.total ? (r.done / r.total) * 100 : 3}%` }} />
              </div>
            </div>
          ) : (
            <Empty
              title="What would they have paid?"
              action={
                state?.demo ? (
                  <DemoLock what="run a replay" onConnect={connect} />
                ) : (
                  <button className="btn primary big" onClick={start}>
                    <Play size={16} strokeWidth={1.8} />
                    Replay the last 90 days
                  </button>
                )
              }
            >
              For every customer and each of the last three months, Stripe prices their real usage under each model with an invoice preview. Nothing
              is charged.
            </Empty>
          )}
        </div>
      </>
    )
  }

  const base = r.baseline
  const best = r.results.find((x) => x.id === model)
  return (
    <>
      {nav}
      <div className="page enter">
        {stale && (
          <div className="card pad hero">
            <div>
              <h2 style={{ fontSize: 21 }}>The models changed after this replay.</h2>
              <p className="muted">Replay again to price the new set.</p>
            </div>
            {state?.demo ? (
              <DemoLock what="run a new replay" onConnect={connect} />
            ) : (
              <button className="btn primary" onClick={start}>
                Replay again
              </button>
            )}
          </div>
        )}
        <div className="seg" role="group" aria-label="Model" style={{ marginBottom: 24 }}>
          {r.results.map((m) => (
            <button key={m.id} className={m.id === model ? 'on' : ''} onClick={() => setPick(m.id)}>
              {m.name}
            </button>
          ))}
        </div>

        {best && (
          <div className="card pad" key={best.id} style={{ animation: 'rise var(--slow) var(--ease-out) both' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 24 }}>
              <Logo kind="stripe" sm />
              <span className="sub">
                {r.stripe_previews} invoice previews in {(r.took_ms / 1000).toFixed(0)}s. Every number below is Stripe's math on real usage.
              </span>
            </div>
            <div className="replay-figs">
              <div>
                <div className="sub">Gross margin, same 90 days</div>
                <div className="big-delta" style={{ marginTop: 8 }}>
                  <span className={base.margin_pct < target ? 'loss-t' : 'gain-t'}>{pct(base.margin_pct)}</span>
                  <span className="arrow">to</span>
                  <span className={best.margin_pct < target ? 'loss-t' : 'gain-t'}>
                    <Count value={best.margin_pct} format={(v) => pct(v)} />
                  </span>
                </div>
                <div className="sub" style={{ marginTop: 6 }}>
                  Your target is{' '}
                  <a className="link" href="/models" onClick={(e) => { e.preventDefault(); go('/models') }}>
                    {target}%
                  </a>
                </div>
              </div>
              <div>
                <div className="sub">Customers losing you money</div>
                <div className="big-delta" style={{ marginTop: 8 }}>
                  {base.loss_customers} <span className="arrow">to</span> <Count value={best.loss_customers} format={(v) => String(Math.round(v))} />
                </div>
              </div>
              <div>
                <div className="sub">Bills that stay the same</div>
                <div className="big-delta" style={{ marginTop: 8 }}>
                  <Count value={best.same} format={(v) => String(Math.round(v))} />
                  <span className="faint" style={{ fontSize: 22, fontWeight: 400 }}>of {best.same + best.pay_more + best.pay_less}</span>
                </div>
                <div className="sub" style={{ marginTop: 6 }}>
                  {best.pay_more} pay more, {best.pay_less} pay less
                </div>
              </div>
            </div>
          </div>
        )}

        <div className="section">
          <div className="section-h">
            <div>
              <h2>Customer by customer</h2>
              <p>
                Biggest change first, priced by Stripe invoice previews.
                {(() => {
                  const cs = new Set(rows.map((x) => x.country).filter(Boolean))
                  const cur = new Set(rows.map((x) => (x.currency || 'usd').toLowerCase()))
                  return cs.size > 1 ? ` ${rows.length} customers in ${cs.size} countries, billed in ${cur.size} ${cur.size === 1 ? 'currency' : 'currencies'}.` : ''
                })()}
                {rows.some((x) => x.currency && x.currency !== 'usd') && ' Customers who pay in another currency are replayed in it, at the local price pricelab suggests; totals above count them in dollars at Stripe\'s rate.'}
              </p>
            </div>
          </div>
          <div className="card table-wrap">
            <table className="ledger">
              <thead>
                <tr>
                  <th>Customer</th>
                  <th className="r">Paid</th>
                  <th className="r">Would pay</th>
                  <th className="r hide-sm">Change</th>
                  <th className="r hide-sm">Margin before</th>
                  <th className="r">After</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((row) => (
                  <tr key={row.customer} title={(row.previews[model] ?? []).filter(Boolean).join('\n')}>
                    <td className="name">
                      {row.name}
                      <span className="meta">
                        {row.plan}
                        {(row.country || row.currency) && (
                          <span className="where">
                            {row.country ? `${flag(row.country)} ${row.country}` : ''}
                            {row.country && row.currency ? ', ' : ''}
                            {(row.currency || 'usd').toUpperCase()}
                          </span>
                        )}
                      </span>
                    </td>
                    <td className="r num">{money(row.actual, row.currency)}</td>
                    <td className="r num">{money(row.next, row.currency)}</td>
                    <td className={'r num hide-sm ' + (row.change < -2 ? 'gain-t' : row.change > 2 ? '' : 'muted')}>{pct(row.change, true)}</td>
                    <td className={'r num hide-sm ' + (row.before < 0 ? 'loss-t' : '')}>{pct(row.before)}</td>
                    <td className={'r num ' + (row.after < 0 ? 'loss-t' : row.after > 55 ? 'gain-t' : '')}>{pct(row.after)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
        <Fold title="All three models side by side" hint="Revenue, margin and who still loses money. Current is what Stripe actually invoiced.">
          <div className="card table-wrap">
            <table className="ledger">
              <thead>
                <tr>
                  <th>Model</th>
                  <th className="r">Revenue, 90 days</th>
                  <th className="r">Margin</th>
                  <th className="r">Losing money</th>
                  <th className="r">Median change</th>
                </tr>
              </thead>
              <tbody>
                {[base, ...r.results].map((m) => (
                  <tr key={m.id} className={(m.id === model ? 'sel ' : '') + (m.id === 'current' ? '' : 'click')} onClick={() => m.id !== 'current' && setPick(m.id)}>
                    <td className="name">
                      {m.name} {m.id === p.recommended && <span className="tag blue">Recommended</span>}
                    </td>
                    <td className="r num">{usdK(m.revenue_cents)}</td>
                    <td className={'r num ' + (m.margin_pct < target ? 'loss-t' : 'gain-t')}>{pct(m.margin_pct)}</td>
                    <td className={'r num ' + (m.loss_customers ? 'loss-t' : '')}>{m.loss_customers}</td>
                    <td className="r num">{m.id === 'current' ? '' : pct(m.median_change_pct, true)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Fold>
      </div>
    </>
  )
}
