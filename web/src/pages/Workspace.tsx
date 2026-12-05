import { Database, KeyRound } from 'lucide-react'
import { useEffect, useState } from 'react'
import { api, type WorkspaceInfo } from '../api'
import { useApp } from '../App'
import { ago, Empty, ErrorBox, Fold, Logo, n, Skeleton, Spin, SubNav, targetMargin, unitPrice, useLoad, usePoll } from '../ui'
import Code from '../Code'

type Seed = { status: string; lines: string[]; started_at: number }

function priceText(p: WorkspaceInfo['catalogue'][number]['prices'][number], meters: WorkspaceInfo['meters']) {
  const cur = (p.currency || 'usd').toUpperCase()
  const amt = p.unit_amount != null ? (p.unit_amount / 100).toLocaleString('en-US', { style: 'currency', currency: cur }) : p.unit_amount_decimal ? unitPrice(+p.unit_amount_decimal) : 'Tiered'
  const per = p.interval ? ` / ${p.interval}` : ' once'
  if (p.usage_type === 'metered') {
    const m = meters.find((x) => x.id === p.meter)
    return `${p.billing_scheme === 'tiered' ? 'tiered' : amt} per unit, metered${m ? ` by ${m.name}` : ''}`
  }
  return `${amt}${per}`
}

