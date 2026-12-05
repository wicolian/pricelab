// connect pricelab to claude, chatgpt or any mcp client. the client gets one address; it
// can read this workspace's margin through five read-only tools and can change nothing.
// the demo uses a fixed address with made-up data. a real workspace makes a key, shown
// once, because pricelab keeps only its fingerprint.
import { Check, Copy, KeyRound, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import { createPortal } from 'react-dom'
import { api } from './api'
import { ago, ErrorBox, Skeleton, Spin, useLoad, Logo } from './ui'
import { Tokens } from './Code'

type Status = {
  demo: boolean
  endpoint: string
  demo_url: string | null
  has_token: boolean
  created_at: number | null
  used_at: number | null
  used_tool: string | null
  tools: { name: string; title: string; description: string }[]
}

type Client = 'claude' | 'chatgpt' | 'code' | 'cursor'
/** one short line per tool for this sheet; the full description goes to the AI app */
const SHORT: Record<string, string> = {
  margin_summary: 'Billed, AI cost and margin, by plan and feature',
  losing_customers: 'Who costs more than they pay, worst first',
  replay_results: 'How each pricing model would have billed',
  pricing_models: 'The drafted models, tiers and the pick',
  data_sources_coverage: 'Where AI cost comes from and how it is matched',
}

const CLIENTS: { id: Client; label: string }[] = [
  { id: 'claude', label: 'Claude' },
  { id: 'chatgpt', label: 'ChatGPT' },
  { id: 'code', label: 'Claude Code' },
  { id: 'cursor', label: 'Cursor' },
]

function CopyLine({ text, label, toast, secret }: { text: string; label: string; toast: (t: string) => void; secret?: boolean }) {
  const [done, setDone] = useState(false)
  return (
    <div className={'mcp-line' + (secret ? ' secret' : '')}>
      <code className="code-tokens">
        <Tokens code={text} />
      </code>
      <button
        className="btn plain small"
        aria-label={`Copy ${label}`}
        onClick={() =>
          navigator.clipboard?.writeText(text).then(
            () => {
              setDone(true)
              setTimeout(() => setDone(false), 1600)
            },
            () => toast('Copy did not work in this browser. Select the text instead.'),
          )
        }
      >
        {done ? <Check size={14} strokeWidth={1.8} /> : <Copy size={14} strokeWidth={1.7} />} {done ? 'Copied' : 'Copy'}
      </button>
    </div>
  )
}

function Steps({ client, url, toast }: { client: Client; url: string; toast: (t: string) => void }) {
  if (client === 'claude')
    return (
      <ol className="mcp-steps">
        <li>In Claude, open Settings, then Connectors.</li>
        <li>Choose Add custom connector. Name it pricelab and paste the address.</li>
        <li>In a chat, turn on pricelab from the tools menu and ask: Which customers lose money?</li>
      </ol>
    )
  if (client === 'chatgpt')
    return (
      <ol className="mcp-steps">
        <li>In ChatGPT, open Settings, then Apps. Under Advanced settings, turn on Developer mode.</li>
        <li>Choose Create app. Paste the address and set Authentication to No authentication.</li>
        <li>In a chat, add pricelab from the plus menu and ask: How did each pricing model replay?</li>
      </ol>
    )
  if (client === 'code')
    return (
      <>
        <p className="mcp-hint">Run this once in a terminal, then ask Claude Code about your margin.</p>
        <CopyLine text={`claude mcp add --transport http pricelab ${url}`} label="command" toast={toast} />
      </>
    )
  return (
    <>
      <p className="mcp-hint">Add this to ~/.cursor/mcp.json, then turn pricelab on in Cursor settings.</p>
      <CopyLine text={JSON.stringify({ mcpServers: { pricelab: { url } } }, null, 2)} label="config" toast={toast} />
    </>
  )
}

export default function McpSheet({ onClose, toast }: { onClose: () => void; toast: (t: string) => void }) {
  const { data: s, error, loading, reload } = useLoad(() =>
    api<Status>('/api/mcp').catch((e: Error) => {
      throw new Error(e instanceof TypeError ? 'pricelab did not answer. Check your connection, then try again.' : e.message)
    }),
  )
  const [client, setClient] = useState<Client>('claude')
  const [fresh, setFresh] = useState<{ token: string; url: string } | null>(null)
  const [making, setMaking] = useState(false)
  const [makeErr, setMakeErr] = useState<string | null>(null)
  const [confirm, setConfirm] = useState(false)

  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', k)
    return () => window.removeEventListener('keydown', k)
  }, [onClose])

  const make = async () => {
    setMaking(true)
    setMakeErr(null)
    try {
      const r = await api<{ token: string; url: string }>('/api/mcp/token', { method: 'POST' })
      setFresh(r)
      setConfirm(false)
      reload()
    } catch (e) {
      setMakeErr((e as Error).message)
    } finally {
      setMaking(false)
    }
  }

  const url = s?.demo ? s.demo_url : fresh?.url
  const placeholder = s ? `${s.endpoint}/YOUR_KEY` : ''

  return createPortal(
    <div className="scrim" onClick={onClose}>
      <div className="sheet-modal mcp-sheet" onClick={(e) => e.stopPropagation()} role="dialog" aria-labelledby="mcp-h">
        <div className="mail-head">
          <div>
            <h2 id="mcp-h">Ask pricelab from Claude or ChatGPT</h2>
            <p className="sub">Paste one address into your AI app. It can read margin, losing customers, replays and pricing models. It cannot change anything.</p>
          </div>
          <button className="btn plain icon" onClick={onClose} aria-label="Close">
            <X size={18} strokeWidth={1.7} />
          </button>
        </div>

        {loading && !s ? (
          <Skeleton rows={5} />
        ) : error && !s ? (
          <ErrorBox error={error} retry={reload} />
        ) : s ? (
          <>
            <section className="mcp-block" aria-label="Address">
              <div className="mcp-label">
                <b>Address</b>
                {s.demo ? <span className="tag blue">Demo data</span> : s.used_at ? <span className="tag gain">Last asked {ago(s.used_at)}</span> : s.has_token ? <span className="tag">Not asked yet</span> : null}
              </div>

              {s.demo ? (
                <>
                  <CopyLine text={s.demo_url ?? ''} label="address" toast={toast} />
                  <p className="mcp-hint">The public demo needs no key. Answers come from pipwick, a made-up AI coding assistant in a Stripe sandbox.</p>
                </>
              ) : fresh ? (
                <div className="mcp-once" role="status">
                  <p>
                    <b>Copy it now.</b> The key is part of the address and is shown only once. pricelab keeps only its fingerprint.
                  </p>
                  <CopyLine text={fresh.url} label="address" toast={toast} secret />
                  <p className="mcp-hint">
                    For apps that take a header instead: <code className="inline">Authorization: Bearer {fresh.token}</code>
                  </p>
                </div>
              ) : s.has_token ? (
                <div className="mcp-keyrow">
                  <KeyRound size={16} strokeWidth={1.7} aria-hidden />
                  <span>
                    Key made {s.created_at ? ago(s.created_at) : 'earlier'}. Its address was shown once.
                    {s.used_tool && <span className="faint"> Last question used {s.used_tool.replace(/_/g, ' ')}.</span>}
                  </span>
                  {confirm ? (
                    <span className="mcp-confirm">
                      <span className="sub">The old address stops working.</span>
                      <button className="btn plain small" onClick={() => setConfirm(false)}>
                        Keep it
                      </button>
                      <button className="btn small primary" onClick={make} disabled={making}>
                        {making ? <Spin /> : null} Make new key
                      </button>
                    </span>
                  ) : (
                    <button className="btn small" onClick={() => setConfirm(true)}>
                      Lost it? Make a new key
                    </button>
                  )}
                </div>
              ) : (
                <div className="mcp-empty">
                  <div>
                    <b>No key yet</b>
                    <p className="sub">A key opens this workspace to one AI app, read only. You can replace it at any time.</p>
                  </div>
                  <button className="btn primary" onClick={make} disabled={making}>
                    {making ? <Spin /> : <KeyRound size={15} strokeWidth={1.7} />} {making ? 'Making key' : 'Make a key'}
                  </button>
                </div>
              )}
              {makeErr && <ErrorBox error={makeErr} retry={make} />}
            </section>

            <section className="mcp-block" aria-label="Set up">
              <div className="mcp-label">
                <b>Set up</b>
                <div className="seg" role="tablist" aria-label="AI app">
                  {CLIENTS.map((c) => (
                    <button key={c.id} role="tab" aria-selected={client === c.id} className={client === c.id ? 'on' : ''} onClick={() => setClient(c.id)}>
                      <Logo kind={c.id} sm />
                      {c.label}
                    </button>
                  ))}
                </div>
              </div>
              <div className={url ? '' : 'mcp-dim'}>
                <Steps client={client} url={url ?? placeholder} toast={toast} />
              </div>
              {!url && <p className="mcp-hint">{s.has_token ? 'Put in the address you copied when the key was made, in place of YOUR_KEY.' : 'Make a key first. The steps then hold your real address.'}</p>}
            </section>

            <section className="mcp-block" aria-label="What it can read">
              <div className="mcp-label">
                <b>What it can read</b>
                <span className="sub">{s.tools.length} tools, read only</span>
              </div>
              <ul className="mcp-tools">
                {s.tools.map((t) => (
                  <li key={t.name}>
                    <b>{t.title}</b>
                    <span>{SHORT[t.name] ?? t.description.replace(/ Read only\.$/, '')}</span>
                  </li>
                ))}
              </ul>
            </section>
          </>
        ) : null}
      </div>
    </div>,
    document.body,
  )
}
