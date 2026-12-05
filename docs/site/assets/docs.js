// pricelab docs: copy buttons, the page list closed on phones, and search over search.json. no dependencies.
for (const b of document.querySelectorAll('.copy')) {
  b.addEventListener('click', async () => {
    const code = b.closest('.code').querySelector('code').innerText
    try {
      await navigator.clipboard.writeText(code)
      b.textContent = 'Copied'
    } catch {
      b.textContent = 'Select and copy'
    }
    setTimeout(() => (b.textContent = 'Copy'), 1600)
  })
}

const side = document.querySelector('.side')
if (side && matchMedia('(max-width: 760px)').matches) side.open = false

const q = document.getElementById('q')
const hits = document.getElementById('hits')
let index = null
let sel = -1

async function load() {
  if (index) return index
  try {
    index = await (await fetch('search.json')).json()
  } catch {
    index = []
  }
  return index
}

function show(items) {
  hits.hidden = false
  sel = -1
  hits.replaceChildren()
  if (!items.length) {
    const li = document.createElement('li')
    li.className = 'empty'
    li.textContent = index.length ? 'Nothing matches. Try a route, a tool name or a word like "webhook".' : 'Search could not load. The page list on the left has every page.'
    hits.append(li)
    return
  }
  for (const it of items.slice(0, 12)) {
    const li = document.createElement('li')
    const a = document.createElement('a')
    a.href = it.href
    a.textContent = it.title
    const small = document.createElement('small')
    small.textContent = it.where
    a.append(small)
    li.append(a)
    hits.append(li)
  }
}

q?.addEventListener('input', async () => {
  const term = q.value.trim().toLowerCase()
  if (term.length < 2) {
    hits.hidden = true
    return
  }
  const all = await load()
  const words = term.split(/\s+/)
  const out = []
  for (const p of all) {
    for (const [text, id] of p.h) if (words.every((w) => text.toLowerCase().includes(w))) out.push({ title: text, where: p.t, href: `${p.u}#${id}`, rank: 0 })
    const hay = `${p.t} ${p.d} ${p.x}`.toLowerCase()
    if (words.every((w) => hay.includes(w))) out.push({ title: p.t, where: p.d, href: p.u, rank: p.t.toLowerCase().includes(term) ? 0 : 1 })
  }
  show(out.sort((a, b) => a.rank - b.rank))
})

q?.addEventListener('keydown', (e) => {
  const links = [...hits.querySelectorAll('a')]
  if (e.key === 'Escape') {
    hits.hidden = true
    return
  }
  if (!links.length || !['ArrowDown', 'ArrowUp', 'Enter'].includes(e.key)) return
  e.preventDefault()
  if (e.key === 'Enter') {
    location.href = (links[sel] || links[0]).href
    return
  }
  sel = (sel + (e.key === 'ArrowDown' ? 1 : -1) + links.length) % links.length
  links.forEach((l, i) => l.setAttribute('aria-selected', String(i === sel)))
  links[sel].scrollIntoView({ block: 'nearest' })
})

document.addEventListener('click', (e) => {
  if (!e.target.closest('.search')) hits.hidden = true
})
document.addEventListener('keydown', (e) => {
  if (e.key === '/' && document.activeElement !== q) {
    e.preventDefault()
    q.focus()
  }
})
