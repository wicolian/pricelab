import { Check, MessageCircleQuestion, Sparkles } from 'lucide-react'
import { useEffect, useState } from 'react'
import { api, type PublicInvoice } from '../api'
import { KIND, longDay, money, span, Totals } from '../invoice-ui'
import { ago, Skeleton, Spin } from '../ui'

/** the page a customer opens from the link: their next invoice, every line explained, and a way to ask about a line */
export default function CustomerInvoice({ token }: { token: string }) {
  const [data, setData] = useState<PublicInvoice | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [asking, setAsking] = useState<string | null>(null)
  const [text, setText] = useState('')
  const [busy, setBusy] = useState(false)
  const [askErr, setAskErr] = useState<string | null>(null)

  const load = () =>
    api<PublicInvoice>(`/api/i/${token}`)
      .then((d) => {
        setData(d)
        setError(null)
      })
      .catch((e) => setError((e as Error).message))

  useEffect(() => {
    try {
      const t = localStorage.getItem('pricelab-theme')
      if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t
    } catch {
      /* no storage: follow the system */
    }
    load()
  }, [token]) // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (data) document.title = `Your next invoice from ${data.company}`
  }, [data])

  const send = async (lineKey: string) => {
    setBusy(true)
    setAskErr(null)
    try {
      await api(`/api/i/${token}/ask`, { method: 'POST', body: { line_key: lineKey, text } })
      setAsking(null)
      setText('')
      await load()
    } catch (e) {
      setAskErr((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  if (error)
    return (
      <main className="cinv">
        <div className="card pad cinv-gone">
          <h1>This invoice link does not work</h1>
          <p className="muted">It may be old, or the company may have made a new link. Ask them for the current one.</p>
          <p className="cinv-err">{error}</p>
        </div>
      </main>
    )
  if (!data)
    return (
      <main className="cinv" aria-busy="true">
        <p className="muted inv-loading">
          <Spin /> Loading your invoice
        </p>
        <Skeleton rows={5} />
      </main>
    )

  const d = data
  return (
    <main className="cinv enter">
      <header className="cinv-head">
        <p className="cinv-from">{d.company}</p>
        <h1>Your next invoice</h1>
        <p className="cinv-total">{money(d.total, d.currency)}</p>
        <p className="muted">
          {d.name}, {d.plan}. It is charged on {longDay(d.bills_at)}. Something looks wrong? Ask about the line before then.
        </p>
      </header>

      <section className="card inv-card" aria-label="Invoice lines">
        <ul className="inv-lines">
          {d.lines.map((l, idx) => {
            const open = asking === l.key
            return (
              <li key={l.key} className={l.amount < 0 ? 'credit' : ''}>
                <div className="inv-line-top">
                  <span className="inv-desc">
                    {l.description}
                    <span className="tag">{KIND[l.kind] ?? l.kind}</span>
                  </span>
                  <span className="inv-amt-v">{money(l.amount, d.currency)}</span>
                </div>
                <p className="inv-explain">
                  <Sparkles size={12} strokeWidth={1.8} aria-hidden />
                  {l.explain}
                </p>
                {span(l) && <p className="inv-span">{span(l)}</p>}
                {l.amount > 0 &&
                  (open ? (
                    <div className="cinv-ask">
                      <label htmlFor={`q-${idx}`} className="sr">
                        Your question about {l.description}
                      </label>
                      <textarea
                        id={`q-${idx}`}
                        autoFocus
                        rows={3}
                        maxLength={500}
                        value={text}
                        onChange={(e) => setText(e.target.value)}
                        placeholder="For example: we had 3 fewer seats this month"
                      />
                      <div className="cinv-ask-row">
                        <span className="muted">{text.length}/500</span>
                        <button className="btn plain" onClick={() => { setAsking(null); setAskErr(null) }}>
                          Cancel
                        </button>
                        <button className="btn primary" onClick={() => send(l.key)} disabled={busy || text.trim().length < 3}>
                          {busy ? <Spin /> : null}
                          Send question
                        </button>
                      </div>
                      {askErr && <p className="inv-err">{askErr}</p>}
                    </div>
                  ) : (
                    <button className="btn plain cinv-ask-btn" onClick={() => { setAsking(l.key); setText('') }}>
                      <MessageCircleQuestion size={14} strokeWidth={1.7} aria-hidden />
                      Ask about this line
                    </button>
                  ))}
              </li>
            )
          })}
        </ul>
        <Totals {...d} />
        <p className="inv-source">Amounts come from Stripe. Line notes: {d.explain_source.charAt(0).toLowerCase() + d.explain_source.slice(1)}.</p>
      </section>

      {d.questions.length > 0 && (
        <section className="card pad cinv-qs" aria-label="Your questions" aria-live="polite">
          <h2>Your questions</h2>
          <ul className="inv-q-list">
            {d.questions.map((q, i) => (
              <li key={i} className={q.status}>
                <div className="inv-q-top">
                  <span className="inv-q-line">{q.line}</span>
                  <span className="muted">{ago(q.at)}</span>
                </div>
                <p className="inv-q-text">{q.text}</p>
                {q.status === 'credited' ? (
                  <p className="inv-q-done">
                    <Check size={13} strokeWidth={2.2} aria-hidden /> {q.reply}
                  </p>
                ) : (
                  <p className="muted cinv-wait">Sent to {d.company}. The answer shows here.</p>
                )}
              </li>
            ))}
          </ul>
        </section>
      )}
      <footer className="cinv-foot muted">Invoice preview by pricelab, with Stripe</footer>
    </main>
  )
}
