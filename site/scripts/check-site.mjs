// runs after vite build: fails if a built page breaks a site rule.
// every page: lang, one title, a description, one h1, every image has alt text.
// no leftover template tokens, no em or en dashes or middle dots, pricelab in lowercase,
// no Stripe key shapes, and every internal link and #anchor points at something that exists.
import { readFileSync, readdirSync, existsSync, statSync } from 'node:fs'
import { join, relative, dirname } from 'node:path'

const dist = new URL('../dist/', import.meta.url).pathname
const pages = []
const walk = (dir) => {
  for (const f of readdirSync(dir)) {
    const p = join(dir, f)
    if (statSync(p).isDirectory()) walk(p)
    else if (f.endsWith('.html')) pages.push(p)
  }
}
walk(dist)

const ids = new Map()
for (const p of pages) ids.set(p, new Set([...readFileSync(p, 'utf8').matchAll(/\sid="([^"]+)"/g)].map((m) => m[1])))

const problems = []
const bad = (page, what) => problems.push(`${relative(dist, page)}: ${what}`)
const target = (href) => {
  const path = href.split('#')[0]
  if (path === '') return null
  const file = path.endsWith('/') ? join(dist, path, 'index.html') : join(dist, path)
  return file
}

for (const p of pages) {
  const html = readFileSync(p, 'utf8')
  const text = html.replace(/<script[\s\S]*?<\/script>/g, '')
  if (!/<html lang="en">/.test(html)) bad(p, 'no lang')
  if ((html.match(/<title>[^<]+<\/title>/g) ?? []).length !== 1) bad(p, 'needs one title')
  if (!/<meta name="description" content="[^"]{20,}"/.test(html)) bad(p, 'no description')
  if ((html.match(/<h1[\s>]/g) ?? []).length !== 1) bad(p, 'needs exactly one h1')
  for (const img of html.match(/<img [^>]*>/g) ?? []) if (!/ alt="[^"]+"/.test(img)) bad(p, `image with no alt: ${img}`)
  if (/\{\{|<x-shot|<!-- include:/.test(html)) bad(p, 'a template token was not filled')
  if (/[\u2014\u2013\u00b7]/.test(text)) bad(p, 'em dash, en dash or middle dot in copy')
  if (/Price[Ll]ab/.test(text)) bad(p, 'write pricelab in lowercase')
  if (/\b[rs]k_(live|test)_[A-Za-z0-9]{6,}/.test(text)) bad(p, 'something that looks like a Stripe key')
  for (const [, href] of html.matchAll(/href="([^"]+)"/g)) {
    if (/^(https?:|mailto:)/.test(href)) continue
    if (href.startsWith('#')) {
      if (href.length > 1 && !ids.get(p).has(href.slice(1))) bad(p, `no #${href.slice(1)} on this page`)
      continue
    }
    if (!href.startsWith('/')) {
      bad(p, `relative link ${href}: use a path from the site root`)
      continue
    }
    const file = target(href)
    if (!existsSync(file)) {
      bad(p, `link to ${href}, which is not built`)
      continue
    }
    const anchor = href.split('#')[1]
    if (anchor && file.endsWith('.html') && !ids.get(file)?.has(anchor)) bad(p, `link to ${href}: no such anchor`)
  }
  for (const [, src] of html.matchAll(/(?:src|srcset)="(\/[^"]+)"/g)) if (!existsSync(join(dist, src))) bad(p, `missing file ${src}`)
}

if (problems.length) {
  console.error(problems.join('\n'))
  console.error(`\nsite check: ${problems.length} problem(s) in ${pages.length} pages`)
  process.exit(1)
}
console.log(`site check: ${pages.length} pages, no problems`)
