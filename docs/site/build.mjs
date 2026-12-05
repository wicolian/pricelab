#!/usr/bin/env node
// builds the pricelab developer docs: pages/*.md to dist/*.html, plus the api reference made from
// openapi/v1.json, the mcp tool list read from the server source and the cli help read from npm/cli.mjs.
// no dependencies. `node build.mjs` writes dist/ and fails when a check fails (see checks() at the end).
// `node build.mjs --out <folder>` writes there instead, for example into the landing site's build as
// site/dist/docs, so the docs are served at /docs. every link is relative, so any folder works.
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync, copyFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const root = join(here, '..', '..')
const DIST = join(here, 'dist')
// a docs build leaves this file in its folder; --out only replaces a folder that has it (or is empty)
const MARK = '.pricelab-docs'
export const DEMO = 'https://pricelab.kelashik.workers.dev'
export const REPO = 'https://github.com/wicolian/pricelab'

// ---------- page list (the nav order) ----------
export function pages() {
  const dir = join(here, 'pages')
  const list = readdirSync(dir).filter((f) => f.endsWith('.md')).map((f) => {
    const text = readFileSync(join(dir, f), 'utf8')
    const { meta, body } = front(text)
    return { file: f, slug: f.replace(/\.md$/, ''), meta, body: fill(body) }
  })
  list.push(apiPage())
  return list.sort((a, b) => Number(a.meta.order) - Number(b.meta.order))
}

function front(text) {
  const m = text.match(/^---\n([\s\S]*?)\n---\n/)
  if (!m) throw new Error('a page needs front matter (title, description, order, section)')
  const meta = Object.fromEntries(m[1].split('\n').map((l) => l.match(/^(\w+):\s*(.*)$/)).filter(Boolean).map((x) => [x[1], x[2]]))
  return { meta, body: text.slice(m[0].length) }
}

// ---------- generated parts ----------
function fill(body) {
  return body
    .replace('{{mcp_tools}}', () => mcpTable())
    .replace('{{cli_help}}', () => '```text\n' + cliHelp() + '\n```')
    .replace('{{error_codes}}', () => errorCodes())
    .replace('{{scopes}}', () => scopesTable())
    .replace('{{webhook_events}}', () => webhookEvents())
}

/** every mcp tool, read from the server source so the page cannot drift from the code */
export function mcpTools() {
  const one = readFileSync(join(root, 'server/app/src/mcp.rs'), 'utf8')
  const two = readFileSync(join(root, 'server/app/src/api/v1/mcp_tools.rs'), 'utf8')
  const re = /name:\s*(?:"([^"]+)"|ONTOLOGY_TOOL),\s*title:\s*"([^"]+)",\s*description:\s*"([^"]+)",(?:[\s\S]*?scope:\s*(None|Some\(Scope::(\w+)\)))?/g
  const tools = []
  for (const m of one.matchAll(re)) tools.push({ name: m[1] || 'pricing_ontology', title: m[2], description: m[3], gate: 'on by default, read only' })
  for (const m of two.matchAll(re)) {
    const scope = m[5] ? { Write: 'write', SwitchWrite: 'switch:write', SwitchApprove: 'switch:approve' }[m[5]] : null
    const extra = m[1] === 'propose_switch' || m[1] === 'confirm_switch' ? ' and the `approvals` flag' : ''
    tools.push({ name: m[1], title: m[2], description: m[3], gate: scope ? `flag \`mcp_write\`${extra}, an api key with \`${scope}\`` : 'flag `mcp_tools_v2`, read only' })
  }
  return tools
}

function mcpTable() {
  const rows = mcpTools().map((t) => `| \`${t.name}\` | ${t.description} | ${t.gate} |`)
  return ['| tool | what it answers | turned on by |', '|---|---|---|', ...rows].join('\n')
}

export function cliHelp() {
  return execFileSync(process.execPath, [join(root, 'npm/cli.mjs'), '--help'], { encoding: 'utf8' }).trimEnd()
}

function spec() {
  return JSON.parse(readFileSync(join(root, 'openapi/v1.json'), 'utf8'))
}

function errorCodes() {
  const codes = spec().components.schemas.Code.enum
  return codes.map((c) => `\`${c}\``).join(', ')
}

function scopesTable() {
  const src = readFileSync(join(root, 'server/core/src/tenancy.rs'), 'utf8')
  const names = [...src.matchAll(/Scope::\w+ => "([a-z:_]+)"/g)].map((m) => m[1])
  return [...new Set(names)].map((s) => `\`${s}\``).join(', ')
}

