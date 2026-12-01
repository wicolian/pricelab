import { useState } from 'react'
import { api, ApiError, type AnalysisResponse, type Component, type PricingModel, type Proposals } from '../api'
import { useApp } from '../App'
import { ArrowRight, Coins, RefreshCw, Tags, Target, TriangleAlert, Users, type LucideIcon } from 'lucide-react'
import { ago, DemoLock, Empty, ErrorBox, Logo, n, Skeleton, Spin, SubNav, unitPrice, usd, useLoad } from '../ui'

function line(c: Component, meters: Record<string, string>) {
  if (c.kind === 'flat') return ['Platform fee', `${usd(c.amount_cents)} / mo`]
  if (c.kind === 'per_seat') return ['Per seat', `${usd(c.amount_cents)} / seat`]
  const name = c.source === 'credits' ? 'Credits' : (meters[c.source ?? ''] ?? c.label)
  if (c.included > 0) return [name, `${n(c.included)} free, then ${unitPrice(c.unit_cents)}`]
  return [name, `${unitPrice(c.unit_cents)} each`]
}

const ICONS: Record<string, LucideIcon> = { seat_overage: Users, credits: Coins, outcome: Target }

function ModelCard({ m, rec, meters, i }: { m: PricingModel; rec: boolean; meters: Record<string, string>; i: number }) {
  const Icon = ICONS[m.id] ?? Tags
  return (
    <div className={'card model' + (rec ? ' rec' : '')} style={{ animation: `rise var(--slow) var(--ease-out) ${i * 60}ms both` }}>
      <div className="model-top">
        <span className="icon-tile">
          <Icon size={20} strokeWidth={1.6} />
        </span>
        {rec && <span className="tag blue">Recommended</span>}
      </div>
      <div>
        <h3>{m.name}</h3>
        <p className="hl">{m.headline}</p>
      </div>
      <ul>
        {m.reasoning.slice(0, 2).map((r, k) => (
          <li key={k}>{r}</li>
        ))}
      </ul>
      {Object.keys(m.credit_rates).length > 0 && (
        <div className="rates">
          {Object.entries(m.credit_rates).map(([k, v]) => (
            <div key={k}>
              <span className="muted">{meters[k] ?? k}</span>
              <b className="num">{v}</b>
            </div>
          ))}
          <span className="sub">Credits per action, 1 credit = {m.credit_cents}c</span>
        </div>
      )}
      {m.risks[0] && (
        <p className="risk">
          <TriangleAlert size={15} strokeWidth={1.7} aria-hidden />
          <span>{m.risks[0]}</span>
        </p>
      )}
    </div>
  )
}

