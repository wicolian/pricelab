import { useEffect, useRef, useState, type ReactNode } from 'react'
import { ChevronDown, Info, Search, Menu, Monitor, Moon, PanelLeftClose, PanelLeftOpen, SlidersHorizontal, Sun, X, type LucideIcon } from 'lucide-react'
import { Logo } from './ui'
import { Mark as Brand } from './brand'
import { MOD } from './Palette'

export type Item = { path: string; label: string; icon?: LucideIcon; brand?: [string, string]; done?: boolean; onClick?: () => void; active?: boolean }
/** a group with fold set starts closed, and opens by itself when the current page is in it */
export type Group = { title: string; items: Item[]; fold?: boolean }
export type Theme = 'auto' | 'light' | 'dark'

export function AppMark() {
  return (
    <svg className="pl-mark" width="22" height="22" viewBox="0 0 32 32" aria-hidden>
      <rect width="32" height="32" rx="8" className="bg" />
      <path d="M8 22h16" className="fg" strokeWidth="2.2" strokeLinecap="round" />
      <path d="M9.5 18l4.5-5.5 3.5 3.5 5-6.5" fill="none" className="fg" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}

type Props = {
  groups: Group[]
  path: string
  go: (p: string) => void
  rail: boolean
  setRail: (v: boolean) => void
  drawer: boolean
  setDrawer: (v: boolean) => void
  theme: Theme
  setTheme: (t: Theme) => void
  onPalette: () => void
  start: ReactNode
  onAbout: () => void
  account: { connected: boolean; name?: string; mode: string; onClick: () => void }
}

const THEMES: { id: Theme; icon: LucideIcon; label: string }[] = [
  { id: 'auto', icon: Monitor, label: 'Auto' },
  { id: 'light', icon: Sun, label: 'Light' },
  { id: 'dark', icon: Moon, label: 'Dark' },
]

function Account({ account, compact }: { account: Props['account']; compact?: boolean }) {
  if (!account.connected)
    return (
      <button className="side-acct connect" onClick={account.onClick}>
        <Logo kind="stripe" sm />
        {!compact && <span className="t">Connect Stripe</span>}
      </button>
    )
  return (
    <button className="side-acct" onClick={account.onClick} title={account.mode === 'Demo' ? 'Use your own Stripe sandbox' : 'Change the Stripe sandbox'}>
      <Logo kind="stripe" sm />
      {!compact && <span className="t">{account.name}</span>}
      <span className="mode">{account.mode}</span>
    </button>
  )
}

/** the app's navigation: a sidebar on wide screens (it folds to an icon rail), a drawer behind a top bar on small ones */
function readTools(): boolean {
  try {
    return localStorage.getItem('pricelab-tools') === 'open'
  } catch {
    return false
  }
}

export default function Nav(p: Props) {
  const panel = useRef<HTMLElement>(null)
  const opener = useRef<HTMLButtonElement>(null)
  const [tools, setTools] = useState(readTools)
  const toggleTools = () => {
    setTools(!tools)
    try {
      localStorage.setItem('pricelab-tools', tools ? 'closed' : 'open')
    } catch {
      /* private mode */
    }
  }

  // the drawer: esc closes it, focus stays inside, focus goes back to the menu button
  useEffect(() => {
    if (!p.drawer) return
    const el = panel.current
    el?.querySelector<HTMLElement>('a, button')?.focus()
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') p.setDrawer(false)
      if (e.key !== 'Tab' || !el) return
      const all = [...el.querySelectorAll<HTMLElement>('a[href], button:not([disabled])')].filter((x) => x.offsetParent !== null)
      if (!all.length) return
      const first = all[0]
      const last = all[all.length - 1]
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault()
        last.focus()
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault()
        first.focus()
      }
    }
    document.addEventListener('keydown', onKey)
    document.body.classList.add('lock')
    const back = opener.current
    return () => {
      document.removeEventListener('keydown', onKey)
      document.body.classList.remove('lock')
      back?.focus()
    }
  }, [p.drawer]) // eslint-disable-line react-hooks/exhaustive-deps

  const link = (it: Item) => {
    const on = it.active ?? p.path === it.path
    return (
      <a
        key={it.path + it.label}
        href={it.path}
        className={'side-link' + (on ? ' on' : '')}
        aria-current={on && it.active === undefined ? 'page' : undefined}
        aria-pressed={it.active}
        role={it.active === undefined ? undefined : 'button'}
        title={p.rail ? it.label : undefined}
        onClick={(e) => {
          e.preventDefault()
          p.setDrawer(false)
          if (it.onClick) it.onClick()
          else p.go(it.path)
        }}
      >
        <span className="ico" aria-hidden>
          {it.brand ? (
            <span className="brand-pair">
              {it.brand.map((b) => (
                <Brand key={b} kind={b} />
              ))}
            </span>
          ) : it.icon ? (
            <it.icon size={16} strokeWidth={1.6} />
          ) : null}
          {it.done && !on && <span className="dot" />}
        </span>
        <span className="t">{it.label}</span>
        {it.done && <span className="sr">, done</span>}
      </a>
    )
  }

  const cycle = () => p.setTheme(p.theme === 'auto' ? 'light' : p.theme === 'light' ? 'dark' : 'auto')
  const ThemeIcon = THEMES.find((t) => t.id === p.theme)?.icon ?? Monitor
  const themeLabel = THEMES.find((t) => t.id === p.theme)?.label ?? 'Auto'

  return (
    <>
      <header className="topbar">
        <button ref={opener} className="icon-btn" onClick={() => p.setDrawer(true)} aria-label="Open menu" aria-expanded={p.drawer} aria-controls="side">
          <Menu size={20} strokeWidth={1.7} />
        </button>
        <a className="brand" href="/" onClick={(e) => { e.preventDefault(); p.go('/') }}>
          <AppMark />
          pricelab
        </a>
        <Account account={p.account} compact />
      </header>

      {p.drawer && <div className="side-scrim" onClick={() => p.setDrawer(false)} aria-hidden />}
      <aside
        id="side"
        ref={panel}
        className={'side' + (p.rail ? ' rail' : '') + (p.drawer ? ' open' : '')}
        aria-label="Navigation"
        {...(p.drawer ? { role: 'dialog', 'aria-modal': true } : {})}
      >
        <div className="side-head">
          <a className="brand" href="/" onClick={(e) => { e.preventDefault(); p.setDrawer(false); p.go('/') }} title="pricelab">
            <AppMark />
            <span className="t">pricelab</span>
          </a>
          <button className="icon-btn side-fold" onClick={() => p.setRail(!p.rail)} aria-label={p.rail ? 'Expand the sidebar' : 'Collapse the sidebar'} title={p.rail ? 'Expand' : 'Collapse'}>
            {p.rail ? <PanelLeftOpen size={16} strokeWidth={1.6} /> : <PanelLeftClose size={16} strokeWidth={1.6} />}
          </button>
          <button className="icon-btn side-close" onClick={() => p.setDrawer(false)} aria-label="Close menu">
            <X size={18} strokeWidth={1.7} />
          </button>
        </div>

        <button className="side-link side-search" onClick={() => { p.setDrawer(false); p.onPalette() }} title={p.rail ? `Search (${MOD} K)` : undefined} aria-keyshortcuts={MOD === 'Ctrl' ? 'Control+K' : 'Meta+K'}>
          <span className="ico" aria-hidden>
            <Search size={16} strokeWidth={1.6} />
          </span>
          <span className="t">Search</span>
          <kbd className="t">{MOD} K</kbd>
        </button>
        <div className="side-start">{p.start}</div>

        <nav className="side-groups">
          {p.groups.map((g) => {
            if (!g.fold)
              return (
                <div key={g.title} className="side-group">
                  <div className="side-h">{g.title}</div>
                  {g.items.map(link)}
                </div>
              )
            const open = tools || g.items.some((it) => it.path === p.path || it.active)
            return (
              <div key={g.title} className="side-group side-fold-group">
                <button className="side-link side-fold-h" aria-expanded={open} onClick={toggleTools} title={p.rail ? g.title : undefined}>
                  <span className="ico" aria-hidden>
                    <SlidersHorizontal size={16} strokeWidth={1.6} />
                  </span>
                  <span className="t">{g.title}</span>
                  <ChevronDown size={14} strokeWidth={1.7} className="chev" aria-hidden />
                </button>
                {open && <div className="side-fold-items">{g.items.map(link)}</div>}
              </div>
            )
          })}
        </nav>

        <div className="side-foot">
          <button className="side-link" onClick={() => { p.setDrawer(false); p.onAbout() }} title={p.rail ? 'About pricelab' : undefined}>
            <span className="ico" aria-hidden>
              <Info size={16} strokeWidth={1.6} />
            </span>
            <span className="t">About</span>
          </button>
          <button className="side-link" onClick={cycle} aria-label={`Theme: ${themeLabel}. Change it`} title={p.rail ? `Theme: ${themeLabel}` : undefined}>
            <span className="ico" aria-hidden>
              <ThemeIcon size={16} strokeWidth={1.6} />
            </span>
            <span className="t">Theme: {themeLabel}</span>
          </button>
          <Account account={p.account} compact={p.rail} />
        </div>
      </aside>
    </>
  )
}
