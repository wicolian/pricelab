import { CornerDownLeft, Search } from 'lucide-react'
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'

// the command palette: cmd+k (ctrl+k) from anywhere, type a few letters, enter.
// every page and the rare actions are here, so nothing has to sit on screen to stay reachable.

export type Command = { id: string; label: string; group: string; icon?: ReactNode; hint?: string; keywords?: string; run: () => void }

export const isMac = typeof navigator !== 'undefined' && /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent)
export const MOD = isMac ? '⌘' : 'Ctrl'

export default function Palette({ commands, onClose }: { commands: Command[]; onClose: () => void }) {
  const [q, setQ] = useState('')
  const [at, setAt] = useState(0)
  const input = useRef<HTMLInputElement>(null)
  const list = useRef<HTMLUListElement>(null)
  const back = useRef<Element | null>(document.activeElement)

  const shown = useMemo(() => {
    const t = q.trim().toLowerCase()
    if (!t) return commands
    const words = t.split(/\s+/)
    return commands.filter((c) => {
      const hay = `${c.label} ${c.group} ${c.keywords ?? ''}`.toLowerCase()
      return words.every((w) => hay.includes(w))
    })
  }, [q, commands])

  useEffect(() => {
    input.current?.focus()
    const prev = back.current
    return () => {
      if (prev instanceof HTMLElement) prev.focus()
    }
  }, [])
  useEffect(() => setAt(0), [q])
  useEffect(() => {
    list.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' })
  }, [at])

  const run = (c?: Command) => {
    if (!c) return
    onClose()
    c.run()
  }
  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault()
      onClose()
    } else if (e.key === 'ArrowDown') {
      e.preventDefault()
      setAt((i) => Math.min(shown.length - 1, i + 1))
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setAt((i) => Math.max(0, i - 1))
    } else if (e.key === 'Enter') {
      e.preventDefault()
      run(shown[at])
    }
  }

  let last = ''
  return (
    <div className="scrim palette-scrim" onClick={onClose}>
      <div className="palette" role="dialog" aria-modal="true" aria-label="Go to or run" onClick={(e) => e.stopPropagation()} onKeyDown={onKey}>
        <label className="palette-in">
          <Search size={16} strokeWidth={1.7} aria-hidden />
          <span className="sr">Go to a page or run an action</span>
          <input
            ref={input}
            type="text"
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Go to a page or run an action"
            role="combobox"
            aria-expanded="true"
            aria-controls="palette-list"
            aria-activedescendant={shown[at] ? `cmd-${shown[at].id}` : undefined}
            autoComplete="off"
            spellCheck={false}
          />
          <kbd>Esc</kbd>
        </label>
        <ul className="palette-list" id="palette-list" role="listbox" ref={list}>
          {shown.length === 0 && <li className="palette-none">Nothing matches "{q}". Try a page name, like replay or bill.</li>}
          {shown.map((c, i) => {
            const head = c.group !== last
            last = c.group
            return (
              <li key={c.id} role="presentation">
                {head && <div className="palette-g">{c.group}</div>}
                <div
                  id={`cmd-${c.id}`}
                  role="option"
                  aria-selected={i === at}
                  className={'palette-item' + (i === at ? ' on' : '')}
                  onMouseMove={() => setAt(i)}
                  onClick={() => run(c)}
                >
                  <span className="palette-ic" aria-hidden>
                    {c.icon}
                  </span>
                  <span className="palette-t">{c.label}</span>
                  {c.hint && <span className="palette-hint">{c.hint}</span>}
                  {i === at && <CornerDownLeft size={14} strokeWidth={1.7} className="palette-enter" aria-hidden />}
                </div>
              </li>
            )
          })}
        </ul>
      </div>
    </div>
  )
}