function webhookEvents() {
  const src = readFileSync(join(root, 'server/app/src/api/v1/webhooks.rs'), 'utf8')
  const m = src.match(/pub const EVENTS: \[&str; \d+\] = \[([^\]]+)\]/)
  return [...m[1].matchAll(/"([^"]+)"/g)].map((x) => `\`${x[1]}\``).join(', ')
}

// ---------- api reference from the openapi document ----------
const TAGS = [
  ['see', 'See: margin, customers, coverage'],
  ['decide', 'Decide: drafts and replays'],
  ['act', 'Act: switches, propose then confirm'],
  ['webhooks', 'Webhooks'],
  ['digest', 'Weekly digest'],
  ['connect', 'Connect: keys, sync, sources, ontology'],
]

function ref(schema, doc) {
  if (!schema) return 'none'
  if (schema.$ref) return `[\`${schema.$ref.split('/').pop()}\`](#schema-${schema.$ref.split('/').pop().toLowerCase()})`
  if (schema.type === 'array') return `array of ${ref(schema.items, doc)}`
  if (Array.isArray(schema.type)) return schema.type.join(' or ')
  if (schema.oneOf) return schema.oneOf.map((s) => ref(s, doc)).join(' or ')
  return schema.type || 'object'
}

function apiPage() {
  const doc = spec()
  const lines = []
  lines.push('# API reference', '')
  lines.push(`Made from \`openapi/v1.json\` at build time. That file is generated from the server's handlers and a CI job fails when they differ, so this page cannot drift from the code. Version ${doc.info.version}.`, '')
  lines.push('Base URL: your own pricelab, for example `http://localhost:8080`. The live demo runs the code on `main`, which does not serve `/v1` yet: use a local stack ([Self-host](self-host.html)). Runnable samples for these routes are in the [quickstart](quickstart.html), [CLI](cli.html) and [keys, errors and limits](auth.html).', '')
  lines.push('**Auth.** Send a workspace api key as `Authorization: Bearer pl_test_...`. Each route names the key scope it needs. Routes marked "app session" take the pricelab app\'s browser session or a member token (`plm_...`), never an api key.', '')
  lines.push('**Errors** are always `{"error": {"code", "message"}, "code"}`. **Writes** take an `Idempotency-Key` header: the same key and body give the same answer, the same key and another body give `idempotency_key_reused`. **Lists** take `limit` and `cursor` and answer `next_cursor`.', '')
  lines.push('Get the raw document from a running server: `GET /v1/openapi.json`.', '')
  const ops = []
  for (const [path, item] of Object.entries(doc.paths)) for (const [method, op] of Object.entries(item)) ops.push({ path, method, op })
  for (const [tag, title] of TAGS) {
    const mine = ops.filter((o) => (o.op.tags || [])[0] === tag)
    if (!mine.length) continue
    lines.push(`## ${title}`, '')
    for (const { path, method, op } of mine) {
      const id = `op-${op.operationId || method + path}`.toLowerCase().replace(/[^a-z0-9-]+/g, '-')
      lines.push(`### <span class="verb verb-${method}">${method.toUpperCase()}</span> \`${path}\` {#${id}}`, '')
      lines.push(cap(op.summary || ''), '')
      const sec = (op.security || []).map((s) => Object.entries(s).map(([k, v]) => (k === 'api_key' ? `api key with \`${v.join('`, `') || 'any scope'}\`` : 'app session')).join(', ')).join(' or ')
      lines.push(`**Auth:** ${sec || 'none'}`, '')
      const params = op.parameters || []
      if (params.length) {
        lines.push('| parameter | in | type | required | what |', '|---|---|---|---|---|')
        for (const p of params) lines.push(`| \`${p.name}\` | ${p.in} | ${ref(p.schema, doc)} | ${p.required ? 'yes' : 'no'} | ${oneLine(p.description || '')} |`)
        lines.push('')
      }
      if (op.requestBody) {
        const s = op.requestBody.content?.['application/json']?.schema
        lines.push(`**Body:** ${ref(s, doc)}`, '')
      }
      lines.push('| status | answer |', '|---|---|')
      for (const [code, r] of Object.entries(op.responses || {})) {
        const s = r.content?.['application/json']?.schema
        lines.push(`| ${code} | ${oneLine(r.description || '')}${s ? ` ${ref(s, doc)}` : ''} |`)
      }
      lines.push('')
    }
  }
  lines.push('## Schemas', '')
  for (const [name, s] of Object.entries(doc.components.schemas)) {
    lines.push(`### \`${name}\` {#schema-${name.toLowerCase()}}`, '')
    if (s.description) lines.push(cap(oneLine(s.description)), '')
    if (s.enum) {
      lines.push(s.enum.map((e) => `\`${e}\``).join(', '), '')
      continue
    }
    const props = Object.entries(s.properties || {})
    if (props.length) {
      lines.push('| field | type | required | what |', '|---|---|---|---|')
      for (const [k, v] of props) lines.push(`| \`${k}\` | ${ref(v, doc)} | ${(s.required || []).includes(k) ? 'yes' : 'no'} | ${oneLine(v.description || '')} |`)
      lines.push('')
    }
  }
  return { file: '(openapi/v1.json)', slug: 'api', meta: { title: 'API reference', description: 'Every /v1 route: auth, request, answer and errors, made from the checked-in OpenAPI document.', order: '40', section: 'Reference' }, body: lines.join('\n') }
}

