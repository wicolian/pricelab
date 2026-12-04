import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { api, type AppState } from './api'
import { Activity, ArrowRightLeft, Building2, ClipboardCheck, Eye, FlaskConical, History, Info, NotebookPen, Plug, Receipt, Tags, TrendingDown, type LucideIcon } from 'lucide-react'
import { Logo, Toast } from './ui'
import Hood from './Hood'
import Connect from './Connect'
import Workspace from './pages/Workspace'
import Margin from './pages/Margin'
import Models from './pages/Models'
import Replay from './pages/Replay'
import Switch from './pages/Switch'
import Crash from './pages/Crash'
import Bill from './pages/Bill'
import Pricing from './pages/Pricing'
import Finance from './pages/Finance'
import Playground from './pages/Playground'
import Sources from './pages/Sources'
import Owner from './pages/Owner'
import About, { AboutBanner, aboutSeen, markAboutSeen } from './About'

type Ctx = {
  state: AppState | null
  refresh: () => void
  go: (path: string) => void
  toast: (t: string) => void
  connect: () => void
}
const AppCtx = createContext<Ctx>({ state: null, refresh: () => {}, go: () => {}, toast: () => {}, connect: () => {} })
export const useApp = () => useContext(AppCtx)

const steps: { path: string; label: string; icon: LucideIcon; done: (s: AppState) => boolean }[] = [
  { path: '/workspace', label: 'Workspace', icon: Building2, done: (s) => !!s.connected && !!s.synced_at },
  { path: '/sources', label: 'Data', icon: Plug, done: (s) => !!s.has_sources },
  { path: '/', label: 'Margin', icon: TrendingDown, done: (s) => !!s.synced_at },
  { path: '/models', label: 'Pricing', icon: Tags, done: (s) => !!s.has_proposals },
  { path: '/replay', label: 'Replay', icon: History, done: (s) => s.replay_status === 'done' },
  { path: '/switch', label: 'Switch', icon: ArrowRightLeft, done: (s) => s.switch_status === 'done' },
  { path: '/crash', label: 'Crash test', icon: ClipboardCheck, done: (s) => s.crash_status === 'done' },
]

