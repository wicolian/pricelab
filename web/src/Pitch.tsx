import { useEffect, useState } from 'react'
import { Check, Copy } from 'lucide-react'
import { siGithub } from 'simple-icons'
import type { AppState } from './api'
import { AppMark } from './Nav'
import { Logo } from './ui'
import './pitch.css'

const ENTERED = 'pricelab-entered'
const REPO = 'https://github.com/wicolian/pricelab'
const INIT = 'npx github:wicolian/pricelab init'

/** the visitor went past the landing page once (or signed in): open the app at / from now on */
export function markEntered() {
  try {
    localStorage.setItem(ENTERED, '1')
  } catch {
    /* private mode */
  }
}
function entered(): boolean {
  try {
    return localStorage.getItem(ENTERED) === '1'
  } catch {
    return false
  }
}

/** the landing shows at /pitch always, and at / for a visitor who has not signed in with their own stripe yet */
export function showPitch(path: string, state: AppState | null): boolean {
  if (path === '/pitch') return true
  if (path !== '/') return false
  // back from the stripe sign-in: straight into the app
  const q = new URLSearchParams(location.search)
  if (q.get('signed_in') || q.get('granted') || location.hash === '#about') {
    markEntered()
    return false
  }
  if (entered()) return false
  return !state || !state.connected || !!state.demo
}

// 45 customers in the pipwick sandbox, 90 days. 7 cost more in AI than they pay today;
// after the replay none do, and 25 of the 45 bills stay exactly the same.
const CUSTOMERS = 45
const LOSING = new Set([3, 9, 16, 22, 27, 35, 41])
const SAME_AFTER = new Set([0, 1, 2, 4, 5, 7, 8, 10, 12, 13, 14, 17, 19, 20, 23, 24, 26, 29, 31, 32, 36, 38, 40, 43, 44])

function Plates({ after }: { after?: boolean }) {
  return (
    <div className="pt-plates" role="img" aria-label={after ? '45 customers, none losing money, 25 bills unchanged' : '45 customers, 7 losing money'}>
      {Array.from({ length: CUSTOMERS }, (_, i) => {
        const kind = after ? (SAME_AFTER.has(i) ? 'same' : 'new') : LOSING.has(i) ? 'loss' : 'ok'
        return <span key={i} className={'pt-plate ' + kind} />
      })}
    </div>
  )
}

function CopyLine({ text }: { text: string }) {
  const [done, setDone] = useState(false)
  useEffect(() => {
    if (!done) return
    const t = setTimeout(() => setDone(false), 1600)
    return () => clearTimeout(t)
  }, [done])
  return (
    <div className="pt-cmd">
      <code>
        <span className="pt-prompt" aria-hidden>$</span> {text}
      </code>
      <button
        className="icon-btn"
        aria-label={done ? 'Copied' : 'Copy command'}
        onClick={() => {
          navigator.clipboard?.writeText(text).then(() => setDone(true), () => {})
        }}
      >
        {done ? <Check size={16} strokeWidth={1.8} /> : <Copy size={16} strokeWidth={1.6} />}
      </button>
    </div>
  )
}

const STEPS = [
  {
    title: 'Find the leak',
    body: 'pricelab reads your Stripe customers, invoices and Billing meters, adds what each customer cost you in AI, and shows who costs more than they pay.',
    stripe: 'Billing meters, Metronome',
  },
  {
    title: 'Prove the new price on real invoices',
    body: 'Pick a fairer price. pricelab replays it on your last 90 days of real invoices with Stripe invoice previews, so you see every bill before anyone does.',
    stripe: 'Invoice preview, tiered prices, credit grants, test clocks',
  },
  {
    title: 'Switch safely',
    body: 'Customers move at their next renewal with notice first. No price goes up more than 50% in one step, and the founder approves every switch.',
    stripe: 'Subscription Schedules, webhooks',
  },
]

