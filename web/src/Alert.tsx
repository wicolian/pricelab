// the weekly margin alert: what the slack message will say, drawn from the same parts
// the server sends, and where it goes. the demo shows the preview only.
import { Bell, Check, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import { createPortal } from 'react-dom'
import { api } from './api'
import { ago, day, ErrorBox, Skeleton, Spin, useLoad } from './ui'

type Message = {
  title: string
  level: string
  headline: string
  detail: string
  figures: [string, string][]
  losing: [string, string][]
  more_losing: number
  link: string
}

type Status = {
  demo: boolean
  can_save: boolean
  saved: boolean
  on: boolean
  hint: string | null
  last_sent_at: number | null
  last_result: string | null
  last_ok: boolean
  next_at: number | null
  preview: Message | null
}

const friendly = (e: Error) => (e instanceof TypeError ? 'pricelab did not answer. Check your connection, then try again.' : e.message)

function Preview({ m }: { m: Message }) {
  return (
    <div className="al-msg" aria-label="Preview of the Slack message">
      <div className="al-av" aria-hidden>
        p
      </div>
      <div className="al-body">
        <div className="al-who">
          <b>pricelab</b> <span className="al-app">App</span> <span className="faint">weekly</span>
        </div>
        <div className="al-title">{m.title}</div>
        <p>
          <b>{m.headline}</b>
          <br />
          {m.detail}
        </p>
        <dl className="al-fields">
          {m.figures.map(([k, v]) => (
            <div key={k}>
              <dt>{k}</dt>
              <dd className={k === 'Losing money' && !v.startsWith('0 ') ? 'loss-t' : ''}>{v}</dd>
            </div>
          ))}
        </dl>
        {m.losing.length > 0 && (
          <div className="al-list">
            <b>Costs more than they pay</b>
            <ul>
              {m.losing.map(([n, d]) => (
                <li key={n}>
                  {n}: {d}
                </li>
              ))}
            </ul>
            {m.more_losing > 0 && <span className="faint">{m.more_losing} more in pricelab</span>}
          </div>
        )}
        <span className="al-btn">Open pricelab</span>
      </div>
    </div>
  )
}

export default function AlertSheet({ onClose, toast, onConnect }: { onClose: () => void; toast: (t: string) => void; onConnect: () => void }) {
  const { data: s, setData, error, loading, reload } = useLoad(() =>
    api<Status>('/api/alert').catch((e: Error) => {
      throw new Error(friendly(e))
    }),
  )
  const [hook, setHook] = useState('')
  const [editing, setEditing] = useState(false)
  const [busy, setBusy] = useState<null | 'save' | 'test' | 'off' | 'remove'>(null)
  const [err, setErr] = useState<string | null>(null)

  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', k)
    return () => window.removeEventListener('keydown', k)
  }, [onClose])

  const act = async (kind: 'save' | 'test' | 'off' | 'remove', fn: () => Promise<Status>, done: (r: Status) => string) => {
    setBusy(kind)
    setErr(null)
    try {
      const r = await fn()
      setData(r)
      toast(done(r))
      return true
    } catch (e) {
      setErr(friendly(e as Error))
      reload()
      return false
    } finally {
      setBusy(null)
    }
  }

  const save = async () => {
    const ok = await act(
      'save',
      () => api<Status>('/api/alert', { method: 'POST', body: { webhook: hook } }),
      () => 'Webhook saved. Weekly alert is on.',
    )
    if (ok) {
      setHook('')
      setEditing(false)
    }
  }
  const test = () => act('test', () => api<Status>('/api/alert/test', { method: 'POST' }), () => 'Sent to Slack')
  const toggle = (on: boolean) => act('off', () => api<Status>('/api/alert', { method: 'POST', body: { on } }), (r) => (r.on ? 'Weekly alert is on' : 'Weekly alert is off'))
  const remove = () => act('remove', () => api<Status>('/api/alert', { method: 'DELETE' }), () => 'Webhook removed')

  const form = (
    <form
      className="al-form"
      onSubmit={(e) => {
        e.preventDefault()
        if (hook.trim()) save()
      }}
    >
      <div className="field">
        <label htmlFor="al-hook">Slack webhook</label>
        <input id="al-hook" type="password" autoComplete="off" spellCheck={false} placeholder="https://hooks.slack.com/services/..." value={hook} onChange={(e) => setHook(e.target.value)} />
        <span className="hint">
          In Slack, make an app with an incoming webhook for the channel you want.{' '}
          <a href="https://api.slack.com/messaging/webhooks" target="_blank" rel="noreferrer">
            How to make one
          </a>
          . pricelab keeps it locked and posts only to Slack.
        </span>
      </div>
      <div className="al-row">
        {editing && (
          <button type="button" className="btn plain" onClick={() => setEditing(false)}>
            Cancel
          </button>
        )}
        <button className="btn primary" disabled={!hook.trim() || busy !== null || !s?.can_save}>
          {busy === 'save' ? <Spin /> : null} Save webhook
        </button>
      </div>
      {s && !s.can_save && <p className="mcp-hint">This server has no key to keep a webhook safe, so it cannot save one.</p>}
    </form>
  )

  return createPortal(
    <div className="scrim" onClick={onClose}>
      <div className="sheet-modal mcp-sheet al-sheet" onClick={(e) => e.stopPropagation()} role="dialog" aria-labelledby="al-h">
        <div className="mail-head">
          <div>
            <h2 id="al-h">Weekly alert</h2>
            <p className="sub">Each week, after the margin check, pricelab posts this to a Slack channel. You hear about a customer losing money before the month closes.</p>
          </div>
          <button className="btn plain icon" onClick={onClose} aria-label="Close">
            <X size={18} strokeWidth={1.7} />
          </button>
        </div>

        {loading && !s ? (
          <Skeleton rows={6} />
        ) : error && !s ? (
          <ErrorBox error={error} retry={reload} />
        ) : s ? (
          <>
            <section className="mcp-block" aria-label="Preview">
              <div className="mcp-label">
                <b>Preview</b>
                <span className="sub">This week's numbers</span>
              </div>
              {s.preview ? (
                <Preview m={s.preview} />
              ) : (
                <div className="mcp-empty">
                  <div>
                    <b>No numbers yet</b>
                    <p className="sub">Check margin first. The alert is made from that check.</p>
                  </div>
                </div>
              )}
            </section>

            <section className="mcp-block" aria-label="Where it goes">
              <div className="mcp-label">
                <b>Where it goes</b>
                {s.saved && (s.on ? <span className="tag gain">On, weekly</span> : <span className="tag">Off</span>)}
              </div>
              {s.demo ? (
                <div className="mcp-keyrow">
                  <Bell size={16} strokeWidth={1.7} aria-hidden />
                  <span>The demo shows the preview only. Bring your own Stripe sandbox to send it to your Slack.</span>
                  <button className="btn small" onClick={onConnect}>
                    Use your own Stripe sandbox
                  </button>
                </div>
              ) : !s.saved || editing ? (
                form
              ) : (
                <>
                  <div className="mcp-keyrow">
                    <Bell size={16} strokeWidth={1.7} aria-hidden />
                    <span>
                      Posts to <code className="inline">{s.hint}</code>.{' '}
                      {s.on && s.next_at ? <>Next one about {day(s.next_at)}.</> : <span className="faint">Turned off.</span>}
                    </span>
                    <button className="btn small plain" onClick={() => setEditing(true)}>
                      Change
                    </button>
                  </div>
                  {s.last_result && (
                    <p className={'al-last ' + (s.last_ok ? 'ok' : 'bad')} role="status">
                      {s.last_ok ? <Check size={14} strokeWidth={2} aria-hidden /> : null}
                      {s.last_ok ? `Sent ${ago(s.last_sent_at ?? 0)}.` : `Last try ${ago(s.last_sent_at ?? 0)} did not send. ${s.last_result}`}
                    </p>
                  )}
                  <div className="al-row">
                    <button className="btn plain" onClick={remove} disabled={busy !== null}>
                      {busy === 'remove' ? <Spin /> : null} Remove
                    </button>
                    <button className="btn" onClick={() => toggle(!s.on)} disabled={busy !== null}>
                      {busy === 'off' ? <Spin /> : null} {s.on ? 'Turn off' : 'Turn on'}
                    </button>
                    <button className="btn primary" onClick={test} disabled={busy !== null || !s.preview}>
                      {busy === 'test' ? <Spin /> : null} {busy === 'test' ? 'Sending' : 'Send a test now'}
                    </button>
                  </div>
                </>
              )}
              {err && !(s.saved && !s.last_ok && s.last_result === err) && <ErrorBox error={err} />}
            </section>
          </>
        ) : null}
      </div>
    </div>,
    document.body,
  )
}
