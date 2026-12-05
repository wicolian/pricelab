// the pricelab marketing site: plain html pages, built by vite into dist/.
// one small plugin at build time:
// - <!-- include:name --> pastes partials/name.html (header, footer)
// - the header link for the current page gets aria-current="page"
// - <x-shot name="margin" alt="..."> becomes a <picture> of a real demo screenshot: light and dark, desktop and phone crops
// - {{demo.key}} and {{{raw.key}}} are filled from content/demo.json, which scripts/capture.mjs
//   captured from the live demo's MCP endpoint. a missing key fails the build: no number is typed by hand.
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { defineConfig } from 'vite'

const root = import.meta.dirname
const pages = ['index', 'product', 'developers', 'embed', 'pricing', 'security', 'about', 'changelog']
const input = Object.fromEntries(
  pages.map((p) => [p, resolve(root, p === 'index' ? 'index.html' : `${p}/index.html`)]).concat([['404', resolve(root, '404.html')]]),
)

// cents to dollars as the demo writes them: $18,524 and $185.24
const usd = (cents) => `$${(cents / 100).toLocaleString('en-US', { minimumFractionDigits: cents % 100 ? 2 : 0, maximumFractionDigits: 2 })}`
const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;')

function demoData() {
  const d = JSON.parse(readFileSync(resolve(root, 'content/demo.json'), 'utf8'))
  const m = d.margin_summary
  const worst = d.losing_top.customers[0]
  const plan = (name) => m.by_plan.find((p) => p.plan === name)
  const model = (name) => d.replay_results.models.find((x) => x.model === name)
  const credits = model('Unified credits')
  const seat = model('Seat plus overage')
  const perOutput = model('Pay per output')
  const when = new Date(d.captured_at)
  const date = `${when.getUTCDate()} ${when.toLocaleString('en-GB', { month: 'short', timeZone: 'UTC' })} ${when.getUTCFullYear()}`
  const flat = {
    'demo.date': date,
    'demo.endpoint': d.endpoint,
    'demo.business': m.business,
    'demo.window': m.window,
    'demo.customers': m.customers,
    'demo.losing': m.customers_losing_money,
    'demo.leak': m.alarm.leak_per_month,
    'demo.alarm': m.alarm.headline,
    'demo.billed': m.billed,
    'demo.ai_cost': m.ai_cost,
    'demo.margin': `${m.gross_margin_pct}%`,
    'demo.failed_payments': m.failed_payments,
    'demo.tools': d.tools.filter((t) => t.read_only).length,
    'worst.name': worst.name,
    'worst.plan': worst.plan,
    'worst.billed': worst.billed,
    'worst.cost': worst.ai_cost,
    'worst.margin_pct': `${worst.margin_pct}%`,
    'worst.feature': worst.costliest_feature,
    'pro.margin': `${plan('pipwick Pro').margin_pct}%`,
    'pro.customers': plan('pipwick Pro').customers,
    'business.margin': `${plan('pipwick Business').margin_pct}%`,
    'team.margin': `${plan('pipwick Team').margin_pct}%`,
    'business.customers': plan('pipwick Business').customers,
    'team.customers': plan('pipwick Team').customers,
    'top_feature.name': m.by_feature[0].feature,
    'top_feature.share': `${m.by_feature[0].share_of_cost_pct}%`,
    'replay.previews': d.replay_results.stripe_previews,
    'credits.margin': `${credits.margin_pct.toFixed(1)}%`,
    'credits.losing': credits.customers_losing_money,
    'credits.more': credits.pay_more,
    'credits.same': credits.same,
    'credits.less': credits.pay_less,
    'seat.margin': `${seat.margin_pct.toFixed(1)}%`,
    'seat.losing': seat.customers_losing_money,
    'seat.more': seat.pay_more,
    'seat.same': seat.same,
    'seat.less': seat.pay_less,
    'output.margin': `${perOutput.margin_pct.toFixed(1)}%`,
    'output.losing': perOutput.customers_losing_money,
    'output.more': perOutput.pay_more,
    'output.same': perOutput.same,
    'output.less': perOutput.pay_less,
    'today.margin': `${d.replay_results.today.margin_pct.toFixed(1)}%`,
    'today.losing': d.replay_results.today.customers_losing_money,
    'fee.revenue': usd(d.pricing_example.revenue_cents),
    'fee.amount': usd(d.pricing_example.fee_cents),
    'fee.window': d.pricing_example.label,
    'coverage.exact': `${d.data_sources_coverage.matched_exactly_pct}%`,
    'coverage.name': `${d.data_sources_coverage.matched_by_name_pct}%`,
  }
  const raw = {
    'raw.api_replay': esc(JSON.stringify(d.api_replay, null, 2)),
    'raw.hero_json': heroJson(d.losing_top),
    'raw.tool_rows': d.tools
      .map((t) => `<tr><td><code>${esc(t.name)}</code></td><td>${esc(t.about || t.title)}${t.read_only ? '' : ' <strong>Writes.</strong>'}</td><td><span class="live">live</span></td></tr>`)
      .join('\n'),
  }
  return { flat, raw }
}