function PriceTable({ models, meters, rec }: { models: PricingModel[]; meters: Record<string, string>; rec: string }) {
  const plans = models[0]?.tiers.map((t) => t.plan) ?? []
  return (
    <div className="card table-wrap">
      <table className="ledger price-table">
        <thead>
          <tr>
            <th>Plan today</th>
            {models.map((m) => {
              const Icon = ICONS[m.id] ?? Tags
              return (
                <th key={m.id} className={m.id === rec ? 'rec' : ''}>
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                    <Icon size={14} strokeWidth={1.7} aria-hidden /> {m.name}
                  </span>
                </th>
              )
            })}
          </tr>
        </thead>
        <tbody>
          {plans.map((plan) => (
            <tr key={plan}>
              <td className="name">{models[0].tiers.find((t) => t.plan === plan)?.name.replace(/ \+ usage$/, '') ?? plan}</td>
              {models.map((m) => {
                const tier = m.tiers.find((t) => t.plan === plan)
                return (
                  <td key={m.id} className={m.id === rec ? 'rec' : ''}>
                    {tier?.components.map((c) => {
                      const [label, price] = line(c, meters)
                      return (
                        <div className="pline" key={c.key}>
                          <span>{label}</span>
                          <span className="num">{price}</span>
                        </div>
                      )
                    })}
                  </td>
                )
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

export default function Models() {
  const { go, refresh, state, connect } = useApp()
  const { data, setData, error, loading, reload } = useLoad(async () => {
    const [p, a] = await Promise.all([
      api<Proposals>('/api/proposals').catch((e) => {
        if (e instanceof ApiError && (e.status === 404 || e.status === 428)) return null
        throw e
      }),
      api<AnalysisResponse>('/api/analysis').catch(() => null),
    ])
    return { p, a }
  }, [state?.account?.id, state?.has_proposals])
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const meters: Record<string, string> = Object.fromEntries((data?.a?.meters ?? []).map((m) => [m.event_name, m.display_name]))

  const generate = async () => {
    setBusy(true)
    setErr(null)
    try {
      const p = await api<Proposals>('/api/proposals', { method: 'POST' })
      setData({ p, a: data?.a ?? null })
      refresh()
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  const p = data?.p
  const nav = (
    <SubNav title="Pricing">
      {p && <span className="sub">{ago(p.generated_at)}</span>}
      {p && !state?.demo && (
        <button className="btn" onClick={generate} disabled={busy}>
          {busy ? <Spin /> : <RefreshCw size={14} strokeWidth={1.8} />}
          {busy ? 'Thinking' : 'Ask again'}
        </button>
      )}
      {p && (
        <button className="btn primary" onClick={() => go('/replay')}>
          Replay on real customers
          <ArrowRight size={15} strokeWidth={1.8} />
        </button>
      )}
    </SubNav>
  )

  if (loading)
    return (
      <>
        {nav}
        <div className="page">
          <div className="grid-3">
            <Skeleton />
            <Skeleton />
            <Skeleton />
          </div>
        </div>
      </>
    )
  if (error)
    return (
      <>
        {nav}
        <div className="page">
          <ErrorBox error={error} retry={reload} />
        </div>
      </>
    )
  if (!data?.a)
    return (
      <>
        {nav}
        <div className="page enter">
          <Empty title="Check margin first" action={<button className="btn primary big" onClick={() => go('/')}>Go to margin</button>}>
            The models are built from your real unit costs and usage.
          </Empty>
        </div>
      </>
    )
  if (!p)
    return (
      <>
        {nav}
        <div className="page enter">
          {err && <ErrorBox error={err} />}
          <Empty
            title="Three ways to price this business"
            action={
              state?.warming ? (
                <span className="sub"><Spin /> Drafting the demo models</span>
              ) : state?.demo ? (
                <DemoLock what="draft pricing models" onConnect={connect} />
              ) : (
                <button className="btn primary big" onClick={generate} disabled={busy}>
                  {busy ? <Spin /> : null}
                  {busy ? 'Reading your numbers' : 'Suggest pricing models'}
                </button>
              )
            }
          >
            Seat plus overage, unified credits and pay per output. Drafted from your unit costs, tuned and explained by AI. Nothing changes in Stripe.
          </Empty>
        </div>
      </>
    )

  const recName = p.models.find((m) => m.id === p.recommended)?.name ?? p.recommended
  return (
    <>
      {nav}
      <div className="page enter">
        <div className="card pad" style={{ display: 'grid', gridTemplateColumns: '44px 1fr', gap: 24, alignItems: 'start', padding: 36 }}>
          <Logo kind="ai" />
          <div>
            <div className="sub">{p.source}</div>
            <h2 style={{ margin: '4px 0 0', font: '600 28px/1.2 var(--display)', letterSpacing: '-0.025em' }}>Start with {recName.charAt(0).toLowerCase() + recName.slice(1)}.</h2>
            <p className="muted" style={{ margin: '10px 0 0', fontSize: 16, maxWidth: 860 }}>
              {p.recommendation.split('. ').slice(0, 2).join('. ').replace(/\.?$/, '.')}
            </p>
          </div>
        </div>
        {err && <ErrorBox error={err} />}
        <div className="grid-3" style={{ marginTop: 32 }}>
          {p.models.map((m, i) => (
            <ModelCard key={m.id} m={m} rec={m.id === p.recommended} meters={meters} i={i} />
          ))}
        </div>
        <div className="section">
          <div className="section-h">
            <div>
              <h2>Price lists</h2>
              <p>What each plan becomes under each model. These go into Stripe when you switch.</p>
            </div>
          </div>
          <PriceTable models={p.models} meters={meters} rec={p.recommended} />
        </div>
        <p className="sub" style={{ marginTop: 32 }}>
          Drafted at about 3x your cost per unit, then tuned by AI inside guard rails. Why credits and outputs beat token passthrough:{' '}
          <a href="https://stripe.com/blog/where-pricing-is-headed" target="_blank" rel="noreferrer">
            Stripe, where pricing is headed
          </a>
          .
        </p>
      </div>
    </>
  )
}
