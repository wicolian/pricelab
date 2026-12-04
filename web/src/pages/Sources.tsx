import { ChevronDown, Play, Terminal } from 'lucide-react'
import { useMemo, useState } from 'react'
import { api, type SourcesData, type SourcesReport, type SourceView } from '../api'
import { useApp } from '../App'
import { ago, DemoLock, Empty, ErrorBox, Logo, n, Skeleton, Spin, SubNav, useLoad } from '../ui'
import Code, { CopyButton, Tokens } from '../Code'

const INIT = 'npx github:wicolian/pricelab init'

/** micros of a dollar to a short money string */
const money = (micros: number) => {
  const v = micros / 1e6
  if (Math.abs(v) >= 1000) return '$' + Math.round(v).toLocaleString('en-US')
  return '$' + v.toFixed(2)
}
const share = (part: number, total: number) => (total > 0 ? Math.round((part / total) * 1000) / 10 : 0)

const stateText: Record<string, [string, string]> = {
  connected: ['Connected', 'on'],
  demo: ['Example data', 'demo'],
  denied: ['Key cannot read usage', 'bad'],
  error: ['Could not read', 'bad'],
  not_set: ['Not connected', ''],
  not_supported: ['No read path yet', ''],
}

const kindText: Record<string, string> = { user: 'tag', api_key: 'API key', project: 'project', workspace: 'workspace' }

function Row({ v }: { v: SourceView }) {
  const [label, cls] = stateText[v.state] ?? [v.state, '']
  return (
    <div className="src-row">
      <Logo kind={v.id} />
      <div className="src-main">
        <h4>{v.name}</h4>
        <p>{v.detail}</p>
        {v.next && <p className="src-next">{v.next}</p>}
        {v.attribution.length > 0 && (
          <div className="src-by">
            <span className="faint">Ties cost by</span>
            {v.attribution.map((a) => (
              <span className="tag" key={a}>
                {a}
              </span>
            ))}
          </div>
        )}
      </div>
      <div className="src-side">
        <span className={'status ' + cls}>{label}</span>
        {v.cost_micros > 0 && <span className="num">{money(v.cost_micros)}</span>}
      </div>
    </div>
  )
}

function CoverageCard({ r }: { r: SourcesReport }) {
  const c = r.coverage
  const matched = c.exact_micros + c.name_micros
  const parts = [
    { key: 'exact', label: 'Matched exactly', v: c.exact_micros, note: 'a tag, a key or project of its own, or Stripe metadata' },
    { key: 'name', label: 'Matched on a name', v: c.name_micros, note: 'a key or project named like the customer; check these' },
    { key: 'alloc', label: 'Shared, split by usage', v: c.allocated_micros, note: 'an estimate: each customer’s share of metered usage' },
    { key: 'none', label: 'Shared, not counted', v: c.unallocated_micros, note: 'no usage to split it by' },
  ].filter((p) => p.v > 0)
  return (
    <div className="card pad cov">
      <div className="cov-head">
        <span className="sub">AI cost in the last 30 days{r.demo ? ', example data' : ''}</span>
        {r.demo && <span className="tag warn">Example data</span>}
      </div>
      {c.total_micros > 0 ? (
        <>
          <div className="cov-big">
            <b className="num">{share(matched, c.total_micros)}%</b>
            <span>
              of {money(c.total_micros)} is matched to a Stripe customer
              {c.allocated_micros > 0 ? `. ${share(c.allocated_micros, c.total_micros)}% is shared and allocated by usage, labelled as an estimate.` : '.'}
            </span>
          </div>
          <div className="cov-bar" role="img" aria-label={parts.map((p) => `${p.label} ${share(p.v, c.total_micros)}%`).join(', ')}>
            {parts.map((p) => (
              <span key={p.key} className={'seg-' + p.key} style={{ width: `${(p.v / c.total_micros) * 100}%` }} />
            ))}
          </div>
          <div className="cov-legend">
            {parts.map((p) => (
              <div key={p.key}>
                <span className={'dot seg-' + p.key} aria-hidden />
                <div>
                  <div>
                    {p.label} <b className="num">{share(p.v, c.total_micros)}%</b> <span className="faint num">{money(p.v)}</span>
                  </div>
                  <div className="sub">{p.note}</div>
                </div>
              </div>
            ))}
          </div>
          <p className="sub cov-foot">
            {n(c.customers_with_cost)} customers carry AI cost.{r.tag_customers > 0 ? ` ${n(r.tag_customers)} are matched by a tag on each request, the most exact way.` : ''}
          </p>
        </>
      ) : (
        <p className="cov-empty">
          No AI cost came back from the providers for the last 30 days. Margin still uses the cost events your app sends, or the cost per unit set on the Workspace page.
        </p>
      )}
    </div>
  )
}