function Mark() {
  return (
    <svg width="20" height="20" viewBox="0 0 32 32" aria-hidden>
      <rect width="32" height="32" rx="8" fill="#fff" />
      <path d="M8 22h16" stroke="#000" strokeWidth="2.2" strokeLinecap="round" />
      <path d="M9.5 18l4.5-5.5 3.5 3.5 5-6.5" fill="none" stroke="#000" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}

type Theme = 'auto' | 'light' | 'dark'
function readTheme(): Theme {
  try {
    const t = localStorage.getItem('pricelab-theme')
    return t === 'light' || t === 'dark' ? t : 'auto'
  } catch {
    return 'auto'
  }
}
function readHood(): boolean {
  try {
    return localStorage.getItem('pricelab-hood') === 'open'
  } catch {
    return false
  }
}

export default function App() {
  const [path, setPath] = useState(location.pathname)
  const [state, setState] = useState<AppState | null>(null)
  const [toast, setToast] = useState<string | null>(null)
  const [theme, setTheme] = useState<Theme>(readTheme)
  const [hood, setHood] = useState(readHood)
  // /connect opens the sheet (the stripe sign-in comes back there on an error)
  const [connectOpen, setConnectOpen] = useState(() => location.pathname === '/connect')
  const [aboutOpen, setAboutOpen] = useState(false)
  const [aboutBar, setAboutBar] = useState(() => !aboutSeen())
  const stepsRef = useRef<HTMLDivElement>(null)
  const [bar, setBar] = useState<{ x: number; w: number } | null>(null)

  // old links and the stripe sign-in's return paths
  useEffect(() => {
    const q = new URLSearchParams(location.search)
    if (location.pathname === '/billing') history.replaceState(null, '', '/bill')
    if (location.pathname === '/connect') history.replaceState(null, '', '/' + (q.toString() ? '?' + q : ''))
    if (q.get('signed_in')) {
      setToast('Signed in with Stripe. Reading your account, read only.')
      history.replaceState(null, '', location.pathname)
    }
    if (q.get('granted')) {
      setToast('Write access granted. You can run the switch now.')
      history.replaceState(null, '', location.pathname)
    }
    if (location.hash === '#about') {
      setAboutOpen(true)
      setAboutBar(false)
    }
    setPath(location.pathname)
  }, [])

  const refresh = useCallback(() => {
    api<AppState>('/api/state')
      .then(setState)
      .catch(() => setState({ connected: false } as AppState))
  }, [])
  useEffect(refresh, [refresh])
  useEffect(() => {
    const on = () => setPath(location.pathname)
    window.addEventListener('popstate', on)
    return () => window.removeEventListener('popstate', on)
  }, [])
  useEffect(() => {
    const root = document.documentElement
    if (theme === 'auto') delete root.dataset.theme
    else root.dataset.theme = theme
    try {
      if (theme === 'auto') localStorage.removeItem('pricelab-theme')
      else localStorage.setItem('pricelab-theme', theme)
    } catch {
      /* private mode */
    }
  }, [theme])
  useEffect(() => {
    try {
      localStorage.setItem('pricelab-hood', hood ? 'open' : 'closed')
    } catch {
      /* private mode */
    }
  }, [hood])
  // the public demo builds its results right after the server starts: follow it until it is ready
  useEffect(() => {
    if (!state?.warming || state.warming === 'error') return
    const t = setTimeout(refresh, 2000)
    return () => clearTimeout(t)
  }, [state, refresh])

  // first visit to the public demo: open the one-pager once
  useEffect(() => {
    if (state?.demo && !aboutSeen()) {
      setAboutOpen(true)
      setAboutBar(false)
    }
  }, [state?.demo])

  // the active-step underline slides between items
  useLayoutEffect(() => {
    const el = stepsRef.current?.querySelector<HTMLAnchorElement>('a.on')
    const host = stepsRef.current
    if (!el || !host) return setBar(null)
    setBar({ x: el.offsetLeft, w: el.offsetWidth })
  }, [path, state])

  const go = useCallback((p: string) => {
    history.pushState(null, '', p)
    setPath(p.split('?')[0])
    window.scrollTo({ top: 0 })
  }, [])

  const page =
    path === '/workspace' ? <Workspace /> :
    path === '/sources' ? <Sources /> :
    path === '/models' ? <Models /> :
    path === '/replay' ? <Replay /> :
    path === '/switch' ? <Switch /> :
    path === '/crash' ? <Crash /> :
    path === '/bill' || path === '/billing' ? <Bill /> :
    path === '/pricing' ? <Pricing /> :
    path === '/finance' ? <Finance /> :
    path === '/playground' ? <Playground /> :
    path === '/owner' ? <Owner /> : <Margin />

  const nav = (to: string, label: string, Icon: LucideIcon, done?: boolean) => (
    <a
      key={to}
      href={to}
      className={(path === to ? 'on ' : '') + (done ? 'done' : '')}
      aria-current={path === to ? 'page' : undefined}
      onClick={(e) => {
        e.preventDefault()
        go(to)
      }}
    >
      <Icon size={15} strokeWidth={1.6} aria-hidden />
      <span className="t">{label}</span>
      {done && path !== to && <span className="dot" aria-label="done" />}
    </a>
  )

  return (
    <AppCtx.Provider value={{ state, refresh, go, toast: setToast, connect: () => setConnectOpen(true) }}>
      <header className="gnav">
        <div className="gnav-in">
          <a className="brand" href="/" onClick={(e) => { e.preventDefault(); go('/') }}>
            <Mark />
            pricelab
          </a>
          <nav className="steps" ref={stepsRef} aria-label="steps">
            {steps.map((s) => nav(s.path, s.label, s.icon, state ? s.done(state) : false))}
            <span className="sep" aria-hidden />
            {nav('/playground', 'Playground', FlaskConical)}
            {nav('/finance', 'Finance', NotebookPen)}
            {nav('/bill', 'Bill', Receipt)}
            <a
              href="#about"
              className={aboutOpen ? 'on-sheet' : ''}
              onClick={(e) => {
                e.preventDefault()
                setAboutOpen(true)
                setAboutBar(false)
              }}
              aria-label="About pricelab"
              title="About pricelab"
            >
              <Info size={15} strokeWidth={1.6} aria-hidden />
              <span className="t about-t">About</span>
            </a>
            {bar && <span className="bar" style={{ width: bar.w, transform: `translateX(${bar.x}px)` }} />}
          </nav>
          <div className="gnav-right">
            <button className={'hood-toggle' + (hood ? ' on' : '')} onClick={() => setHood((h) => !h)} aria-pressed={hood} aria-label="Under the hood" title="Under the hood">
              <Activity size={14} strokeWidth={1.8} aria-hidden />
              <span className="hood-label">Under the hood</span>
            </button>
            {state?.connected ? (
              <button className="acct-chip" onClick={() => setConnectOpen(true)} title={state.demo ? 'Use your own Stripe sandbox' : 'Change the Stripe sandbox'}>
                <Logo kind="stripe" sm />
                <span className="hood-label">{state.account?.name}</span>
                <span className="mode">{state.demo ? 'Demo' : state.mode === 'test' ? 'Test' : 'Sandbox'}</span>
              </button>
            ) : (
              <button className="acct-chip connect" onClick={() => setConnectOpen(true)}>
                Connect Stripe
              </button>
            )}
            <div className="theme" role="group" aria-label="theme">
              {(['auto', 'light', 'dark'] as Theme[]).map((t) => (
                <button key={t} className={theme === t ? 'on' : ''} onClick={() => setTheme(t)}>
                  {t[0].toUpperCase() + t.slice(1)}
                </button>
              ))}
            </div>
          </div>
        </div>
      </header>
      <main className={'main' + (hood ? ' shift' : '')}>
        {aboutBar && (
          <AboutBanner
            onOpen={() => {
              setAboutOpen(true)
              setAboutBar(false)
            }}
            onDismiss={() => {
              markAboutSeen()
              setAboutBar(false)
            }}
          />
        )}
        {state?.demo && (
          <div className="demo-bar" role="status">
            <div className="demo-bar-in">
              <Eye size={15} strokeWidth={1.7} aria-hidden />
              <span>
                <b>Demo data, view only.</b>{' '}
                <span className="demo-why">tutorly is a made-up AI tutoring app in a Stripe sandbox. Bring your own sandbox to run the switch.</span>
              </span>
              <button className="btn" onClick={() => setConnectOpen(true)}>
                Use your own Stripe sandbox
              </button>
            </div>
          </div>
        )}
        {page}
      </main>
      <Hood open={hood} onClose={() => setHood(false)} />
      {aboutOpen && <About onClose={() => setAboutOpen(false)} go={go} />}
      {connectOpen && <Connect onClose={() => setConnectOpen(false)} />}
      {toast && <Toast text={toast} onDone={() => setToast(null)} />}
    </AppCtx.Provider>
  )
}
