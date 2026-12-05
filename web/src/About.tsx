import { useEffect, useRef } from 'react'
import { ProviderGroups, WORKS_WITH } from './brand'
import { Fold } from './ui'
import { ArrowRight, Check, CreditCard, History, ShieldCheck, Sparkles, TrendingDown, Wallet, X, Plug } from 'lucide-react'

// what a first-time visitor (often a judge) needs to check pricelab in under a minute.
// plain words, short sentences. numbers here match the bill page.
export const FEE = { pct: 1, floor: 9, cap: 499 }

const REPO = 'https://github.com/wicolian/pricelab'
const LIVE = 'https://pricelab.kelashik.workers.dev'
// the narrated tour (voice made with ElevenLabs), served from web/public/tour
const TOUR = { video: '/tour/pricelab-tour.mp4', captions: '/tour/pricelab-tour.vtt', poster: '/tour/poster.jpg' }

const KEY = 'pricelab-about'
export function aboutSeen(): boolean {
  try {
    return localStorage.getItem(KEY) === 'seen'
  } catch {
    return false
  }
}
export function markAboutSeen() {
  try {
    localStorage.setItem(KEY, 'seen')
  } catch {
    /* private mode: the banner shows again next time, which is fine */
  }
}

/** the problem in one picture: what a customer pays next to what their ai use costs */
function LeakPicture() {
  const max = 60
  const w = (v: number) => (v / max) * 180
  return (
    <svg className="about-leak" viewBox="0 0 340 112" role="img" aria-label="A customer pays 20 dollars a month. Their AI use costs 60 dollars. You lose 40 dollars a month on them.">
      <text x="0" y="22" className="t-label">Pays you</text>
      <rect x="100" y="8" width={w(20)} height="20" rx="5" className="b-paid" />
      <text x={108 + w(20)} y="23" className="t-num">$20</text>
      <text x="0" y="62" className="t-label">AI cost</text>
      <rect x="100" y="48" width={w(60)} height="20" rx="5" className="b-cost" />
      <text x={108 + w(60)} y="63" className="t-num">$60</text>
      <line x1={100 + w(20)} x2={100 + w(20)} y1="4" y2="76" className="l-mark" />
      <rect x={100 + w(20)} y="84" width={w(40)} height="20" rx="5" className="b-loss" />
      <text x="0" y="99" className="t-label loss">You lose</text>
      <text x={108 + w(60)} y="99" className="t-num loss">-$40</text>
    </svg>
  )
}

const STEPS = [
  { icon: Plug, title: 'Connect Stripe', body: 'Sign in with Stripe. pricelab reads customers, invoices and usage. Read only.' },
  { icon: Sparkles, title: 'AI finds the leaks', body: 'It puts AI cost next to what each customer pays, and drafts better prices.' },
  { icon: History, title: 'Replay real customers', body: 'Stripe prices every past month again under each new plan (invoice preview).' },
  { icon: ShieldCheck, title: 'Guardrails and a crash test', body: 'Fixed rules block unsafe changes, and simulated customers run 3 months ahead first.' },
  { icon: Wallet, title: 'Switch, then pay', body: `Customers move at renewal. pricelab bills ${FEE.pct}% of your Stripe revenue by meter.` },
]

const PROBLEMS = [
  { title: "Pricing that follows the customer's revenue", how: `pricelab charges ${FEE.pct}% of your own Stripe revenue, with a $${FEE.floor} floor and a $${FEE.cap} cap. A meter and a tiered price in Stripe do the math.` },
  { title: 'Crash tests for billing flows', how: 'Before a switch, simulated customers run 3 months ahead on test clocks. pricelab flags any bill that is not what the plan says.' },
  { title: 'Invoices customers can question before they pay', how: 'A customer sees the next invoice, line by line, in plain words. They can ask about a line, and you can credit it before it is final.' },
]

