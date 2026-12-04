import { Check, ChevronDown, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import type { AppState } from './api'

// the getting started list: the journey in six steps, ticked off as the person really does them.
// on your own sandbox a step is done when the data says so; on the demo, when you have opened it.
// it goes away when every step is done, or when it is hidden.

const SEEN = 'pricelab-seen'
const HIDE = 'pricelab-start'

type Step = { id: string; label: string; path?: string; done: (s: AppState, seen: Set<string>) => boolean }

const STEPS: Step[] = [
  { id: 'margin', label: 'See who costs more than they pay', path: '/', done: (s, v) => (s.demo ? v.has('/') : !!s.synced_at) },
  { id: 'price', label: 'Pick a better price', path: '/models', done: (s, v) => (s.demo ? v.has('/models') : !!s.has_proposals) },
  { id: 'replay', label: 'Replay it on real customers', path: '/replay', done: (s, v) => (s.demo ? v.has('/replay') : s.replay_status === 'done') },
  { id: 'switch', label: 'Switch, inside the guardrails', path: '/switch', done: (s, v) => (s.demo ? v.has('/switch') : s.switch_status === 'done') },
  { id: 'paid', label: 'Get paid: start the plan', path: '/bill', done: (_s, v) => v.has('/bill') },
  { id: 'own', label: 'Use your own Stripe sandbox', done: (s) => s.connected && !s.demo },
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

/** remember that a page was opened, so the demo list can tick it */
export function markSeen(path: string) {
  const all = new Set((read(SEEN) ?? '').split(',').filter(Boolean))
  if (all.has(path)) return
  all.add(path)
  write(SEEN, [...all].join(','))
}

export default function GettingStarted({ state, path, go, connect }: { state: AppState | null; path: string; go: (p: string) => void; connect: () => void }) {
  const [hidden, setHidden] = useState(() => read(HIDE) === 'hidden')
  // open by default on wide screens; on a phone it starts as one line, so the nav stays in view
  const [open, setOpen] = useState(() => {
    const v = read(HIDE)
    if (v === 'open' || v === 'closed') return v === 'open'
    return typeof window === 'undefined' || window.innerWidth > 760
  })
  const [seen, setSeen] = useState(() => new Set((read(SEEN) ?? '').split(',').filter(Boolean)))
  // the page being shown counts as seen
  useEffect(() => {
    markSeen(path)
    setSeen(new Set((read(SEEN) ?? '').split(',').filter(Boolean)))
  }, [path])
  if (!state?.connected || hidden) return null
  const done = STEPS.map((s) => s.done(state, seen))
  const count = done.filter(Boolean).length
  if (count === STEPS.length) return null
  const next = done.indexOf(false)
  const toggle = () => {
    write(HIDE, open ? 'closed' : 'open')
    setOpen(!open)
  }
  return (
    <section className="start" aria-label="Getting started">
      <div className="start-h">
        <button className="start-toggle" onClick={toggle} aria-expanded={open}>
          <span className="start-t">Getting started</span>
          <span className="start-n">
            {count} of {STEPS.length}
          </span>
          <ChevronDown size={14} strokeWidth={1.7} className="chev" aria-hidden />
        </button>
        <button
          className="start-x"
          aria-label="Hide getting started"
          title="Hide"
          onClick={() => {
            write(HIDE, 'hidden')
            setHidden(true)
          }}
        >
          <X size={14} strokeWidth={1.7} />
        </button>
      </div>
      <div className="start-bar" aria-hidden>
        <div style={{ width: `${(count / STEPS.length) * 100}%` }} />
      </div>
      {open && (
        <ol className="start-list">
          {STEPS.map((s, i) => (
            <li key={s.id} className={(done[i] ? 'done' : '') + (i === next ? ' next' : '')}>
              <button onClick={() => (s.path ? go(s.path) : connect())}>
                <span className="start-dot" aria-hidden>
                  {done[i] ? <Check size={11} strokeWidth={2.4} /> : i + 1}
                </span>
                <span>{s.label}</span>
                {done[i] && <span className="sr">, done</span>}
              </button>
            </li>
          ))}
        </ol>
      )}
    </section>
  )
}
