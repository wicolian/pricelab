// the owner's page: reset the public demo to its seeded state. it is not linked anywhere and
// shows nothing until the server accepts the owner token. the token stays in this tab only.
import { Check, KeyRound, RotateCcw } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'
import { api, ApiError } from '../api'
import { useApp } from '../App'
import { ago, Empty, ErrorBox, Skeleton, Spin, SubNav } from '../ui'

type Last = { started_at: number; finished_at: number | null; status: string; undone: string[]; error: string | null }
type Owner = { demo: boolean; business?: string | null; warming?: string; synced_at?: number | null; last?: Last | null }

const KEY = 'pricelab-owner'
const read = () => {
  try {
    return sessionStorage.getItem(KEY) ?? ''
  } catch {
    return ''
  }
}
const keep = (t: string) => {
  try {
    if (t) sessionStorage.setItem(KEY, t)
    else sessionStorage.removeItem(KEY)
  } catch {
    /* private mode: the token lives in memory only */
  }
}

/** what the demo does on the way back, in the order the server runs it */
const STEPS: [string, string][] = [
  ['sandbox', 'Undo pricelab changes in the sandbox'],
  ['margin', 'Check margin'],
  ['sources', 'Read data sources'],
  ['context', 'Read pricing context'],
  ['pricing', 'Draft pricing models'],
  ['replay', 'Replay on real customers'],
]

const friendly = (e: unknown) => {
  if (e instanceof ApiError && e.status === 404) return 'Reset is off on this server. Set PRICELAB_OWNER_TOKEN (24 characters or more), then restart it.'
  if (e instanceof TypeError) return 'pricelab did not answer. Check your connection, then try again.'
  return (e as Error).message
}

