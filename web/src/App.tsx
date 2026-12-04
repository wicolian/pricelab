import { createContext, useCallback, useContext, useEffect, useState } from 'react'
import { api, type AppState } from './api'
import { ArrowRightLeft, Building2, ClipboardCheck, Eye, FileText, FlaskConical, History, NotebookPen, Plug, Receipt, Tags, TrendingDown, type LucideIcon } from 'lucide-react'
import { Toast } from './ui'
import Nav, { type Group, type Theme } from './Nav'
import McpSheet from './Mcp'
import Hood from './Hood'
import Connect from './Connect'
import Workspace from './pages/Workspace'
import Margin from './pages/Margin'
import Models from './pages/Models'
import Replay from './pages/Replay'
import Switch from './pages/Switch'
import Crash from './pages/Crash'
import Bill from './pages/Bill'
import Invoices from './pages/Invoices'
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

function readTheme(): Theme {
  try {
    const t = localStorage.getItem('pricelab-theme')
    return t === 'light' || t === 'dark' ? t : 'auto'
  } catch {
    return 'auto'
  }
}
function readRail(): boolean {
  try {
    return localStorage.getItem('pricelab-rail') === 'on'
  } catch {
    return false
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
  const [rail, setRail] = useState(readRail)
  const [drawer, setDrawer] = useState(false)
  const [mcp, setMcp] = useState(false)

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
      localStorage.setItem('pricelab-rail', rail ? 'on' : 'off')
    } catch {
      /* private mode */
    }
  }, [rail])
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
    path === '/invoices' ? <Invoices /> :
    path === '/pricing' ? <Pricing /> :
    path === '/finance' ? <Finance /> :
    path === '/playground' ? <Playground /> :
    path === '/owner' ? <Owner /> : <Margin />

  const step = (path: string) => {
    const st = steps.find((x) => x.path === path)!
    return { path, label: st.label, icon: st.icon, done: state ? st.done(state) : false }
  }
  // the nav follows the story: find the leak, fix the pricing, get paid
  const groups: Group[] = [
    { title: 'Find', items: [step('/workspace'), step('/sources'), step('/')] },
    { title: 'Fix', items: [step('/models'), step('/replay'), step('/switch'), step('/crash')] },
    { title: 'Get paid', items: [{ path: '/bill', label: 'Bill', icon: Receipt }, { path: '/invoices', label: 'Invoices', icon: FileText }, { path: '/finance', label: 'Finance', icon: NotebookPen }] },
    {
      title: 'Tools',
      items: [
        { path: '/playground', label: 'Playground', icon: FlaskConical },
        { path: '#ai-chat', label: 'AI chat', brand: ['claude', 'chatgpt'], onClick: () => setMcp(true) },
      ],
    },
  ]

  return (
    <AppCtx.Provider value={{ state, refresh, go, toast: setToast, connect: () => setConnectOpen(true) }}>
      <div className={'shell' + (rail ? ' railed' : '')}>
      <Nav
        groups={groups}
        path={path}
        go={go}
        rail={rail}
        setRail={setRail}
        drawer={drawer}
        setDrawer={setDrawer}
        hood={hood}
        setHood={setHood}
        theme={theme}
        setTheme={setTheme}
        onAbout={() => {
          setAboutOpen(true)
          setAboutBar(false)
        }}
        account={{
          connected: !!state?.connected,
          name: state?.account?.name,
          mode: state?.demo ? 'Demo' : state?.mode === 'test' ? 'Test' : 'Sandbox',
          onClick: () => setConnectOpen(true),
        }}
      />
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
      </div>
      <Hood open={hood} onClose={() => setHood(false)} />
      {mcp && <McpSheet onClose={() => setMcp(false)} toast={setToast} />}
      {aboutOpen && <About onClose={() => setAboutOpen(false)} go={go} />}
      {connectOpen && <Connect onClose={() => setConnectOpen(false)} />}
      {toast && <Toast text={toast} onDone={() => setToast(null)} />}
    </AppCtx.Provider>
  )
}
