import { useEffect, useMemo, useState } from 'react'
import { api, ApiError, type AnalysisResponse, type AuthStatus, type Proposals, type Replay, type SwitchRun } from '../api'
import { useApp } from '../App'
import { ArrowRightLeft, Check, ClipboardCheck, ExternalLink, Info, Lock, Mail, ShieldCheck } from 'lucide-react'
import EmailsSheet from '../Emails'
import { Count, day, DemoLock, Empty, ErrorBox, Fold, Logo, MenuItem, More, pct, plainReason, Skeleton, Spin, SubNav, targetMargin, usd, useLoad, usePoll } from '../ui'
import Code from '../Code'

const count = (k: number, word: string) => `${k} ${word}${k === 1 ? '' : 's'}`

type Hold = { summary: string; until: string | null; channel: string; link: string | null; fictional: boolean; kind: string }
type Guard = { rule: string; detail: string }
type Rule = { id: string; title: string; detail: string }
type PlanRow = { id: string; name: string; plan_name: string; old: number; next: number; capped: number | null; margin_after: number; movable: boolean; scheduled: boolean; hold: Hold | null; guard: Guard | null; switch_at: number }
type Plan = { rows: PlanRow[]; stale: boolean; rules: Rule[] }
type GuardLog = { at: number; customer: string; name: string; rule: string; detail: string; model: string; source: string; fact?: string | null }
type GuardRule = { id: string; title: string; detail: string }
const RULE_NAME: Record<string, string> = { max_increase: 'Max 50% increase', price_cap: '$2,000 cap', notice: '30 days notice', dispute: 'Open dispute', unpaid: 'Unpaid invoice', unchecked: 'Not checked' }

