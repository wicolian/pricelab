import { Check, Copy, ExternalLink, MessageCircleQuestion, Search, Sparkles } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { api, type InvCustomer, type InvPreview, type InvQuestion } from '../api'
import { useApp } from '../App'
import { KIND, longDay, money, span, Totals } from '../invoice-ui'
import { ago, DemoLock, Empty, ErrorBox, Skeleton, Spin, SubNav, useLoad } from '../ui'

function CreditForm({ q, preview, onDone }: { q?: InvQuestion; preview: InvPreview; onDone: (p: InvPreview) => void }) {
  const { state, connect, toast } = useApp()
  const [amount, setAmount] = useState('')
  const [reason, setReason] = useState('')
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  if (state?.demo) return <DemoLock what="issue a credit" onConnect={connect} />
  const cents = Math.round(parseFloat(amount || '0') * 100)
  const send = async () => {
    setErr(null)
    setBusy(true)
    try {
      const p = await api<InvPreview>(`/api/invoices/${preview.customer}/credit`, { method: 'POST', body: { amount_cents: cents, reason, question: q?.id } })
      onDone(p)
      toast(`${money(cents, preview.currency)} credited. It is on the next invoice now`)
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(false)
    }
  }
  return (
    <div className="inv-credit">
      <label className="inv-amt">
        <span className="sr">Credit amount</span>
        <span className="cur" aria-hidden>
          {money(0, preview.currency).replace(/[\d.,\s]/g, '')}
        </span>
        <input type="number" min="0" step="0.01" inputMode="decimal" value={amount} onChange={(e) => setAmount(e.target.value)} placeholder="0" />
      </label>
      <input className="inv-reason" type="text" aria-label="Reason, shown on the invoice" value={reason} onChange={(e) => setReason(e.target.value)} placeholder="Reason, shown on the invoice" maxLength={120} />
      <button className="btn primary" onClick={send} disabled={busy || cents <= 0 || reason.trim().length < 3}>
        {busy ? <Spin /> : null}
        {cents > 0 ? `Credit ${money(cents, preview.currency)}` : 'Credit'}
      </button>
      {err && <p className="inv-err">{err}</p>}
    </div>
  )
}

function Detail({ id, onChange }: { id: string; onChange: () => void }) {
  const { toast } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<InvPreview>(`/api/invoices/${id}`), [id])
  const [copied, setCopied] = useState(false)
  useEffect(() => {
    if (!copied) return
    const t = setTimeout(() => setCopied(false), 1600)
    return () => clearTimeout(t)
  }, [copied])

  if (loading)
    return (
      <div className="card pad" aria-busy="true">
        <p className="muted inv-loading">
          <Spin /> Asking Stripe for the next invoice and explaining each line
        </p>
        <Skeleton rows={4} />
      </div>
    )
  if (error || !data) return <ErrorBox error={error ?? 'No invoice'} retry={reload} />
  const p = data
  const changed = (n: InvPreview) => {
    setData(n)
    onChange()
  }
  const open = p.questions.filter((q) => q.status === 'open')

  const link = async (openIt: boolean) => {
    try {
      const r = await api<{ url: string; token: string }>(`/api/invoices/${p.customer}/link`, { method: 'POST' })
      setData({ ...p, link: r.token })
      if (openIt) window.open(`/i/${r.token}`, '_blank', 'noopener')
      else {
        await navigator.clipboard?.writeText(r.url)
        setCopied(true)
        toast('Customer link copied')
      }
    } catch (e) {
      toast((e as Error).message)
    }
  }

  return (
    <div className="inv-detail">
      <div className="inv-head">
        <div>
          <h2>{p.name}</h2>
          <p className="muted">
            {p.plan}. Stripe makes this invoice final on {longDay(p.bills_at)}: until then, a credit changes it.
          </p>
        </div>
        <div className="inv-head-actions">
          <button className="btn" onClick={() => link(false)}>
            {copied ? <Check size={14} strokeWidth={2} /> : <Copy size={14} strokeWidth={1.7} />}
            {copied ? 'Copied' : 'Copy customer link'}
          </button>
          <button className="btn" onClick={() => link(true)} aria-label="Open the customer's page">
            <ExternalLink size={14} strokeWidth={1.7} />
            <span className="hide-sm">Customer view</span>
          </button>
        </div>
      </div>

      <section className="card inv-card" aria-label="Next invoice">
        <div className="inv-card-h">
          <span>Next invoice</span>
          <span className="muted">Charged on {longDay(p.bills_at)}</span>
        </div>
        <ul className="inv-lines">
          {p.lines.map((l) => {
            const qs = p.questions.filter((q) => q.line_key === l.key || q.line === l.description)
            return (
              <li key={l.key} className={l.amount < 0 ? 'credit' : ''}>
                <div className="inv-line-top">
                  <span className="inv-desc">
                    {l.description}
                    <span className="tag">{KIND[l.kind] ?? l.kind}</span>
                  </span>
                  <span className="inv-amt-v">{money(l.amount, p.currency)}</span>
                </div>
                <p className="inv-explain">
                  <Sparkles size={12} strokeWidth={1.8} aria-hidden />
                  {l.explain}
                </p>
                {span(l) && <p className="inv-span">{span(l)}</p>}
                {qs.length > 0 && (
                  <p className={'inv-asked' + (qs.some((q) => q.status === 'open') ? ' open' : '')}>
                    <MessageCircleQuestion size={13} strokeWidth={1.8} aria-hidden />
                    {(() => {
                      const o = qs.filter((q) => q.status === 'open').length
                      return o ? `${o} open question${o === 1 ? '' : 's'} on this line` : `${qs.length} question${qs.length === 1 ? '' : 's'} on this line, answered`
                    })()}
                  </p>
                )}
              </li>
            )
          })}
        </ul>
        <Totals {...p} />
        <p className="inv-source">Amounts from Stripe's invoice preview. Line notes: {p.explain_source.charAt(0).toLowerCase() + p.explain_source.slice(1)}.</p>
      </section>

      <section className="card pad inv-qs" aria-label="Questions from the customer">
        <h3>
          Questions from {p.name}
          {open.length > 0 && <span className="tag warn">{open.length} open</span>}
        </h3>
        {p.questions.length === 0 ? (
          <p className="muted">
            No questions yet. Send the customer link: they see this invoice with every line explained, and can ask about any line before{' '}
            {longDay(p.bills_at)}.
          </p>
        ) : (
          <ul className="inv-q-list">
            {p.questions.map((q) => (
              <li key={q.id} className={q.status}>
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
                  <CreditForm q={q} preview={p} onDone={changed} />
                )}
              </li>
            ))}
          </ul>
        )}
        <details className="inv-more">
          <summary>Add a credit without a question</summary>
          <CreditForm preview={p} onDone={changed} />
        </details>
      </section>
    </div>
  )
}

