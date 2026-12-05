import { useEffect, useState } from 'react'
import { ExternalLink, Hash, Plus, Trash2 } from 'lucide-react'
import { api, type AnalysisResponse, type FinanceData, type FinanceNote } from '../api'
import { useApp } from '../App'
import { Thinking } from '../ai'
import { ago, DemoLock, Empty, ErrorBox, Skeleton, Spin, SubNav, useLoad } from '../ui'

const KINDS: [string, string][] = [
  ['price_lock', 'Price lock'],
  ['custom_deal', 'Custom deal'],
  ['discount', 'Discount'],
  ['exception', 'Plan exception'],
  ['renewal', 'Renewal'],
  ['cost', 'Cost note'],
]
const kindLabel = (k: string) => KINDS.find(([v]) => v === k)?.[1] ?? k
const today = () => new Date().toISOString().slice(0, 10)
const holds = (n: FinanceNote) => (n.kind === 'price_lock' || n.kind === 'custom_deal') && !!n.customer_id && (!n.until || n.until >= today())

/** finance context from slack: what pricing has to respect, each note linked to its message */
export default function Finance() {
  const { state, connect, toast } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<FinanceData>('/api/finance'), [state?.account?.id])
  const customers = useLoad(() => api<AnalysisResponse>('/api/analysis').then((a) => a.analysis.customers.map((c) => ({ id: c.id, name: c.name }))).catch(() => []), [state?.account?.id])
  const [notes, setNotes] = useState<FinanceNote[]>([])
  const [dirty, setDirty] = useState(false)
  const [busy, setBusy] = useState<string | null>(null)
  const [err, setErr] = useState<string | null>(null)
  const [channels, setChannels] = useState<{ id: string; name: string; is_private: boolean; members: number }[] | null>(null)
  const [picked, setPicked] = useState<Set<string>>(new Set())

  useEffect(() => {
    if (!data) return
    setNotes(data.notes)
    setDirty(false)
    setPicked(new Set((data.connected?.channels ?? []).map(([id]) => id)))
  }, [data])

  // back from slack
  useEffect(() => {
    const q = new URLSearchParams(location.search)
    const e = q.get('slack_error') ?? (q.get('slack') === 'not_set_up' ? 'Slack sign-in is not set up on this server.' : null)
    if (e) setErr(e)
    if (q.get('connected')) toast('Slack connected. Pick the channels to read.')
    if (q.has('slack_error') || q.has('slack') || q.has('connected')) {
      for (const param of ['slack_error', 'slack', 'connected']) q.delete(param)
      const search = q.toString()
      history.replaceState(null, '', location.pathname + (search ? '?' + search : '') + location.hash)
    }
  }, [toast])

  const run = async (what: string, fn: () => Promise<void>) => {
    setBusy(what)
    setErr(null)
    try {
      await fn()
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(null)
    }
  }
  const loadChannels = () => run('channels', async () => setChannels((await api<{ channels: typeof channels }>('/api/finance/channels')).channels))
  const savePick = () =>
    run('pick', async () => {
      const list = (channels ?? []).filter((c) => picked.has(c.id)).map((c) => [c.id, c.name])
      await api('/api/finance/channels', { method: 'POST', body: { channels: list } })
      setChannels(null)
      setData(await api<FinanceData>('/api/finance'))
    })
  const read = () =>
    run('read', async () => {
      const r = await api<{ notes: FinanceNote[] }>('/api/finance/read', { method: 'POST' })
      setData((d) => (d ? { ...d, notes: r.notes, connected: d.connected ? { ...d.connected, read_at: Date.now() / 1000 } : null } : d))
      toast(`${r.notes.length} notes from Slack`)
    })
  const example = () =>
    run('example', async () => {
      const r = await api<{ notes: FinanceNote[] }>('/api/finance/example', { method: 'POST' })
      setData((d) => (d ? { ...d, notes: r.notes } : d))
    })
  const save = () =>
    run('save', async () => {
      const r = await api<{ notes: FinanceNote[] }>('/api/finance/notes', { method: 'PUT', body: notes })
      setData((d) => (d ? { ...d, notes: r.notes } : d))
      toast('Notes saved. Explanations and the switch use them now.')
    })
  const disconnect = () =>
    run('disconnect', async () => {
      await api('/api/finance', { method: 'DELETE' })
      setData(await api<FinanceData>('/api/finance'))
    })
  const edit = (i: number, patch: Partial<FinanceNote>) => {
    setNotes((ns) => ns.map((n, j) => (j === i ? { ...n, ...patch } : n)))
    setDirty(true)
  }

  const nav = <SubNav title="Finance notes" />
  if (loading)
    return (
      <>
        {nav}
        <div className="page">
          <Skeleton rows={6} />
        </div>
      </>
    )
  if (error || !data)
    return (
      <>
        {nav}
        <div className="page">
          <ErrorBox error={error ?? 'No data'} retry={reload} />
        </div>
      </>
    )
  const f = data
  const fictional = notes.some((n) => n.fictional)
  const held = notes.filter(holds).length

  return (
    <>
      {nav}
      <div className="page enter">
        <div className="page-intro">
          <p className="lead">What your finance team already agreed.</p>
          <p className="lead-sub">
            Price locks, deals and renewal dates from the Slack channels you pick. The switch skips those customers. Read only, and no message text is kept.
          </p>
        </div>
        {err && (
          <div style={{ marginTop: 24 }}>
            <ErrorBox error={err} />
          </div>
        )}

        <div className="card pad" style={{ marginTop: 24 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', gap: 16, alignItems: 'center', flexWrap: 'wrap' }}>
            <div>
              <h3 style={{ margin: 0, font: '600 19px/1.3 var(--display)' }}>Slack</h3>
              <p className="muted" style={{ margin: '6px 0 0' }}>
                {f.connected
                  ? `${f.connected.team}: ${f.connected.channels.length ? f.connected.channels.map(([, n]) => '#' + n).join(', ') : 'no channels picked yet'}${f.connected.read_at ? `. Read ${ago(f.connected.read_at)}.` : ''}`
                  : f.slack_ready
                    ? `Read only. pricelab asks for ${f.scopes.replace(/,/g, ', ')}.`
                    : 'Slack sign-in is not set up on this server. The example below shows what it does.'}
              </p>
            </div>
            <div className="chips">
              {f.demo ? (
                <DemoLock what="read your own Slack" onConnect={connect} />
              ) : f.connected ? (
                <>
                  <button className="btn" disabled={!!busy} onClick={loadChannels}>
                    {busy === 'channels' ? <Spin /> : <Hash size={14} />}
                    Pick channels
                  </button>
                  <button className="btn primary" disabled={!!busy || !f.connected.channels.length || !f.has_ai} onClick={read}>
                    {busy === 'read' ? <Spin /> : null}
                    Read the last 90 days
                  </button>
                  <button className="btn plain" disabled={!!busy} onClick={disconnect}>
                    Disconnect
                  </button>
                </>
              ) : (
                <a className={'btn primary' + (f.slack_ready ? '' : ' disabled')} aria-disabled={!f.slack_ready} href={f.slack_ready ? '/auth/slack/start' : undefined}>
                  Connect Slack
                </a>
              )}
            </div>
          </div>
          {f.connected && !f.has_ai && <p className="sub" style={{ margin: '12px 0 0' }}>Reading Slack needs an AI key. Add one in the workspace.</p>}
          {f.live && <p className="sub" style={{ margin: '12px 0 0' }}>On a live account this is part of Enterprise.</p>}
          {channels && (
            <div style={{ marginTop: 20, borderTop: '1px solid var(--hairline-2)', paddingTop: 16 }}>
              {!channels.length && <p className="muted">No channels found. Invite the pricelab app to a channel in Slack first.</p>}
              <div className="chips">
                {channels.map((c) => (
                  <button
                    key={c.id}
                    className={'chip' + (picked.has(c.id) ? ' on' : '')}
                    aria-pressed={picked.has(c.id)}
                    onClick={() => setPicked((s) => {
                      const n = new Set(s)
                      if (n.has(c.id)) n.delete(c.id)
                      else n.add(c.id)
                      return n
                    })}
                  >
                    #{c.name}
                    <span className="n">{c.members}</span>
                  </button>
                ))}
              </div>
              <div className="chips" style={{ marginTop: 16 }}>
                <button className="btn primary" disabled={!!busy || !picked.size} onClick={savePick}>
                  {busy === 'pick' ? <Spin /> : null}
                  Use {picked.size} {picked.size === 1 ? 'channel' : 'channels'}
                </button>
                <button className="btn plain" onClick={() => setChannels(null)}>
                  Cancel
                </button>
              </div>
            </div>
          )}
        </div>

        <div className="section">
          <div className="section-h">
            <div>
              <h2>Notes</h2>
              <p>{notes.length ? `${notes.length} notes. ${held} ${held === 1 ? 'customer is' : 'customers are'} held back from the switch.` : 'Edit any note; pricelab keeps your edits when it reads again.'}</p>
            </div>
            <div className="chips">
              {!f.demo && (
                <button className="btn" onClick={() => { setNotes((ns) => [...ns, { id: `new${ns.length}`, kind: 'price_lock', customer_id: null, customer: 'All customers', summary: '', until: null, channel: 'added by hand', link: null, fictional: false, edited: true }]); setDirty(true) }}>
                  <Plus size={14} /> Add a note
                </button>
              )}
              {!f.demo && dirty && (
                <button className="btn primary" disabled={!!busy} onClick={save}>
                  {busy === 'save' ? <Spin /> : null}
                  Save notes
                </button>
              )}
            </div>
          </div>
          {fictional && (
            <div className="note-bar" role="note" style={{ marginBottom: 16 }}>
              Fictional example. pricelab wrote these Slack messages about the demo customers and read them the same way. No real workspace was read.
            </div>
          )}
          {busy === 'example' || busy === 'read' ? (
            <div className="card pad">
              <Thinking label={busy === 'read' ? 'Reading the picked channels' : 'Reading the example messages'} />
            </div>
          ) : !notes.length ? (
            <Empty
              title="No finance notes yet"
              action={
                <button className="btn" disabled={!!busy || !f.has_ai} onClick={example}>
                  Show a fictional example
                </button>
              }
            >
              {f.connected ? 'Pick channels and read them, or add a note by hand.' : 'Connect Slack, or see what pricelab pulls out of a made-up finance channel.'}
              {!f.has_ai ? ' The example needs an AI key.' : ''}
            </Empty>
          ) : (
            <div className="card table-wrap">
              <table className="ledger notes">
                <thead>
                  <tr>
                    <th>Customer</th>
                    <th>Kind</th>
                    <th>What was agreed</th>
                    <th>Until</th>
                    <th className="hide-sm">Source</th>
                    <th />
                  </tr>
                </thead>
                <tbody>
                  {notes.map((n, i) => (
                    <tr key={n.id}>
                      <td>
                        {f.demo ? (
                          <span className="name">{n.customer}</span>
                        ) : (
                          <select aria-label="Customer" value={n.customer_id ?? ''} onChange={(e) => edit(i, { customer_id: e.target.value || null, customer: customers.data?.find((c) => c.id === e.target.value)?.name ?? 'All customers' })}>
                            <option value="">All customers</option>
                            {(customers.data ?? []).map((c) => (
                              <option key={c.id} value={c.id}>
                                {c.name}
                              </option>
                            ))}
                          </select>
                        )}
                        {holds(n) && <span className="tag warn" style={{ marginTop: 6 }}>Held from the switch</span>}
                      </td>
                      <td>
                        {f.demo ? (
                          kindLabel(n.kind)
                        ) : (
                          <select aria-label="Kind" value={n.kind} onChange={(e) => edit(i, { kind: e.target.value })}>
                            {KINDS.map(([v, l]) => (
                              <option key={v} value={v}>
                                {l}
                              </option>
                            ))}
                          </select>
                        )}
                      </td>
                      <td style={{ minWidth: 240 }}>
                        {f.demo ? n.summary : <input type="text" aria-label="What was agreed" value={n.summary} onChange={(e) => edit(i, { summary: e.target.value })} />}
                      </td>
                      <td className="nowrap">{f.demo ? n.until ?? 'No end date' : <input type="date" aria-label="Until" value={n.until ?? ''} onChange={(e) => edit(i, { until: e.target.value || null })} />}</td>
                      <td className="muted hide-sm">
                        {n.link ? (
                          <a className="link" href={n.link} target="_blank" rel="noreferrer">
                            #{n.channel} <ExternalLink size={12} />
                          </a>
                        ) : n.channel === 'added by hand' ? (
                          'Added by hand'
                        ) : (
                          `#${n.channel}`
                        )}
                        {n.fictional && <span className="meta">Fictional</span>}
                        {n.edited && !n.fictional && <span className="meta">Edited</span>}
                      </td>
                      <td className="r">
                        {!f.demo && (
                          <button className="btn plain small" aria-label="Remove note" onClick={() => { setNotes((ns) => ns.filter((_, j) => j !== i)); setDirty(true) }}>
                            <Trash2 size={14} />
                          </button>
                        )}
                      </td>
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
