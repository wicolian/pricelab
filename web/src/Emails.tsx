// the price change emails: one draft per customer, written while you watch, never sent.
// people read them here, then take them away as .eml files (open as drafts in a mail
// app) or one csv for a mail merge.
import { Copy, Download, FileText, Mail, X } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { aborted, AiFoot, Thinking, streamPost, type AiStatus } from './ai'

export type Draft = { customer_id: string; name: string; email: string; subject: string; body: string; source: 'ai' | 'template' }

const slug = (s: string) => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'customer'

/** an unsent message: mail apps open it as a draft to edit and send */
export function eml(d: Draft) {
  const enc = (s: string) => (/^[\x20-\x7e]*$/.test(s) ? s : `=?UTF-8?B?${btoa(unescape(encodeURIComponent(s)))}?=`)
  return [
    `To: ${d.email ? `"${d.name.replace(/"/g, '')}" <${d.email}>` : ''}`,
    `Subject: ${enc(d.subject)}`,
    'X-Unsent: 1',
    'MIME-Version: 1.0',
    'Content-Type: text/plain; charset=UTF-8',
    'Content-Transfer-Encoding: 8bit',
    '',
    d.body.replace(/\r?\n/g, '\r\n'),
    '',
  ].join('\r\n')
}

export function csv(ds: Draft[]) {
  const q = (s: string) => `"${s.replace(/"/g, '""')}"`
  return ['name,email,subject,body,written_by', ...ds.map((d) => [d.name, d.email, d.subject, d.body, d.source === 'ai' ? 'AI' : 'template'].map(q).join(','))].join('\r\n')
}

