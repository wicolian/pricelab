import { useEffect, useState } from 'react'
import { ExternalLink, Receipt } from 'lucide-react'
import { api, type Bill as BillT } from '../api'
import { useApp } from '../App'
import { markSeen, PAID_SEEN } from '../Start'
import { day, ErrorBox, Fold, Skeleton, Spin, SubNav, usd, useLoad } from '../ui'

/** an amount in the invoice's own currency */
export const money = (cents: number, currency = 'usd') =>
  new Intl.NumberFormat('en-US', { style: 'currency', currency: currency.toUpperCase(), maximumFractionDigits: 2 }).format(cents / 100)

/** pricelab's own bill: a share of the account's stripe revenue, with a floor and a cap, billed by a stripe meter */
export default function Bill() {
  const { toast, state, go } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<BillT>('/api/bill'), [state?.account?.id])
  const [busy, setBusy] = useState<string | null>(null)
  const [err, setErr] = useState<string | null>(null)

  // back from stripe checkout: confirm the subscription and save the card
  useEffect(() => {
    const sid = new URLSearchParams(location.search).get('setup')
    if (!sid) return
    setBusy('confirm')
    api<{ currency: string; card: string | null }>('/api/bill/confirm', { method: 'POST', body: { session_id: sid } })
      .then(async (r) => {
        const query = new URLSearchParams(location.search)
        query.delete('setup')
        const search = query.toString()
        history.replaceState(null, '', location.pathname + (search ? '?' + search : '') + location.hash)
        toast(`Plan started${r.card ? ` with ${r.card}` : ''}. Billed in ${r.currency.toUpperCase()}.`)
        setData(await api<BillT>('/api/bill'))
      })
      .catch((e) => setErr(e.message))
      .finally(() => setBusy(null))
  }, [setData, toast])

  // after the month closes stripe charges the card on its own time; the webhook marks it paid
  const watchPaid = (before: number) => {
    let n = 0
    const tick = async () => {
      n += 1
      const next = await api<BillT>('/api/bill').catch(() => null)
      if (next) setData(next)
      if (next && (next.state?.paid ?? []).length > before) return toast('Paid. Stripe sent the invoice.paid webhook.')
      if (n < 20) setTimeout(tick, 3000)
    }
    setTimeout(tick, 3000)
  }

  const act = async (what: string, path: string, done?: (v: Record<string, unknown>) => void) => {
    setBusy(what)
    setErr(null)
    try {
      const v = await api<Record<string, unknown>>(path, { method: 'POST' })
      if (typeof v.url === 'string') {
        location.href = v.url
        return
      }
      done?.(v)
      setData(await api<BillT>('/api/bill'))
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(null)
    }
  }

  const nav = (
    <SubNav title="Your bill">
      <button className="btn plain" onClick={() => go('/pricing')}>
        See plans
      </button>
    </SubNav>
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
  if (error || !data)
    return (
      <>
        {nav}
        <div className="page">
          <ErrorBox error={error ?? 'No bill data'} retry={reload} />
        </div>
      </>
    )

  const b = data
  const cur = b.state?.currency ?? 'usd'
  const t = b.share
  const r = b.revenue
  const paid = b.state?.paid ?? []
  const lastPaid = paid[paid.length - 1]
  // where this month sits on the scale from the floor to the cap, for the bar
  const span = t.cap_revenue_cents - t.floor_revenue_cents
  const at = r ? Math.min(1, Math.max(0, (r.cents - t.floor_revenue_cents) / span)) : 0

  return (
    <>
      {nav}
      <div className="page enter">
        <div className="page-intro">
          <p className="lead">pricelab costs {t.pct}% of your Stripe revenue.</p>
          <p className="lead-sub">
            Never less than {usd(t.floor_cents, 0)} a month, never more than {usd(t.cap_cents, 0)}. A Stripe meter and a tiered price bill it, so Stripe enforces
            the floor and the cap.
          </p>
        </div>
        {err && (
          <div style={{ marginTop: 24 }}>
            <ErrorBox error={err} />
          </div>
        )}
        {busy === 'confirm' && (
          <div className="card pad" style={{ display: 'flex', gap: 12, alignItems: 'center', marginTop: 24 }}>
            <Spin /> Confirming the payment with Stripe
          </div>
        )}

        <div className="figures three">
          <div className="card figure">
            <div className="label">Your Stripe revenue</div>
            <div className={'value' + (r ? '' : ' faint')}>{r ? usd(r.cents) : 'Not yet'}</div>
            <div className="note">{r ? `${r.label}, ${r.invoices} paid ${r.invoices === 1 ? 'invoice' : 'invoices'}` : 'No paid invoices in the last 30 days'}</div>
          </div>
          <div className="card figure">
            <div className="label">pricelab fee</div>
            <div className="value">{usd(r?.fee_cents ?? t.floor_cents)}</div>
            <div className="note">{!r || r.on_floor ? `The ${usd(t.floor_cents, 0)} floor` : r.at_cap ? `Capped at ${usd(t.cap_cents, 0)}` : `${t.pct}% of revenue`}</div>
          </div>
          <div className="card figure">
            <div className="label">Next pricelab invoice</div>
            <div className={'value' + (b.next ? '' : ' faint')}>{b.next ? money(b.next.total, b.next.currency) : 'Not yet'}</div>
            <div className="note">{b.next ? `Stripe preview, due ${day(b.next.period_end)}` : b.state?.has_card ? 'After the month is sent to the meter' : 'After you start the plan'}</div>
          </div>
        </div>

        <div style={{ marginTop: 24 }}>
          <div className="card pad">
            <h3 style={{ margin: 0, font: '600 19px/1.3 var(--display)' }}>
              Payment{' '}
              {!b.demo && <span className={'tag ' + (lastPaid ? 'gain' : b.state?.has_card ? 'blue' : '')}>{lastPaid ? 'Paid' : b.state?.has_card ? 'Active' : 'Not started'}</span>}
            </h3>
            {b.state?.has_card ? (
              <>
                <p className="muted" style={{ margin: '8px 0 20px' }}>
                  Card {b.state.card ?? 'on file'}. Billed monthly in {cur.toUpperCase()}
                  {b.state.status ? `, subscription ${b.state.status}` : ''}.
                  {lastPaid ? ` Last invoice ${money(lastPaid[1], cur)}, confirmed by a Stripe webhook.` : ''}
                </p>
                <div className="chips">
                  <button className="btn" disabled={!!busy || b.demo} onClick={() => act('portal', '/api/bill/portal')}>
                    {busy === 'portal' ? <Spin /> : null}
                    Manage in Stripe
                  </button>
                  {b.state.subscription_url && (
                    <a className="btn plain" href={b.state.subscription_url} target="_blank" rel="noreferrer">
                      Subscription <ExternalLink size={13} />
                    </a>
                  )}
                </div>
              </>
            ) : (
              <>
                <p className="muted" style={{ margin: '8px 0 20px' }}>
                  {b.live
                    ? 'Start the plan with Stripe Checkout. The first invoice comes at the end of the month.'
                    : 'Start the plan with Stripe Checkout. In a sandbox, pay with the test card 4242 4242 4242 4242.'}
                </p>
                {b.demo ? (
                  <DemoPay />
                ) : (
                  <button className="btn primary" disabled={!!busy} onClick={() => act('setup', '/api/bill/setup')}>
                    {busy === 'setup' ? <Spin /> : null}
                    Start with Stripe Checkout
                  </button>
                )}
              </>
            )}
          </div>
        </div>

        <Fold
          title="Month end"
          hint="Send the month to the Stripe meter, then close it. In a sandbox a test clock moves past the month end."
          open={!!b.state?.has_card && !paid.length && !b.demo}
        >
          <div className="card pad">
            <p className="muted" style={{ margin: '0 0 20px' }}>
              {b.state?.has_card ? '' : 'Start the plan first. '}
              Tax: {b.tax ? 'Stripe Tax adds it.' : 'not added, Stripe Tax is off on this account.'}
            </p>
            {b.state && !b.demo && (
              <div className="chips">
                <button className="btn" disabled={!!busy || !b.state.has_card} onClick={() => act('report', '/api/bill/report', (v) => {
                  const s = v.sent as { revenue_cents: number } | null
                  toast(s ? `Sent ${usd(s.revenue_cents)} of revenue to the meter` : 'This period was already sent')
                })}>
                  {busy === 'report' ? <Spin /> : null}
                  Send to the meter
                </button>
                {b.sandbox && b.state.test_clock && (
                  <button className="btn" disabled={!!busy || !b.state.has_card} onClick={() => act('close', '/api/bill/close-month', () => {
                  toast('Month closed. Waiting for Stripe to charge the card.')
                  watchPaid((b.state?.paid ?? []).length)
                })}>
                    {busy === 'close' ? <Spin /> : null}
                    Close the month
                  </button>
                )}
              </div>
            )}
          </div>
        </Fold>

        <Fold title="How the fee is counted" hint={`${t.pct}% of each dollar between the floor and the cap.`}>
        <div className="card pad">
          <div className="share-scale" aria-label={`Fee scale from ${usd(t.floor_cents, 0)} to ${usd(t.cap_cents, 0)}`}>
            <div className="share-track">
              <div className="share-fill" style={{ width: `${at * 100}%` }} />
              {r && <div className="share-dot" style={{ left: `${at * 100}%` }} title={usd(r.cents)} />}
            </div>
            <div className="share-ticks">
              <span>
                Up to {usd(t.floor_revenue_cents, 0)} revenue
                <b>{usd(t.floor_cents, 0)} flat</b>
              </span>
              <span className="r">
                {usd(t.cap_revenue_cents, 0)} and above
                <b>{usd(t.cap_cents, 0)} cap</b>
              </span>
            </div>
          </div>
          <p className="sub" style={{ margin: '16px 0 0' }}>
            Between the two, {t.pct}% of each dollar. Your own pricelab invoices are not counted as revenue.
          </p>
        </div>

        </Fold>

        <div className="section">
          <div className="section-h">
            <div>
              <h2>pricelab invoices</h2>
              <p>{b.billed_by === 'pricelab' ? 'Issued by pricelab from its own Stripe account.' : 'Issued from this sandbox, so you can see the whole loop.'}</p>
            </div>
            {b.state && (
              <a className="btn plain" href={b.state.meter_url} target="_blank" rel="noreferrer">
                Meter in Stripe <ExternalLink size={13} />
              </a>
            )}
          </div>
          {!b.invoices.length ? (
            <div className="card">
              <div className="empty" style={{ padding: '40px 28px' }}>
                <Receipt size={22} strokeWidth={1.5} className="faint" />
                <p>No invoices yet. The first one comes at the end of the month after a fee is sent to the meter.</p>
              </div>
            </div>
          ) : (
            <div className="card table-wrap">
              <table className="ledger">
                <thead>
                  <tr>
                    <th>Invoice</th>
                    <th className="hide-sm">Period</th>
                    <th>Status</th>
                    <th className="r">Amount</th>
                  </tr>
                </thead>
                <tbody>
                  {b.invoices.map((inv) => (
                    <tr key={inv.id}>
                      <td className="name">
                        {inv.url ? (
                          <a className="link" href={inv.url} target="_blank" rel="noreferrer">
                            {inv.number ?? inv.id}
                          </a>
                        ) : (
                          inv.number ?? inv.id
                        )}
                        <span className="meta">{(inv.lines ?? []).map((l) => l.description).filter(Boolean).join(', ')}</span>
                      </td>
                      <td className="muted hide-sm nowrap">
                        {day(inv.period_start)} to {day(inv.period_end)}
                      </td>
                      <td>
                        <span className={'tag ' + (inv.status === 'paid' ? 'gain' : inv.status === 'open' ? 'blue' : '')}>{inv.status}</span>
                      </td>
                      <td className="r num">{money(inv.total, inv.currency)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </div>
      </div>
    </>
  )
}

type Visit = { status: string; paid_at: number | null; invoice: string | null; amount: number; currency: string; via: string | null; events: number; invoice_url: string | null; has_webhook: boolean }
const VISIT = 'pricelab-demo-visit'

/** the demo's one writable step: start the plan in stripe checkout and pay with the test card.
 * each visit gets its own checkout, so one visitor paying never shows "Paid" to the next */
function DemoPay() {
  const params = new URLSearchParams(location.search)
  const [visit] = useState<string | null>(() => {
    const v = params.get('visit')
    if (v) {
      try { localStorage.setItem(VISIT, v) } catch { /* private mode */ }
      return v
    }
    try { return localStorage.getItem(VISIT) } catch { return null }
  })
  const [session] = useState(() => params.get('paid'))
  const [v, setV] = useState<Visit | null>(null)
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const [waited, setWaited] = useState(0)

  // poll while back from checkout and not paid yet: the webhook flips it, usually in 2 to 5 seconds
  useEffect(() => {
    if (!visit) return
    let stop = false
    let n = 0
    const tick = async () => {
      const q = session ? `?session=${encodeURIComponent(session)}` : ''
      const r = await api<Visit>(`/api/bill/demo/${visit}${q}`).catch(() => null)
      if (stop) return
      if (r) setV(r)
      n += 1
      setWaited(n)
      if (session && r && r.status !== 'paid' && n < 40) setTimeout(tick, 1000)
    }
    tick()
    return () => {
      stop = true
    }
  }, [visit, session])

  const start = async () => {
    setBusy(true)
    setErr(null)
    try {
      const r = await api<{ visit: string; url: string }>('/api/bill/demo', { method: 'POST' })
      try { localStorage.setItem(VISIT, r.visit) } catch { /* private mode */ }
      location.href = r.url
    } catch (e) {
      setErr((e as Error).message)
      setBusy(false)
    }
  }

  useEffect(() => {
    if (v?.status === 'paid') markSeen(PAID_SEEN)
  }, [v?.status])

  if (v?.status === 'paid')
    return (
      <div className="demo-paid" role="status">
        <p style={{ margin: 0, font: '600 17px/1.4 var(--display)' }}>
          <span className="tag gain">Paid</span> {money(v.amount, v.currency)} for the first month
        </p>
        <p className="muted" style={{ margin: '8px 0 12px' }}>
          {v.via === 'webhook'
            ? `Stripe sent the signed ${v.events > 1 ? `webhook (${v.events} events, counted once)` : 'webhook'}, and pricelab read the payment back before marking it paid.`
            : 'pricelab read the finished checkout back from Stripe. The webhook had not arrived yet.'}
        </p>
        <div className="chips">
          {v.invoice_url && (
            <a className="btn plain" href={v.invoice_url} target="_blank" rel="noreferrer">
              Invoice in Stripe <ExternalLink size={13} />
            </a>
          )}
          <button className="btn plain" onClick={() => { try { localStorage.removeItem(VISIT) } catch { /* */ } location.href = '/bill' }}>
            Pay again as someone new
          </button>
        </div>
      </div>
    )
  if (session && v && v.status !== 'paid')
    return (
      <div className="demo-wait" role="status" aria-live="polite">
        <Spin /> Waiting for Stripe to confirm the payment{waited > 6 ? '. Still waiting, checking with Stripe directly' : ''}.
      </div>
    )
  return (
    <div>
      {err && <p className="err-line" style={{ margin: '0 0 12px', color: 'var(--loss, #c0392b)' }}>{err}</p>}
      <button className="btn primary" disabled={busy} onClick={start}>
        {busy ? <Spin /> : null}
        Start the plan and pay $9 with a test card
      </button>
      <p className="sub" style={{ margin: '10px 0 0' }}>
        Test mode only. Card 4242 4242 4242 4242, any future date, any CVC; any billing address works. Only this step writes on the demo; the rest stays view only.
      </p>
    </div>
  )
}
