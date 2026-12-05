const params = new URLSearchParams(location.search)
const customer = params.get('view') === 'customer'
const theme = params.get('theme') === 'dark' ? 'dark' : 'light'
const before = params.has('before')
const react = location.pathname.endsWith('react.html')
let tokenPromise
let tokenExpiry = 0
let expiredProof = false
let currentGeneration
const config = {
  get apiBase() { return currentGeneration?.apiBase ?? location.origin },
  async getToken({ reason, signal }) {
    if ((reason === 'expired' && tokenExpiry > 0) || (tokenExpiry > 0 && tokenExpiry <= Date.now())) {
      tokenExpiry = 0
      tokenPromise = undefined
    }
    if (!tokenPromise) {
      tokenPromise = fetch(`/session/${customer ? 'customer' : 'admin'}`, { method: 'POST', credentials: 'omit', cache: 'no-store' })
        .then(async response => {
          if (!response.ok) throw new Error('Connect the demo to a local workspace.')
          currentGeneration = await response.json()
          tokenExpiry = currentGeneration.expires_at * 1000
          return currentGeneration
        }).catch(error => {
          tokenPromise = undefined
          throw error
        })
    }
    const auth = await tokenPromise
    if (signal.aborted) throw signal.reason
    if (params.has('expired') && !expiredProof && reason === 'initial') {
      expiredProof = true
      return { ...auth, expires_at: 0 }
    }
    return auth
  },
  appUrl: params.get('app') || undefined,
  supportUrl: 'mailto:billing@pipwick.example',
  locale: 'en-US',
}

const groups = customer
  ? [{ id: 'usage', title: 'Usage', names: ['customer'] }]
  : [
      { id: 'see', title: 'See', names: ['margin', 'ledger'] },
      { id: 'decide', title: 'Decide', names: ['ontology', 'pricing'] },
      { id: 'act', title: 'Act', names: ['harness'] },
    ]

export { before, config, customer, groups, theme }

const url = (changes, otherHost = false) => {
  const result = new URL(otherHost ? (react ? './index.html' : './react.html') : location.href, location.href)
  result.search = location.search
  for (const [key, value] of Object.entries(changes)) {
    if (value) result.searchParams.set(key, value)
    else result.searchParams.delete(key)
  }
  return result.pathname + result.search
}

export function shell() {
  const app = document.querySelector('#app')
  document.documentElement.dataset.theme = theme
  app.innerHTML = `
    <header class="host-header"><div class="host-wrap host-bar">
      <a href="${url({ view: '' })}" class="wordmark"><span aria-hidden="true" class="logo">p</span>Pipwick</a>
      <nav aria-label="Billing workspace" class="switch">
        <a href="${url({ view: '' })}" ${!customer ? 'aria-current="page"' : ''}>Workspace</a>
        <a href="${url({ view: 'customer' })}" ${customer ? 'aria-current="page"' : ''}>Customer</a>
      </nav>
      <a href="${url({ theme: theme === 'dark' ? 'light' : 'dark' })}" class="theme-toggle">${theme === 'dark' ? 'Light mode' : 'Dark mode'}</a>
    </div></header>
    <main class="host-wrap host-main">
      <div class="page-heading">
        <h1>${customer ? 'Usage and billing' : 'Billing workspace'}</h1>
        <p>${customer ? 'Track your usage and review your next invoice.' : 'Review margins, check billing gaps and compare pricing.'}</p>
      </div>
      <div class="host-toolbar">
        <a href="${url({}, true)}">${react ? 'Plain HTML host' : 'React host'}</a>
        <label><input type="checkbox" id="hostile"> Host CSS stress test</label>
      </div>
      <div class="test-region" id="views"></div>
      <footer>Fictional billing workspace</footer>
    </main>`
  const views = app.querySelector('#views')
  const toggle = app.querySelector('#hostile')
  const setStress = active => {
    views.classList.toggle('hostile', active)
    toggle.checked = active
  }
  setStress(params.has('stress'))
  toggle.onchange = () => setStress(toggle.checked)
  if (before) {
    views.innerHTML = '<div class="host-empty"><h2>Billing details</h2><p>There are no billing views in this host.</p></div>'
    return []
  }
  return groups.map(group => {
    const outline = document.createElement('section')
    outline.className = 'host-section'
    const heading = document.createElement('h2')
    heading.textContent = group.title
    heading.id = group.id
    heading.className = 'host-label'
    outline.setAttribute('aria-labelledby', heading.id)
    const mount = document.createElement('div')
    mount.className = 'host-cards'
    outline.append(heading, mount)
    views.append(outline)
    return { ...group, mount }
  })
}