function Mapping({ r }: { r: SourcesReport }) {
  const tagCost = r.by_how_all?.tag ?? 0
  const name = (s: string) => r.providers.find((p) => p.id === s)?.name ?? s
  const total = r.coverage_all.total_micros
  if (!r.rules.length && !r.unmatched.length && !tagCost) return null
  return (
    <div className="section">
      <div className="section-h">
        <div>
          <h2>How cost is tied to customers</h2>
          <p>Best first: a tag on the request, then a key or project of its own. Anything else is shared.</p>
        </div>
      </div>
      <div className="card table-wrap">
        <table className="ledger map">
          <thead>
            <tr>
              <th>Provider cost</th>
              <th>Goes to</th>
              <th>How</th>
              <th className="r">Cost</th>
            </tr>
          </thead>
          <tbody>
            {tagCost > 0 && (
              <tr>
                <td className="name">
                  Requests tagged with the Stripe customer id
                  <span className="meta">{r.providers.filter((p) => p.attribution.includes('tag') && p.cost_micros > 0).map((p) => p.name).join(', ')}</span>
                </td>
                <td>{n(r.tag_customers)} customers, one each</td>
                <td>
                  <span className="tag gain">Exact</span>
                </td>
                <td className="r num">{money(tagCost)}</td>
              </tr>
            )}
            {r.rules.map((x) => (
              <tr key={x.rule.provider + x.rule.id}>
                <td className="name">
                  {x.rule.name || x.rule.id}
                  <span className="meta">
                    {name(x.rule.provider)} {kindText[x.rule.kind]}
                  </span>
                </td>
                <td>
                  {x.rule.customer_name || x.rule.customer}
                  <span className="meta mono">{x.rule.customer}</span>
                </td>
                <td>
                  <span className={'tag ' + (x.rule.how === 'name' ? 'blue' : 'gain')} title={x.how_label}>
                    {x.rule.how === 'name' ? 'Name match, check it' : x.how_label}
                  </span>
                </td>
                <td className="r num">{money(x.cost_micros)}</td>
              </tr>
            ))}
            {r.unmatched.map((u) => (
              <tr key={u.provider + u.id}>
                <td className="name">
                  {u.name || u.id || 'Requests with no customer tag'}
                  <span className="meta">
                    {name(u.provider)} {u.kind ? kindText[u.kind] : ''}
                  </span>
                </td>
                <td className="muted">{r.coverage_all.allocated_micros > 0 ? 'Every customer, by metered usage' : 'Nobody yet'}</td>
                <td>
                  <span className="tag warn">{r.coverage_all.allocated_micros > 0 ? 'Estimate' : 'Not counted'}</span>
                </td>
                <td className="r num">{money(u.cost_micros)}</td>
              </tr>
            ))}
          </tbody>
          {total > 0 && (
            <tfoot>
              <tr>
                <td colSpan={3} className="muted">
                  All provider cost read, {n(Math.round((r.coverage_all.to - r.coverage_all.from) / 86400))} days
                </td>
                <td className="r num">{money(total)}</td>
              </tr>
            </tfoot>
          )}
        </table>
      </div>
    </div>
  )
}

