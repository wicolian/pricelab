import { useRef, useState } from 'react'
import { api, ApiError, type AiSource, type AnalysisResponse, type Claim, type Component, type PricingModel, type Proposals, type TargetMargin } from '../api'
import { useApp } from '../App'
import { ArrowRight, Coins, Globe2, Lock, RefreshCw, Tags, Target, TriangleAlert, Users, type LucideIcon } from 'lucide-react'
import { ago, DemoLock, Empty, ErrorBox, Fold, Logo, MenuItem, More, n, Skeleton, Spin, SubNav, unitPrice, usd, useLoad } from '../ui'
import { aborted, AiClaims, AiFoot, revealAll, streamPost, Thinking, useReplay, Workings, type AiStatus } from '../ai'
import PricingContextPanel from './PricingContext'
import LocalPricesSheet from '../LocalPrices'

function line(c: Component, meters: Record<string, string>) {
  if (c.kind === 'flat') return ['Platform fee', `${usd(c.amount_cents)} / mo`]
  if (c.kind === 'per_seat') return ['Per seat', `${usd(c.amount_cents)} / seat`]
  const name = c.source === 'credits' ? 'Credits' : (meters[c.source ?? ''] ?? c.label)
  if (c.included > 0) return [name, `${n(c.included)} free, then ${unitPrice(c.unit_cents)}`]
  return [name, `${unitPrice(c.unit_cents)} each`]
}

const ICONS: Record<string, LucideIcon> = { seat_overage: Users, credits: Coins, outcome: Target }

const IDS = ['seat_overage', 'credits', 'outcome']
const NAMES: Record<string, string> = { seat_overage: 'Seat plus overage', credits: 'Unified credits', outcome: 'Pay per output' }

/** the text parts of a model while it streams, or after */
type ModelText = { id: string; name: string; headline: string; explain: Claim[]; risks: string[] }

/** shown when pricing stopped for lack of AI cost: set it right here, then run again */
function CostFix({ meters, demo, onSaved, go }: { meters: Record<string, string>; demo?: boolean; onSaved: () => void; go: (to: string) => void }) {
  const [costs, setCosts] = useState<Record<string, string>>({})
  const [saving, setSaving] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const ids = Object.keys(meters)
  const filled = Object.values(costs).some((v) => v !== '' && Number(v) > 0)
  const save = async () => {
    setSaving(true)
    setErr(null)
    try {
      const body = Object.fromEntries(Object.entries(costs).filter(([, v]) => v !== '').map(([k, v]) => [k, Number(v)]))
      await api('/api/unit-costs', { method: 'POST', body })
      onSaved()
    } catch (e) {
      setErr(e instanceof Error ? e.message : 'Could not save the costs.')
    } finally {
      setSaving(false)
    }
  }
  return (
    <div className="cost-fix">
      <p className="sub">What does one unit of each meter cost you in AI? A rough number is fine; you can change it later.</p>
      {ids.length === 0 ? (
        <a className="link" href="/workspace" onClick={(e) => { e.preventDefault(); go('/workspace') }}>
          Set AI cost on the Connections page
        </a>
      ) : (
        <>
          {ids.map((id) => (
            <label className="sub unit-cost" key={id}>
              <span className="cost-fix-name">{meters[id]}</span>
              Cents per unit
              <input type="number" min={0} step={0.1} placeholder="0" disabled={demo} value={costs[id] ?? ''} onChange={(e) => setCosts({ ...costs, [id]: e.target.value })} />
            </label>
          ))}
          {err && <p className="sub bad">{err}</p>}
          <button className="btn primary small" onClick={save} disabled={demo || saving || !filled}>
            {saving ? <Spin /> : null}
            Save cost and draft prices
          </button>
        </>
      )}
    </div>
  )
}

