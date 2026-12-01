import { useEffect, useRef, useState } from 'react'
import { api, type ActivityItem } from './api'
import { Logo } from './ui'

type Group = { key: string; first: ActivityItem; last: ActivityItem; count: number; ms: number; failed: number }

const label: Record<string, string> = { stripe: 'Stripe', metronome: 'Metronome', ai: 'AI', providers: 'AI providers' }

/** live feed of every stripe, metronome and llm call this workspace makes, with the reason */
export default function Hood({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [groups, setGroups] = useState<Group[]>([])
  const [totals, setTotals] = useState({ stripe: 0, metronome: 0, ai: 0, providers: 0 })
  const last = useRef(0)

  useEffect(() => {
    let stop = false
    const tick = async () => {
      while (!stop) {
        try {
          const r = await api<{ items: ActivityItem[]; totals: typeof totals; last: number }>(`/api/activity?after=${last.current}`)
          setTotals(r.totals)
          if (r.items.length) {
            last.current = r.items[r.items.length - 1].id
            setGroups((prev) => {
              const out = [...prev]
              for (const it of r.items) {
                // runs of the same kind of call collapse into one row with a counter
                const key = `${it.service}|${it.what}|${it.why.split(':')[0]}`
                const top = out[0]
                if (top && top.key === key) {
                  out[0] = { ...top, last: it, count: top.count + 1, ms: top.ms + it.ms, failed: top.failed + (it.status >= 400 ? 1 : 0) }
                } else {
                  out.unshift({ key, first: it, last: it, count: 1, ms: it.ms, failed: it.status >= 400 ? 1 : 0 })
                }
              }
              return out.slice(0, 120)
            })
          }
        } catch {
          /* not connected yet */
        }
        await new Promise((r) => setTimeout(r, open ? 700 : 2500))
      }
    }
    tick()
    return () => {
      stop = true
    }
  }, [open])

  return (
    <aside className={'hood' + (open ? ' open' : '')} aria-hidden={!open} aria-label="Under the hood">
      <div className="hood-head">
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <h3>Under the hood</h3>
          <button className="btn plain" onClick={onClose} aria-label="Close">
            Close
          </button>
        </div>
        <p>Every call pricelab makes, why it makes it, and what came back.</p>
        <div className="hood-totals">
          {(['stripe', 'metronome', 'ai', 'providers'] as const).filter((k) => k !== 'providers' || totals.providers > 0).map((k) => (
            <div className="hood-total" key={k}>
              <Logo kind={k} sm />
              <div>
                <b>{totals[k]}</b>
                {label[k]}
              </div>
            </div>
          ))}
        </div>
      </div>
      <div className="hood-feed" aria-live="polite">
        {groups.length === 0 && (
          <div className="hood-empty">Nothing yet. Check margin or run a replay and watch the calls land here.</div>
        )}
        {groups.map((g) => (
          <div className="hood-item" key={g.key + g.first.id}>
            <Logo kind={g.first.service} sm />
            <div style={{ minWidth: 0 }}>
              <div className="t">
                {g.last.what} {g.count > 1 && <span className="x" key={g.count}>x{g.count}</span>}
              </div>
              <div className="w">{g.last.why || 'No reason recorded'}</div>
              <div className="e">
                <span>
                  {g.first.method} {g.first.path}
                </span>
                <span className={g.failed ? 'bad' : 'ok'}>{g.failed ? `${g.failed} failed` : g.last.status}</span>
                <span>{Math.round(g.ms / g.count)} ms{g.count > 1 ? ' avg' : ''}</span>
                {g.last.object && <span>{g.last.object}</span>}
              </div>
            </div>
          </div>
        ))}
      </div>
    </aside>
  )
}