function Snippets({ r }: { r: SourcesReport }) {
  const [on, setOn] = useState(r.snippets[0]?.stack ?? '')
  const s = r.snippets.find((x) => x.stack === on) ?? r.snippets[0]
  if (!s) return null
  return (
    <div className="card">
      <div className="snip-tabs" role="tablist" aria-label="Your stack">
        {r.snippets.map((x) => (
          <button key={x.stack} role="tab" aria-selected={x.stack === s.stack} className={x.stack === s.stack ? 'on' : ''} onClick={() => setOn(x.stack)}>
            <Logo kind={x.stack} sm />
            {x.title}
          </button>
        ))}
      </div>
      <div className="snip-body">
        <Code code={s.code} lang="ts" label={`${s.title} code`} />
        <p className="sub">{s.note}</p>
      </div>
    </div>
  )
}

/** a visitor's own keys, used for one run and never stored */
function ReadNow({ data, onDone }: { data: SourcesData; onDone: (r: SourcesReport) => void }) {
  const { state } = useApp()
  const usable = data.providers.filter((p) => !p.unsupported && (p.id !== 'litellm' || !state?.visitor))
  const [keys, setKeys] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const run = async () => {
    setBusy(true)
    setErr(null)
    try {
      onDone(await api<SourcesReport>('/api/sources/run', { method: 'POST', body: { keys: Object.fromEntries(Object.entries(keys).filter(([, v]) => v.trim())) } }))
      setKeys({})
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(false)
    }
  }
  return (
    <div className="card pad read-now">
      <div className="read-grid">
        {usable.map((p) => (
          <label className="field" key={p.id}>
            <span>{p.name}</span>
            <input
              type="password"
              autoComplete="off"
              spellCheck={false}
              placeholder={state?.visitor ? 'Read only key' : `${p.key_env} from the server, or paste one`}
              value={keys[p.id] ?? ''}
              onChange={(e) => setKeys({ ...keys, [p.id]: e.target.value })}
            />
            <small>{p.hint}.</small>
          </label>
        ))}
      </div>
      {err && <ErrorBox error={err} />}
      <div className="read-foot">
        <span className="sub">Keys are used for this one read and are not stored. pricelab only reads.</span>
        <button className="btn primary" onClick={run} disabled={busy}>
          {busy ? <Spin /> : <Play size={14} strokeWidth={1.8} />}
          Read AI cost
        </button>
      </div>
    </div>
  )
}

