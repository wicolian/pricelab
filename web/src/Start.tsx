import { ArrowRight, Check, ChevronDown, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import type { AppState } from './api'
import { Logo } from './ui'

// "Start here": the one path from sign up to payment, in six steps, ticked off as the person
// really does them. on your own sandbox a step is done when the data says so; on the demo,
// when you have opened it. the home page shows it in full; every step page shows where you are
// and the one click to the next step.

const SEEN = 'pricelab-seen'
const HIDE = 'pricelab-start'
/** set when this browser saw its own payment land (the demo's checkout, or your own bill) */
export const PAID_SEEN = 'paid'

type Step = { id: string; label: string; short: string; path?: string; done: (s: AppState, seen: Set<string>) => boolean }

export const STEPS: Step[] = [
  { id: 'connect', label: 'Sign up: connect Stripe and your AI cost', short: 'Sign up', done: (s) => s.connected },
  { id: 'leak', label: 'Find the leak: who costs more than they pay', short: 'Find the leak', path: '/', done: (s, v) => (s.demo ? v.has('/') : !!s.synced_at) },
  { id: 'replay', label: 'Prove the new price on every customer', short: 'Prove the new price', path: '/replay', done: (s, v) => (s.demo ? v.has('/replay') : s.replay_status === 'done') },
  { id: 'switch', label: 'Switch safely: the server refuses what breaks a rule', short: 'Switch safely', path: '/switch', done: (s, v) => (s.demo ? v.has('/switch') : s.switch_status === 'done') },
  { id: 'pay', label: 'Pay pricelab: start the plan, test card 4242', short: 'Pay pricelab', path: '/bill', done: (_s, v) => v.has('/bill') },
  { id: 'land', label: 'See it land: the page flips to Paid', short: 'See it land', path: '/bill', done: (_s, v) => v.has(PAID_SEEN) },
]

function read(key: string): string | null {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}
function write(key: string, v: string) {
  try {
    localStorage.setItem(key, v)
  } catch {
    /* private mode: the list simply forgets */
  }
}
const readSeen = () => new Set((read(SEEN) ?? '').split(',').filter(Boolean))

/** remember that a page was opened (or that a payment landed), so the list can tick it */
export function markSeen(path: string) {
  const all = readSeen()
  if (all.has(path)) return
  all.add(path)
  write(SEEN, [...all].join(','))
  window.dispatchEvent(new Event('pricelab-seen'))
}

function useSeen(path: string) {
  const [seen, setSeen] = useState(readSeen)
  useEffect(() => {
    markSeen(path)
    setSeen(readSeen())
    const on = () => setSeen(readSeen())
    window.addEventListener('pricelab-seen', on)
    return () => window.removeEventListener('pricelab-seen', on)
  }, [path])
  return seen
}

/** step 1: the three ways to plug any product-led app on Stripe in, and the demo to just look */
export function ConnectWays({ connect, go, demo, onLook }: { connect: () => void; go: (p: string) => void; demo: boolean; onLook?: () => void }) {
  return (
    <div className="ways">
      <ol className="ways-list">
        <li>
          <span className="ways-n">1</span>
          <div>
            <b>Connect Stripe.</b> One click with Continue with Stripe, or paste a test key. Read only.
            <div className="ways-row">
              <Logo kind="stripe" sm />
              <button className="btn" onClick={connect}>
                Connect Stripe
              </button>
            </div>
          </div>
        </li>
        <li>
          <span className="ways-n">2</span>
          <div>
            <b>Connect AI cost.</b> Pick your provider, or send cost events, or set a cost per unit.
            <div className="ways-row">
              {['openai', 'anthropic', 'openrouter', 'vercel_ai_gateway'].map((k) => (
                <Logo key={k} kind={k} sm />
              ))}
              <button className="btn plain" onClick={() => go('/sources')}>
                Data sources
              </button>
            </div>
            <ul className="ways-sub">
              <li>
                <Logo kind="litellm" sm /> LiteLLM proxy: via <code>npx init</code>
              </li>
              <li>
                Your app posts cost events: <code>POST /api/cost-events</code>
              </li>
              <li>
                Or a cost per unit for each meter, on the{' '}
                <button className="link" onClick={() => go('/workspace')}>
                  Workspace
                </button>{' '}
                page
              </li>
            </ul>
          </div>
        </li>
        <li>
          <span className="ways-n">3</span>
          <div>
            <b>Done.</b> Your margin per customer in about a minute.
          </div>
        </li>
      </ol>
      <p className="ways-cli">
        Or in your app's folder: <code>npx github:wicolian/pricelab init</code>
      </p>
      {demo && (
        <button className="btn primary ways-demo" onClick={() => { onLook?.(); go('/') }}>
          Just look around: the demo is connected <ArrowRight size={14} />
        </button>
      )}
    </div>
  )
}

/** the six steps as a numbered list. `home` is the full version at the top of the home page */
export default function GettingStarted({
  state,
  path,
  go,
  connect,
  home,
}: {
  state: AppState | null
  path: string
  go: (p: string) => void
  connect: () => void
  home?: boolean
}) {
  const [hidden, setHidden] = useState(() => read(HIDE) === 'hidden')
  // open by default on wide screens; on a phone it starts as one line, so the nav stays in view
  const [open, setOpen] = useState(() => {
    const v = read(HIDE)
    if (v === 'open' || v === 'closed') return v === 'open'
    return typeof window === 'undefined' || window.innerWidth > 760
  })
  const [ways, setWays] = useState(false)
  const seen = useSeen(path)
  if (!state) return null
  // the home page always shows the path; the sidebar copy steps aside there
  if (!home && (hidden || path === '/')) return null
  const done = STEPS.map((s) => s.done(state, seen))
  const count = done.filter(Boolean).length
  const next = done.indexOf(false)
  const isOpen = home || open
  const toggle = () => {
    write(HIDE, open ? 'closed' : 'open')
    setOpen(!open)
  }
  const pick = (s: Step) => {
    // the sidebar is too narrow for the three ways: there it opens the connect sheet instead
    if (s.id === 'connect' && home) setWays(!ways)
    else if (s.id === 'connect') connect()
    else if (s.path) go(s.path)
  }
  return (
    <section className={'start' + (home ? ' start-home' : '')} aria-label="Start here">
      <div className="start-h">
        {home ? (
          <div className="start-toggle">
            <span className="start-t">Start here: from sign up to payment, in six steps</span>
            <span className="start-n">
              {count} of {STEPS.length}
            </span>
          </div>
        ) : (
          <button className="start-toggle" onClick={toggle} aria-expanded={open}>
            <span className="start-t">Start here</span>
            <span className="start-n">
              {count} of {STEPS.length}
            </span>
            <ChevronDown size={14} strokeWidth={1.7} className="chev" aria-hidden />
          </button>
        )}
        {!home && (
          <button
            className="start-x"
            aria-label="Hide start here"
            title="Hide"
            onClick={() => {
              write(HIDE, 'hidden')
              setHidden(true)
            }}
          >
            <X size={14} strokeWidth={1.7} />
          </button>
        )}
      </div>
      <div className="start-bar" aria-hidden>
        <div style={{ width: `${(count / STEPS.length) * 100}%` }} />
      </div>
      {isOpen && (
        <ol className="start-list">
          {STEPS.map((s, i) => (
            <li key={s.id} className={(done[i] ? 'done' : '') + (i === next ? ' next' : '') + (s.id === 'connect' && ways ? ' open' : '')}>
              <button onClick={() => pick(s)} aria-expanded={s.id === 'connect' && home ? ways : undefined}>
                <span className="start-dot" aria-hidden>
                  {done[i] ? <Check size={11} strokeWidth={2.4} /> : i + 1}
                </span>
                <span>{s.label}</span>
                {done[i] && <span className="sr">, done</span>}
              </button>
              {s.id === 'connect' && ways && <ConnectWays connect={connect} go={go} demo={!!state.demo} onLook={() => setWays(false)} />}
            </li>
          ))}
        </ol>
      )}
      {home && next >= 0 && next !== 0 && (
        <button className="btn primary start-go" onClick={() => pick(STEPS[next])}>
          Step {next + 1}: {STEPS[next].short} <ArrowRight size={14} />
        </button>
      )}
    </section>
  )
}

/** on each step's page: where you are on the path, and the one click to the next step */
export function NextStep({ path, go }: { path: string; go: (p: string) => void }) {
  const at = STEPS.findIndex((s) => s.path === path && s.id !== 'land')
  if (at < 1) return null
  const next = STEPS[at + 1]
  return (
    <nav className="next-step" aria-label="Start here path">
      <span className="next-step-at">
        Step {at + 1} of {STEPS.length}: {STEPS[at].short}
      </span>
      {next && next.path && next.path !== path && (
        <button className="btn plain" onClick={() => go(next.path!)}>
          Next: {next.short} <ArrowRight size={14} />
        </button>
      )}
      {next && next.path === path && <span className="next-step-hint">Then: {next.short.toLowerCase()} on this page</span>}
    </nav>
  )
}
