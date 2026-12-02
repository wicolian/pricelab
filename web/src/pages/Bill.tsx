import { useEffect, useState } from 'react'
import { ExternalLink, Receipt } from 'lucide-react'
import { api, type Bill as BillT, type BillMonth } from '../api'
import { useApp } from '../App'
import { day, DemoLock, Empty, ErrorBox, Skeleton, Spin, SubNav, usd, useLoad } from '../ui'

/** an amount in the invoice's own currency */
export const money = (cents: number, currency = 'usd') =>
  new Intl.NumberFormat('en-US', { style: 'currency', currency: currency.toUpperCase(), maximumFractionDigits: 2 }).format(cents / 100)

const monthName = (m: string) => {
  const [y, mo] = m.split('-').map(Number)
  return new Date(Date.UTC(y, mo - 1, 1)).toLocaleDateString('en-US', { month: 'long', year: 'numeric', timeZone: 'UTC' })
}

/** pricelab's own bill: what it recovered for you, the 5% fee, and the stripe invoices behind each number */
export default function Bill() {
  const { toast, state, connect, go } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<BillT>('/api/bill'), [state?.account?.id])
  const [busy, setBusy] = useState<string | null>(null)
  const [err, setErr] = useState<string | null>(null)

  // back from stripe checkout (setup mode): save the card and start the outcome subscription
  useEffect(() => {
    const sid = new URLSearchParams(location.search).get('setup')
    if (!sid) return
    setBusy('confirm')
    api<{ currency: string; card: string | null }>('/api/bill/confirm', { method: 'POST', body: { session_id: sid } })
      .then(async (r) => {
        history.replaceState(null, '', '/bill')
        toast(`Card saved${r.card ? ` (${r.card})` : ''}. You are billed in ${r.currency.toUpperCase()}.`)
        setData(await api<BillT>('/api/bill'))
      })
      .catch((e) => setErr(e.message))
      .finally(() => setBusy(null))
  }, [setData, toast])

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
  const months = b.months.slice().sort((x, y) => y.month.localeCompare(x.month))
  const latest: BillMonth | undefined = months[0]
  const real = b.moved.filter((m) => !m.simulated).length
  const twins = b.moved.length - real
  const recoveredAll = b.months.reduce((s, m) => s + m.recovered_cents, 0)
  const feeAll = b.months.reduce((s, m) => s + m.fee_cents, 0)
  const unreported = b.months.filter((m) => !m.reported && m.fee_cents > 0).length

  return (
    <>
      {nav}
      <div className="page enter">
        <p className="lead">You pay when pricelab earns you more.</p>
        <p className="lead-sub">
          {b.fee_pct}% of the extra revenue from customers you moved with pricelab, for {b.months_covered} months after each move. Measured from your real
          Stripe invoices: the new bill minus the old one, never below zero. At most {usd(b.cap_cents, 0)} a month. Margin checks and replays are free.
        </p>
        {err && (
          <div style={{ marginTop: 24 }}>
            <ErrorBox error={err} />
          </div>
        )}
        {busy === 'confirm' && (
          <div className="card pad" style={{ display: 'flex', gap: 12, alignItems: 'center', marginTop: 24 }}>
            <Spin /> Saving the card with Stripe
          </div>
        )}

        <div className="figures">
          <div className="card figure">
            <div className="label">Recovered so far</div>
            <div className="value">{usd(recoveredAll)}</div>
            <div className="note">
              {b.moved.length ? `${real} moved ${real === 1 ? 'customer' : 'customers'}${twins ? `, ${twins} test-clock ${twins === 1 ? 'twin' : 'twins'}` : ''}` : 'Nobody moved yet'}
            </div>
          </div>
          <div className="card figure">
            <div className="label">Fee so far</div>
            <div className="value">{usd(feeAll)}</div>
            <div className="note">{b.fee_pct}% of what was recovered</div>
          </div>
          <div className="card figure">
            <div className="label">This month</div>
            <div className="value">{latest ? usd(latest.fee_cents) : usd(0)}</div>
            <div className="note">{latest?.capped ? `Capped at ${usd(b.cap_cents, 0)}` : latest ? monthName(latest.month) : 'No paid invoices yet'}</div>
          </div>
          <div className="card figure">
            <div className="label">Next pricelab invoice</div>
            <div className={'value' + (b.next ? '' : ' faint')}>{b.next ? money(b.next.total, b.next.currency) : 'None'}</div>
            <div className="note">{b.next ? `Stripe preview, due ${day(b.next.period_end)}` : b.state?.has_card ? 'Nothing due yet' : 'After you add a card'}</div>
          </div>
        </div>

        <div className="grid-2" style={{ marginTop: 24 }}>
          <div className="card pad">
            <h3 style={{ margin: 0, font: '600 19px/1.3 var(--display)' }}>Payment</h3>
            {b.state?.has_card ? (
              <>
                <p className="muted" style={{ margin: '8px 0 20px' }}>
                  Card {b.state.card ?? 'on file'}. Billed monthly in {cur.toUpperCase()}
                  {b.state.status ? `, subscription ${b.state.status}` : ''}.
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
                    ? 'Your switch needs a card on file first. Nothing is charged until a moved customer pays more.'
                    : 'Add a card to see the outcome fee bill end to end. In a sandbox, use a Stripe test card.'}
                </p>
                {b.demo ? (
                  <DemoLock what="add a card and see your own bill" onConnect={connect} />
                ) : (
                  <button className="btn primary" disabled={!!busy} onClick={() => act('setup', '/api/bill/setup')}>
                    {busy === 'setup' ? <Spin /> : null}
                    Add a card
                  </button>
                )}
              </>
            )}
          </div>
          <div className="card pad">
            <h3 style={{ margin: 0, font: '600 19px/1.3 var(--display)' }}>Your currency</h3>
            <p className="muted" style={{ margin: '8px 0 12px' }}>
              The fee is set in US dollars. Stripe bills cards from India in INR and from the UK in GBP, at fixed prices pricelab sets:
            </p>
            <div className="sub" style={{ lineHeight: 1.9 }}>
              {b.local.map((l) => (
                <div key={l.currency}>
                  {l.label}: a {usd(5_000, 0)} fee is {money(Math.round(5_000 * l.per_usd), l.currency)} (1 USD = {l.per_usd} {l.label})
                </div>
              ))}
              <div>Tax: {b.tax ? 'Stripe Tax adds it on each invoice.' : 'not added yet. Stripe Tax is not active on this account.'}</div>
            </div>
          </div>
        </div>

        <div className="section">
          <div className="section-h">
            <div>
              <h2>Recovered revenue</h2>
              <p>Each number links to the Stripe invoices it comes from.</p>
            </div>
            {b.state && !b.demo && (
              <div className="chips">
                <button className="btn" disabled={!!busy || !unreported || !b.state.has_card} onClick={() => act('report', '/api/bill/report', (v) => toast(`Sent ${v.sent} ${v.sent === 1 ? 'month' : 'months'} to the meter`))}>
                  {busy === 'report' ? <Spin /> : null}
                  Send to the meter{unreported ? ` (${unreported})` : ''}
                </button>
                {b.sandbox && b.state.test_clock && (
                  <button className="btn" disabled={!!busy || !b.state.has_card} onClick={() => act('close', '/api/bill/close-month', () => toast('Test clock moved past the month end. Stripe made the invoice.'))}>
                    {busy === 'close' ? <Spin /> : null}
                    Close the month
                  </button>
                )}
              </div>
            )}
          </div>
          {!b.months.length ? (
            <Empty
              title={b.moved.length ? 'No new invoices yet' : 'Nothing to pay yet'}
              action={
                <button className="btn primary" onClick={() => go('/switch')}>
                  Go to the switch
                </button>
              }
            >
              {b.moved.length
                ? `${b.moved.length} moved ${b.moved.length === 1 ? 'customer is' : 'customers are'} on new prices. The fee starts when their first new invoice is paid.`
                : 'You pay only after a switch moves customers and their new invoices bring in more than their old ones.'}
            </Empty>
          ) : (
            months.map((m) => (
                <div className="card table-wrap" key={m.month} style={{ marginBottom: 20 }}>
                  <table className="ledger">
                    <thead>
                      <tr>
                        <th>{monthName(m.month)}</th>
                        <th className="r">Old bill</th>
                        <th className="r">New bill</th>
                        <th className="r">Recovered</th>
                      </tr>
                    </thead>
                    <tbody>
                      {m.lines.map((l) => (
                        <tr key={l.customer}>
                          <td className="name">
                            {l.name}
                            <span className="meta">{l.simulated ? 'Simulated on a test clock' : 'Moved by pricelab'}</span>
                          </td>
                          <td className="r num">{usd(l.baseline_cents)}</td>
                          <td className="r num">
                            {l.invoices.map((inv, i) => (
                              <a key={inv.id} className="link" href={inv.url} target="_blank" rel="noreferrer" title={inv.id}>
                                {i ? ', ' : ''}
                                {usd(inv.cents)}
                              </a>
                            ))}
                          </td>
                          <td className={'r num ' + (l.recovered_cents > 0 ? 'gain-t' : 'faint')}>{usd(l.recovered_cents)}</td>
                        </tr>
                      ))}
                    </tbody>
                    <tfoot>
                      <tr>
                        <td colSpan={3}>
                          Fee: {b.fee_pct}% of {usd(m.counted_cents)}
                          {m.capped ? ` (capped at ${usd(b.cap_cents, 0)})` : ''}. {m.reported ? 'Sent to the meter.' : 'Not sent yet.'}
                        </td>
                        <td className="r num" style={{ fontWeight: 600 }}>
                          {usd(m.fee_cents)}
                        </td>
                      </tr>
                    </tfoot>
                  </table>
                </div>
              ))
          )}
        </div>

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
                    <th>Period</th>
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
                      <td className="muted">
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
