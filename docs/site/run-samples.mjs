#!/usr/bin/env node
// runs every code sample in docs/site/pages and fails when one breaks.
//
//   node docs/site/run-samples.mjs            demo and offline samples (no secrets)
//   node docs/site/run-samples.mjs --offline  offline samples only (CI blocks on this)
//   node docs/site/run-samples.mjs --demo     live demo samples only (CI runs this without blocking)
//   node docs/site/run-samples.mjs --local    local samples too, against PRICELAB_URL with PRICELAB_API_KEY
//                                             (scripts/local-stack.sh starts a throwaway server and calls this)
//   --only <page>   one page, for example --only quickstart
//   --list          print what would run, run nothing
//
// a sample is a fenced block with a run mark: ```sh run=demo expect="text"
//   run=demo     the live demo (read only)        run=local    your own pricelab
//   run=offline  no server                        run=none     shown, not run; needs why="..."
// expect is text the output must hold; "a|b" means either. every sh, bash, js, ts and python block
// must carry a run mark, so no sample can slip past the check.
import { spawnSync } from 'node:child_process'
import { readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { fenceInfo } from './build.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const root = join(here, '..', '..')
const args = process.argv.slice(2)
const local = args.includes('--local')
const offlineOnly = args.includes('--offline')
const demoOnly = args.includes('--demo')
const only = args.includes('--only') ? args[args.indexOf('--only') + 1] : null
const CODE = new Set(['sh', 'bash', 'js', 'mjs', 'ts', 'python', 'py'])
const MODES = new Set(['demo', 'local', 'offline', 'none'])

export function samples() {
  const dir = join(here, 'pages')
  const out = []
  for (const f of readdirSync(dir).filter((x) => x.endsWith('.md')).sort()) {
    const lines = readFileSync(join(dir, f), 'utf8').split('\n')
    for (let i = 0; i < lines.length; i++) {
      const m = lines[i].match(/^```(.*)$/)
      if (!m) continue
      const start = i + 1
      const { lang, attrs } = fenceInfo(m[1].trim())
      const body = []
      i++
      while (i < lines.length && !lines[i].startsWith('```')) body.push(lines[i++])
      if (m[1].trim() === '' || !CODE.has(lang)) continue
      out.push({ page: f.replace(/\.md$/, ''), line: start, lang, run: attrs.run, why: attrs.why, expect: attrs.expect, code: body.join('\n') })
    }
  }
  return out
}

function run(s) {
  const env = { ...process.env, NO_COLOR: '1' }
  // a sample talks to pricelab or the demo, never to Stripe: it never sees a Stripe key
  delete env.STRIPE_SECRET_KEY
  delete env.PRICELAB_DOCS_SANDBOX_KEY
  if (s.run !== 'local') {
    delete env.PRICELAB_URL
    delete env.PRICELAB_API_KEY
  }
  const opts = { cwd: root, env, encoding: 'utf8', timeout: 90_000 }
  if (s.lang === 'sh' || s.lang === 'bash') return spawnSync('bash', ['-eo', 'pipefail', '-c', s.code], opts)
  if (s.lang === 'python' || s.lang === 'py') return spawnSync('python3', ['-I', '-c', s.code], opts)
  // js and ts run as a module file in the repo root, so `./harness/...` imports work as written
  const file = join(root, `.docs-sample-${process.pid}-${s.line}.${s.lang === 'ts' ? 'mts' : 'mjs'}`)
  writeFileSync(file, s.code)
  try {
    return spawnSync(process.execPath, [file], opts)
  } finally {
    rmSync(file, { force: true })
  }
}

function main() {
  const all = samples().filter((s) => !only || s.page === only)
  const errors = []
  for (const s of all) {
    if (!MODES.has(s.run)) errors.push(`${s.page}.md:${s.line}: a ${s.lang} block needs run=demo|local|offline|none`)
    if (s.run === 'none' && !s.why) errors.push(`${s.page}.md:${s.line}: run=none needs why="..."`)
  }
  if (errors.length) {
    console.error(errors.join('\n'))
    process.exit(1)
  }
  if (local && (!process.env.PRICELAB_URL || !process.env.PRICELAB_API_KEY)) {
    console.error('run-samples: --local needs PRICELAB_URL and PRICELAB_API_KEY. scripts/local-stack.sh sets both.')
    process.exit(2)
  }
  if (offlineOnly && demoOnly) {
    console.error('run-samples: use --offline or --demo, not both.')
    process.exit(2)
  }
  const want = (s) => {
    if (offlineOnly) return s.run === 'offline'
    if (demoOnly) return s.run === 'demo'
    return s.run === 'demo' || s.run === 'offline' || (local && s.run === 'local')
  }
  if (args.includes('--list')) {
    for (const s of all) console.log(`${want(s) ? 'run ' : 'skip'}  ${s.run.padEnd(7)} ${s.page}.md:${s.line}${s.run === 'none' ? `  (${s.why})` : ''}`)
    return
  }
  let pass = 0
  let fail = 0
  let skip = 0
  for (const s of all) {
    if (!want(s)) {
      skip++
      continue
    }
    const t = Date.now()
    const r = run(s)
    const output = `${r.stdout || ''}${r.stderr || ''}`
    const okExit = r.status === 0
    const okText = !s.expect || s.expect.split('|').some((e) => output.includes(e))
    const ms = Date.now() - t
    if (okExit && okText) {
      pass++
      console.log(`ok    ${s.run.padEnd(7)} ${s.page}.md:${s.line} (${ms} ms)`)
    } else {
      fail++
      const why = !okExit ? `exit ${r.status ?? r.signal}${r.error ? ` ${r.error.message}` : ''}` : `output misses "${s.expect}"`
      console.log(`FAIL  ${s.run.padEnd(7)} ${s.page}.md:${s.line}: ${why}`)
      // never echo a key: mask anything shaped like one
      console.log(output.replace(/\b(pl|sk|rk)_(test|live)_[A-Za-z0-9_]+/g, '$1_$2_[masked]').replace(/whsec_[A-Za-z0-9_]+/g, 'whsec_[masked]').split('\n').slice(0, 15).map((l) => `      ${l}`).join('\n'))
    }
  }
  console.log(`\n${pass} passed, ${fail} failed, ${skip} not run here${local ? '' : ' (local samples need --local, see scripts/local-stack.sh)'}`)
  if (fail) process.exit(1)
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main()
