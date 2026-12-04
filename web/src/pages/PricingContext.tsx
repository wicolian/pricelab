// the business context on the pricing screen: the pricing page the founder gives,
// and up to 3 competitors. pages are read on the server; the plans appear as the
// model reads them, and the founder can correct any of it.
import { useRef, useState } from 'react'
import { Check, ExternalLink, Pencil, Plus, X } from 'lucide-react'
import { api, type ContextResponse, type PageInfo, type PagePlan, type PricingContext } from '../api'
import { aborted, revealAll, streamPost, Thinking, useReplay, webHref } from '../ai'
import { ago, DemoLock, ErrorBox, Skeleton, useLoad } from '../ui'

const money = (x: number) => (x >= 100 ? `$${Math.round(x).toLocaleString('en-US')}` : `$${+x.toFixed(2)}`)
const per = (p: PagePlan) => (p.unit && p.unit !== 'account' ? ` per ${p.unit}` : '')
const period = (p: PagePlan) => ({ month: ' a month', year: ' a year', one_time: ' once' })[p.period] ?? ''
const printed = (p: PagePlan) => (p.price == null ? 'Contact sales' : `${money(p.price)}${per(p)}${period(p)}`)
/** the comparable number: a month of one unit */
const monthly = (p: PagePlan) => (p.price == null ? null : p.period === 'year' ? p.price / 12 : p.period === 'month' ? p.price : null)
const host = (u: string) => {
  try {
    return new URL(u).host
  } catch {
    return u
  }
}

type Job = { id: string; label: string; info?: PageInfo; error?: string; done?: boolean }