const ANSWERS = [
  {
    q: 'Who it is for',
    a: 'Founders of AI apps on Stripe who sell flat plans. Their best customers can cost them the most, and nobody sees it until the bill from the AI provider lands.',
  },
  {
    q: 'Why now',
    a: 'Every app now pays per token, but still sells per seat. Cloudflare emailed its customers about new observability pricing; pricelab is that flow, without the spreadsheet.',
  },
  {
    q: 'How Stripe powers it',
    a: 'Continue with Stripe to connect. Meters and tiered prices define the plan, 405 invoice previews prove it, Subscription Schedules apply it, Checkout and webhooks collect pricelab’s own fee.',
  },
  {
    q: 'What is original',
    a: 'Pricing is usually a guess. pricelab replays a new price on your real past invoices first, so the margin number you approve is the one you get.',
  },
  {
    q: 'Cross-border',
    a: 'pipwick bills customers in 18 countries in USD, and its Stripe account settles in INR. pricelab shows margin per country and per currency.',
  },
  {
    q: 'Is it fair',
    a: 'At most 50% more per step, notice before any change, and 25 of 45 bills do not change at all. The server refuses to switch a customer with an open dispute or an unpaid invoice.',
  },
]

const SOURCES: [string, string][] = [
  ['stripe', 'Stripe'],
  ['openai', 'OpenAI'],
  ['anthropic', 'Anthropic'],
  ['openrouter', 'OpenRouter'],
  ['vercel_ai_gateway', 'Vercel AI Gateway'],
  ['litellm', 'LiteLLM'],
  ['metronome', 'Metronome'],
  ['slack', 'Slack'],
]

