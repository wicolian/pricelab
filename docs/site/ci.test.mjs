// what the docs ci relies on (decision 14): the docs build can write into another site's build at /docs
// without wiping that site, and the sandbox samples run only with a restricted test key.
//   node --test docs/site/ci.test.mjs
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync, mkdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const gate = join(here, 'scripts', 'ci-samples.sh')

function temp() {
  return mkdtempSync(join(tmpdir(), 'pricelab-docs-test-'))
}

test('build --out writes the docs into that folder, with relative links that work under /docs', () => {
  const site = temp()
  try {
    const out = join(site, 'dist', 'docs')
    const r = spawnSync(process.execPath, [join(here, 'build.mjs'), '--out', out], { encoding: 'utf8' })
    assert.equal(r.status, 0, r.stderr)
    for (const f of ['index.html', 'quickstart.html', 'api.html', 'search.json', 'docs.css', 'docs.js']) {
      assert.ok(existsSync(join(out, f)), `${f} is in the --out folder`)
    }
    const index = readFileSync(join(out, 'index.html'), 'utf8')
    // a root-absolute link would leave /docs and land on the landing site
    assert.doesNotMatch(index, /(href|src)="\/(?!\/)/)
  } finally {
    rmSync(site, { recursive: true, force: true })
  }
})

test('build --out refuses a folder that holds files it did not write, and leaves them', () => {
  const site = temp()
  try {
    const out = join(site, 'dist')
    mkdirSync(out, { recursive: true })
    writeFileSync(join(out, 'index.html'), 'the landing home page')
    const r = spawnSync(process.execPath, [join(here, 'build.mjs'), '--out', out], { encoding: 'utf8' })
    assert.notEqual(r.status, 0)
    assert.match(r.stderr, /not a docs build/)
    assert.equal(readFileSync(join(out, 'index.html'), 'utf8'), 'the landing home page')
  } finally {
    rmSync(site, { recursive: true, force: true })
  }
})

function runGate(key) {
  const dir = temp()
  const output = join(dir, 'output')
  const summary = join(dir, 'summary')
  writeFileSync(output, '')
  writeFileSync(summary, '')
  const env = { ...process.env, GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary }
  delete env.PRICELAB_DOCS_SANDBOX_KEY
  if (key !== undefined) env.PRICELAB_DOCS_SANDBOX_KEY = key
  const r = spawnSync('bash', [gate, 'sandbox-gate'], { encoding: 'utf8', env })
  const res = { status: r.status, text: `${r.stdout}${r.stderr}`, output: readFileSync(output, 'utf8'), summary: readFileSync(summary, 'utf8') }
  rmSync(dir, { recursive: true, force: true })
  return res
}

test('sandbox gate: no secret skips the sandbox samples with a clear message and does not fail', () => {
  for (const key of [undefined, '']) {
    const r = runGate(key)
    assert.equal(r.status, 0)
    assert.match(r.output, /^run=false$/m)
    assert.match(r.text, /PRICELAB_DOCS_SANDBOX_KEY/)
    assert.match(r.summary, /skipped/)
  }
})

test('sandbox gate: only a restricted test key runs, a live or full secret key is refused and never echoed', () => {
  const fake = 'Abc123fictional000'
  for (const key of [`sk_live_${fake}`, `rk_live_${fake}`, `sk_test_${fake}`, `pl_test_${fake}`]) {
    const r = runGate(key)
    assert.notEqual(r.status, 0, `${key.slice(0, 8)} is refused`)
    assert.match(r.output, /^run=false$/m)
    assert.ok(!r.text.includes(fake) && !r.summary.includes(fake), 'the key is never printed')
  }
  const ok = runGate(`rk_test_${fake}`)
  assert.equal(ok.status, 0)
  assert.match(ok.output, /^run=true$/m)
  assert.ok(!ok.text.includes(fake))
})

test('local stack: the server gets the Stripe key, the sample shells get no Stripe key', () => {
  // a fake server binary and a fake curl on PATH stand in for the real server, so no Stripe call is made.
  // the server and every curl the samples run record which keys they could see.
  const dir = temp()
  try {
    const shim = join(dir, 'bin')
    mkdirSync(shim)
    const seen = join(dir, 'seen')
    writeFileSync(seen, '')
    const record = 'no_color=${NO_COLOR:-} stripe=${STRIPE_SECRET_KEY:+set} sandbox=${PRICELAB_DOCS_SANDBOX_KEY:+set}'
    writeFileSync(join(shim, 'curl'), `#!/usr/bin/env bash
echo "curl ${record}" >>"${seen}"
case "$*" in *"/v1/keys"*) echo '{"key":"pl_test_fictional"}' ;; *) echo '{}' ;; esac
`, { mode: 0o755 })
    const server = join(dir, 'pricelab')
    writeFileSync(server, `#!/usr/bin/env bash
echo "server ${record}" >>"${seen}"
exec sleep 60
`, { mode: 0o755 })
    // as CI calls it (ci-samples.sh sandbox): both names hold the sandbox key
    const env = {
      ...process.env,
      PATH: `${shim}:${process.env.PATH}`,
      PRICELAB_BIN: server,
      PRICELAB_DOCS_PORT: '18799',
      STRIPE_SECRET_KEY: 'rk_test_Abc123fictional000',
      PRICELAB_DOCS_SANDBOX_KEY: 'rk_test_Abc123fictional000',
    }
    delete env.NO_COLOR
    spawnSync('bash', [join(here, 'scripts', 'local-stack.sh'), '--only', 'quickstart'], { encoding: 'utf8', env, timeout: 60_000 })
    const lines = readFileSync(seen, 'utf8').trim().split('\n')
    assert.deepEqual(lines.filter((l) => l.startsWith('server ')), ['server no_color= stripe=set sandbox='], 'the server reads Stripe with STRIPE_SECRET_KEY only')
    // run-samples.mjs sets NO_COLOR=1 for every sample shell, so these are the samples' own curl calls
    const samples = lines.filter((l) => l.startsWith('curl no_color=1'))
    assert.ok(samples.length > 0, 'the local samples ran')
    for (const l of samples) assert.equal(l, 'curl no_color=1 stripe= sandbox=', 'a sample shell sees no Stripe key')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