const cap = (s) => (s ? (s[0].toUpperCase() + s.slice(1)).replace(/([.?!] )([a-z])/g, (_, p, c) => p + c.toUpperCase()) : s)
const oneLine = (s) => s.replace(/\s*\n\s*/g, ' ').replace(/\|/g, '\\|')

// ---------- a small markdown renderer: headings, paragraphs, lists, tables, code, quotes ----------
const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
export const slugify = (s) => s.toLowerCase().replace(/<[^>]+>/g, '').replace(/`/g, '').replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '')

function inline(s) {
  const codes = []
  s = s.replace(/`([^`]+)`/g, (_, c) => `\u0000${codes.push(esc(c)) - 1}\u0000`)
  // raw html spans we write ourselves (verbs, coming marks) pass through; anything else is escaped
  const raw = []
  s = s.replace(/<span class="[a-z -]+">[^<]*<\/span>/g, (m) => `\u0001${raw.push(m) - 1}\u0001`)
  s = esc(s)
  s = s.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_, t, h) => `<a href="${h}">${t}</a>`)
  s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>').replace(/(^|[\s(])_([^_]+)_(?=[\s).,:]|$)/g, '$1<em>$2</em>')
  s = s.replace(/\u0001(\d+)\u0001/g, (_, i) => raw[i])
  return s.replace(/\u0000(\d+)\u0000/g, (_, i) => `<code>${codes[i]}</code>`)
}