function save(name: string, text: string, type: string) {
  const url = URL.createObjectURL(new Blob([text], { type }))
  const a = document.createElement('a')
  a.href = url
  a.download = name
  document.body.appendChild(a)
  a.click()
  a.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export default function EmailsSheet({ model, customers, onClose, toast }: { model: string; customers: string[]; onClose: () => void; toast: (t: string) => void }) {
  const [status, setStatus] = useState<AiStatus>('thinking')
  const [label, setLabel] = useState('Reading each customer\'s bills')
  const [drafts, setDrafts] = useState<Draft[]>([])
  const [note, setNote] = useState<string | null>(null)
  const [error, setError] = useState<string>()
  const [pick, setPick] = useState(0)
  const ctl = useRef<AbortController | null>(null)

  const run = () => {
    ctl.current?.abort()
    const c = new AbortController()
    ctl.current = c
    setStatus('thinking')
    setError(undefined)
    setNote(null)
    setDrafts([])
    setPick(0)
    streamPost(
      '/api/emails/stream',
      { model, customers },
      (event, data) => {
        if (event === 'stage') setLabel(data.label)
        else if (event === 'partial') {
          setStatus('streaming')
          setDrafts(data.emails)
        } else if (event === 'done') {
          setDrafts(data.emails)
          setNote(data.note ?? null)
          setStatus('done')
        } else if (event === 'error') {
          setError(data.message)
          if (data.emails?.length) setDrafts(data.emails)
          setStatus('error')
        }
      },
      c.signal,
    )
      .then(() => setStatus((s) => (s === 'streaming' || s === 'thinking' ? 'done' : s)))
      .catch((e) => {
        if (aborted(e)) return
        setError(e.message ?? String(e))
        setStatus('error')
      })
  }

  useEffect(() => {
    run()
    return () => ctl.current?.abort()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])
  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', k)
    return () => window.removeEventListener('keydown', k)
  }, [onClose])

  const live = status === 'thinking' || status === 'streaming'
  const d = drafts[Math.min(pick, Math.max(drafts.length - 1, 0))]
  const ready = status === 'done' || status === 'error'
  const n = customers.length

  return (
    <div className="scrim" onClick={onClose}>
      <div className="sheet-modal wide mail-sheet" onClick={(e) => e.stopPropagation()} role="dialog" aria-labelledby="mail-h">
        <div className="mail-head">
          <div>
            <h2 id="mail-h">Emails for {n === 1 ? '1 customer' : `${n} customers`}</h2>
            <p className="sub">Drafts only. pricelab never sends them. Read each one, then download and send from your own mail.</p>
          </div>
          <button className="btn plain icon" onClick={onClose} aria-label="Close">
            <X size={18} strokeWidth={1.7} />
          </button>
        </div>

        {status === 'thinking' && drafts.length === 0 ? (
          <div className="mail-wait">
            <Thinking label={label} />
          </div>
        ) : drafts.length === 0 ? (
          <div className="mail-wait">
            <AiFoot status={status} error={error} onRetry={run} />
          </div>
        ) : (
          <div className="mail-split">
            <ul className="mail-list" aria-label="Customers">
              {drafts.map((x, i) => (
                <li key={x.customer_id || i}>
                  <button className={i === pick ? 'on' : ''} onClick={() => setPick(i)} aria-current={i === pick}>
                    <b>{x.name || 'Customer'}</b>
                    <span>{x.email || 'No email in Stripe'}</span>
                  </button>
                </li>
              ))}
              {live && drafts.length < n && (
                <li className="mail-more">
                  <span className="ai-pulse" aria-hidden /> {n - drafts.length} more
                </li>
              )}
            </ul>
            {d && (
              <article className="mail-doc" aria-busy={live}>
                <div className="mail-meta">
                  <span className="k">To</span>
                  <span>{d.email ? `${d.name} <${d.email}>` : <span className="faint">No email on this customer in Stripe</span>}</span>
                  <span className="k">Subject</span>
                  <b>{d.subject || ' '}</b>
                </div>
                <div className="mail-body">
                  {d.body}
                  {live && pick === drafts.length - 1 && <span className="ai-caret" aria-hidden />}
                </div>
                {ready && (
                  <div className="mail-tools">
                    <span className="tag">{d.source === 'ai' ? 'Written by AI, amounts checked' : 'Plain template'}</span>
                    <div className="chips">
                      <button
                        className="btn plain small"
                        onClick={() => {
                          navigator.clipboard?.writeText(`Subject: ${d.subject}\n\n${d.body}`).then(() => toast('Copied'), () => toast('Copy did not work in this browser'))
                        }}
                      >
                        <Copy size={14} strokeWidth={1.7} /> Copy
                      </button>
                      <button className="btn small" onClick={() => save(`${slug(d.name)}.eml`, eml(d), 'message/rfc822')}>
                        <Mail size={14} strokeWidth={1.7} /> Download .eml
                      </button>
                    </div>
                  </div>
                )}
              </article>
            )}
          </div>
        )}

        <div className="sheet-actions">
          <span className="sub">
            {live
              ? label
              : !drafts.length
                ? ''
                : (note ?? (status === 'stopped' ? 'Stopped. What arrived is kept.' : status === 'error' ? `${error ?? 'The AI stopped'}. These use the plain template.` : `${drafts.length} drafts. Every amount comes from the customer's own bills.`))}
          </span>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            {live && (
              <button
                className="btn plain"
                onClick={() => {
                  ctl.current?.abort()
                  setStatus('stopped')
                }}
              >
                Stop
              </button>
            )}
            {(status === 'stopped' || status === 'error') && drafts.length > 0 && (
              <button className="btn plain" onClick={run}>
                Try again
              </button>
            )}
            <button className="btn" disabled={!ready || !drafts.length} onClick={() => save('customer-emails.csv', csv(drafts), 'text/csv')}>
              <FileText size={15} strokeWidth={1.7} /> Download CSV
            </button>
            <button
              className="btn primary"
              disabled={!ready || !drafts.length}
              onClick={() => {
                drafts.forEach((x, i) => setTimeout(() => save(`${slug(x.name)}.eml`, eml(x), 'message/rfc822'), i * 250))
                toast(`${drafts.length} .eml files downloading`)
              }}
            >
              <Download size={15} strokeWidth={1.7} /> Download all .eml
            </button>
          </div>
        </div>
      </div>
    </div>
  )
}