export default function Sources() {
  const { state, connect, go } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<SourcesData>('/api/sources'), [state?.account?.id, state?.warming])
  const [more, setMore] = useState(false)
  const [showRead, setShowRead] = useState(false)
  const r = data?.report ?? null

  const groups = useMemo(() => {
    if (!r) return { live: [] as SourceView[], off: [] as SourceView[] }
    const order = ['connected', 'demo', 'denied', 'error']
    const live = r.providers.filter((p) => order.includes(p.state)).sort((a, b) => order.indexOf(a.state) - order.indexOf(b.state) || b.cost_micros - a.cost_micros)
    const off = r.providers.filter((p) => !order.includes(p.state))
    return { live, off }
  }, [r])

  if (!state?.connected)
    return (
      <>
        <SubNav title="Data sources" />
        <div className="page enter">
          <Empty title="Connect a Stripe sandbox first" action={<button className="btn primary big" onClick={connect}>Connect Stripe</button>}>
            Data sources ties your AI provider cost to Stripe customers, so pricelab needs the customers first.
          </Empty>
        </div>
      </>
    )

  const setReport = (rep: SourcesReport) => {
    if (data) setData({ ...data, report: rep })
    setShowRead(false)
  }
  const action = state.demo ? null : (
    <button className="btn" onClick={() => setShowRead((s) => !s)}>
      <Play size={14} strokeWidth={1.8} />
      {r ? 'Read again' : 'Read AI cost'}
    </button>
  )

  return (
    <>
      <SubNav title="Data sources">
        {r && r.coverage.total_micros > 0 && (
          <button className="btn primary" onClick={() => go('/')}>
            See margin
          </button>
        )}
      </SubNav>
      <div className="page enter">
        {loading && <Skeleton rows={8} />}
        {error && <ErrorBox error={error} retry={reload} />}
        {data && (
          <>
            <div className="section-h" style={{ marginBottom: 32 }}>
              <div>
                <h2 className="lead">Where your AI cost per customer comes from.</h2>
                <p className="lead-sub">
                  pricelab reads cost from your AI providers' own usage APIs and ties each dollar to a Stripe customer. Read only, and every call shows under the hood.
                </p>
              </div>
            </div>

            {state.demo && r && (
              <div className="note-bar" role="note">
                <b>Example data.</b> {r.note}
              </div>
            )}
            {state.warming && !r && (
              <div className="card pad muted" style={{ display: 'flex', gap: 12, alignItems: 'center' }}>
                <Spin /> Loading the demo data
              </div>
            )}

            {!r && !state.warming && (
              <Empty title="No AI cost read yet" action={action}>
                Run <code className="inline">{INIT}</code> in your app's folder. It finds your keys, matches cost to customers and sets up collection. Or read the
                providers from here.
              </Empty>
            )}

            {showRead && !state.demo && (
              <div className="section" style={{ marginTop: 24 }}>
                <ReadNow data={data} onDone={setReport} />
              </div>
            )}

            {r && (
              <>
                <CoverageCard r={r} />

                <div className="section">
                  <div className="section-h">
                    <div>
                      <h2>Connections</h2>
                      <p>
                        Read {ago(r.generated_at)}. {r.schedule === 'Off' ? 'Collection runs when you read again.' : `${r.schedule}.`}
                      </p>
                    </div>
                    {state.demo ? <DemoLock what="read your own AI providers" onConnect={connect} /> : action}
                  </div>
                  <div className="card">
                    <div className="src-group">Billing</div>
                    <Row v={r.stripe} />
                    <Row v={r.metronome} />
                    <div className="src-group">AI providers</div>
                    {groups.live.length === 0 && <div className="src-row-empty muted">No AI provider is connected yet.</div>}
                    {groups.live.map((v) => (
                      <Row v={v} key={v.id} />
                    ))}
                    {groups.off.length > 0 && (
                      <>
                        <button className="src-more" aria-expanded={more} onClick={() => setMore((m) => !m)}>
                          <ChevronDown size={15} strokeWidth={1.7} style={{ transform: more ? 'rotate(180deg)' : undefined }} />
                          {more ? 'Hide' : 'Show'} {groups.off.length} not connected
                        </button>
                        {more && groups.off.map((v) => <Row v={v} key={v.id} />)}
                      </>
                    )}
                  </div>
                </div>

                <Mapping r={r} />

                <div className="section">
                  <div className="section-h">
                    <div>
                      <h2>Close the gap in your code</h2>
                      <p>Tag each AI call with the Stripe customer id. Shared cost then becomes exact cost.</p>
                    </div>
                  </div>
                  {r.gaps.length > 0 && (
                    <ol className="gaps">
                      {r.gaps.map((g) => (
                        <li key={g}>{g}</li>
                      ))}
                    </ol>
                  )}
                  <Snippets r={r} />
                </div>

                <div className="section">
                  <div className="section-h">
                    <div>
                      <h2>Set it up on your machine</h2>
                      <p>One command finds your keys, writes a config you can review (no keys in it) and backfills 90 days.</p>
                    </div>
                  </div>
                  <div className="card pad cmd">
                    <Terminal size={16} strokeWidth={1.6} aria-hidden />
                    <code className="code-tokens">
                      <Tokens code={INIT} lang="bash" />
                    </code>
                    <CopyButton text={INIT} label="command" />
                  </div>
                  {r.config && (
                    <details className="cfg">
                      <summary>pricelab.config.json from the last run</summary>
                      <Code code={r.config} lang="json" label="config" />
                    </details>
                  )}
                </div>
              </>
            )}
          </>
        )}
      </div>
    </>
  )
}
