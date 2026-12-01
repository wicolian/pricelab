import { useEffect, useState } from 'react'
import { api, type Billing as BillingT } from '../api'
import { useApp } from '../App'
import { ago, Count, day, DemoLock, Empty, ErrorBox, Logo, n, Skeleton, Spin, SubNav, usd, useLoad } from '../ui'

const PACKS = [1, 5, 10]

export default function Billing() {
  const { toast, state, connect } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<BillingT & { billed_by?: string }>('/api/billing'), [state?.account?.id])
  const [busy, setBusy] = useState<string | null>(null)
  const [err, setErr] = useState<string | null>(null)
  const [auto, setAuto] = useState<BillingT['auto'] | null>(null)

  useEffect(() => {
    if (data?.auto) setAuto(data.auto)
  }, [data])

  // back from stripe checkout
  useEffect(() => {
    const sid = new URLSearchParams(location.search).get('session_id')
    if (!sid) return
    setBusy('confirm')
    api<{ credits: number }>('/api/billing/confirm', { method: 'POST', body: { session_id: sid } })
      .then(async (r) => {
        history.replaceState(null, '', '/billing')
        if (r.credits) toast(`${n(r.credits)} credits added. Card saved for auto top-up.`)
        setData(await api<BillingT>('/api/billing'))
      })
      .catch((e) => setErr(e.message))
      .finally(() => setBusy(null))
  }, [setData, toast])

  const topup = async (packs: number) => {
    setBusy(`pack-${packs}`)
    setErr(null)
    try {
      const r = await api<{ url: string }>('/api/billing/topup', { method: 'POST', body: { packs } })
      location.href = r.url
    } catch (e) {
      setErr((e as Error).message)
      setBusy(null)
    }
  }
  const saveAuto = async (next: BillingT['auto']) => {
    setAuto(next)
    setBusy('auto')
    setErr(null)
    try {
      await api('/api/billing/auto', { method: 'POST', body: next })
      toast(next.enabled ? `Auto top-up on: ${n(next.pack)} credits under ${n(next.threshold)}` : 'Auto top-up off')
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(null)
    }
  }
  const runAuto = async () => {
    setBusy('run')
    setErr(null)
    try {
      const r = await api<{ credits: number }>('/api/billing/auto/run', { method: 'POST' })
      toast(`Charged the saved card, ${n(r.credits)} credits granted`)
      setData(await api<BillingT>('/api/billing'))
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(null)
    }
  }

  const nav = <SubNav title="Credits" />
  if (loading)
    return (
      <>
        {nav}
        <div className="page">
          <Skeleton rows={6} />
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
  if (!data?.enabled)
    return (
      <>
        {nav}
        <div className="page enter">
          {state?.demo ? (
            <Empty title="Credits live in your own sandbox" action={<DemoLock what="see pricelab's credits, Checkout top-ups and auto top-up" onConnect={connect} />}>
              pricelab bills its own usage on Stripe: one credit for each customer it checks, paid with Checkout or a saved card. The demo data bills nobody.
            </Empty>
          ) : (
            <Empty title="pricelab is free here">PRICELAB_SELF_BILLING=off is set on this install.</Empty>
          )}
        </div>
      </>
    )
  const b = data
  const low = b.available < (b.auto.threshold || 300)
  const usedPct = b.granted > 0 ? Math.min(100, (b.used_this_period / b.granted) * 100) : 100

  return (
    <>
      {nav}
      <div className="page enter">
        {err && <ErrorBox error={err} />}
        {busy === 'confirm' && (
          <div className="card pad" style={{ display: 'flex', gap: 12, alignItems: 'center' }}>
            <Spin /> checking the payment with Stripe
          </div>
        )}
        <div className="grid-2">
          <div className="card pad">
            <div className="sub">Credits left</div>
            <div className={'big-delta' + (low ? ' loss-t' : '')} style={{ fontSize: 64, marginTop: 8 }}>
              <Count value={b.available} format={n} />
            </div>
            <p className="muted" style={{ margin: '8px 0 0' }}>One credit checks one customer once. One cent each.</p>
            <div className="progress" style={{ marginTop: 24 }}>
              <div style={{ width: `${usedPct}%`, background: low ? 'var(--loss)' : 'var(--blue)' }} />
            </div>
            <div className="sub" style={{ marginTop: 8 }}>
              {n(b.used_this_period)} used of {n(b.granted)} since {day(b.period_start)}
            </div>
            <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', marginTop: 28 }}>
              {PACKS.map((p) => (
                <button key={p} className={'btn' + (p === 5 ? ' primary' : '')} onClick={() => topup(p)} disabled={!!busy}>
                  {busy === `pack-${p}` ? <Spin /> : null}
                  {n(p * 1000)} for {usd(p * 1000, 0)}
                </button>
              ))}
            </div>
          </div>
          <div className="card pad" style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 16 }}>
              <div>
                <div style={{ font: '600 21px var(--display)', letterSpacing: '-0.02em' }}>Auto top-up</div>
                <div className="sub" style={{ marginTop: 4 }}>
                  {b.has_card ? 'Charges your saved card when credits run low.' : 'Do one top-up first. It saves your card.'}
                </div>
              </div>
              {auto && (
                <button
                  className={'switch' + (auto.enabled ? ' on' : '')}
                  role="switch"
                  aria-checked={auto.enabled}
                  aria-label="Auto top-up"
                  disabled={!b.has_card || busy === 'auto'}
                  onClick={() => saveAuto({ ...auto, enabled: !auto.enabled })}
                />
              )}
            </div>
            {auto && b.has_card && (
              <div style={{ display: 'flex', gap: 16, alignItems: 'flex-end', flexWrap: 'wrap' }}>
                <label className="sub" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                  Under
                  <input type="number" min={50} step={50} value={auto.threshold} onChange={(e) => setAuto({ ...auto, threshold: +e.target.value })} />
                </label>
                <label className="sub" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                  Add
                  <input type="number" min={500} step={500} value={auto.pack} onChange={(e) => setAuto({ ...auto, pack: +e.target.value })} />
                </label>
                <button className="btn" disabled={busy === 'auto'} onClick={() => saveAuto(auto)}>
                  Save
                </button>
                <button className="btn plain" onClick={runAuto} disabled={!!busy}>
                  {busy === 'run' ? <Spin /> : null}
                  Top up now
                </button>
              </div>
            )}
            <div style={{ display: 'flex', gap: 12, alignItems: 'center', marginTop: 'auto', paddingTop: 16, borderTop: '1px solid var(--hairline-2)' }}>
              <Logo kind="stripe" sm />
              <span className="sub">
                Billed by {b.billed_by ?? 'pricelab'} on Stripe: a billing meter, credit grants, Checkout, off-session payments
                {b.alert ? ', and a usage alert' : ''}.
              </span>
            </div>
          </div>
        </div>

        <div className="grid-2 section">
          <div>
            <div className="section-h">
              <div>
                <h2>Credit grants</h2>
                <p>From the Stripe Billing credits API.</p>
              </div>
            </div>
            <div className="card table-wrap">
              <table className="ledger">
                <tbody>
                  {b.ledger.length === 0 && (
                    <tr>
                      <td className="muted">No grants yet</td>
                    </tr>
                  )}
                  {b.ledger.map((l) => (
                    <tr key={l.object}>
                      <td className="name">
                        {l.label}
                        <span className="meta">{ago(l.at)}</span>
                      </td>
                      <td>
                        <span className={'tag ' + (l.kind === 'paid' ? 'blue' : l.kind === 'applied' ? '' : 'gain')}>{l.kind.charAt(0).toUpperCase() + l.kind.slice(1)}</span>
                      </td>
                      <td className={'r num ' + (l.credits < 0 ? '' : 'gain-t')}>
                        {l.credits > 0 ? '+' : ''}
                        {n(l.credits)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
          <div>
            <div className="section-h">
              <div>
                <h2>Usage</h2>
                <p>Each check is a Stripe meter event.</p>
              </div>
            </div>
            <div className="card table-wrap">
              <table className="ledger">
                <tbody>
                  {b.recent_usage.length === 0 && (
                    <tr>
                      <td className="muted">Nothing used yet</td>
                    </tr>
                  )}
                  {b.recent_usage.map(([t, c, why], i) => (
                    <tr key={i}>
                      <td className="name">
                        {why}
                        <span className="meta">{ago(t)}</span>
                      </td>
                      <td className="r num">-{n(c)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      </div>
    </>
  )
}
