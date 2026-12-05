import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { brandOf, Mark } from './brand'
import { ChevronDown, Ellipsis, Lock, Plug, type LucideIcon } from 'lucide-react'

export const usd = (cents: number, digits?: number) => {
  const v = cents / 100
  const d = digits ?? (Math.abs(v) >= 1000 ? 0 : 2)
  return (v < 0 ? '-$' : '$') + Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: d, maximumFractionDigits: d })
}
export const usdK = (cents: number) => {
  const v = cents / 100
  if (Math.abs(v) >= 10000) return (v < 0 ? '-$' : '$') + (Math.abs(v) / 1000).toFixed(1) + 'k'
  return usd(cents, 0)
}
// under a dollar still reads in dollars: $0.58, $0.095, $0.0015 (people read prices in dollars, not cents)
export const unitPrice = (cents: number) => {
  if (cents >= 100 || cents === 0) return usd(cents)
  const t = (cents / 100).toFixed(4).replace(/0+$/, '')
  return '$' + (t.split('.')[1].length < 2 ? (cents / 100).toFixed(2) : t)
}
// 100% and up reads as a whole number with a thousands comma (+1,553%), under 100 keeps one decimal
export const pct = (p: number, signed = false) =>
  `${signed && p > 0 ? '+' : ''}${Math.abs(p) >= 100 ? Math.round(p).toLocaleString('en-US') : p.toFixed(1)}%`
