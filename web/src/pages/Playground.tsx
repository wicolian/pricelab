import { Bot, Download, Play, RotateCcw, Upload } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import type { Database } from 'sql.js'
import type { EditorView } from '@codemirror/view'
import { api, type Analysis, type Proposals } from '../api'
import { useApp } from '../App'
import { Count, ErrorBox, n, pct, Skeleton, SubNav, usd, usdK } from '../ui'
import { AGENT_PROMPT, BUSINESSES, fromCsv, toCsv, type Tables } from '../playground/data'
import Code from '../Code'

type Engine = typeof import('../playground/engine')
type Checked = { analysis: Analysis; proposals: Proposals }
type Ran = { columns: string[]; rows: unknown[][]; changed: number; statements: number }

const SCHEMA = {
  customers: ['id', 'name', 'plan', 'seats'],
  bills: ['customer', 'month', 'billed_usd', 'paid_usd'],
  usage: ['customer', 'month', 'meter', 'units', 'ai_cost_usd'],
}

function readPick(): string {
  try {
    return localStorage.getItem('pricelab-playground') ?? 'live'
  } catch {
    return 'live'
  }
}

/** a margin for people: a free plan has no margin to speak of, it only costs */
const marginText = (billed: number, cost: number, p: number) => (billed === 0 ? (cost > 0 ? 'Free, costs money' : 'Free') : pct(p))