export default function Pitch({ onDemo, onSignUp, onSignIn }: { onDemo: () => void; onSignUp: () => void; onSignIn: () => void }) {
  useEffect(() => {
    const prev = document.title
    document.title = 'pricelab: find the AI customers who cost you money'
    return () => {
      document.title = prev
    }
  }, [])

  return (
    <div className="pitch">
      <header className="pt-bar">
        <div className="pt-bar-in">
          <a className="pt-brand" href="/pitch">
            <AppMark />
            pricelab
          </a>
          <nav className="pt-links" aria-label="Page">
            <a href="#how">How it works</a>
            <a href="#pricing">Pricing</a>
          </nav>
          <button className="btn plain" onClick={onSignIn}>
            Sign in
          </button>
        </div>
      </header>

      <main>
        <section className="pt-hero">
          <h1>Stop losing money on your heaviest AI users.</h1>
          <p className="pt-lede">
            pricelab reads your Stripe account, finds the customers who cost more in AI than they pay, proves a fairer price on your real invoices, and moves them over safely.
          </p>
          <div className="pt-ctas">
            <button className="btn primary big" onClick={onDemo}>
              Try the live demo
            </button>
            <button className="btn big" onClick={onSignUp}>
              Sign up
            </button>
          </div>
          <p className="pt-built">
            <Logo kind="stripe" sm /> Built on Stripe. The demo is a sandbox, nothing is charged.
          </p>
        </section>

        <section className="pt-section pt-problem" aria-labelledby="pt-problem-h">
          <div className="pt-head">
            <h2 id="pt-problem-h">A flat plan is an all‑you‑can‑eat buffet.</h2>
            <p>Most customers take one plate. A few take ten. On a flat price, you pay for every plate they take.</p>
          </div>

          <div className="pt-compare">
            <figure className="pt-panel">
              <figcaption>
                <span className="pt-when">Today</span>
                <span className="pt-big">47.5%</span>
                <span className="pt-sub">gross margin</span>
              </figcaption>
              <Plates />
              <p className="pt-key">
                <span className="pt-plate loss" aria-hidden /> <b className="pt-loss">7 customers</b> cost more in AI than they pay
              </p>
            </figure>
            <figure className="pt-panel">
              <figcaption>
                <span className="pt-when">After the replay</span>
                <span className="pt-big pt-gain">79.0%</span>
                <span className="pt-sub">gross margin, with Unified credits</span>
              </figcaption>
              <Plates after />
              <p className="pt-key">
                <b className="pt-gain">0 customers</b> lose money.
                <br />
                <span className="pt-plate same" aria-hidden /> 25 bills stay the same
                <span className="pt-gap" />
                <span className="pt-plate new" aria-hidden /> 21 get a new price
              </p>
            </figure>
          </div>

          <div className="pt-worst">
            <p className="pt-worst-t">The heaviest customer paid $5,700 and used $11,203 of AI.</p>
            <div className="pt-bars" aria-hidden>
              <span className="pt-bar-row">
                <span className="pt-bar-l">Paid</span>
                <span className="pt-bar-track"><span className="pt-bar-fill paid" style={{ width: '50.8%' }} /></span>
                <span className="pt-bar-v">$5,700</span>
              </span>
              <span className="pt-bar-row">
                <span className="pt-bar-l">AI cost</span>
                <span className="pt-bar-track"><span className="pt-bar-fill cost" style={{ width: '100%' }} /></span>
                <span className="pt-bar-v">$11,203</span>
              </span>
            </div>
          </div>
          <p className="pt-note">
            pipwick, a made-up AI coding assistant, over 90 days in a Stripe sandbox: $58,152 billed, $30,507 of AI cost, 45 customers.
          </p>
        </section>

        <section className="pt-section" id="how" aria-labelledby="pt-how-h">
          <div className="pt-head">
            <h2 id="pt-how-h">How it works</h2>
            <p>Three steps, each one on Stripe. You can stop after any of them.</p>
          </div>
          <ol className="pt-steps">
            {STEPS.map((s, i) => (
              <li key={s.title} className="pt-step">
                <span className="pt-num" aria-hidden>{i + 1}</span>
                <h3>{s.title}</h3>
                <p>{s.body}</p>
                <p className="pt-uses">
                  <Logo kind="stripe" sm /> {s.stripe}
                </p>
              </li>
            ))}
          </ol>
        </section>

        <section className="pt-section" aria-labelledby="pt-qa-h">
          <div className="pt-head">
            <h2 id="pt-qa-h">The short answers</h2>
          </div>
          <dl className="pt-answers">
            {ANSWERS.map((x) => (
              <div key={x.q} className="pt-answer">
                <dt>{x.q}</dt>
                <dd>{x.a}</dd>
              </div>
            ))}
          </dl>
        </section>

        <section className="pt-section" aria-labelledby="pt-plug-h">
          <div className="pt-head">
            <h2 id="pt-plug-h">Plug in what you already use</h2>
            <p>Continue with Stripe, or paste a test key. AI cost comes from your provider&rsquo;s cost API, your gateway, or one POST per call.</p>
          </div>
          <ul className="pt-logos">
            {SOURCES.map(([id, name]) => (
              <li key={id}>
                <Logo kind={id} />
                <span>{name}</span>
              </li>
            ))}
          </ul>
          <div className="pt-code">
            <CopyLine text={INIT} />
            <p className="pt-api">
              Or send each AI call to <code>POST /api/cost-events</code>
            </p>
          </div>
        </section>

        <section className="pt-section" id="pricing" aria-labelledby="pt-price-h">
          <div className="pt-head">
            <h2 id="pt-price-h">One price, and it is usage-based too</h2>
          </div>
          <div className="pt-price">
            <div className="pt-price-main">
              <p className="pt-price-amt">
                1%<span> of the revenue you bill through Stripe</span>
              </p>
              <p className="pt-price-sub">Free in a sandbox. In live mode, $9 to $499 a month, metered by Stripe.</p>
            </div>
            <ul className="pt-price-list">
              <li><Check size={16} strokeWidth={1.8} aria-hidden /> Margin per customer, model and country</li>
              <li><Check size={16} strokeWidth={1.8} aria-hidden /> Replay on real invoices before you change anything</li>
              <li><Check size={16} strokeWidth={1.8} aria-hidden /> Safe switch with notice and limits</li>
            </ul>
            <button className="btn primary big" onClick={onSignUp}>
              Start free
            </button>
          </div>
        </section>
      </main>

      <footer className="pt-foot">
        <span>Built for Make it Count, Stripe x The Product Folks, Chennai 2026.</span>
        <a href={REPO} target="_blank" rel="noreferrer">
          <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden>
            <path d={siGithub.path} fill="currentColor" />
          </svg>
          Source on GitHub
        </a>
      </footer>
    </div>
  )
}