export default function Switch() {
  const { go, refresh, toast, state, connect } = useApp()
  const target = targetMargin(state)
  const { data, setData, error, loading, reload } = useLoad(async () => {
    const [p, r, a, run] = await Promise.all([
      api<Proposals>('/api/proposals').catch((e) => {
        if (e instanceof ApiError && (e.status === 404 || e.status === 428)) return null
        throw e
      }),
      api<Replay>('/api/replay').catch(() => null),
      api<AnalysisResponse>('/api/analysis').catch(() => null),
      api<SwitchRun>('/api/switch').catch(() => null),
    ])
    return { p, r, a, run }
  }, [state?.account?.id])
  const [model, setModel] = useState<string>(() => new URLSearchParams(location.search).get('model') ?? '')
  const [chosen, setChosen] = useState<Set<string> | null>(null)
  const [err, setErr] = useState<string | null>(null)
  const [confirming, setConfirming] = useState(false)
  const [planning, setPlanning] = useState(false)
  // write access: a read-only stripe sign-in asks once, with the exact list of what the switch creates
  const [consent, setConsent] = useState<AuthStatus['consent'] | null>(null)
  const [needsCard, setNeedsCard] = useState(false)
  // the price change emails: for the picked customers before a switch, or the moved ones after
  const [mail, setMail] = useState<{ model: string; customers: string[] } | null>(null)
  const run = data?.run
  const p = data?.p
  const r = data?.r
  const a = data?.a?.analysis
  const m = model || p?.recommended || ''

  useEffect(() => {
    if (a && chosen === null) setChosen(new Set(a.customers.filter((c) => c.loss).map((c) => c.id)))
  }, [a, chosen])

  usePoll(
    () => api<SwitchRun>('/api/switch'),
    (v) => {
      setData((d) => (d ? { ...d, run: v } : d))
      if (v.status === 'done') {
        refresh()
        toast(`Live in Stripe. ${v.schedules.length} customers move at renewal.`)
      }
    },
    run?.status === 'running',
  )

  // every bill on this page comes from the server, which reads the replay's stripe previews
  const plan = useLoad(() => (m && r?.status === 'done' ? api<Plan>(`/api/switch/plan?model=${m}`) : Promise.resolve(null)), [m, r?.status, state?.account?.id])
  const losing = useMemo(() => new Set((a?.customers ?? []).filter((c) => c.loss).map((c) => c.id)), [a])
  const rows = useMemo(
    () => (plan.data?.rows ?? []).map((row) => ({ ...row, loss: losing.has(row.id), movable: row.movable && !row.hold && !row.guard })),
    [plan.data, losing],
  )
  // every switch the locked rules refused, newest first, from the server's log
  const glog = useLoad(() => api<{ log: GuardLog[]; rules: GuardRule[] }>('/api/guardrails'), [state?.account?.id])
  // the refusal the server just gave, shown in the why card
  const [refused, setRefused] = useState<string | null>(null)
  const [trying, setTrying] = useState<string | null>(null)
  const tryOne = async (id: string, name: string) => {
    setTrying(id)
    try {
      await api('/api/guardrails/try', { method: 'POST', body: { model: m, customer: id } })
      setRefused(null)
      toast(`${name} passes every rule.`)
    } catch (e) {
      setRefused((e as Error).message)
      toast((e as Error).message)
    } finally {
      setTrying(null)
      glog.reload()
    }
  }

  const start = async () => {
    setErr(null)
    setConfirming(false)
    try {
      const v = await api<SwitchRun>('/api/switch', { method: 'POST', body: { model: m, customers: [...(chosen ?? [])] } })
      setPlanning(false)
      setData((d) => (d ? { ...d, run: v } : d))
      window.scrollTo({ top: 0 })
    } catch (e) {
      if (e instanceof ApiError && e.code === 'needs_write') {
        const a = await api<AuthStatus>('/api/auth').catch(() => null)
        setConsent(a?.consent ?? [])
        return
      }
      if (e instanceof ApiError && e.code === 'needs_card') {
        setNeedsCard(true)
        return
      }
      setErr((e as Error).message)
    }
  }

  const showRun = run && !planning && (run.status === 'running' || run.status === 'done' || run.status === 'error')
  const nav = (
    <SubNav title="Switch">
      {showRun && run?.status !== 'running' && (
        <button className="btn" onClick={() => setPlanning(true)}>
          Plan another switch
        </button>
      )}
      <More>
        <MenuItem icon={ClipboardCheck} onClick={() => go('/crash')}>
          Crash test the billing first
        </MenuItem>
      </More>
    </SubNav>
  )

  if (loading)
    return (
      <>
        {nav}
        <div className="page">
          <Skeleton rows={10} />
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
  if (plan.data?.stale && !showRun)
    return (
      <>
        {nav}
        <div className="page enter">
          <Empty title="The models changed after the last replay" action={<button className="btn primary big" onClick={() => go('/replay')}>Replay again</button>}>
            The switch prices every customer from the replay, so it needs one on the current models.
          </Empty>
        </div>
      </>
    )
  if (!p || !r || r.status !== 'done' || !a)
    return (
      <>
        {nav}
        <div className="page enter">
          <Empty title="Replay before you switch" action={<button className="btn primary big" onClick={() => go('/replay')}>Go to replay</button>}>
            The switch uses the replay to show each new bill and to cap the first one.
          </Empty>
        </div>
      </>
    )

  if (showRun && run) {
    const fb = run.first_bill
    return (
      <>
        {nav}
        {mail && <EmailsSheet model={mail.model} customers={mail.customers} onClose={() => setMail(null)} toast={toast} />}
        <div className="page enter">
          {run.status === 'error' && <ErrorBox error={run.error ?? 'The switch stopped'} retry={start} />}
          {run.status === 'done' && run.projection && run.baseline ? (
            <div className="tile">
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 16, flexWrap: 'wrap' }}>
                <p style={{ margin: 0 }}>Live in Stripe. {count(run.schedules.length, 'customer')} {run.schedules.length === 1 ? 'moves' : 'move'} to {run.model_name.charAt(0).toLowerCase() + run.model_name.slice(1)} at renewal.</p>
                <button className="btn on-tile" onClick={() => setMail({ model: run.model_id, customers: run.schedules.map((s) => s[0]) })}>
                  <Mail size={16} strokeWidth={1.7} />
                  Tell them: draft emails
                </button>
              </div>
              <div className="grid-2" style={{ marginTop: 16, alignItems: 'end' }}>
                <div className="big-delta">
                  <span className="loss-t">{pct(run.baseline[2])}</span>
                  <span className="arrow" style={{ color: 'var(--tile-ink-2)' }}>to</span>
                  <span className="gain-t">
                    <Count value={run.projection[2]} format={(v) => pct(v)} ms={900} />
                  </span>
                </div>
                <div style={{ textAlign: 'right' }}>
                  <p style={{ margin: 0 }}>Gross margin on the same 90 days</p>
                  <p style={{ margin: '4px 0 0' }}>
                    Losing money: {run.baseline[3]} to <span className="gain-t">{run.projection[3]}</span>
                  </p>
                </div>
              </div>
            </div>
          ) : run.status === 'running' ? (
            <div className="card pad" style={{ display: 'flex', alignItems: 'center', gap: 16 }}>
              <Spin />
              <div style={{ font: '600 24px var(--display)', letterSpacing: '-0.02em' }}>Writing to Stripe</div>
            </div>
          ) : null}

          <div className="grid-2 section" style={{ marginTop: 32 }}>
            <div>
              <div className="section-h">
                <div>
                  <h2>What changed</h2>
                  <p>Every object, with its ID. Open any of them in Stripe.</p>
                </div>
              </div>
              <div className="card log" aria-live="polite">
                {run.steps.map((s, i) => (
                  <div className="row" key={i}>
                    <Logo kind={s.label === 'metronome' ? 'metronome' : 'stripe'} sm />
                    <span>{s.detail}</span>
                    <span className="obj">{s.url ? <a href={s.url} target="_blank" rel="noreferrer">{(s.object ?? 'open').slice(0, 22)}</a> : (s.object ?? '').slice(0, 22)}</span>
                  </div>
                ))}
                {run.status === 'running' && (
                  <div className="row">
                    <Spin />
                    <span className="muted">{run.steps.at(-1)?.label === 'usage' ? 'Test clock jumping one month ahead, about a minute' : 'Working'}</span>
                    <span />
                  </div>
                )}
              </div>
            </div>
            <div>
              <div className="section-h">
                <div>
                  <h2>The first bill, before anyone gets it</h2>
                  <p>A twin with last month's real usage, one month ahead on a test clock.</p>
                </div>
              </div>
              {fb ? (
                <div className="card receipt">
                  <div className="rl" style={{ fontFamily: 'var(--sans)', fontWeight: 600, fontSize: 15 }}>
                    <span>{fb.source_name}</span>
                    <span>{fb.status === 'paid' ? 'paid' : fb.status}</span>
                  </div>
                  <div className="rl muted" style={{ animationDelay: '40ms' }}>
                    <span>
                      {day(fb.period_start)} to {day(fb.period_end)}
                    </span>
                    <span>{fb.invoice_id.slice(0, 16)}</span>
                  </div>
                  <div className="rule" />
                  {fb.lines.map(([d, amt], i) => (
                    <div className="rl" key={i} style={{ animationDelay: `${120 + i * 70}ms` }}>
                      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={d}>
                        {d}
                      </span>
                      <span>{usd(amt)}</span>
                    </div>
                  ))}
                  {fb.ramp_credit_cents > 0 && (
                    <div className="rl gain-t" style={{ animationDelay: `${120 + fb.lines.length * 70}ms` }}>
                      <span>Credit grant applied by Stripe</span>
                      <span>-{usd(fb.ramp_credit_cents)}</span>
                    </div>
                  )}
                  <div className="rule" />
                  <div className="rl tot" style={{ animationDelay: `${200 + fb.lines.length * 70}ms` }}>
                    <span>Total</span>
                    <span>{usd(fb.total_cents)}</span>
                  </div>
                  <div className="rule" />
                  <div className="rl muted" style={{ animationDelay: `${260 + fb.lines.length * 70}ms` }}>
                    <span>Old bill, same usage</span>
                    <span>{usd(fb.old_bill_cents)}</span>
                  </div>
                  <div className="rl muted" style={{ animationDelay: `${300 + fb.lines.length * 70}ms` }}>
                    <span>AI cost of that usage</span>
                    <span>{usd(fb.cost_cents)}</span>
                  </div>
                  {fb.hosted_invoice_url && (
                    <div style={{ marginTop: 16, fontFamily: 'var(--sans)' }}>
                      <a className="btn" href={fb.hosted_invoice_url} target="_blank" rel="noreferrer">
                        <ExternalLink size={14} strokeWidth={1.8} />
                        Open the Stripe invoice
                      </a>
                    </div>
                  )}
                </div>
              ) : (
                <div className="card pad muted">{run.status === 'running' ? 'Coming up once the test clock has run.' : 'No first bill on this run.'}</div>
              )}
              {run.status === 'done' && run.meters.length > 0 && (
                <div className="card pad" style={{ marginTop: 24 }}>
                  <div style={{ display: 'flex', gap: 10, alignItems: 'center', marginBottom: 12 }}>
                    <Info size={16} strokeWidth={1.7} />
                    <b>One thing for your app</b>
                  </div>
                  <p className="muted" style={{ margin: '0 0 12px' }}>From renewal, report credits to the new meter at the model's rates, or the credits price bills nothing.</p>
                  <Code lang="ts" label="code" code={`await stripe.billing.meterEvents.create({
  event_name: '${run.steps.find((s) => s.label === 'meter')?.detail.split(' ').pop() ?? 'credits'}',
  payload: { stripe_customer_id, value: credits },
})`} />
                </div>
              )}
            </div>
          </div>
        </div>
      </>
    )
  }

  const sel = chosen ?? new Set<string>()
  const toggle = (id: string) => {
    const next = new Set(sel)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    setChosen(next)
  }
  const picked = rows.filter((x) => sel.has(x.id) && x.movable)
  const ramps = picked.filter((x) => x.capped !== null).length
  const modelObj = p.models.find((x) => x.id === m)
  const pickedPlans = new Set(a.customers.filter((c) => picked.some((x) => x.id === c.id)).map((c) => c.plan))
  const tiers = modelObj ? modelObj.tiers.filter((t) => pickedPlans.has(t.plan)) : []
  const prices = tiers.reduce((s, t) => s + t.components.length, 0)

  return (
    <>
      {nav}
      <div className="page enter with-bar">
        <div className="page-intro">
          <h2 className="lead">Move the customers who cost you money.</h2>
          <p className="lead-sub">The new price starts at their first renewal after 30 days notice.</p>
        </div>
        {err && <ErrorBox error={err} />}
        <div style={{ display: 'flex', gap: 16, alignItems: 'center', margin: '32px 0 20px', flexWrap: 'wrap' }}>
          <div className="seg" role="group" aria-label="Model">
            {p.models.map((x) => (
              <button key={x.id} className={x.id === m ? 'on' : ''} onClick={() => setModel(x.id)}>
                {x.name}
              </button>
            ))}
          </div>
          <div className="chips">
            <button className="chip" onClick={() => setChosen(new Set(a.customers.filter((c) => c.loss).map((c) => c.id)))}>
              Losing money
            </button>
            <button className="chip" onClick={() => setChosen(new Set(rows.filter((x) => x.movable).map((x) => x.id)))}>
              Everyone
            </button>
            <button className="chip" onClick={() => setChosen(new Set())}>
              Nobody
            </button>
          </div>
        </div>

        {plan.data?.rules && (
          <Fold
            className="guard-fold"
            title={
              <span className="rule-line">
                <ShieldCheck size={16} strokeWidth={1.7} aria-hidden />
                <span>
                  <b>{plan.data.rules.length} locked rules</b> keep every switch safe
                </span>
              </span>
            }
            hint="Checked by the server against Stripe before anything is written. They cannot be turned off here."
          >
            <ul className="guard-list">
              {plan.data.rules.map((r) => (
                <li key={r.id}>
                  <b>{r.title}</b>
                  <span>{r.detail}</span>
                </li>
              ))}
            </ul>
            <p className="sub" style={{ margin: '16px 0 0' }}>
              Want proof on Stripe first?{' '}
              <a className="link" href="/crash" onClick={(e) => { e.preventDefault(); go('/crash') }}>
                Run a crash test
              </a>
              : six test customers live three months on Stripe test clocks.
            </p>
          </Fold>
        )}

        {(() => {
          const last = glog.data?.log.find((g) => g.source === 'try')
          const blocked = rows.find((x) => x.guard && ['unpaid', 'dispute'].includes(x.guard.rule)) ?? rows.find((x) => x.guard)
          const rule = last && glog.data?.rules.find((r) => r.id === last.rule)
          if (!last && !blocked) return null
          return (
            <div className="card pad why-card" aria-live="polite">
              <div className="why-h">
                <Lock size={16} strokeWidth={1.8} aria-hidden />
                <h3>{last ? `Why the server refused ${last.name}` : 'Watch the server refuse a switch'}</h3>
              </div>
              {last ? (
                <dl className="why-dl">
                  <dt>The rule</dt>
                  <dd>
                    <span className="tag loss">{RULE_NAME[last.rule] ?? last.rule}</span> {rule?.detail ?? ''}
                  </dd>
                  <dt>The Stripe fact</dt>
                  <dd>
                    {plainReason(last.detail)}.
                  </dd>
                  <dt>The answer</dt>
                  <dd>{refused ?? 'Refused by the server and logged below.'}</dd>
                </dl>
              ) : (
                <p className="muted" style={{ margin: '8px 0 0' }}>
                  {blocked!.name} is locked. {plainReason(blocked!.guard!.detail)}. Press the button and the server checks Stripe again, then refuses.
                </p>
              )}
              <p className="why-lock">
                This rule runs on the server, against Stripe, before anything is written. It cannot be turned off from the screen.
              </p>
              {blocked && (
                <button className="btn primary" disabled={trying === blocked.id} onClick={() => tryOne(blocked.id, blocked.name)}>
                  {trying === blocked.id ? <Spin /> : null}
                  Try to switch {blocked.name}
                </button>
              )}
            </div>
          )
        })()}

        <div className="card table-wrap">
          <table className="ledger sw-table">
            <thead>
              <tr>
                <th style={{ width: 40 }} />
                <th>Customer</th>
                <th className="r hide-sm">Last bill</th>
                <th className="r">New bill</th>
                <th className="r hide-sm">First bill</th>
                <th className="r">Margin after</th>
              </tr>
            </thead>
            <tbody>
              {plan.loading && (
                <tr>
                  <td colSpan={6} className="muted" style={{ padding: 28 }}>
                    <Spin /> Reading the replay
                  </td>
                </tr>
              )}
              {rows.map((x) => (
                <tr key={x.id} className={'click' + (sel.has(x.id) && x.movable ? ' sel' : '')} onClick={() => x.movable && toggle(x.id)}>
                  <td>
                    <input type="checkbox" disabled={!x.movable} checked={sel.has(x.id) && x.movable} onChange={() => toggle(x.id)} onClick={(e) => e.stopPropagation()} aria-label={`Move ${x.name}`} />
                  </td>
                  <td className="name">
                    {x.name}
                    <span className="meta">
                      {x.plan_name}
                      {x.loss ? ', losing money' : ''}
                      {x.scheduled ? ', already scheduled' : ''}
                      {!x.movable && !x.hold && !x.guard ? ', several items, move by hand' : ''}
                      {x.movable ? `, new price from ${day(x.switch_at)}` : ''}
                    </span>
                    {x.guard && (
                      <span className="hold">
                        <span className="tag loss">
                          <Lock size={11} strokeWidth={2} aria-hidden /> {RULE_NAME[x.guard.rule] ?? 'Blocked'}
                        </span>
                        <span>{plainReason(x.guard.detail)}.</span>
                        <button
                          className="btn plain small"
                          disabled={trying === x.id}
                          onClick={(e) => {
                            e.stopPropagation()
                            tryOne(x.id, x.name)
                          }}
                        >
                          {trying === x.id ? <Spin /> : null}
                          Try to switch
                        </button>
                      </span>
                    )}
                    {x.hold && (
                      <span className="hold">
                        <span className="tag warn">Held</span>
                        <span>
                          {plainReason(x.hold.summary)}
                          {x.hold.until ? ` Until ${x.hold.until}.` : ''} Per{' '}
                          {x.hold.link ? (
                            <a className="link" href={x.hold.link} target="_blank" rel="noreferrer" onClick={(e) => e.stopPropagation()}>
                              #{x.hold.channel}
                            </a>
                          ) : (
                            `#${x.hold.channel}`
                          )}
                          {x.hold.fictional ? ' (a made-up example)' : ''}.
                        </span>
                      </span>
                    )}
                  </td>
                  <td className="r num hide-sm">{usd(x.old, 0)}</td>
                  <td className="r num">{usd(x.next, 0)}</td>
                  <td className="r num hide-sm">{x.capped !== null ? <span className="gain-t">{usd(x.capped, 0)}</span> : <span className="faint">Same</span>}</td>
                  <td className={'r num ' + (x.margin_after < 0 ? 'loss-t' : x.margin_after >= target ? 'gain-t' : '')}>{x.margin_after ? pct(x.margin_after) : ''}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>

        {glog.error ? (
          <div className="section">
            <ErrorBox error={glog.error} retry={glog.reload} />
          </div>
        ) : glog.data?.log.length ? (
          <div className="section">
            <div className="section-h">
              <div>
                <h2>Blocked by the rules</h2>
                <p>Every switch the locked rules refused, with the rule that refused it.</p>
              </div>
            </div>
            <div className="card table-wrap">
              <table className="ledger">
                <thead>
                  <tr>
                    <th>Customer</th>
                    <th>Rule</th>
                    <th>Why</th>
                    <th className="r">When</th>
                  </tr>
                </thead>
                <tbody>
                  {glog.data.log.slice(0, 12).map((g, i) => (
                    <tr key={i}>
                      <td className="name">
                        {g.name}
                        <span className="meta">{g.source === 'switch' ? 'Skipped by a switch' : 'Tried by hand'}</span>
                      </td>
                      <td>
                        <span className="tag loss">{RULE_NAME[g.rule] ?? g.rule}</span>
                      </td>
                      <td className="muted">{plainReason(g.detail)}</td>
                      <td className="r muted">{new Date(g.at * 1000).toLocaleTimeString('en-US', { hour: 'numeric', minute: '2-digit' })}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        ) : glog.data ? (
          <p className="sub" style={{ marginTop: 20 }}>
            <Lock size={12} strokeWidth={1.8} aria-hidden /> Nothing blocked yet. Press Try to switch on a locked customer to see a rule refuse it.
          </p>
        ) : null}
      </div>

      <div className="action-bar">
        <div className="action-bar-in">
          <div className="action-bar-text">
            <div style={{ fontWeight: 600 }}>
              {picked.length ? `${count(picked.length, 'customer')} to ${modelObj ? modelObj.name.charAt(0).toLowerCase() + modelObj.name.slice(1) : ''}` : 'Pick at least one customer'}
            </div>
            <div className="sub">
              {picked.length
                ? `Stripe gets ${count(tiers.length, 'product')}, ${count(prices, 'price')}${m === 'credits' ? ', 1 meter' : ''}, ${count(picked.length, 'schedule')}${ramps ? `, ${count(ramps, 'credit grant')}` : ''}.`
                : 'Tick customers in the table, or press Losing money.'}
            </div>
          </div>
          <div className="action-bar-btns">
          <button className="btn" disabled={!picked.length} onClick={() => setMail({ model: m, customers: picked.map((x) => x.id) })}>
            <Mail size={16} strokeWidth={1.7} />
            Draft customer emails
          </button>
          {state?.demo ? (
            <DemoLock what="run the switch" onConnect={connect} />
          ) : confirming ? (
            <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
              {m === 'credits' && <span className="sub" style={{ maxWidth: 300 }}>After renewal your app reports credits to the new meter. The code is on the next screen.</span>}
              <button className="btn plain" onClick={() => setConfirming(false)}>
                Cancel
              </button>
              <button className="btn primary big" onClick={start}>
                Go live in Stripe
              </button>
            </div>
          ) : (
            <button className="btn primary big" disabled={!picked.length} onClick={() => setConfirming(true)}>
              <ArrowRightLeft size={17} strokeWidth={1.8} />
              Switch {picked.length} {picked.length === 1 ? 'customer' : 'customers'}
            </button>
          )}
          </div>
        </div>
      </div>
      {mail && <EmailsSheet model={mail.model} customers={mail.customers} onClose={() => setMail(null)} toast={toast} />}
      {needsCard && (
        <div className="scrim" onClick={() => setNeedsCard(false)}>
          <div className="sheet-modal" onClick={(e) => e.stopPropagation()} role="dialog" aria-labelledby="card-h">
            <h2 id="card-h">Add a card first</h2>
            <p>
              On a live account, pricelab costs 1% of your Stripe revenue a month, at least $9 and at most $499. Start the plan with a card, then come back and
              press Switch.
            </p>
            <div className="sheet-actions">
              <button className="btn plain" onClick={() => setNeedsCard(false)}>
                Not now
              </button>
              <button className="btn primary big" onClick={() => go('/bill')}>
                Add a card
              </button>
            </div>
          </div>
        </div>
      )}
      {consent && (
        <div className="scrim" onClick={() => setConsent(null)}>
          <div className="sheet-modal" onClick={(e) => e.stopPropagation()} role="dialog" aria-labelledby="consent-h">
            <div className="consent-mark" aria-hidden>
              <ShieldCheck size={22} strokeWidth={1.6} />
            </div>
            <h2 id="consent-h">Allow pricelab to change your Stripe account</h2>
            <p>You signed in read only. To move {picked.length} {picked.length === 1 ? 'customer' : 'customers'}, Stripe asks you once to give pricelab write access. This is all it does with it:</p>
            <ul className="consent-list">
              {consent.map((c) => (
                <li key={c.title}>
                  <Check size={16} strokeWidth={1.8} aria-hidden />
                  <div>
                    <b>{c.title}</b>
                    <span>{c.detail}</span>
                  </div>
                </li>
              ))}
            </ul>
            <div className="sheet-actions">
              <span className="sub">You can remove access any time in Stripe under Installed apps.</span>
              <div style={{ display: 'flex', gap: 8 }}>
                <button className="btn plain" onClick={() => setConsent(null)}>
                  Cancel
                </button>
                <a className="btn primary big" href={`/auth/stripe/start?app=switch`}>
                  Continue to Stripe
                </a>
              </div>
            </div>
          </div>
        </div>
      )}
    </>
  )
}