const JUDGING = [
  { title: 'AI is the core', how: 'The AI reads cost and revenue per customer, drafts the plans, explains every invoice line and writes the emails. Without it there is no product.' },
  { title: 'Stripe does real work', how: 'Invoice previews, meters, tiered prices, test clocks, subscription schedules, credit grants and Checkout. Every money number comes from Stripe.' },
  { title: 'End to end', how: 'Sign in with Stripe, find the leak, replay, switch, then pay the fee with a test card. It all runs on the live site.' },
]


const PRODUCTS = ['Billing meters', 'Tiered prices', 'Invoice preview', 'Test clocks', 'Subscription Schedules', 'Credit grants', 'Credit notes', 'Checkout', 'Adaptive Pricing', 'Stripe Apps OAuth']

const ALTERNATIVES: [string, string, string][] = [
  ['Spreadsheets', 'Flexible. You copy data out of Stripe and guess the new bills by hand.', 'Stripe computes each bill. Nothing to copy.'],
  ['Stripe Sigma and Billing analytics', 'SQL and reports on your Stripe data: revenue, churn, MRR.', 'AI cost per customer, a replay of new prices, and a safe switch.'],
  ['Usage billing tools (Metronome, Orb, Lago)', 'Meter and bill the plan you already chose. Some can simulate rates on past usage.', 'Picks the plan from margin per customer, then moves customers in your Stripe with guardrails.'],
  ['Pricing consultants', 'Research and strategy, in weeks, for a fixed fee.', 'Answers from your own invoices in minutes. Costs nothing until you earn.'],
]