export default function Workspace() {
  const { state, go, toast, connect, refresh } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<WorkspaceInfo>('/api/workspace'), [state?.account?.id])
  const [costs, setCosts] = useState<Record<string, string>>({})
  const [saving, setSaving] = useState(false)
  const [seed, setSeed] = useState<Seed | null>(null)
  const [err, setErr] = useState<string | null>(null)

  useEffect(() => {
    if (data) setCosts(Object.fromEntries(Object.entries(data.unit_costs).map(([k, v]) => [k, String(v)])))
  }, [data])
  useEffect(() => {
    api<Seed>('/api/seed').then(setSeed).catch(() => {})
  }, [state?.account?.id])
  usePoll(
    () => api<Seed>('/api/seed'),
    (v) => {
      setSeed(v)
      if (v.status === 'done') {
        toast('Demo business ready. Margin is checked.')
        refresh()
        reload()
      }
    },
    seed?.status === 'running',
    1500,
  )

  if (!state?.connected)
    return (
      <>
        <SubNav title="Connections" />
        <div className="page enter">
          <Empty title="Connect a Stripe sandbox to start" action={<button className="btn primary big" onClick={connect}>Connect Stripe</button>}>
            Paste a sandbox secret key. pricelab imports your products, prices, meters, customers and invoices. Add Metronome and an OpenAI key if you have them.
          </Empty>
        </div>
      </>
    )

  const startSeed = async () => {
    setErr(null)
    try {
      setSeed(await api<Seed>('/api/seed', { method: 'POST' }))
    } catch (e) {
      setErr((e as Error).message)
    }
  }
  const saveCosts = async () => {
    if (!data) return
    setSaving(true)
    try {
      const body = Object.fromEntries(Object.entries(costs).filter(([, v]) => v !== '').map(([k, v]) => [k, Number(v)]))
      await api('/api/unit-costs', { method: 'POST', body })
      setData({ ...data, unit_costs: body })
      toast('Saved. Months without cost events now use these.')
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setSaving(false)
    }
  }

  const empty = data && data.catalogue.length === 0 && !data.customers
  return (
    <>
      <SubNav title="Connections">
        {data?.synced_at ? (
          <button className="btn primary" onClick={() => go('/')}>
            See margin
          </button>
        ) : (
          !empty && (
            <button className="btn primary" onClick={() => go('/')}>
              Check margin
            </button>
          )
        )}
      </SubNav>
      <div className="page enter">
        {loading && <Skeleton rows={8} />}
        {error && <ErrorBox error={error} retry={reload} />}
        {err && <ErrorBox error={err} />}
        {data && (
          <>
            <div className="page-intro">
              <h2 className="lead">{data.account.name}</h2>
              <p className="lead-sub">
                {n(data.catalogue.length)} products, {n(data.meters.length)} meters
                {data.customers != null ? `, ${n(data.customers)} customers` : ''} imported from Stripe
                {data.synced_at ? `, checked ${ago(data.synced_at)}` : ''}.
              </p>
            </div>

            <div className="section">
              <div className="section-h">
                <div>
                  <h2>Connected</h2>
                  <p>What pricelab reads and writes.</p>
                </div>
                {!state?.demo && (
                  <button className="btn" onClick={connect}>
                    <KeyRound size={14} strokeWidth={1.8} />
                    Change keys
                  </button>
                )}
              </div>
              <div className="card">
                <div className="src-group">Billing</div>
                <div className="conn">
                  <Logo kind="stripe" />
                  <div>
                    <h4>Stripe</h4>
                    <p>Reads customers, invoices and usage. Writes only when you switch, and the switch lists every object first.</p>
                  </div>
                  <span className="status on">{data.account.id}</span>
                </div>
                <div className="conn">
                  <Logo kind="metronome" />
                  <div>
                    <h4>Metronome</h4>
                    <p>Keeps AI cost per token and model, and rate cards for contract deals.</p>
                  </div>
                  <span className={'status' + (data.metronome ? ' on' : '')}>{data.metronome ? 'Connected' : 'Not connected'}</span>
                </div>
                <div className="src-group">AI provider</div>
                <div className="conn">
                  <Logo kind="ai" />
                  <div>
                    <h4>OpenAI: writes pricing ideas</h4>
                    <p>Drafts and explains three pricing models. It does not tell pricelab what AI costs you: set that under AI cost per unit below.</p>
                  </div>
                  <span className={'status' + (data.llm ? ' on' : '')}>{data.llm ? data.llm.model : 'Drafts without AI'}</span>
                </div>
                <div className="src-group">Finance context</div>
                <div className="conn">
                  <Logo kind="slack" />
                  <div>
                    <h4>Slack</h4>
                    <p>Reads price locks and deals, so the switch skips those customers.</p>
                  </div>
                  <a className="status link" href="/finance">
                    Set up
                  </a>
                </div>
              </div>
            </div>

            {empty ? (
              <div className="section">
                <Empty
                  title="This sandbox is empty"
                  action={
                    seed?.status === 'running' ? null : (
                      <button className="btn primary big" onClick={startSeed}>
                        <Database size={16} strokeWidth={1.8} />
                        Build the demo business here
                      </button>
                    )
                  }
                >
                  pricelab can build pipwick, a fictional AI coding assistant: 45 software teams on 15 test clocks, 90 days of real invoices and meter usage,
                  a few customers losing money, three failed payments. It takes about six minutes.
                </Empty>
              </div>
            ) : null}
            {seed && seed.status && seed.status !== '' && (
              <div className="section">
                <div className="section-h">
                  <div>
                    <h2>{seed.status === 'running' ? 'Building the demo business' : seed.status === 'done' ? 'Demo business ready' : 'Demo build stopped'}</h2>
                    <p>Test clocks walk forward a month at a time while usage lands on billing meters.</p>
                  </div>
                  {seed.status === 'running' && <Spin />}
                </div>
                <div className="card">
                  <div className="progress" style={{ margin: '20px 28px 4px' }}>
                    <div style={{ width: `${Math.min(100, (seed.lines.filter((l) => l.includes('month')).length / 45) * 100)}%` }} />
                  </div>
                  <div className="log">
                    {seed.lines.slice(-6).reverse().map((l, i) => (
                      <div className="row" key={l + i}>
                        <Logo kind="stripe" sm />
                        <span>{l.replace(/^seed: /, '')}</span>
                        <span />
                      </div>
                    ))}
                  </div>
                </div>
              </div>
            )}

            {data.catalogue.length > 0 && (
              <Fold title="Your catalogue" hint={`${n(data.catalogue.length)} products and their prices, straight from Stripe.`}>
                <div className="card table-wrap">
                  <table className="ledger">
                    <thead>
                      <tr>
                        <th>Product</th>
                        <th>Prices</th>
                        <th className="r">Source</th>
                      </tr>
                    </thead>
                    <tbody>
                      {data.catalogue.map((p) => (
                        <tr key={p.id}>
                          <td className="name">
                            {p.name}
                            {p.description && <span className="meta">{p.description}</span>}
                          </td>
                          <td className="muted">
                            {p.prices.length === 0 ? 'No active prices' : p.prices.map((x) => priceText(x, data.meters)).join(', ')}
                          </td>
                          <td className="r">{p.by_pricelab ? <span className="tag blue">Made by pricelab</span> : <span className="tag">Yours</span>}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </Fold>
            )}

            {data.meters.length > 0 && (
              <Fold
                open={data.cost_events === 0}
                title="AI cost per unit"
                hint={
                  data.cost_events > 0
                    ? `${n(data.cost_events)} cost events reported. Set a cost here only for meters your app does not report.`
                    : 'No cost events yet. Tell pricelab what one unit of each meter costs you, or send cost events from your app.'
                }
              >
                <div className="card">
                  {data.meters.map((m) => (
                    <div className="row-item" key={m.id}>
                      <div>
                        <div style={{ fontWeight: 600 }}>{m.name}</div>
                        <div className="sub mono">{m.event_name}</div>
                      </div>
                      <label className="sub unit-cost">
                        Cents per unit
                        <input
                          type="number"
                          min={0}
                          step={0.1}
                          placeholder="0"
                          disabled={state?.demo}
                          value={costs[m.event_name] ?? ''}
                          onChange={(e) => setCosts({ ...costs, [m.event_name]: e.target.value })}
                        />
                      </label>
                    </div>
                  ))}
                </div>
                <p className="sub" style={{ marginTop: 12 }}>
                  Pricing drafts charge about {state?.markup ?? '3x'} these costs, for your {targetMargin(state)}% target margin.{' '}
                  <a className="link" href="/models" onClick={(e) => { e.preventDefault(); go('/models') }}>
                    Change the target
                  </a>
                </p>
                <Code lang="bash" label="command" style={{ marginTop: 16 }} code={`# send real ai cost from your app (one row per call or per batch)
curl -X POST ${location.origin}/api/cost-events \\
  -H 'content-type: application/json'${data.ingest_token ? " \\\n  -H 'authorization: Bearer $PRICELAB_INGEST_TOKEN'" : ''} \\
  -d '[{"id":"call_123","customer":"cus_...","feature":"${data.meters[0]?.event_name ?? 'your_meter'}","model":"gpt-6-luna","input_tokens":900,"output_tokens":300,"cost_micros":4200,"ts":${Math.floor(Date.now() / 1000)}}]'`} />
                {!state?.demo && (
                  <div style={{ marginTop: 16 }}>
                    <button className="btn primary" onClick={saveCosts} disabled={saving}>
                      {saving ? <Spin /> : null}
                      Save costs
                    </button>
                  </div>
                )}
              </Fold>
            )}
          </>
        )}
      </div>
    </>
  )
}