// the real JSON the tool returned, pretty printed, with the margin line marked for the red pen
function heroJson(obj) {
  const text = JSON.stringify(obj, null, 2)
  return text
    .split('\n')
    .map((line) => {
      const m = line.match(/^(\s*)"([^"]+)": (.*)$/)
      if (!m) return esc(line)
      const [, pad, key, rest] = m
      const value =
        key === 'margin_pct'
          ? `<span class="pen" id="pen">${esc(rest.replace(/,$/, ''))}</span>${rest.endsWith(',') ? ',' : ''}`
          : `<span class="v">${esc(rest)}</span>`
      return `${pad}<span class="k">"${esc(key)}"</span>: ${value}`
    })
    .join('\n')
}

// sizes of the cropped demo shots, written by scripts/shots.py next to the images
const shotSizes = JSON.parse(readFileSync(resolve(root, 'content/shots.json'), 'utf8'))

// one picture, four files: light and dark, a desktop crop and a phone crop of the same part of the screen
function shot(attrs) {
  const name = attrs.match(/name="([^"]+)"/)?.[1]
  const alt = attrs.match(/alt="([^"]+)"/)?.[1]
  if (!name || !alt) throw new Error(`x-shot needs name and alt: ${attrs}`)
  const wide = shotSizes[name]
  const phone = shotSizes[`${name}-phone`]
  if (!wide || !phone) throw new Error(`x-shot ${name}: no size in content/shots.json, run scripts/shots.py`)
  const lazy = attrs.includes('eager') ? 'eager" fetchpriority="high' : 'lazy'
  const narrow = '(max-width: 560px)'
  const dark = '(prefers-color-scheme: dark)'
  const src = (theme, sfx, [w, h], media) => `<source srcset="/shots/${name}-${theme}${sfx}.webp" media="${media}" width="${w}" height="${h}">`
  return (
    `<picture class="shot">` +
    src('dark', '-phone', phone, `${dark} and ${narrow}`) +
    src('light', '-phone', phone, narrow) +
    src('dark', '', wide, dark) +
    `<img src="/shots/${name}-light.webp" alt="${alt}" width="${wide[0]}" height="${wide[1]}" loading="${lazy}" decoding="async"></picture>`
  )
}

function site() {
  const { flat, raw } = demoData()
  return {
    name: 'pricelab-site',
    transformIndexHtml: {
      order: 'pre',
      handler(html, ctx) {
        const here = ctx.path.replace(/index\.html$/, '')
        let out = html.replace(/<!-- include:(\w+) -->/g, (_, n) => readFileSync(resolve(root, `partials/${n}.html`), 'utf8'))
        out = out.replace(/<a ([^>]*?)data-nav="([^"]+)"/g, (all, pre, nav) => (nav === here ? `<a ${pre}aria-current="page" data-nav="${nav}"` : all))
        out = out.replace(/<x-shot ([^>]*)><\/x-shot>/g, (_, a) => shot(a))
        out = out.replace(/\{\{\{([\w.]+)\}\}\}/g, (_, k) => {
          if (!(k in raw)) throw new Error(`${ctx.path}: no raw value for ${k}`)
          return raw[k]
        })
        out = out.replace(/\{\{([\w.]+)\}\}/g, (_, k) => {
          if (!(k in flat)) throw new Error(`${ctx.path}: no demo value for ${k}`)
          return esc(flat[k])
        })
        return out
      },
    },
  }
}

export default defineConfig({
  plugins: [site()],
  build: { rollupOptions: { input }, assetsInlineLimit: 0 },
  server: { host: '127.0.0.1' },
  preview: { host: '127.0.0.1' },
})
