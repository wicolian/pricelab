import { Check } from 'lucide-react'
import { api, type PublicPricing } from '../api'
import { useApp } from '../App'
import { ProviderGroups, WORKS_WITH } from '../brand'
import { ErrorBox, Skeleton, SubNav, usd, useLoad } from '../ui'

/** the public pricing page: free to find the leak, a share of stripe revenue with a floor and a cap, and enterprise */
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
  const t = p.share
  const ex = p.example
  const rev = ex?.revenue_cents ?? 1_476_560
  const fee = ex?.fee_cents ?? Math.min(t.cap_cents, Math.max(t.floor_cents, Math.round(rev * (t.pct / 100))))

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
        <p className="lead">Pricing that follows your revenue.</p>
        <p className="lead-sub">
          pricelab finds the customers your AI costs more than they pay, and moves them to pricing that covers it. It costs {t.pct}% of your Stripe revenue, never
          less than {usd(t.floor_cents, 0)} and never more than {usd(t.cap_cents, 0)} a month. A slow month costs you less.
        </p>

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
            'Revenue share',
            `${t.pct}%`,
            ' of your Stripe revenue',
            `${usd(t.floor_cents, 0)} a month at least, ${usd(t.cap_cents, 0)} at most.`,
            [
              'Counted once a month from your paid Stripe invoices',
              'Billed by a Stripe meter and a tiered price, so the floor and cap are Stripe rules',
              'The switch, its guardrails and customer invoices included; crash tests $1 a run',
              'Pay with Stripe Checkout; cancel in the Stripe portal',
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
              <p>{ex ? `A live example: the demo business, ${ex.business}, from its Stripe sandbox.` : 'A worked example.'}</p>
            </div>
          </div>
          <div className="card receipt">
            <div className="rl">
              <span>Stripe revenue{ex ? `, ${ex.label}` : ', one month'}</span>
              <span>{usd(rev)}</span>
            </div>
            <div className="rl">
              <span>
                {t.pct}% share
              </span>
              <span>{usd(Math.round(rev * (t.pct / 100)))}</span>
            </div>
            <div className="rl">
              <span>Floor and cap</span>
              <span>
                {usd(t.floor_cents, 0)} to {usd(t.cap_cents, 0)}
              </span>
            </div>
            <div className="rule" />
            <div className="rl tot">
              <span>pricelab fee</span>
              <span>{usd(fee)}</span>
            </div>
          </div>
          <div className="share-tiers">
            {[
              [`Up to ${usd(t.floor_revenue_cents, 0)}`, `${usd(t.floor_cents, 0)} flat`],
              [`${usd(t.floor_revenue_cents, 0)} to ${usd(t.cap_revenue_cents, 0)}`, `${t.pct}% of revenue`],
              [`Above ${usd(t.cap_revenue_cents, 0)}`, `${usd(t.cap_cents, 0)}, no more`],
            ].map(([a, b]) => (
              <div key={a} className="card">
                <span className="sub">{a}</span>
                <b>{b}</b>
              </div>
            ))}
          </div>
        </div>

        <div className="section">
          <div className="section-h">
            <div>
              <h2>Works with</h2>
              <p>Every plan reads the same providers. Costs come from your AI providers; prices and invoices stay in Stripe.</p>
            </div>
          </div>
          <div className="card pad">
            <ProviderGroups groups={WORKS_WITH} />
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