export default function Invoices() {
  const { state, go } = useApp()
  const listFn = () => api<{ customers: InvCustomer[]; open_questions: number }>('/api/invoices')
  const { data, setData, error, loading, reload } = useLoad(listFn, [state?.account?.id, state?.synced_at])
  // after a credit: refresh the counts quietly, without the skeleton
  const quiet = () => listFn().then(setData).catch(() => {})
  const [pick, setPick] = useState<string | null>(() => new URLSearchParams(location.search).get('customer'))
  const [q, setQ] = useState('')
  const list = useMemo(() => {
    const all = [...(data?.customers ?? [])].sort((a, b) => b.open_questions - a.open_questions || b.mrr_cents - a.mrr_cents)
    const t = q.trim().toLowerCase()
    return t ? all.filter((c) => c.name.toLowerCase().includes(t) || c.plan.toLowerCase().includes(t)) : all
  }, [data, q])
  const current = pick ?? list[0]?.id ?? null
  // keep the open customer in view in the list (a link can open one far down), without moving the page
  useEffect(() => {
    const box = document.querySelector<HTMLElement>('.inv-list')
    const on = box?.querySelector<HTMLElement>('button.on')
    if (box && on && (on.offsetTop < box.scrollTop || on.offsetTop + on.offsetHeight > box.scrollTop + box.clientHeight))
      box.scrollTop = on.offsetTop - box.clientHeight / 2
  }, [current, loading])

  const nav = <SubNav title="Invoices">{data && data.open_questions > 0 && <span className="tag warn">{data.open_questions} open {data.open_questions === 1 ? 'question' : 'questions'}</span>}</SubNav>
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
          {/check margin/i.test(error) ? (
            <Empty title="No customers yet" action={<button className="btn primary big" onClick={() => go('/')}>Check margin</button>}>
              Invoices come from your Stripe subscriptions. Check margin first, so pricelab knows who your customers are.
            </Empty>
          ) : (
            <ErrorBox error={error} retry={reload} />
          )}
        </div>
      </>
    )
  return (
    <>
      {nav}
      <div className="page enter inv-page">
        <aside className="card inv-list" aria-label="Customers">
          <label className="inv-search">
            <Search size={14} strokeWidth={1.7} aria-hidden />
            <span className="sr">Find a customer</span>
            <input type="text" value={q} onChange={(e) => setQ(e.target.value)} placeholder="Find a customer" />
          </label>
          {list.length === 0 ? (
            <p className="muted inv-none">No customer matches "{q}".</p>
          ) : (
            <ul>
              {list.map((c) => (
                <li key={c.id}>
                  <button className={c.id === current ? 'on' : ''} aria-current={c.id === current ? 'true' : undefined} onClick={() => setPick(c.id)}>
                    <span className="n">{c.name}</span>
                    <span className="p">
                      {c.plan}, {money(c.mrr_cents, c.currency)}
                    </span>
                    {c.open_questions > 0 && <span className="q" aria-label={`${c.open_questions} open questions`}>{c.open_questions}</span>}
                  </button>
                </li>
              ))}
            </ul>
          )}
        </aside>
        {current ? <Detail key={current} id={current} onChange={quiet} /> : <Empty title="No subscriptions">No customer has an active subscription, so there is no next invoice to show.</Empty>}
      </div>
    </>
  )
}
