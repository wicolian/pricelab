// how pricelab shows ai text: streamed from the server as it is written, with a calm
// working line, the sources of every number as small chips, a fold with the facts,
// stop, and retry that keeps what arrived. the view-only demo replays the stored
// text with the same animation.
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { ApiError, type AiSource, type Claim, type Fact } from './api'

/** post to a server-sent event endpoint and hand each event to `on`. resolves when the stream ends */
export async function streamPost(path: string, body: unknown, on: (event: string, data: any) => void, signal: AbortSignal): Promise<void> {
  const res = await fetch(path, {
    method: 'POST',
    headers: body ? { 'content-type': 'application/json' } : undefined,
    body: body ? JSON.stringify(body) : undefined,
    signal,
  })
  if (!res.ok) {
    let msg = `request failed (${res.status})`
    try {
      msg = (await res.json())?.error ?? msg
    } catch {
      /* not json */
    }
    throw new ApiError(res.status, msg)
  }
  const reader = res.body!.getReader()
  const dec = new TextDecoder()
  let buf = ''
  for (;;) {
    const { value, done } = await reader.read()
    if (done) break
    buf += dec.decode(value, { stream: true })
    let i
    while ((i = buf.indexOf('\n\n')) >= 0) {
      const block = buf.slice(0, i)
      buf = buf.slice(i + 2)
      let event = 'message'
      const data: string[] = []
      for (const line of block.split('\n')) {
        if (line.startsWith('event:')) event = line.slice(6).trim()
        else if (line.startsWith('data:')) data.push(line.slice(5).replace(/^ /, ''))
      }
      if (data.length) {
        try {
          on(event, JSON.parse(data.join('\n')))
        } catch {
          /* a broken event is skipped */
        }
      }
    }
  }
}

/** a link only for a web address; anything else (javascript:, data:) renders as plain text */
export const webHref = (url?: string | null) => (url && /^https?:\/\//i.test(url) ? url : undefined)

export const aborted = (e: unknown) => e instanceof DOMException && e.name === 'AbortError'

export function reducedMotion() {
  return typeof window !== 'undefined' && window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
}

/** 0 to 1 over `ms`, once, when `active` turns on. instant with reduced motion */
export function useReplay(active: boolean, ms = 1500) {
  const [p, setP] = useState(active ? 0 : 1)
  useEffect(() => {
    if (!active || reducedMotion()) {
      setP(1)
      return
    }
    setP(0)
    let raf = 0
    const start = performance.now()
    const tick = (t: number) => {
      const x = Math.min(1, (t - start) / ms)
      setP(x)
      if (x < 1) raf = requestAnimationFrame(tick)
    }
    raf = requestAnimationFrame(tick)
    return () => cancelAnimationFrame(raf)
  }, [active, ms])
  return p
}

/** cut a list of texts so that `p` of all their characters show, in order, like a stream */
export function revealAll(texts: string[], p: number): string[] {
  if (p >= 1) return texts
  const total = texts.reduce((a, t) => a + t.length, 0)
  let left = Math.ceil(total * p)
  return texts.map((t) => {
    const take = Math.max(0, Math.min(t.length, left))
    left -= take
    return t.slice(0, take)
  })
}

export type AiStatus = 'thinking' | 'streaming' | 'done' | 'error' | 'stopped'

const SHORT: Record<string, string> = { page: 'Pricing page', stripe: 'Stripe', cost: 'AI cost', pricelab: 'This proposal' }

export function SourceChip({ id, sources }: { id: string; sources: AiSource[] }) {
  const s = sources.find((x) => x.id === id)
  if (!s) return null
  const label = s.kind === 'competitor' ? s.label : (SHORT[s.id] ?? s.label)
  const title = `${s.label}${s.fictional ? ' (fictional)' : ''}`
  const href = webHref(s.url)
  return href ? (
    <a className={'src-chip k-' + s.kind} href={href} target="_blank" rel="noreferrer" title={title}>
      {label}
    </a>
  ) : (
    <span className={'src-chip k-' + s.kind} title={title}>
      {label}
    </span>
  )
}

/** a thinking line: what is happening, never a bare spinner */
export function Thinking({ label }: { label: string }) {
  return (
    <div className="ai-thinking" role="status">
      <span className="ai-pulse" aria-hidden />
      <span>{label}</span>
    </div>
  )
}

/** claims with their source chips. the caret sits at the end while text still arrives */
export function AiClaims({ claims, sources, status }: { claims: Claim[]; sources: AiSource[]; status: AiStatus }) {
  const live = status === 'streaming' || status === 'thinking'
  return (
    <div className="ai-text" aria-busy={live}>
      {claims.map((c, i) => (
        <p key={i}>
          {c.text}
          {live && i === claims.length - 1 ? <span className="ai-caret" aria-hidden /> : null}
          {c.sources.length > 0 && (!live || i < claims.length - 1) && (
            <span className="src-chips">
              {c.sources.map((s) => (
                <SourceChip key={s} id={s} sources={sources} />
              ))}
            </span>
          )}
        </p>
      ))}
    </div>
  )
}

/** the foot of a streamed answer: stop while it runs, retry when it stopped or failed */
export function AiFoot({ status, error, onStop, onRetry, kept }: { status: AiStatus; error?: string; onStop?: () => void; onRetry?: () => void; kept?: boolean }) {
  if (status === 'streaming' || status === 'thinking')
    return onStop ? (
      <div className="ai-foot">
        <button className="btn plain small" onClick={onStop}>
          Stop
        </button>
      </div>
    ) : null
  if (status === 'error' || status === 'stopped')
    return (
      <div className={'ai-foot ' + (status === 'error' ? 'bad' : '')} role={status === 'error' ? 'alert' : undefined}>
        <span>
          {status === 'stopped' ? 'Stopped.' : <b>That did not finish.</b>} {status === 'error' && error ? error + ' ' : ''}
          {kept ? 'What arrived is kept above.' : ''}
        </span>
        {onRetry && (
          <button className="btn small" onClick={onRetry}>
            Try again
          </button>
        )}
      </div>
    )
  return null
}

/** "how this was worked out": every fact the answer could use, by source */
export function Workings({ facts, sources, dropped, model, children }: { facts: Fact[]; sources: AiSource[]; dropped?: number; model?: string; children?: ReactNode }) {
  const ref = useRef<HTMLDetailsElement>(null)
  if (!facts.length) return null
  const groups = sources.filter((s) => facts.some((f) => f.source === s.id))
  return (
    <details className="ai-fold" ref={ref}>
      <summary>How this was worked out</summary>
      <div className="ai-fold-body">
        <p className="sub">
          Each number in the explanations is one of these facts. pricelab checks every sentence after it is written
          {dropped ? `, and removed ${dropped} that quoted a number found in no source.` : ', and removes any sentence with a number found in no source.'}
          {model ? ` Written by ${model}.` : ''}
        </p>
        {children}
        {groups.map((s) => (
          <div key={s.id} className="ai-facts">
            <div className="ai-facts-h">
              <SourceChip id={s.id} sources={sources} />
              {s.fictional && <span className="tag">Fictional</span>}
            </div>
            <ul>
              {facts
                .filter((f) => f.source === s.id)
                .map((f, i) => (
                  <li key={i}>{f.text}</li>
                ))}
            </ul>
          </div>
        ))}
      </div>
    </details>
  )
}