export default function About({ onClose, go }: { onClose: () => void; go: (path: string) => void }) {
  const ref = useRef<HTMLDivElement>(null)
  useEffect(() => {
    markAboutSeen()
    const k = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', k)
    ref.current?.focus()
    const prev = document.body.style.overflow
    document.body.style.overflow = 'hidden'
    return () => {
      window.removeEventListener('keydown', k)
      document.body.style.overflow = prev
    }
  }, [onClose])
  const jump = (p: string) => {
    onClose()
    go(p)
  }
  return (
    <div className="scrim about-scrim" onClick={onClose}>
      <div className="sheet-modal about" role="dialog" aria-modal="true" aria-labelledby="about-h" tabIndex={-1} ref={ref} onClick={(e) => e.stopPropagation()}>
        <div className="about-top">
          <span className="about-kicker">About pricelab</span>
          <button className="btn plain icon" onClick={onClose} aria-label="Close">
            <X size={18} strokeWidth={1.7} />
          </button>
        </div>

        <h2 id="about-h">Pricing that follows your customer's revenue.</h2>
        <p className="about-lede">
          For AI products. pricelab finds the customers who cost more than they pay and moves them to a price that covers it, safely. It earns only when you
          earn: {FEE.pct}% of your Stripe revenue, ${FEE.floor} to ${FEE.cap} a month.
        </p>

        <section className="about-sec about-tour" aria-labelledby="about-tour-h">
          <h3 id="about-tour-h">Watch the tour</h3>
          <p className="about-sub">Six minutes, in plain words: what pricelab does, shown step by step on the demo. Captions are on.</p>
          <video className="about-video" controls preload="none" playsInline poster={TOUR.poster}>
            <source src={TOUR.video} type="video/mp4" />
            <track kind="captions" src={TOUR.captions} srcLang="en" label="English" default />
          </video>
        </section>

        <section className="about-sec">
          <h3>Three things to check</h3>
          <ul className="about-checks">
            {JUDGING.map((p) => (
              <li key={p.title}>
                <Check size={16} strokeWidth={2} aria-hidden />
                <div>
                  <b>{p.title}</b>
                  <span>{p.how}</span>
                </div>
              </li>
            ))}
          </ul>
          <div className="about-products" aria-label="Stripe products used">
            {PRODUCTS.map((p) => (
              <span key={p}>{p}</span>
            ))}
          </div>
        </section>

        <section className="about-sec about-problem">
          <div>
            <h3>The problem</h3>
            <p>AI products pay for every model call. A customer on a $20 plan can burn $60 of AI in a month. You lose money on your best users, and the Stripe dashboard does not show it.</p>
          </div>
          <LeakPicture />
        </section>

        <section className="about-sec">
          <h3>How it works</h3>
          <ol className="about-flow">
            {STEPS.map((s, i) => (
              <li key={s.title}>
                <span className="about-step-ic" aria-hidden>
                  <s.icon size={16} strokeWidth={1.6} />
                </span>
                <span className="about-step-n">{i + 1}</span>
                <b>{s.title}</b>
                <span>{s.body}</span>
              </li>
            ))}
          </ol>
        </section>

        <section className="about-sec about-try">
          <h3>Try it in 60 seconds</h3>
          <p className="about-sub">The demo is pipwick, a made-up AI coding assistant in a Stripe sandbox.</p>
          <div className="about-try-row">
            <button className="btn" onClick={() => jump('/')}>
              <TrendingDown size={15} strokeWidth={1.7} aria-hidden /> See the margin
            </button>
            <button className="btn" onClick={() => jump('/replay')}>
              <History size={15} strokeWidth={1.7} aria-hidden /> See the replay
            </button>
            <button className="btn primary" onClick={() => jump('/bill')}>
              <CreditCard size={15} strokeWidth={1.7} aria-hidden /> Pay with a test card <ArrowRight size={15} strokeWidth={1.7} aria-hidden />
            </button>
          </div>
          <p className="about-card">Test card: <code className="inline">4242 4242 4242 4242</code>, any future date, any CVC.</p>
        </section>

        <Fold className="about-fold" title="What it solves from the Make it Count list" hint="Three problems from the organisers' list.">
          <ul className="about-checks">
            {PROBLEMS.map((p) => (
              <li key={p.title}>
                <Check size={16} strokeWidth={2} aria-hidden />
                <div>
                  <b>{p.title}</b>
                  <span>{p.how}</span>
                </div>
              </li>
            ))}
          </ul>
        </Fold>

        <Fold className="about-fold" title="Works with" hint="Stripe, Metronome, the AI providers and Slack.">
          <ProviderGroups groups={WORKS_WITH} compact />
        </Fold>

        <Fold className="about-fold" title="Next to what you use today" hint="Spreadsheets, Sigma, usage billing tools and consultants.">
          <div className="about-table" role="table" aria-label="pricelab next to other options">
            <div className="about-tr head" role="row">
              <span role="columnheader">Option</span>
              <span role="columnheader">What it does</span>
              <span role="columnheader">What pricelab adds</span>
            </div>
            {ALTERNATIVES.map(([name, does, adds]) => (
              <div className="about-tr" role="row" key={name}>
                <b role="cell">{name}</b>
                <span role="cell">{does}</span>
                <span role="cell" className="adds">{adds}</span>
              </div>
            ))}
          </div>
        </Fold>

        <footer className="about-foot">
          <span>Built for Make it Count, Chennai, 5 Dec 2026.</span>
          <span className="about-links">
            <a href={REPO} target="_blank" rel="noreferrer">Source on GitHub</a>
            <a href={LIVE} target="_blank" rel="noreferrer">Live app</a>
          </span>
        </footer>
      </div>
    </div>
  )
}

export function AboutBanner({ onOpen, onDismiss }: { onOpen: () => void; onDismiss: () => void }) {
  return (
    <div className="about-bar" role="region" aria-label="About pricelab">
      <div className="about-bar-in">
        <Sparkles size={15} strokeWidth={1.7} aria-hidden />
        <span>
          <b>New here?</b> What pricelab is, in 30 seconds.
        </span>
        <button className="btn small" onClick={onOpen}>
          Read it
        </button>
        <button className="btn plain icon small" onClick={onDismiss} aria-label="Hide this">
          <X size={15} strokeWidth={1.7} />
        </button>
      </div>
    </div>
  )
}