export default function Playground() {
  const { state, toast } = useApp()
  const [pick, setPick] = useState(readPick)
  const business = BUSINESSES.find((b) => b.id === pick) ?? BUSINESSES[0]
  const [base, setBase] = useState<Tables | null>(null)
  const [loadErr, setLoadErr] = useState<string | null>(null)
  const [sql, setSql] = useState(business.sql)
  const [ran, setRan] = useState<Ran | null>(null)
  const [runErr, setRunErr] = useState<string | null>(null)
  const [checked, setChecked] = useState<Checked | null>(null)
  const [checking, setChecking] = useState(false)
  const engine = useRef<Engine | null>(null)
  const db = useRef<Database | null>(null)
  const view = useRef<EditorView | null>(null)
  const host = useRef<HTMLDivElement>(null)
  const file = useRef<HTMLInputElement>(null)
  const runRef = useRef<() => void>(() => {})

  // the data for the chosen business: live from the workspace, or made here
  useEffect(() => {
    let off = false
    setBase(null)
    setLoadErr(null)
    setRan(null)
    setChecked(null)
    try {
      localStorage.setItem('pricelab-playground', pick)
    } catch {
      /* private mode */
    }
    const load = async () => {
      if (pick === 'csv') return null
      const b = BUSINESSES.find((x) => x.id === pick) ?? BUSINESSES[0]
      if (b.make) return b.make()
      return api<Tables>('/api/playground/data')
    }
    load()
      .then((t) => !off && t && setBase(t))
      .catch((e) => !off && setLoadErr((e as Error).message))
    return () => {
      off = true
    }
  }, [pick, state?.account?.id, state?.synced_at])

  const check = useCallback(async () => {
    if (!db.current || !engine.current) return
    setChecking(true)
    try {
      const t = engine.current.readTables(db.current, base?.meters)
      setChecked(await api<Checked>('/api/playground/check', { method: 'POST', body: t }))
      setRunErr(null)
    } catch (e) {
      setRunErr((e as Error).message)
    } finally {
      setChecking(false)
    }
  }, [base])

  // load the tables into SQLite in the browser, then check margin once
  useEffect(() => {
    if (!base) return
    let off = false
    ;(async () => {
      engine.current ??= await import('../playground/engine')
      if (off) return
      db.current?.close()
      db.current = await engine.current.openDb(base)
      if (!off) await check()
    })().catch((e) => !off && setLoadErr((e as Error).message))
    return () => {
      off = true
    }
  }, [base, check])

  const run = useCallback(async () => {
    if (!db.current || !engine.current) return
    try {
      const r = engine.current.runSql(db.current, view.current?.state.doc.toString() ?? sql)
      setRan(r)
      setRunErr(null)
      if (r.changed > 0) await check()
    } catch (e) {
      setRunErr((e as Error).message)
    }
  }, [check, sql])
  runRef.current = run

  // the editor mounts once; the business's first query replaces its text
  useEffect(() => {
    let alive = true
    ;(async () => {
      engine.current ??= await import('../playground/engine')
      if (!alive || !host.current || view.current) return
      view.current = engine.current.mountEditor(host.current, business.sql, () => runRef.current(), setSql, SCHEMA)
    })()
    return () => {
      alive = false
    }
  }, [business.sql])
  useEffect(() => {
    const v = view.current
    if (v && v.state.doc.toString() !== business.sql) v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: business.sql } })
    setSql(business.sql)
  }, [business.sql])
  useEffect(() => () => view.current?.destroy(), [])

  const reset = () => base && setBase({ ...base })

  const download = () => {
    if (!db.current || !engine.current) return
    const blob = new Blob([toCsv(engine.current.readTables(db.current))], { type: 'text/csv' })
    const a = document.createElement('a')
    a.href = URL.createObjectURL(blob)
    a.download = `pricelab-${pick}.csv`
    a.click()
    URL.revokeObjectURL(a.href)
  }

  const upload = async (f: File) => {
    try {
      const t = fromCsv(await f.text())
      setPick('csv')
      setBase(t)
      toast(`Loaded ${n(t.customers.length)} customers from ${f.name}`)
    } catch (e) {
      setLoadErr((e as Error).message)
    }
  }

  const copyPrompt = async () => {
    try {
      await navigator.clipboard.writeText(AGENT_PROMPT)
      toast('Copied. Paste it into your AI agent, save the CSV it writes, then press Upload CSV.')
    } catch {
      setLoadErr('Your browser blocked the clipboard. Select the prompt below and copy it by hand.')
    }
  }

  const a = checked?.analysis
  const p = checked?.proposals
  const t = a?.totals
  const worst = (a?.customers ?? []).filter((c) => c.loss).slice(0, 8)
  const story = pick === 'csv' ? 'Your own CSV. Change it with SQL, then check margin again.' : business.story

  return (
    <>
      <SubNav title="Playground">
        <div className="pg-tools">
          <label className="sub" htmlFor="pg-pick">
            Try another business
          </label>
          <select id="pg-pick" className="pg-pick" value={pick} onChange={(e) => setPick(e.target.value)}>
            {BUSINESSES.map((b) => (
              <option key={b.id} value={b.id}>
                {b.id === 'live' && state?.connected && !state.demo ? 'Your Stripe data' : b.label}
              </option>
            ))}
            {pick === 'csv' && <option value="csv">Your CSV</option>}
          </select>
        </div>
      </SubNav>
      <div className="page enter">
        <p className="pg-story">{story} Nothing here touches Stripe.</p>
        {loadErr && <ErrorBox error={loadErr} />}

        <div className="card">
          <div ref={host} className="pg-editor" aria-label="SQL editor" />
          <div className="pg-bar">
            <button className="btn primary" onClick={run} disabled={!base}>
              <Play size={14} strokeWidth={1.8} />
              Run
            </button>
            <span className="sub">
              <kbd>Ctrl</kbd> + <kbd>Enter</kbd>. Tables: customers, bills, usage. A change checks margin again.
            </span>
            <button className="btn plain" onClick={reset} disabled={!base}>
              <RotateCcw size={14} strokeWidth={1.8} />
              Reset
            </button>
          </div>
        </div>

        {runErr && <ErrorBox error={runErr} />}
        {ran && (
          <div className="card table-wrap pg-result" style={{ marginTop: 16 }}>
            {ran.columns.length ? (
              <table className="ledger">
                <thead>
                  <tr>
                    {ran.columns.map((c) => (
                      <th key={c}>{c}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {ran.rows.map((r, i) => (
                    <tr key={i}>
                      {r.map((v, k) => (
                        <td key={k}>{v === null ? <span className="faint">null</span> : typeof v === 'number' ? +v.toFixed(4) : String(v)}</td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <div className="card pad muted">{ran.changed ? `${n(ran.changed)} rows changed. Margin checked again below.` : 'Done. Nothing changed.'}</div>
            )}
          </div>
        )}

        <div className="section">
          <div className="section-h">
            <div>
              <h2>Margin on this data</h2>
              <p>The same margin check and pricing drafts as a connected workspace, run on these three tables.</p>
            </div>
            <div className="pg-tables">
              <button className="btn" onClick={() => file.current?.click()}>
                <Upload size={14} strokeWidth={1.8} />
                Upload CSV
              </button>
              <button className="btn" onClick={download} disabled={!base}>
                <Download size={14} strokeWidth={1.8} />
                Download CSV
              </button>
              <button className="btn" onClick={copyPrompt}>
                <Bot size={14} strokeWidth={1.8} />
                Copy for agent
              </button>
              <input ref={file} type="file" accept=".csv,text/csv" hidden onChange={(e) => e.target.files?.[0] && upload(e.target.files[0])} />
            </div>
          </div>

          {!t ? (
            pick === 'csv' && !base ? (
              <div className="card pad muted">Upload a CSV to start.</div>
            ) : (
              <Skeleton rows={4} />
            )
          ) : (
            <>
              <div className="figures" aria-busy={checking}>
                <div className="card figure">
                  <div className="label">Billed, 3 months</div>
                  <div className="value">
                    <Count value={t.billed_cents} format={usdK} />
                  </div>
                  <div className="note">{n(t.customers)} customers</div>
                </div>
                <div className="card figure">
                  <div className="label">AI cost, 3 months</div>
                  <div className="value">
                    <Count value={t.cost_cents} format={usdK} />
                  </div>
                  <div className="note">From the usage table</div>
                </div>
                <div className="card figure">
                  <div className="label">Gross margin</div>
                  <div className={'value' + (t.margin_pct < 60 ? ' loss' : '')}>
                    {t.billed_cents === 0 ? 'None' : <Count value={t.margin_pct} format={(v) => pct(v)} />}
                  </div>
                  <div className="note">Software usually runs 70 to 80%</div>
                </div>
                <div className="card figure">
                  <div className="label">Losing money</div>
                  <div className={'value' + (t.loss_customers ? ' loss' : '')}>
                    <Count value={t.loss_customers} format={(v) => String(Math.round(v))} />
                    <span className="faint" style={{ fontSize: 20, fontWeight: 400 }}> of {t.customers}</span>
                  </div>
                  <div className="note">{t.failed_payments ? `${t.failed_payments} failed payments too` : 'No failed payments'}</div>
                </div>
              </div>

              <div className="grid-2" style={{ marginTop: 24 }}>
                <div className="card table-wrap">
                  <table className="ledger">
                    <thead>
                      <tr>
                        <th>Costs more than they pay</th>
                        <th className="r">Paid</th>
                        <th className="r">AI cost</th>
                        <th className="r">Margin</th>
                      </tr>
                    </thead>
                    <tbody>
                      {worst.length === 0 && (
                        <tr>
                          <td colSpan={4} className="muted">
                            Nobody. Every customer pays more than they cost.
                          </td>
                        </tr>
                      )}
                      {worst.map((c) => (
                        <tr key={c.id}>
                          <td className="name">
                            {c.name}
                            <span className="meta">{c.plan_name}</span>
                          </td>
                          <td className="r num">{usd(c.billed_cents, 0)}</td>
                          <td className="r num">{usd(c.cost_cents, 0)}</td>
                          <td className="r num loss-t">{marginText(c.billed_cents, c.cost_cents, c.margin_pct)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
                {p && (
                  <div className="card pad">
                    <div className="sub">Pricing drafts, no AI</div>
                    {p.models.map((m) => (
                      <div key={m.id} style={{ padding: '14px 0', borderBottom: '1px solid var(--hairline-2)' }}>
                        <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                          <b>{m.name}</b>
                          {m.id === p.recommended && <span className="tag blue">Recommended</span>}
                        </div>
                        <div className="muted" style={{ marginTop: 4 }}>
                          {m.headline}
                        </div>
                      </div>
                    ))}
                    <p className="sub" style={{ margin: '14px 0 0' }}>
                      Connect a Stripe sandbox to replay these on real invoices and switch customers.
                    </p>
                  </div>
                )}
              </div>
            </>
          )}
        </div>

        <details className="card pad" style={{ marginTop: 32 }}>
          <summary style={{ cursor: 'pointer', fontWeight: 600 }}>The CSV format, and the prompt Copy for agent gives you</summary>
          <Code code={AGENT_PROMPT} lang="text" label="prompt" style={{ marginTop: 16 }} />
        </details>
      </div>
    </>
  )
}