function ModelCard({ m, text, rec, meters, i, sources, status, writing }: { m?: PricingModel; text: ModelText; rec: boolean; meters: Record<string, string>; i: number; sources: AiSource[]; status: AiStatus; writing: boolean }) {
  const Icon = ICONS[text.id] ?? Tags
  const claims = text.explain.length || status !== 'done' ? text.explain : (m?.reasoning ?? []).slice(0, 3).map((r) => ({ text: r, sources: [] }))
  return (
    <div className={'card model' + (rec ? ' rec' : '')} style={{ animation: `rise var(--slow) var(--ease-out) ${i * 60}ms both` }}>
      <div className="model-top">
        <span className="icon-tile">
          <Icon size={20} strokeWidth={1.6} />
        </span>
        {rec && <span className="tag blue">Recommended</span>}
      </div>
      <div>
        <h3>{text.name || NAMES[text.id]}</h3>
        <p className="hl">{text.headline || (status === 'done' ? '' : '\u00a0')}</p>
      </div>
      {claims.length ? (
        status === 'done' && claims.length > 1 ? (
          <>
            <AiClaims claims={claims.slice(0, 1)} sources={sources} status="done" />
            <Fold className="bare claims-more" title={`${claims.length - 1} more ${claims.length === 2 ? 'reason' : 'reasons'}`}>
              <AiClaims claims={claims.slice(1)} sources={sources} status="done" />
            </Fold>
          </>
        ) : (
          <AiClaims claims={claims} sources={sources} status={status === 'streaming' && !writing ? 'done' : status} />
        )
      ) : status !== 'done' ? <Thinking label="Waiting for its turn" /> : null}
      {m && status === 'done' && Object.keys(m.credit_rates).length > 0 && (
        <div className="rates">
          {Object.entries(m.credit_rates).map(([k, v]) => (
            <div key={k}>
              <span className="muted">{meters[k] ?? k}</span>
              <b className="num">{v}</b>
            </div>
          ))}
          <span className="sub">Credits per action, 1 credit = {unitPrice(m.credit_cents)}</span>
        </div>
      )}
      {text.risks[0] && (
        <p className="risk">
          <TriangleAlert size={15} strokeWidth={1.7} aria-hidden />
          <span>{text.risks[0]}</span>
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

type Run = { status: AiStatus; stage: string; partial: any; error?: string }

/** the streamed json, read as the model texts so far */
function partialTexts(v: any): { recommended: string; recommendation: string; models: ModelText[] } {
  const models: any[] = Array.isArray(v?.models) ? v.models : []
  return {
    recommended: typeof v?.recommended === 'string' ? v.recommended : '',
    recommendation: typeof v?.recommendation === 'string' ? v.recommendation : '',
    models: IDS.map((id) => {
      const m = models.find((x) => x?.id === id) ?? {}
      return {
        id,
        name: typeof m.name === 'string' ? m.name : '',
        headline: typeof m.headline === 'string' ? m.headline : '',
        explain: (Array.isArray(m.explain) ? m.explain : []).filter((c: any) => typeof c?.text === 'string').map((c: any) => ({ text: c.text, sources: Array.isArray(c.sources) ? c.sources : [] })),
        risks: (Array.isArray(m.risks) ? m.risks : []).filter((r: any) => typeof r === 'string'),
      }
    }),
  }
}

const MARGINS = [50, 60, 67, 75, 80]

/** how many times the ai cost a unit is priced at: 3x, 2.5x, 5x (same rounding as the server) */
function markup(pct: number) {
  const x = Math.round(10 / ((100 - pct) / 100)) / 10
  return `${x}x`
}

/** the margin the drafts aim for. it changes the next draft, never the models already on screen */
function MarginControl({ m, busy, onPick, onRedraft, redrafting, hasModels }: { m: TargetMargin; busy: boolean; onPick: (pct: number) => void; onRedraft: () => void; redrafting: boolean; hasModels: boolean }) {
  const options = MARGINS.includes(m.target_margin_pct) ? MARGINS : [...MARGINS, m.target_margin_pct].sort((a, b) => a - b)
  return (
    <div className="card pad margin-card">
      <div className="margin-copy">
        <h3 id="margin-label">Target margin on AI usage</h3>
        <p className="sub">
          Prices are drafted at about <b className="num">{markup(m.target_margin_pct)}</b> what AI costs you.
        </p>
      </div>
      <div className="seg margin-seg" role="radiogroup" aria-labelledby="margin-label">
        {options.map((v) => (
          <button
            key={v}
            role="radio"
            aria-checked={v === m.target_margin_pct}
            className={v === m.target_margin_pct ? 'on' : ''}
            disabled={m.demo || busy}
            onClick={() => v !== m.target_margin_pct && onPick(v)}
          >
            <span className="num">{v}%</span>
          </button>
        ))}
      </div>
      {m.demo ? (
        <p className="margin-foot sub">
          <Lock size={13} strokeWidth={1.7} aria-hidden />
          <span>View only on the demo. Connect your own sandbox to set your margin.</span>
        </p>
      ) : m.stale && hasModels && m.drafted_at_pct != null ? (
        <p className="margin-foot sub">
          <span>
            The models below were drafted at <span className="num">{m.drafted_at_pct}%</span>.
          </span>
          <button className="btn" onClick={onRedraft} disabled={redrafting}>
            {redrafting ? 'Drafting' : `Redraft at ${m.target_margin_pct}%`}
          </button>
        </p>
      ) : null}
    </div>
  )
}

export default function Models() {
  const { go, refresh, state, connect, toast } = useApp()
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
  const [run, setRun] = useState<Run | null>(null)
  const [stale, setStale] = useState(false)
  const [local, setLocal] = useState(false)
  const margin = useLoad(() => api<TargetMargin>('/api/target-margin').catch(() => null), [state?.account?.id])
  const [savingMargin, setSavingMargin] = useState(false)
  const pickMargin = async (pct: number) => {
    const before = margin.data
    if (!before) return
    // registered at once: the line and the chosen option move before the server answers
    margin.setData({ ...before, target_margin_pct: pct, stale: before.drafted_at_pct != null && before.drafted_at_pct !== pct })
    setSavingMargin(true)
    try {
      margin.setData(await api<TargetMargin>('/api/target-margin', { method: 'POST', body: { target_margin_pct: pct } }))
      refresh()
    } catch (e) {
      margin.setData(before)
      toast((e as Error).message)
    } finally {
      setSavingMargin(false)
    }
  }
  const ctrl = useRef<AbortController | null>(null)
  const meters: Record<string, string> = Object.fromEntries((data?.a?.meters ?? []).map((m) => [m.event_name, m.display_name]))
  const demo = !!state?.demo
  const p = data?.p
  // the demo's answer is stored; it replays with the same streaming look, in about 1.5 seconds
  const replay = useReplay(demo && !!p, 1500)

  const generate = async () => {
    ctrl.current?.abort()
    ctrl.current = new AbortController()
    setRun({ status: 'thinking', stage: 'Reading your numbers', partial: null })
    let finished = false
    try {
      await streamPost(
        '/api/proposals/stream',
        null,
        (ev, d) => {
          if (ev === 'stage') setRun((r) => r && { ...r, stage: d.label })
          if (ev === 'partial') setRun((r) => r && { ...r, status: 'streaming', partial: d })
          if (ev === 'error') {
            finished = true
            setRun((r) => r && { ...r, status: 'error', error: d.message })
          }
          if (ev === 'done') {
            finished = true
            setData({ p: d, a: data?.a ?? null })
            margin.reload()
            setRun(null)
            setStale(false)
            refresh()
          }
        },
        ctrl.current.signal,
      )
      if (!finished) setRun((r) => r && { ...r, status: 'error', error: 'The connection closed before the answer finished.' })
    } catch (e) {
      if (aborted(e)) setRun((r) => r && { ...r, status: 'stopped' })
      else setRun((r) => r && { ...r, status: 'error', error: (e as Error).message })
    }
  }
  const stop = () => ctrl.current?.abort()
  const live = run && (run.status === 'thinking' || run.status === 'streaming')

  const nav = (
    <SubNav title="Pricing">
      {p && <span className="sub">{ago(p.generated_at)}</span>}
      {p && (
        <More>
          {!demo && (
            <MenuItem icon={RefreshCw} onClick={generate} disabled={!!live}>
              {live ? 'Writing' : 'Ask the AI again'}
            </MenuItem>
          )}
          <MenuItem icon={Globe2} onClick={() => setLocal(true)}>
            Local prices by country
          </MenuItem>
        </More>
      )}
      {p && (
        <button className="btn primary" onClick={() => go('/replay')}>
          Replay on real customers
          <ArrowRight size={15} strokeWidth={1.8} />
        </button>
      )}
      {local && <LocalPricesSheet onClose={() => setLocal(false)} toast={toast} onDraft={() => setLocal(false)} />}
    </SubNav>
  )
  const context = <PricingContextPanel demo={demo} onConnect={connect} onChanged={() => setStale(true)} />
  const marginControl = margin.data && (
    <MarginControl m={margin.data} busy={savingMargin} onPick={pickMargin} onRedraft={generate} redrafting={!!live} hasModels={!!p} />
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

  // the text on screen: the stream while it runs, the stored answer after (replayed in the demo)
  const sources: AiSource[] = p?.sources ?? []
  let status: AiStatus = 'done'
  let rec = p?.recommended ?? ''
  let recText = p?.recommendation ?? ''
  let texts: ModelText[] = (p?.models ?? []).map((m) => ({ id: m.id, name: m.name, headline: m.headline, explain: m.explain ?? [], risks: m.risks }))
  if (run) {
    const t = partialTexts(run.partial)
    status = run.status
    rec = t.recommended || rec
    recText = t.recommendation
    texts = t.models
  } else if (replay < 1) {
    status = 'streaming'
    const flat = [recText, ...texts.flatMap((m) => [m.headline, ...m.explain.map((c) => c.text), ...m.risks])]
    const cut = revealAll(flat, replay)
    let k = 0
    recText = cut[k++]
    texts = texts.map((m) => ({
      ...m,
      headline: cut[k++],
      explain: m.explain.map((c) => ({ ...c, text: cut[k++] })).filter((c) => c.text),
      risks: m.risks.map(() => cut[k++]).filter(Boolean),
    }))
  }

  if (!p && !run)
    return (
      <>
        {nav}
        <div className="page enter">
          <Empty
            title="Three ways to price this business"
            action={
              state?.warming ? (
                <span className="sub">
                  <Spin /> Drafting the demo models
                </span>
              ) : demo ? (
                <DemoLock what="draft pricing models" onConnect={connect} />
              ) : (
                <button className="btn primary big" onClick={generate}>
                  Suggest pricing models
                </button>
              )
            }
          >
            Seat plus overage, unified credits and pay per output. Drafted from your unit costs, tuned and explained by AI against your pricing page. Nothing changes in Stripe.
          </Empty>
          {marginControl}
          {context}
        </div>
      </>
    )

  // only the block being written right now carries the caret: the last one with text
  const filled = (t: ModelText) => !!(t.headline || t.explain.length || t.risks.length)
  const writing = status === 'streaming' ? (texts.map(filled).lastIndexOf(true) >= 0 ? texts[texts.map(filled).lastIndexOf(true)].id : 'rec') : ''

  const recName = texts.find((m) => m.id === rec)?.name || p?.models.find((m) => m.id === rec)?.name || NAMES[rec] || ''
  return (
    <>
      {nav}
      <div className="page enter">
        {stale && !run && !demo && (
          <div className="note-bar action">
            The business context changed. Open the menu next to <b>Replay on real customers</b> and pick <b>Ask the AI again</b> to explain the models against it.
          </div>
        )}
        <div className="card pad rec-card">
          <Logo kind="ai" />
          <div style={{ minWidth: 0 }}>
            <div className="sub">{run ? (run.status === 'thinking' ? 'Working' : 'Writing') : p?.source}</div>
            {run?.status === 'thinking' && !recText ? (
              <Thinking label={run.stage} />
            ) : (
              <>
                <h2 className="rec-h">{recName ? `Start with ${recName.charAt(0).toLowerCase() + recName.slice(1)}.` : '\u00a0'}</h2>
                <AiClaims claims={recText ? [{ text: recText, sources: [] }] : []} sources={sources} status={status === 'streaming' && writing !== 'rec' ? 'done' : status} />
              </>
            )}
            {run && <AiFoot status={run.status} error={run.error} onStop={stop} onRetry={generate} kept={!!run.partial} />}
            {run?.status === 'error' && /needs AI cost/.test(run.error ?? '') && <CostFix meters={meters} demo={state?.demo} go={go} onSaved={generate} />}
          </div>
        </div>
        <div className="grid-3" style={{ marginTop: 32 }}>
          {texts.map((t, i) => (
            <ModelCard key={t.id} m={p?.models.find((m) => m.id === t.id)} text={t} rec={t.id === rec} meters={meters} i={i} sources={sources} status={status} writing={writing === t.id} />
          ))}
        </div>
        {marginControl}
        {p && !run && (
          <Workings facts={p.facts ?? []} sources={sources} dropped={p.dropped} model={p.source.includes(' via ') ? p.source : undefined} />
        )}
        {p && (
          <Fold title="Price lists" hint="What each plan becomes under each model. These go into Stripe when you switch.">
            <PriceTable models={p.models} meters={meters} rec={p.recommended} />
          </Fold>
        )}
        <Fold title="Business context" hint="Your pricing page and competitors, read by AI. The models are explained against it.">
          <PricingContextPanel demo={demo} onConnect={connect} onChanged={() => setStale(true)} bare />
        </Fold>
        <p className="sub" style={{ marginTop: 32 }}>
          Drafted at about {markup(p?.target_margin_pct ?? 67)} your cost per unit, then tuned by AI inside guard rails. Why credits and outputs beat token passthrough:{' '}
          <a href="https://stripe.com/blog/where-pricing-is-headed" target="_blank" rel="noreferrer">
            Stripe, where pricing is headed
          </a>
          .
        </p>
      </div>
    </>
  )
}
