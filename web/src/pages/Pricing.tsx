import { Check } from 'lucide-react'
import { api, type PublicPricing } from '../api'
import { useApp } from '../App'
import { ErrorBox, Skeleton, SubNav, usd, useLoad } from '../ui'

/** the public pricing page: free to find the leak, a share of what it recovers, and enterprise */
export default function Pricing() {
  const { go, connect } = useApp()
  const { data, error, loading, reload } = useLoad(() => api<PublicPricing>('/api/pricing'))
  const nav = <SubNav title="Pricing" />
  if (loading)
    return (
      <>
        {nav}
        <div className="page">
          <Skeleton rows={8} />
        </div>
      </>
    )
  if (error || !data)
    return (
      <>
        {nav}
        <div className="page">
          <ErrorBox error={error ?? 'No pricing data'} retry={reload} />
        </div>
      </>
    )
  const p = data
  const signIn = () => (p.stripe_sign_in ? (location.href = '/auth/stripe/start') : connect())
  const e = p.enterprise

  const plan = (
    name: string,
    price: React.ReactNode,
    unit: string,
    blurb: string,
    items: string[],
    action: React.ReactNode,
    highlight?: boolean,
  ) => (
    <div className={'card plan-card' + (highlight ? ' on' : '')}>
      <div className="plan-name">{name}</div>
      <div className="plan-price">
        {price}
        <span className="unit">{unit}</span>
      </div>
      <p className="muted plan-blurb">{blurb}</p>
      <div className="plan-action">{action}</div>
      <ul className="plan-items">
        {items.map((t) => (
          <li key={t}>
            <Check size={15} strokeWidth={1.8} aria-hidden />
            <span>{t}</span>
          </li>
        ))}
      </ul>
    </div>
  )

  return (
    <>
      {nav}
      <div className="page enter">
        <p className="lead">See your leak for free. Pay only when pricelab fixes it.</p>
        <p className="lead-sub">pricelab finds the customers your AI costs more than they pay, and moves them to pricing that covers it. You pay a share of the revenue it recovers, nothing before.</p>

        <div className="plan-grid">
          {plan(
            'Free',
            '$0',
            '',
            'Find out where AI eats your margin.',
            [
              'Unlimited margin checks and replays',
              'Any Stripe sandbox or test account, no account needed',
              'Live accounts through Continue with Stripe, read only',
              'Pricing models with sources for every claim',
            ],
            <button className="btn" onClick={() => go('/')}>
              Open the demo
            </button>,
          )}
          {plan(
            'Pay when it works',
            `${p.fee_pct}%`,
            ' of recovered revenue',
            `For ${p.months} months after each customer moves, at most ${usd(p.cap_cents, 0)} a month.`,
            [
              'Measured monthly from your real Stripe invoices: new bill minus old bill, never below zero',
              'Billed through a Stripe meter, in your currency (USD, INR or GBP)',
              'Every number on your bill links to the invoice it came from',
              'Nothing is charged if a switch does not raise revenue',
            ],
            <button className="btn primary" onClick={signIn}>
              Continue with Stripe
            </button>,
            true,
          )}
          {plan(
            'Enterprise',
            e ? usd(e.monthly_cents, 0) : '$499',
            ' a month',
            e ? `Or ${usd(e.annual_cents, 0)} a year. Contract terms in Metronome.` : 'Or annual. Contract terms in Metronome.',
            [
              'Slack finance context: price locks, custom deals and renewal dates the switch respects',
              'Several Stripe accounts',
              'Contracts and rate cards in Metronome',
              'Priority support. SSO later',
            ],
            e?.monthly ? (
              <div className="chips" style={{ alignItems: 'center' }}>
                <a className="btn" href={e.monthly} target="_blank" rel="noreferrer">
                  Monthly
                </a>
                {e.annual && (
                  <a className="btn plain" href={e.annual} target="_blank" rel="noreferrer">
                    Annual
                  </a>
                )}
                {p.test_mode && <span className="sub">Test mode: use card 4242 4242 4242 4242</span>}
              </div>
            ) : (
              <span className="sub">Payment links are not set up on this server.</span>
            ),
          )}
        </div>

        <div className="section">
          <div className="section-h">
            <div>
              <h2>How the fee is counted</h2>
              <p>A worked example for one customer you move.</p>
            </div>
          </div>
          <div className="card receipt">
            <div className="rl">
              <span>Old monthly bill (last month before the move)</span>
              <span>$400.00</span>
            </div>
            <div className="rl">
              <span>New monthly bill (paid Stripe invoice)</span>
              <span>$520.00</span>
            </div>
            <div className="rule" />
            <div className="rl">
              <span>Recovered</span>
              <span>$120.00</span>
            </div>
            <div className="rl tot">
              <span>pricelab fee, {p.fee_pct}%</span>
              <span>{usd(12_000 * (p.fee_pct / 100))}</span>
            </div>
          </div>
        </div>

        <div className="section">
          <div className="section-h">
            <div>
              <h2>Self-hosting</h2>
              <p>
                pricelab is source available. Sandboxes, test mode, evaluation and companies under $100k revenue are free. Production on live Stripe data needs a
                paid licence; self-hosted builds refuse live keys without one.{' '}
                <a className="link" href="https://github.com/wicolian/pricelab/blob/main/LICENSE" target="_blank" rel="noreferrer">
                  Read the licence
                </a>
              </p>
            </div>
          </div>
        </div>
      </div>
    </>
  )
}