export const n = (v: number) => Math.round(v).toLocaleString('en-US')
export const day = (t: number) => new Date(t * 1000).toLocaleDateString('en-US', { month: 'short', day: 'numeric' })
export const ago = (t: number) => {
  const s = Math.max(0, Date.now() / 1000 - t)
  if (s < 60) return 'just now'
  if (s < 3600) return `${Math.floor(s / 60)} min ago`
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`
  return `${Math.floor(s / 86400)} days ago`
}
export const flag = (cc: string) =>
  cc && cc.length === 2 ? String.fromCodePoint(...[...cc.toUpperCase()].map((c) => 127397 + c.charCodeAt(0))) : ''

/** marks we do not ship a logo file for: the first letters of the name, plainly */
const initials: Record<string, [string, string]> = {
  bedrock: ['Br', 'AWS Bedrock'],
}

/** a provider's official mark in a small tile (see brand.tsx for where each comes from) */
export function Logo({ kind, sm }: { kind: string; sm?: boolean }) {
  if (kind === 'providers')
    return (
      <span className={`logo-mark letter${sm ? ' sm' : ''}`} aria-label="AI providers" role="img">
        <Plug strokeWidth={1.6} />
      </span>
    )
  const [id, b] = brandOf(kind)
  if (!b) {
    const [t, label] = initials[kind] ?? [kind.slice(0, 2), kind]
    return (
      <span className={`logo-mark letter${sm ? ' sm' : ''}`} aria-label={label} role="img">
        {t}
      </span>
    )
  }
  // stripe keeps its purple tile and openai its black one; the rest sit on the quiet inset tile
  const tile = id === 'stripe' ? 'stripe' : id === 'openai' || id === 'chatgpt' || id === 'codex' ? 'ai' : id === 'metronome' ? 'metronome' : 'brand'
  return (
    <span className={`logo-mark ${tile}${sm ? ' sm' : ''}`} title={b.name}>
      <Mark kind={id} />
    </span>
  )
}

/** number that counts up from the last value it showed (or zero) */
export function Count({ value, format, ms = 700 }: { value: number; format: (v: number) => string; ms?: number }) {
  const [shown, setShown] = useState(value)
  const from = useRef(0)
  useEffect(() => {
    const reduce = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
    if (reduce) {
      setShown(value)
      return
    }
    const start = performance.now()
    const a = from.current
    let raf = 0
    const tick = (t: number) => {
      const k = Math.min(1, (t - start) / ms)
      const e = 1 - Math.pow(1 - k, 3)
      setShown(a + (value - a) * e)
      if (k < 1) raf = requestAnimationFrame(tick)
      else from.current = value
    }
    raf = requestAnimationFrame(tick)
    return () => cancelAnimationFrame(raf)
  }, [value, ms])
  return <>{format(shown)}</>
}

/** what they pay against what they cost, with a break-even tick where pay ends */
export function MarginBar({ paid, cost, scale }: { paid: number; cost: number; scale: number }) {
  const w = 160
  const pw = Math.min(w, Math.max(2, (paid / scale) * w))
  const cw = Math.min(w, Math.max(2, (cost / scale) * w))
  return (
    <div className="mbar" title={`pays ${usd(paid)}, costs ${usd(cost)}`} aria-label={`pays ${usd(paid)}, costs ${usd(cost)}`}>
      <div className="paid" style={{ width: pw }} />
      <div className={'cost' + (cost > paid ? ' over' : '')} style={{ width: cw }} />
      <div className="tick" style={{ left: pw }} />
    </div>
  )
}

export function SubNav({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="subnav">
      <div className="subnav-in">
        <h1>{title}</h1>
        <div className="actions">{children}</div>
      </div>
    </div>
  )
}

export function Spin() {
  return <span className="spin" role="status" aria-label="Working" />
}

export function ErrorBox({ error, retry }: { error: string; retry?: () => void }) {
  return (
    <div className="err" role="alert">
      <div style={{ flex: 1 }}>
        <b>That did not work.</b> {error}
      </div>
      {retry && (
        <button className="btn" onClick={retry}>
          Try again
        </button>
      )}
    </div>
  )
}

/** in the public demo, a write action becomes this calm line: what it would do, and how to do it on your own data */
export function DemoLock({ what, onConnect }: { what: string; onConnect: () => void }) {
  return (
    <div className="demo-lock">
      <Lock size={14} strokeWidth={1.7} aria-hidden />
      <span>Connect your own sandbox to {what}.</span>
      <button className="btn" onClick={onConnect}>
        Use your own Stripe sandbox
      </button>
    </div>
  )
}

export function Empty({ title, children, action }: { title: string; children: ReactNode; action?: ReactNode }) {
  return (
    <div className="card">
      <div className="empty">
        <h3>{title}</h3>
        <p>{children}</p>
        {action}
      </div>
    </div>
  )
}

export function Skeleton({ rows = 6 }: { rows?: number }) {
  return (
    <div className="card" style={{ padding: 28, display: 'flex', flexDirection: 'column', gap: 14 }} aria-busy="true">
      {Array.from({ length: rows }).map((_, i) => (
        <div key={i} className="skel" style={{ height: 16, width: `${90 - (i % 3) * 18}%` }} />
      ))}
    </div>
  )
}

/** fetch on mount, expose reload */
export function useLoad<T>(fn: () => Promise<T>, deps: unknown[] = []) {
  const [data, setData] = useState<T | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const fnRef = useRef(fn)
  fnRef.current = fn
  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      setData(await fnRef.current())
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setLoading(false)
    }
  }, [])
  useEffect(() => {
    load()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps)
  return { data, setData, error, setError, loading, reload: load }
}

/** poll while a background job runs */
export function usePoll<T extends { status: string }>(fn: () => Promise<T>, onTick: (v: T) => void, active: boolean, ms = 700) {
  const fnRef = useRef(fn)
  fnRef.current = fn
  const tickRef = useRef(onTick)
  tickRef.current = onTick
  useEffect(() => {
    if (!active) return
    let stop = false
    const run = async () => {
      while (!stop) {
        try {
          const v = await fnRef.current()
          tickRef.current(v)
          if (v.status !== 'running') return
        } catch {
          /* keep polling through a blip */
        }
        await new Promise((r) => setTimeout(r, ms))
      }
    }
    run()
    return () => {
      stop = true
    }
  }, [active, ms])
}

export function Toast({ text, onDone }: { text: string; onDone: () => void }) {
  useEffect(() => {
    const t = setTimeout(onDone, 4200)
    return () => clearTimeout(t)
  }, [onDone])
  return (
    <div className="toast" role="status">
      {text}
    </div>
  )
}

/** progressive disclosure: a quiet row that opens to the detail. native details, so keyboard and screen readers get it for free */
export function Fold({ title, hint, open, children, className }: { title: ReactNode; hint?: ReactNode; open?: boolean; children: ReactNode; className?: string }) {
  return (
    <details className={'fold' + (className ? ' ' + className : '')} open={open}>
      <summary>
        <span className="fold-t">
          <b>{title}</b>
          {hint && <span className="fold-hint">{hint}</span>}
        </span>
        <ChevronDown className="fold-chev" size={18} strokeWidth={1.7} aria-hidden />
      </summary>
      <div className="fold-body">{children}</div>
    </details>
  )
}

/** the overflow for a page's secondary actions, so the header keeps one main button */
export function More({ label = 'More actions', children }: { label?: string; children: ReactNode }) {
  const [open, setOpen] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  const btn = useRef<HTMLButtonElement>(null)
  useEffect(() => {
    if (!open) return
    box.current?.querySelector<HTMLElement>('[role=menuitem]')?.focus()
    const away = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false)
    }
    const key = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setOpen(false)
        btn.current?.focus()
      }
      if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return
      e.preventDefault()
      const items = [...(box.current?.querySelectorAll<HTMLElement>('[role=menuitem]') ?? [])]
      const i = items.indexOf(document.activeElement as HTMLElement)
      items[(i + (e.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length]?.focus()
    }
    document.addEventListener('mousedown', away)
    document.addEventListener('keydown', key)
    return () => {
      document.removeEventListener('mousedown', away)
      document.removeEventListener('keydown', key)
    }
  }, [open])
  return (
    <div className="more" ref={box}>
      <button ref={btn} className="btn more-btn" aria-haspopup="menu" aria-expanded={open} aria-label={label} title={label} onClick={() => setOpen(!open)}>
        <Ellipsis size={18} strokeWidth={1.8} aria-hidden />
      </button>
      {open && (
        <div className="menu" role="menu" onClick={() => setOpen(false)}>
          {children}
        </div>
      )}
    </div>
  )
}

export function MenuItem({ icon: Icon, children, onClick, disabled }: { icon?: LucideIcon; children: ReactNode; onClick: () => void; disabled?: boolean }) {
  return (
    <button role="menuitem" className="menu-item" onClick={onClick} disabled={disabled}>
      {Icon && <Icon size={15} strokeWidth={1.7} aria-hidden />}
      <span>{children}</span>
    </button>
  )
}

/** "1 customer", "7 customers" */
export const plural = (k: number, word: string, many = word + 's') => `${k.toLocaleString('en-US')} ${k === 1 ? word : many}`

/** a refusal or hold reason from the server, in words a person reads: no raw stripe ids, no "is needs response" */
export const plainReason = (t: string) =>
  t
    .replace(/\s*\b(?:du|in|cus|sub|sub_sched|pi|ch|price|prod|cs|evt)_[A-Za-z0-9]{6,}\b/g, '')
    .replace(/\s*\b[A-Z0-9]{6,}-\d{3,}\b/g, '')
    .replace(/\bis needs response\b/g, 'needs a response')
    .replace(/\bis needs_response\b/g, 'needs a response')
    .replace(/\s{2,}/g, ' ')
    .trim()

/** the gross margin the workspace aims for, set on the pricing page (67 until someone changes it) */
export function targetMargin(state: { target_margin_pct?: number } | null | undefined) {
  return state?.target_margin_pct ?? 67
}