/** parse a fence info string: ```sh run=demo expect="pipwick" */
export function fenceInfo(info) {
  const lang = (info.match(/^(\S*)/) || [])[1] || ''
  const attrs = {}
  for (const m of info.matchAll(/(\w+)=(?:"([^"]*)"|'([^']*)'|(\S+))/g)) attrs[m[1]] = m[2] ?? m[3] ?? m[4]
  return { lang, attrs }
}

export function render(md) {
  const lines = md.split('\n')
  const html = []
  const toc = []
  let i = 0
  while (i < lines.length) {
    const line = lines[i]
    const fence = line.match(/^```(.*)$/)
    if (fence) {
      const { lang, attrs } = fenceInfo(fence[1].trim())
      const body = []
      i++
      while (i < lines.length && !lines[i].startsWith('```')) body.push(lines[i++])
      i++
      const text = body.join('\n')
      if (lang === 'mermaid') {
        html.push(`<pre class="mermaid">${esc(text)}</pre>`)
        continue
      }
      const where = { demo: 'runs against the live demo', local: 'runs against a local stack', offline: 'runs on your machine, no server', none: 'not run' }[attrs.run]
      const label = attrs.run && attrs.run !== 'none' ? `<span class="runs runs-${attrs.run}">${where}</span>` : ''
      html.push(`<div class="code">${label || lang ? `<div class="code-top"><span>${esc(lang)}</span>${label}<button class="copy" type="button">Copy</button></div>` : ''}<pre><code>${esc(text)}</code></pre></div>`)
      continue
    }
    const h = line.match(/^(#{1,4})\s+(.*?)(?:\s+\{#([a-z0-9-]+)\})?$/)
    if (h) {
      const level = h[1].length
      const id = h[3] || slugify(h[2])
      if (level === 2 || level === 3) toc.push({ level, id, text: h[2].replace(/<[^>]+>/g, '').replace(/`/g, '') })
      html.push(`<h${level} id="${id}">${inline(h[2])}${level > 1 ? ` <a class="anchor" href="#${id}" aria-label="Link to this section">#</a>` : ''}</h${level}>`)
      i++
      continue
    }
    if (line.startsWith('|') && lines[i + 1]?.match(/^\|[-| :]+\|$/)) {
      const cells = (l) => l.replace(/^\||\|$/g, '').split(/(?<!\\)\|/).map((c) => inline(c.trim().replace(/\\\|/g, '|')))
      const head = cells(line)
      i += 2
      const rows = []
      while (i < lines.length && lines[i].startsWith('|')) rows.push(cells(lines[i++]))
      html.push(`<div class="table"><table><thead><tr>${head.map((c) => `<th>${c}</th>`).join('')}</tr></thead><tbody>${rows.map((r) => `<tr>${r.map((c) => `<td>${c}</td>`).join('')}</tr>`).join('')}</tbody></table></div>`)
      continue
    }
    if (/^\s*([-*]|\d+\.)\s+/.test(line)) {
      const ordered = /^\s*\d+\./.test(line)
      const items = []
      while (i < lines.length && /^\s*([-*]|\d+\.)\s+/.test(lines[i])) {
        let item = lines[i++].replace(/^\s*([-*]|\d+\.)\s+/, '')
        while (i < lines.length && /^\s{2,}\S/.test(lines[i]) && !/^\s*([-*]|\d+\.)\s+/.test(lines[i])) item += ' ' + lines[i++].trim()
        items.push(`<li>${inline(item)}</li>`)
      }
      html.push(`<${ordered ? 'ol' : 'ul'}>${items.join('')}</${ordered ? 'ol' : 'ul'}>`)
      continue
    }
    if (line.startsWith('> ')) {
      const q = []
      while (i < lines.length && lines[i].startsWith('> ')) q.push(lines[i++].slice(2))
      html.push(`<aside class="note">${inline(q.join(' '))}</aside>`)
      continue
    }
    if (line.trim() === '') {
      i++
      continue
    }
    const para = []
    while (i < lines.length && lines[i].trim() !== '' && !/^(#|```|\||> |\s*([-*]|\d+\.)\s)/.test(lines[i])) para.push(lines[i++])
    html.push(`<p>${inline(para.join(' '))}</p>`)
  }
  return { html: html.join('\n'), toc }
}

// ---------- layout ----------
function layout(page, all, body, toc) {
  const sections = []
  for (const p of all) {
    let s = sections.find((x) => x.name === p.meta.section)
    if (!s) sections.push((s = { name: p.meta.section, pages: [] }))
    s.pages.push(p)
  }
  const nav = sections.map((s) => `<div class="nav-group"><p class="nav-head">${esc(s.name)}</p><ul>${s.pages.map((p) => `<li><a href="${p.slug}.html"${p.slug === page.slug ? ' aria-current="page"' : ''}>${esc(p.meta.title)}</a></li>`).join('')}</ul></div>`).join('')
  const onThis = toc.filter((t) => t.level === 2).slice(0, 40)
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${esc(page.meta.title)} · pricelab docs</title>
<meta name="description" content="${esc(page.meta.description)}">
<link rel="icon" href="favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="docs.css">
</head>
<body>
<a class="skip" href="#main">Skip to the content</a>
<header class="top">
  <a class="brand" href="index.html" aria-label="pricelab docs, home">
    <svg viewBox="0 0 32 32" aria-hidden="true"><rect width="32" height="32" rx="7" class="brand-tile"/><path d="M7 22h18" class="brand-line"/><path d="M9 18l5-6 4 4 5-7" class="brand-line"/></svg>
    <span>pricelab <span class="brand-sub">docs</span></span>
  </a>
  <div class="search" role="search">
    <label class="sr" for="q">Search the docs</label>
    <input id="q" type="search" placeholder="Search the docs" autocomplete="off">
    <ul id="hits" class="hits" hidden></ul>
  </div>
  <nav class="top-links" aria-label="Elsewhere">
    <a href="${REPO}">GitHub</a>
    <a class="btn" href="${DEMO}/margin">Live demo</a>
  </nav>
</header>
<div class="shell">
  <details class="side" open>
    <summary>Pages</summary>
    <nav aria-label="Docs">${nav}</nav>
  </details>
  <main id="main">
    <article>
${body}
    </article>
    <footer class="foot">
      <p>Edit this page: <a href="${REPO}/blob/main/docs/site/${page.slug === 'api' ? 'build.mjs' : 'pages/' + page.file}">${page.slug === 'api' ? 'docs/site/build.mjs (made from openapi/v1.json)' : 'docs/site/pages/' + page.file}</a></p>
    </footer>
  </main>
  ${onThis.length > 2 ? `<nav class="toc" aria-label="On this page"><p class="nav-head">On this page</p><ul>${onThis.map((t) => `<li><a href="#${t.id}">${esc(t.text)}</a></li>`).join('')}</ul></nav>` : '<div class="toc"></div>'}
</div>
<script src="docs.js" defer></script>
<script type="module">
if (document.querySelector('pre.mermaid')) {
  const dark = matchMedia('(prefers-color-scheme: dark)').matches
  import('https://cdn.jsdelivr.net/npm/mermaid@11.12.2/dist/mermaid.esm.min.mjs').then(({ default: m }) => { m.initialize({ startOnLoad: false, theme: dark ? 'dark' : 'neutral' }); m.run() }).catch(() => {})
}
</script>
</body>
</html>
`
}

// ---------- checks ----------
function checks(built) {
  const errors = []
  const files = new Set(built.map((b) => `${b.slug}.html`))
  for (const b of built) {
    const ids = new Set([...b.html.matchAll(/ id="([^"]+)"/g)].map((m) => m[1]))
    if ((b.html.match(/<h1[ >]/g) || []).length !== 1) errors.push(`${b.slug}: needs exactly one h1`)
    if (/[\u2014\u2013\u00b7]/.test(b.source)) errors.push(`${b.slug}: an em dash, en dash or middle dot`)
    if (/\bPrice[Ll]ab\b/.test(b.source)) errors.push(`${b.slug}: write pricelab in lowercase`)
    if (/\b[sr]k_(live|test)_[A-Za-z0-9]{8,}/.test(b.source)) errors.push(`${b.slug}: a string shaped like a Stripe key`)
    if (/\bpl_(live|test)_[A-Za-z0-9]{12,}/.test(b.source)) errors.push(`${b.slug}: a string shaped like a pricelab key`)
    for (const m of b.html.matchAll(/href="([^"]+)"/g)) {
      const h = m[1]
      if (/^(https?:|mailto:)/.test(h)) continue
      const [file, anchor] = h.split('#')
      const target = file ? built.find((x) => `${x.slug}.html` === file) : b
      if (file && !files.has(file) && !['docs.css', 'docs.js', 'favicon.svg'].includes(file)) errors.push(`${b.slug}: link to ${h} points nowhere`)
      if (anchor && target) {
        const tids = target === b ? ids : new Set([...target.html.matchAll(/ id="([^"]+)"/g)].map((x) => x[1]))
        if (!tids.has(anchor)) errors.push(`${b.slug}: link to #${anchor} points nowhere`)
      }
    }
  }
  return errors
}

// ---------- build ----------
export function build(out = DIST) {
  const all = pages()
  if (out !== DIST && existsSync(out) && readdirSync(out).length && !existsSync(join(out, MARK))) {
    throw new Error(`${out} is not a docs build (no ${MARK} in it) and is not empty: pick an empty or new folder, for example site/dist/docs`)
  }
  rmSync(out, { recursive: true, force: true })
  mkdirSync(out, { recursive: true })
  writeFileSync(join(out, MARK), 'written by docs/site/build.mjs; the next build replaces this folder\n')
  const built = []
  const index = []
  for (const p of all) {
    const { html, toc } = render(p.body)
    built.push({ slug: p.slug, html, source: p.body })
    writeFileSync(join(out, `${p.slug}.html`), layout(p, all, html, toc))
    const text = html.replace(/<pre[\s\S]*?<\/pre>/g, ' ').replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ')
    index.push({ t: p.meta.title, u: `${p.slug}.html`, d: p.meta.description, h: toc.map((x) => [x.text, x.id]), x: text.slice(0, 4000) })
  }
  writeFileSync(join(out, 'search.json'), JSON.stringify(index))
  for (const f of ['docs.css', 'docs.js', 'favicon.svg']) copyFileSync(join(here, 'assets', f), join(out, f))
  const errors = checks(built)
  return { pages: all.length, errors }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2)
  const at = args.indexOf('--out')
  if (at >= 0 && !args[at + 1]) {
    console.error('docs: --out needs a folder, for example --out site/dist/docs')
    process.exit(2)
  }
  const out = at >= 0 ? resolve(args[at + 1]) : DIST
  let result
  try {
    result = build(out)
  } catch (e) {
    console.error(`docs: ${e.message}`)
    process.exit(1)
  }
  if (result.errors.length) {
    console.error(result.errors.map((e) => `docs: ${e}`).join('\n'))
    process.exit(1)
  }
  console.log(`docs: built ${result.pages} pages into ${out === DIST ? 'docs/site/dist' : out}`)
}
