import { createContext, lazy, Suspense, useCallback, useContext, useEffect, useState } from 'react'
import { api, type AppState } from './api'
import { Activity, ArrowRightLeft, BadgeDollarSign, Building2, Info, KeyRound, ListChecks, MessageSquare, SunMoon, ClipboardCheck, Eye, FileText, FlaskConical, History, NotebookPen, Plug, PlayCircle, Receipt, Tags, TrendingDown, X, type LucideIcon } from 'lucide-react'
import { Skeleton, Toast } from './ui'
import { flagOn, type FlagsResponse } from './jobs/flags'
import { jobRoot, jobUrl } from './jobs/routes'
import './jobs/jobs.css'
import Nav, { type Group, type Theme } from './Nav'
import McpSheet from './Mcp'
import Hood from './Hood'
import Connect from './Connect'
import Palette, { type Command } from './Palette'
import GettingStarted, { NextStep } from './Start'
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
import Pitch, { markEntered, showPitch } from './Pitch'

const See = lazy(() => import('./jobs/See'))
const Setup = lazy(() => import('./jobs/Workflows').then(({ Setup }) => ({ default: Setup })))
const Decide = lazy(() => import('./jobs/Workflows').then(({ Decide }) => ({ default: Decide })))
const Act = lazy(() => import('./jobs/Workflows').then(({ Act }) => ({ default: Act })))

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
  { path: '/workspace', label: 'Connections', icon: Building2, done: (s) => !!s.connected && !!s.synced_at },
  { path: '/sources', label: 'AI cost sources', icon: Plug, done: (s) => !!s.has_sources },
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
  const [url, setUrl] = useState(() => location.pathname + location.search)
  const path = url.split(/[?#]/)[0]
  const [flags, setFlags] = useState<FlagsResponse | null>(null)
  const [state, setState] = useState<AppState | null>(null)
  const [toast, setToast] = useState<string | null>(null)
  const [demoBarClosed, setDemoBarClosed] = useState(() => {
    try { return localStorage.getItem('pricelab-demo-bar') === 'closed' } catch { return false }
  })
  const [theme, setTheme] = useState<Theme>(readTheme)
  const [hood, setHood] = useState(readHood)
  // /connect opens the sheet (the stripe sign-in comes back there on an error)
  const [connectOpen, setConnectOpen] = useState(() => location.pathname === '/connect')
  const [aboutOpen, setAboutOpen] = useState(false)
  const [aboutBar, setAboutBar] = useState(() => !aboutSeen())
  const [rail, setRail] = useState(readRail)
  const [drawer, setDrawer] = useState(false)
  const [mcp, setMcp] = useState(false)
  const [palette, setPalette] = useState(false)
  // bumping this remounts the getting started list after it is asked for again
  const [startKey, setStartKey] = useState(0)

  // old links and the stripe sign-in's return paths
  useEffect(() => {
    const q = new URLSearchParams(location.search)
    if (location.pathname === '/billing') history.replaceState(null, '', '/bill' + location.search + location.hash)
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
    setUrl(location.pathname + location.search)
  }, [])

  const refresh = useCallback(() => {
    api<AppState>('/api/state')
      .then(setState)
      .catch(() => setState({ connected: false } as AppState))
  }, [])
  useEffect(refresh, [refresh])
  useEffect(() => {
    const on = () => setUrl(location.pathname + location.search)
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

  // the public demo opens on the Start here path; the one-pager stays one click away in the banner
  // cmd+k (ctrl+k) opens the command palette from anywhere
  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setPalette((o) => !o)
      }
    }
    window.addEventListener('keydown', k)
    return () => window.removeEventListener('keydown', k)
  }, [])

  useEffect(() => {
    setFlags(null)
    if (!state?.connected) return
    let cancelled = false
    api<FlagsResponse>('/api/flags').then((data) => {
      if (!cancelled) setFlags(data)
    }).catch(() => {
      if (!cancelled) setFlags(null)
    })
    return () => { cancelled = true }
  }, [state?.connected, state?.account?.id, state?.demo])

  // The platform has capability flags. A workspace opts into the four jobs by
  // enabling one of the features that lives in them.
  const preview = !!state?.connected && (['ledger_check', 'ontology_approve', 'what_if', 'harness_enforce', 'money_levers'] as const)
    .some((flag) => flagOn(flags, flag))
  const root = jobRoot(path)
  useEffect(() => {
    if (!preview) return
    const target = jobUrl(location.href)
    if (target !== location.pathname + location.search + location.hash) {
      history.replaceState(null, '', target)
      setUrl(location.pathname + location.search)
    }
  }, [preview, url])

  const go = useCallback((p: string) => {
    const target = preview ? jobUrl(p) : p
    history.pushState(null, '', target)
    setUrl(location.pathname + location.search)
    window.scrollTo({ top: 0 })
  }, [preview])

  const legacyPage =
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

  const page = !preview || path === '/owner' || path === '/playground' || path === '/pricing'
    ? legacyPage
    : <Suspense fallback={<div className="page"><Skeleton /></div>}>
      {root === '/setup' ? <Setup key={state?.account?.id} path={path} flags={flags} openMcp={() => setMcp(true)} />
        : root === '/decide' ? <Decide key={url} path={path} flags={flags} />
        : root === '/act' ? <Act key={url} path={path} flags={flags} />
        : <See key={state?.account?.id} path={path} flags={flags} />}
    </Suspense>

  const step = (path: string) => {
    const st = steps.find((x) => x.path === path)!
    return { path, label: st.label, icon: st.icon, done: state ? st.done(state) : false }
  }
  // the nav follows the journey: who loses money, a better price, replay it, switch, get paid.
  // setup and rare tools sit in one folded group, still one click away
  const groups: Group[] = preview ? [{
    title: 'Workspace',
    items: [
      { path: '/setup', label: 'Connect', icon: Plug },
      { path: '/', label: 'See', icon: TrendingDown },
      { path: '/decide', label: 'Decide', icon: Tags },
      { path: '/act', label: 'Act', icon: ArrowRightLeft },
    ],
  }] : [
    { title: 'The path', items: [step('/'), step('/replay'), step('/switch'), { path: '/bill', label: 'Your bill', icon: Receipt }] },
    {
      title: 'More tools',
      fold: true,
      items: [
        step('/models'),
        { path: '/invoices', label: 'Invoices', icon: FileText },
        step('/workspace'),
        step('/sources'),
        step('/crash'),
        { path: '/finance', label: 'Finance notes', icon: NotebookPen },
        { path: '/playground', label: 'Playground', icon: FlaskConical },
        { path: '#ai-chat', label: 'AI chat', brand: ['claude', 'chatgpt'], onClick: () => setMcp(true) },
        { path: '#hood', label: 'Under the hood', icon: Activity, onClick: () => setHood(!hood), active: hood },
      ],
    },
  ]

  const nextTheme: Theme = theme === 'auto' ? 'light' : theme === 'light' ? 'dark' : 'auto'
  const commands: Command[] = [
    ...groups.flatMap((g) =>
      g.items.map((it) => ({
        id: it.path + it.label,
        label: it.label,
        group: 'Go to',
        keywords: g.title,
        icon: it.icon ? <it.icon size={15} strokeWidth={1.7} /> : <MessageSquare size={15} strokeWidth={1.7} />,
        run: () => (it.onClick ? it.onClick() : go(it.path)),
      })),
    ),
    ...(preview && (flagOn(flags, 'ledger_check') || flagOn(flags, 'harness_enforce')) ? [
      { id: 'keys', label: 'API keys', group: 'Go to', keywords: 'sdk token', icon: <KeyRound size={15} />, run: () => go('/setup/keys') },
    ] : []),
    ...(preview ? [
      { id: 'bill', label: 'Manage billing', group: 'Go to', keywords: 'plan stripe receipt', icon: <Receipt size={15} />, run: () => go('/setup/billing') },
      { id: 'hood', label: 'Under the hood', group: 'Do', keywords: 'activity log', icon: <Activity size={15} />, run: () => setHood((open) => !open) },
    ] : []),
    { id: 'plans', label: 'Plans and pricing', group: 'Go to', keywords: 'pricing page fee', icon: <BadgeDollarSign size={15} strokeWidth={1.7} />, run: () => go('/pricing') },
    { id: 'connect', label: 'Use your own Stripe sandbox', group: 'Do', keywords: 'connect keys sign in', icon: <KeyRound size={15} strokeWidth={1.7} />, run: () => setConnectOpen(true) },
    { id: 'tour', label: 'Watch the 6 minute tour', group: 'Do', keywords: 'video tour help how', icon: <PlayCircle size={15} strokeWidth={1.7} />, run: () => setAboutOpen(true) },
    { id: 'about', label: 'What is pricelab?', group: 'Do', keywords: 'about help judges', icon: <Info size={15} strokeWidth={1.7} />, run: () => setAboutOpen(true) },
    { id: 'theme', label: `Switch theme to ${nextTheme}`, group: 'Do', keywords: 'dark light auto appearance', icon: <SunMoon size={15} strokeWidth={1.7} />, run: () => setTheme(nextTheme) },
    {
      id: 'start',
      label: 'Show getting started',
      group: 'Do',
      keywords: 'checklist onboarding steps',
      icon: <ListChecks size={15} strokeWidth={1.7} />,
      run: () => {
        if (preview) {
          go('/setup')
          return
        }
        try {
          localStorage.setItem('pricelab-start', 'open')
        } catch {
          /* private mode */
        }
        setStartKey((k) => k + 1)
      },
    },
  ]

  // signed-out visitors (and /pitch) get the landing page; the sign-up and sign-in sheets still open over it
  if (showPitch(path, state)) {
    const enter = () => {
      markEntered()
      markAboutSeen()
      setAboutOpen(false)
      setAboutBar(false)
      go('/')
    }
    return (
      <AppCtx.Provider value={{ state, refresh, go, toast: setToast, connect: () => setConnectOpen(true) }}>
        <Pitch onDemo={enter} onSignUp={() => setConnectOpen(true)} onSignIn={() => setConnectOpen(true)} />
        {connectOpen && <Connect onClose={() => setConnectOpen(false)} />}
        {toast && <Toast text={toast} onDone={() => setToast(null)} />}
      </AppCtx.Provider>
    )
  }

  return (
    <AppCtx.Provider value={{ state, refresh, go, toast: setToast, connect: () => setConnectOpen(true) }}>
      <div className={'shell' + (rail ? ' railed' : '')}>
      <Nav
        groups={groups}
        path={preview ? root : path}
        go={go}
        rail={rail}
        setRail={setRail}
        drawer={drawer}
        setDrawer={setDrawer}
        theme={theme}
        setTheme={setTheme}
        onPalette={() => setPalette(true)}
        start={!preview && <GettingStarted key={startKey} state={state} path={path} go={go} connect={() => setConnectOpen(true)} />}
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
        {aboutBar && !preview && (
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
        {state?.demo && !demoBarClosed && (
          <div className="demo-bar" role="status">
            <div className="demo-bar-in">
              <Eye size={15} strokeWidth={1.7} aria-hidden />
              <span>
                <b>You are looking at pipwick's Stripe sandbox.</b>{' '}
                <span className="demo-why">A sample AI app with real Stripe test data. Try it on yours.</span>
              </span>
              <button className="btn" onClick={() => setConnectOpen(true)}>
                Try with your sandbox
              </button>
              <button
                className="demo-bar-x"
                aria-label="Close"
                title="Close"
                onClick={() => {
                  try { localStorage.setItem('pricelab-demo-bar', 'closed') } catch { /* private window */ }
                  setDemoBarClosed(true)
                }}
              >
                <X size={14} strokeWidth={1.7} />
              </button>
            </div>
          </div>
        )}
        {state?.connected && !preview && <NextStep path={path} go={go} />}
        {page}
      </main>
      </div>
      <Hood open={hood} onClose={() => setHood(false)} />
      {mcp && <McpSheet onClose={() => setMcp(false)} toast={setToast} />}
      {aboutOpen && <About onClose={() => setAboutOpen(false)} go={go} />}
      {connectOpen && <Connect onClose={() => setConnectOpen(false)} />}
      {palette && <Palette commands={commands} onClose={() => setPalette(false)} />}
      {toast && <Toast text={toast} onDone={() => setToast(null)} />}
    </AppCtx.Provider>
  )
}
