import { AlertTriangle, ArrowRight, Check, Play, X } from 'lucide-react'
import { useState } from 'react'
import { api, type Crash as CrashT, type CrashCase } from '../api'
import { useApp } from '../App'
import { ago, ErrorBox, Fold, Logo, Skeleton, Spin, SubNav, usd, useLoad, usePoll } from '../ui'

// the run's steps as the server names them, so progress can show where it is
const STEPS = [
  'Cleaning up the last run',
  'Reading your plan prices',
  'Starting two test clocks',
  'Signing up six simulated customers',
  'Moving the clocks to day 15',
  'Day 15: upgrade, price change, schedule and cancel',
  'Moving the clocks to month 1',
  'Moving the clocks to month 2',
  'Moving the clocks to month 3',
  'Comparing every invoice with the plan',
  'Deleting the test clocks',
]

const cents = (v: number) => usd(v, v % 100 === 0 ? 0 : 2)

function Checks({ c }: { c: CrashCase }) {
  return (
    <table className="crash-table">
      <thead>
        <tr>
          <th scope="col">Invoice</th>
          <th scope="col" className="num">Plan says</th>
          <th scope="col" className="num">Stripe billed</th>
          <th scope="col"><span className="sr">Result</span></th>
        </tr>
      </thead>
      <tbody>
        {c.checks.map((k, n) => (
          <tr key={n} className={k.ok ? '' : 'bad'}>
            <td>{k.label}</td>
            <td className="num">{cents(k.expected_cents)}</td>
            <td className="num">{k.actual_cents == null ? 'None' : cents(k.actual_cents)}</td>
            <td className="res">
              {k.ok ? <Check size={14} strokeWidth={2.2} aria-label="Matches" /> : <X size={14} strokeWidth={2.2} aria-label="Differs" />}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  )
}

export default function Crash() {
  const { go, toast, state } = useApp()
  const { data, setData, error, loading, reload } = useLoad(() => api<CrashT>('/api/crash'), [state?.account?.id])
  const [err, setErr] = useState<string | null>(null)
  const r = data

  usePoll(
    () => api<CrashT>('/api/crash'),
    (v) => {
      setData(v)
      if (v.status === 'done') toast(v.flagged ? `${v.flagged} billing flow${v.flagged === 1 ? '' : 's'} flagged` : 'Every invoice matched the plan')
    },
    r?.status === 'running',
    1500,
  )

  const start = async () => {
    setErr(null)
    try {
      setData(await api<CrashT>('/api/crash', { method: 'POST' }))
    } catch (e) {
      setErr((e as Error).message)
    }
  }

  const running = r?.status === 'running'
  const nav = (
    <SubNav title="Crash test">
      {r?.status === 'done' && (
        <button className="btn" onClick={start}>
          <Play size={14} strokeWidth={1.8} />
          Run again
        </button>
      )}
      {r?.status === 'done' && (
        <button className="btn primary" onClick={() => go('/switch')}>
          Go to the switch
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
          <Skeleton rows={8} />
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

  if (!r || r.status === '' || r.status === 'error' || running) {
    const at = running ? Math.max(0, STEPS.indexOf(r.step)) : -1
    return (
      <>
        {nav}
        <div className="page enter">
          {(err || r?.error) && <ErrorBox error={err ?? r?.error ?? ''} retry={start} />}
          <div className="card pad crash-intro" aria-live="polite">
            <div className="crash-intro-h">
              <Logo kind="stripe" />
              <div>
                <h2>{running ? r.step || 'Starting' : 'Crash test your billing before customers do'}</h2>
                <p>
                  Six test customers live three months on Stripe test clocks: a trial, an upgrade, two price rises, a coupon and a cancel. Every
                  invoice Stripe bills differently from the plan is flagged.
                </p>
              </div>
            </div>
            {running ? (
              <ol className="crash-steps">
                {STEPS.map((s, n) => (
                  <li key={s} className={n < at ? 'done' : n === at ? 'now' : ''}>
                    {n < at ? <Check size={13} strokeWidth={2.2} aria-hidden /> : n === at ? <Spin /> : <span className="dot" aria-hidden />}
                    {s}
                  </li>
                ))}
              </ol>
            ) : (
              <div className="crash-go">
                <button className="btn primary big" onClick={start}>
                  <Play size={15} strokeWidth={1.8} />
                  Run the crash test
                </button>
                <span className="muted">2 test clocks, 3 customers each, about 3 minutes. Only simulated customers are billed.</span>
              </div>
            )}
          </div>
        </div>
      </>
    )
  }

  const cases = [...r.cases].sort((a, b) => Number(a.ok) - Number(b.ok))
  return (
    <>
      {nav}
      <div className="page enter">
        <div className={'card pad crash-hero' + (r.flagged ? ' bad' : ' good')}>
          <h2>
            {r.flagged
              ? `${r.flagged} of ${r.cases.length} billing flows would bill wrong`
              : `All ${r.cases.length} billing flows billed what the plan says`}
          </h2>
          <p>
            Every amount is from a real Stripe invoice, checked against the plan. {r.customers} test customers, {r.clocks} test clocks, plans{' '}
            {r.plans.map(([n, c]) => `${n} ${cents(c)}`).join(' and ')}.
          </p>
          <div className="crash-meta">
            <span>Ran {ago(r.finished_at)}</span>
            {r.metered && <span>{r.metered}</span>}
          </div>
        </div>

        <div className="crash-cases">
          {cases.map((c) => (
            <section key={c.id} className={'card crash-case' + (c.ok ? '' : ' bad')} aria-label={c.title}>
              <header>
                <span className={'crash-ico' + (c.ok ? ' ok' : ' bad')} aria-hidden>
                  {c.ok ? <Check size={14} strokeWidth={2.2} /> : <AlertTriangle size={14} strokeWidth={2} />}
                </span>
                <div className="crash-case-t">
                  <h3>{c.title}</h3>
                  <p>{c.action}</p>
                </div>
                <span className={'tag ' + (c.ok ? 'gain' : 'loss')}>{c.ok ? 'Matches the plan' : 'Flagged'}</span>
              </header>
              {!c.ok && (
                <div className="crash-finding">
                  <b>{c.finding}</b>
                  <span>{c.risk}</span>
                </div>
              )}
              {c.ok ? (
                <Fold className="bare" title={`${c.checks.length} invoices checked`}>
                  <Checks c={c} />
                </Fold>
              ) : (
                <Checks c={c} />
              )}
            </section>
          ))}
        </div>
      </div>
    </>
  )
}