export default function OwnerPage() {
  const { toast, refresh } = useApp()
  const [token, setToken] = useState(read)
  const [typed, setTyped] = useState('')
  const [o, setO] = useState<Owner | null>(null)
  const [err, setErr] = useState<string | null>(null)
  const [busy, setBusy] = useState<null | 'open' | 'reset'>(null)
  const [confirm, setConfirm] = useState(false)

  const load = useCallback(async (t: string) => {
    const r = await api<Owner>('/api/owner/demo', { headers: { authorization: `Bearer ${t}` } })
    setO(r)
    return r
  }, [])

  // a saved token is checked again on load; a refused one is dropped
  useEffect(() => {
    if (!token) return
    load(token).catch((e) => {
      if (e instanceof ApiError && (e.status === 401 || e.status === 404)) {
        keep('')
        setToken('')
      }
      setErr(friendly(e))
    })
  }, [token, load])

  const running = !!o && (o.last?.status === 'running' || (!!o.warming && o.warming !== 'error'))
  // follow a reset until the demo is ready again
  useEffect(() => {
    if (!token || !running) return
    const t = setTimeout(() => {
      load(token)
        .then((r) => {
          if (r.last?.status === 'done' && !r.warming) {
            toast('Demo reset and ready')
            refresh()
          }
        })
        .catch((e) => setErr(friendly(e)))
    }, 2000)
    return () => clearTimeout(t)
  }, [token, running, o, load, toast, refresh])

  const open = async (e: React.FormEvent) => {
    e.preventDefault()
    const t = typed.trim()
    if (!t) return
    setBusy('open')
    setErr(null)
    try {
      await load(t)
      keep(t)
      setToken(t)
      setTyped('')
    } catch (x) {
      setErr(friendly(x))
    } finally {
      setBusy(null)
    }
  }

  const reset = async () => {
    setBusy('reset')
    setErr(null)
    try {
      setO(await api<Owner>('/api/owner/demo/reset', { method: 'POST', headers: { authorization: `Bearer ${token}` } }))
      setConfirm(false)
    } catch (e) {
      setErr(friendly(e))
    } finally {
      setBusy(null)
    }
  }

  const forget = () => {
    keep('')
    setToken('')
    setO(null)
    setConfirm(false)
    setErr(null)
  }

  const nav = (
    <SubNav title="Owner">
      {token && (
        <button className="btn plain" onClick={forget}>
          Forget token
        </button>
      )}
    </SubNav>
  )

  if (!token)
    return (
      <>
        {nav}
        <div className="page enter owner">
          <div className="card pad owner-card">
            <KeyRound size={20} strokeWidth={1.6} aria-hidden className="owner-ic" />
            <h3>Owner token</h3>
            <p className="muted">This page resets the public demo. Paste the token set as PRICELAB_OWNER_TOKEN on the server. It stays in this tab only.</p>
            <form onSubmit={open} className="owner-form">
              <div className="field">
                <label htmlFor="owner-t">Token</label>
                <input id="owner-t" type="password" autoComplete="off" spellCheck={false} value={typed} onChange={(e) => setTyped(e.target.value)} />
              </div>
              <button className="btn primary" disabled={!typed.trim() || busy !== null}>
                {busy === 'open' ? <Spin /> : null} Open
              </button>
            </form>
            {err && <ErrorBox error={err} />}
          </div>
        </div>
      </>
    )

  if (!o)
    return (
      <>
        {nav}
        <div className="page owner">{err ? <ErrorBox error={err} retry={() => load(token).then(() => setErr(null)).catch((e) => setErr(friendly(e)))} /> : <Skeleton rows={5} />}</div>
      </>
    )

  if (!o.demo)
    return (
      <>
        {nav}
        <div className="page enter owner">
          <Empty title="No public demo on this server">Reset works on a server that runs the public demo (PRICELAB_DEFAULT_READONLY=on with a seeded sandbox). This server has none, so there is nothing to reset.</Empty>
        </div>
      </>
    )

  const step = o.warming && o.warming !== 'error' ? o.warming : null
  const at = step ? STEPS.findIndex(([k]) => k === step) : -1
  const last = o.last

  return (
    <>
      {nav}
      <div className="page enter owner">
        <div className="card pad owner-card">
          <div className="owner-head">
            <div>
              <h3>Public demo{o.business ? `: ${o.business}` : ''}</h3>
              <p className="muted" role="status">
                {step ? 'Resetting. Visitors see the demo loading until it is ready.' : o.warming === 'error' ? 'The demo did not build. Reset to try again.' : o.synced_at ? `Ready. Margin checked ${ago(o.synced_at)}.` : 'Ready.'}
              </p>
            </div>
            {!step && !confirm && (
              <button className="btn primary" onClick={() => setConfirm(true)} disabled={busy !== null}>
                <RotateCcw size={15} strokeWidth={1.7} aria-hidden /> Reset demo
              </button>
            )}
          </div>

          {confirm && !step && (
            <div className="owner-confirm">
              <p>
                pricelab releases its switch schedules, voids transition credits, deletes first-bill twins and archives switch products in the demo sandbox. Then it builds margin, pricing and the replay again. Seeded customers and usage stay. Visitors see the demo
                loading for a few minutes.
              </p>
              <div className="al-row">
                <button className="btn plain" onClick={() => setConfirm(false)}>
                  Keep it
                </button>
                <button className="btn primary" onClick={reset} disabled={busy !== null}>
                  {busy === 'reset' ? <Spin /> : <RotateCcw size={15} strokeWidth={1.7} aria-hidden />} Reset demo
                </button>
              </div>
            </div>
          )}

          {step && (
            <ol className="owner-steps" aria-label="Reset progress">
              {STEPS.map(([k, label], n) => (
                <li key={k} className={n < at ? 'done' : n === at ? 'now' : ''}>
                  {n < at ? <Check size={14} strokeWidth={2} aria-hidden /> : n === at ? <Spin /> : <span className="owner-dot" aria-hidden />}
                  {label}
                </li>
              ))}
            </ol>
          )}

          {last && !step && (
            <div className={'owner-last ' + (last.status === 'error' ? 'bad' : 'ok')}>
              <b>{last.status === 'error' ? 'Last reset did not finish' : 'Last reset'}</b>
              <span className="muted">
                {' '}
                {ago(last.finished_at ?? last.started_at)}
                {last.finished_at ? `, took ${Math.max(1, Math.round((last.finished_at - last.started_at) / 60))} min` : ''}
              </span>
              {last.undone.length > 0 && (
                <ul>
                  {last.undone.map((u) => (
                    <li key={u}>{u}</li>
                  ))}
                </ul>
              )}
              {last.error && <p className="loss-t">{last.error}</p>}
            </div>
          )}
          {err && <ErrorBox error={err} />}
        </div>
      </div>
    </>
  )
}