function Plans({ page, edit, onChange, reveal = 1 }: { page: PageInfo; edit: boolean; onChange: (p: PagePlan[]) => void; reveal?: number }) {
  const set = (i: number, patch: Partial<PagePlan>) => onChange(page.plans.map((p, k) => (k === i ? { ...p, ...patch } : p)))
  const rows = page.plans.slice(0, Math.max(reveal >= 1 ? page.plans.length : Math.ceil(page.plans.length * reveal), 0))
  return (
    <div className="table-wrap ctx-plans">
      <table className="ledger">
        <thead>
          <tr>
            <th>Plan</th>
            <th>Price</th>
            <th>Includes</th>
            <th>Limits and overage</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((p, i) => (
            <tr key={i} className="appear">
              <td className="name">
                {edit ? <input className="cell-in" value={p.name} aria-label="Plan name" onChange={(e) => set(i, { name: e.target.value })} /> : p.name}
              </td>
              <td data-label="Price">
                {edit ? (
                  <div className="cell-row">
                    <input
                      className="cell-in num"
                      inputMode="decimal"
                      value={p.price ?? ''}
                      placeholder="Contact sales"
                      aria-label={`${p.name} price`}
                      onChange={(e) => {
                        const v = e.target.value.replace(/[^0-9.]/g, '')
                        set(i, { price: v === '' ? null : +v })
                      }}
                    />
                    <select className="cell-in" value={p.period} aria-label={`${p.name} billing period`} onChange={(e) => set(i, { period: e.target.value })}>
                      <option value="month">a month</option>
                      <option value="year">a year</option>
                      <option value="one_time">once</option>
                      <option value="custom">custom</option>
                    </select>
                    <input className="cell-in" value={p.unit} aria-label={`${p.name} unit`} placeholder="account" onChange={(e) => set(i, { unit: e.target.value })} />
                  </div>
                ) : (
                  <span className="num">
                    {printed(p)}
                    {!p.verified && (
                      <span className="tag warn" title="This price is not in the page text. Check it, or edit it.">
                        Check this
                      </span>
                    )}
                  </span>
                )}
              </td>
              <td className="muted" data-label="Includes">
                {edit ? (
                  <input className="cell-in" value={p.included.join('; ')} aria-label={`${p.name} includes`} onChange={(e) => set(i, { included: e.target.value.split(';').map((s) => s.trim()).filter(Boolean) })} />
                ) : (
                  p.included.join('; ') || 'Not listed'
                )}
              </td>
              <td className="muted" data-label="Limits and overage">
                {edit ? (
                  <input className="cell-in" value={[...p.limits, p.overage].filter(Boolean).join('; ')} aria-label={`${p.name} limits`} onChange={(e) => set(i, { limits: e.target.value.split(';').map((s) => s.trim()).filter(Boolean), overage: '' })} />
                ) : (
                  [...p.limits, p.overage].filter(Boolean).join('; ') || 'None listed'
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function PageHead({ page, you }: { page: PageInfo; you?: boolean }) {
  return (
    <div className="ctx-head">
      <div>
        <div className="ctx-name">
          <b>{page.name || host(page.url)}</b>
          {you && <span className="tag blue">Your page</span>}
          {page.fictional && <span className="tag">Fictional</span>}
          {page.edited && <span className="tag">Corrected by you</span>}
        </div>
        <a className="sub ctx-url" href={webHref(page.url)} target="_blank" rel="noreferrer">
          {host(page.url)}
          {new URL(page.url, location.href).pathname}
          <ExternalLink size={12} strokeWidth={1.8} aria-hidden />
        </a>
      </div>
      <span className="sub">
        Read {ago(page.read_at)} by {page.source}
      </span>
    </div>
  )
}

/** the comparable price of every plan on every page, a month of one unit */
function Benchmark({ ctx }: { ctx: PricingContext }) {
  const pages = [ctx.page, ...ctx.competitors].filter(Boolean) as PageInfo[]
  return (
    <div className="card table-wrap">
      <table className="ledger bench">
        <thead>
          <tr>
            <th>Company</th>
            <th>Plan</th>
            <th>As printed</th>
            <th className="r">A month of one {'unit'}</th>
            <th>One unit is</th>
          </tr>
        </thead>
        <tbody>
          {pages.flatMap((pg) =>
            pg.plans.map((p, i) => {
              const m = monthly(p)
              return (
                <tr key={pg.id + i} className={pg.id === 'page' ? 'you' : ''}>
                  <td className="name">
                    {i === 0 ? (
                      <>
                        {pg.name}
                        {pg.id === 'page' ? <span className="meta">You</span> : pg.fictional ? <span className="meta">Fictional</span> : null}
                      </>
                    ) : null}
                  </td>
                  <td>{p.name}</td>
                  <td className="muted">{printed(p)}</td>
                  <td className="r num">
                    {m == null ? 'Not comparable' : money(m)}
                    {m != null && <span className="per">{p.unit && p.unit !== 'account' ? `a ${p.unit}` : 'the account'}</span>}
                  </td>
                  <td className="muted">{p.unit && p.unit !== 'account' ? `a ${p.unit}` : 'the whole account'}</td>
                </tr>
              )
            }),
          )}
        </tbody>
      </table>
    </div>
  )
}

function UrlForm({ initial, busy, onRead, onCancel }: { initial: { page_url: string; competitors: string[] }; busy: boolean; onRead: (page: string, comps: string[]) => void; onCancel?: () => void }) {
  const [page, setPage] = useState(initial.page_url)
  const [comps, setComps] = useState<string[]>(initial.competitors.length ? initial.competitors : [])
  return (
    <form
      className="ctx-form"
      onSubmit={(e) => {
        e.preventDefault()
        onRead(page, comps)
      }}
    >
      <label className="field">
        <span>Your pricing page</span>
        <input type="text" inputMode="url" autoComplete="url" placeholder="yourapp.com/pricing" value={page} onChange={(e) => setPage(e.target.value)} disabled={busy} />
      </label>
      <div className="field">
        <span>Competitors, optional</span>
        {comps.map((c, i) => (
          <div className="ctx-comp" key={i}>
            <input type="text" inputMode="url" placeholder="competitor.com/pricing" aria-label={`Competitor ${i + 1}`} value={c} onChange={(e) => setComps(comps.map((x, k) => (k === i ? e.target.value : x)))} disabled={busy} />
            <button type="button" className="btn plain" aria-label={`Remove competitor ${i + 1}`} onClick={() => setComps(comps.filter((_, k) => k !== i))} disabled={busy}>
              <X size={15} strokeWidth={1.8} />
            </button>
          </div>
        ))}
        {comps.length < 3 && (
          <button type="button" className="btn plain add" onClick={() => setComps([...comps, ''])} disabled={busy}>
            <Plus size={15} strokeWidth={1.8} /> Add a competitor
          </button>
        )}
      </div>
      <div className="ctx-actions">
        <button className="btn primary" type="submit" disabled={busy || (!page.trim() && !comps.some((c) => c.trim()))}>
          Read pages
        </button>
        {onCancel && (
          <button type="button" className="btn plain" onClick={onCancel} disabled={busy}>
            Cancel
          </button>
        )}
        <span className="sub">pricelab reads public https pages only, never sites on a private network.</span>
      </div>
    </form>
  )
}

export default function PricingContextPanel({ demo, onConnect, onChanged, bare }: { demo: boolean; onConnect: () => void; onChanged: () => void; bare?: boolean }) {
  const { data, setData, error, loading, reload } = useLoad(() => api<ContextResponse>('/api/context'), [])
  const [mode, setMode] = useState<'view' | 'form' | 'edit'>('view')
  const [jobs, setJobs] = useState<Job[] | null>(null)
  const [runErr, setRunErr] = useState<string | null>(null)
  const [draft, setDraft] = useState<PricingContext | null>(null)
  const [saving, setSaving] = useState(false)
  const [asked, setAsked] = useState<{ page_url: string; competitors: string[] } | null>(null)
  const ctrl = useRef<AbortController | null>(null)
  const ctx = data?.context && (data.context.page || data.context.competitors.length) ? data.context : null
  // the demo replays its stored reading: the plans appear like a live read
  const reveal = useReplay(demo && !!ctx, 1200)

  const read = async (page_url: string, competitors: string[]) => {
    const comps = competitors.map((c) => c.trim()).filter(Boolean)
    setRunErr(null)
    setAsked({ page_url, competitors: comps })
    setJobs([...(page_url.trim() ? [{ id: 'page', label: `Reading ${page_url.trim()}` }] : []), ...comps.map((c, i) => ({ id: `c${i + 1}`, label: `Reading ${c}` }))])
    ctrl.current = new AbortController()
    let finished = false
    try {
      await streamPost(
        '/api/context/read',
        { page_url, competitors: comps },
        (ev, d) => {
          if (ev === 'stage') setJobs((js) => js?.map((j) => (j.id === d.id ? { ...j, label: d.label } : j)) ?? js)
          if (ev === 'partial') setJobs((js) => js?.map((j) => (j.id === d.id ? { ...j, info: d.info } : j)) ?? js)
          if (ev === 'page') setJobs((js) => js?.map((j) => (j.id === d.id ? { ...j, info: d.info, done: true } : j)) ?? js)
          if (ev === 'page_error') setJobs((js) => js?.map((j) => (j.id === d.id ? { ...j, error: d.message, done: true } : j)) ?? js)
          if (ev === 'error') setRunErr(d.message)
          if (ev === 'done') {
            finished = true
            setData({ context: d.context, suggested: data?.suggested ?? null })
            if (!d.failed?.length) {
              setJobs(null)
              setMode('view')
            }
            onChanged()
          }
        },
        ctrl.current.signal,
      )
      if (!finished) setRunErr((e) => e ?? 'The connection closed before the pages were read. What arrived is kept below.')
    } catch (e) {
      if (aborted(e)) setRunErr('Stopped. Nothing was saved.')
      else setRunErr((e as Error).message)
    }
  }

  const save = async () => {
    if (!draft) return
    setSaving(true)
    try {
      const c = await api<PricingContext>('/api/context', { method: 'PUT', body: draft })
      setData({ context: c, suggested: data?.suggested ?? null })
      setMode('view')
      onChanged()
    } catch (e) {
      setRunErr((e as Error).message)
    } finally {
      setSaving(false)
    }
  }

  const busy = !!jobs && jobs.some((j) => !j.done) && !runErr
  const initial = {
    page_url: ctx?.page?.url ?? data?.suggested?.page_url ?? '',
    competitors: ctx ? ctx.competitors.map((c) => c.url) : (data?.suggested?.competitors ?? []),
  }

  let body
  if (loading) body = <Skeleton rows={3} />
  else if (error) body = <ErrorBox error={error} retry={reload} />
  else if (jobs)
    body = (
      <div className="card pad ctx-card">
        <UrlForm initial={asked ?? initial} busy={busy} onRead={read} />
        <div className="ctx-jobs">
          {jobs.map((j) => (
            <div key={j.id} className="ctx-job">
              {j.error ? (
                <div className="err" role="alert">
                  <div style={{ flex: 1 }}>
                    <b>{j.id === 'page' ? 'Your page' : 'A competitor'} could not be read.</b> {j.error}
                  </div>
                </div>
              ) : j.info ? (
                <>
                  {j.info.url && <PageHead page={{ ...j.info, read_at: j.info.read_at || Date.now() / 1000 }} you={j.id === 'page'} />}
                  <Plans page={j.info} edit={false} onChange={() => {}} />
                  {!j.done && <Thinking label={j.label} />}
                </>
              ) : (
                <Thinking label={j.label} />
              )}
            </div>
          ))}
        </div>
        {runErr && <ErrorBox error={runErr} retry={() => read((asked ?? initial).page_url, (asked ?? initial).competitors)} />}
        {busy && (
          <div className="ai-foot">
            <button className="btn plain small" onClick={() => ctrl.current?.abort()}>
              Stop
            </button>
          </div>
        )}
        {!busy && jobs.some((j) => j.error) && (
          <div className="ai-foot">
            <button className="btn" onClick={() => { setJobs(null); setMode('view') }}>
              Done
            </button>
          </div>
        )}
      </div>
    )
  else if (!ctx || mode === 'form')
    body = demo ? (
      <div className="card pad">
        <DemoLock what="read your own pricing page" onConnect={onConnect} />
      </div>
    ) : (
      <div className="card pad ctx-card">
        {!ctx && (
          <p className="ctx-why">
            Give pricelab your public pricing page, and the three models are explained against what it promises. Add a competitor or two to see where each new price sits.
          </p>
        )}
        <UrlForm initial={initial} busy={false} onRead={read} onCancel={ctx ? () => setMode('view') : undefined} />
      </div>
    )
  else {
    const view = mode === 'edit' && draft ? draft : ctx
    const pages = [view.page, ...view.competitors].filter(Boolean) as PageInfo[]
    const [pos] = revealAll([view.page?.positioning ?? ''], reveal)
    body = (
      <>
        {runErr && <ErrorBox error={runErr} />}
        <div className="card pad ctx-card">
          {view.page && (
            <div className="ctx-page">
              <PageHead page={view.page} you />
              {view.page.positioning && (
                <blockquote className="ctx-quote">
                  {mode === 'edit' ? (
                    <input className="cell-in wide" value={view.page.positioning} aria-label="What the page promises" onChange={(e) => setDraft({ ...view, page: { ...view.page!, positioning: e.target.value } })} />
                  ) : (
                    <>&ldquo;{pos}&rdquo;</>
                  )}
                  {view.page.target_customer && <span className="sub"> For {view.page.target_customer.replace(/^for /i, '')}</span>}
                </blockquote>
              )}
              <Plans page={view.page} edit={mode === 'edit'} reveal={reveal} onChange={(plans) => setDraft({ ...view, page: { ...view.page!, plans } })} />
            </div>
          )}
          {mode === 'edit' &&
            view.competitors.map((c, k) => (
              <div className="ctx-page" key={c.id}>
                <PageHead page={c} />
                <Plans page={c} edit onChange={(plans) => setDraft({ ...view, competitors: view.competitors.map((x, j) => (j === k ? { ...x, plans } : x)) })} />
              </div>
            ))}
          <div className="ctx-actions">
            {demo ? (
              <DemoLock what="read your own pricing page" onConnect={onConnect} />
            ) : mode === 'edit' ? (
              <>
                <button className="btn primary" onClick={save} disabled={saving}>
                  <Check size={15} strokeWidth={1.8} /> {saving ? 'Saving' : 'Save corrections'}
                </button>
                <button className="btn plain" onClick={() => setMode('view')} disabled={saving}>
                  Cancel
                </button>
              </>
            ) : (
              <>
                <button className="btn" onClick={() => { setDraft(structuredClone(ctx)); setMode('edit') }}>
                  <Pencil size={14} strokeWidth={1.8} /> Correct what was read
                </button>
                <button className="btn plain" onClick={() => setMode('form')}>
                  Change pages
                </button>
              </>
            )}
          </div>
        </div>
        {pages.length > 1 && mode !== 'edit' && (
          <div className="section ctx-bench">
            <div className="section-h">
              <div>
                <h2>Against the competitors</h2>
                <p>Every plan as a month of one unit, so a per student price and a flat school price sit side by side.</p>
              </div>
            </div>
            <Benchmark ctx={view} />
          </div>
        )}
      </>
    )
  }

  if (bare) return <div className="ctx">{body}</div>
  return (
    <div className="section ctx">
      <div className="section-h">
        <div>
          <h2>Business context</h2>
          <p>What your pricing page promises, read from the page itself. The models below are explained against it.</p>
        </div>
      </div>
      {body}
    </div>
  )
}
