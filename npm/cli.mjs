#!/usr/bin/env node
// npx pricelab: downloads the pricelab server for this machine from the GitHub release,
// checks its SHA-256, and runs it on http://localhost:8080. Stripe keys come from the
// connect sheet in the browser, or from STRIPE_SECRET_KEY in the environment or a .env file.
import { createHash } from 'node:crypto'
import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = 'wicolian/pricelab'
const here = dirname(fileURLToPath(import.meta.url))
const pkg = JSON.parse(readFileSync(join(here, '..', 'package.json'), 'utf8'))
const args = process.argv.slice(2)

if (args.includes('--help') || args.includes('-h')) {
  console.log(`pricelab ${pkg.version}: a pricing guard for AI products, on your Stripe sandbox.

Usage:
  npx github:${REPO}                 start on http://localhost:8080 and open the browser
  npx github:${REPO} init            connect your billing and AI providers, read only
  npx github:${REPO} init --help     what init reads, and its options
  npx github:${REPO} seed            build the fictional demo business in your sandbox
  npx github:${REPO} --no-open       start without opening the browser

Environment (or a .env file in this folder):
  STRIPE_SECRET_KEY   a sandbox or test key (sk_test_ or rk_test_). Live keys are refused.
  OPENAI_API_KEY      optional, tunes the pricing models with AI
  METRONOME_API_KEY   optional, the AI cost ledger
  PORT                default 8080
  PRICELAB_VERSION    a release tag to run instead of v${pkg.version}`)
  process.exit(0)
}

const targets = {
  'linux-x64': 'x86_64-unknown-linux-gnu',
  'linux-arm64': 'aarch64-unknown-linux-gnu',
  'darwin-x64': 'x86_64-apple-darwin',
  'darwin-arm64': 'aarch64-apple-darwin',
  'win32-x64': 'x86_64-pc-windows-msvc',
}
const target = targets[`${process.platform}-${process.arch}`]
if (!target) {
  console.error(`pricelab has no build for ${process.platform} ${process.arch} yet. Run it with Docker instead: see the README.`)
  process.exit(1)
}

const tag = process.env.PRICELAB_VERSION || `v${pkg.version}`
const cacheRoot = process.platform === 'win32' ? join(process.env.LOCALAPPDATA || homedir(), 'pricelab') : join(process.env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'pricelab')
const dir = join(cacheRoot, tag, target)
const exe = join(dir, process.platform === 'win32' ? 'pricelab.exe' : 'pricelab')

async function get(url) {
  const res = await fetch(url, { redirect: 'follow', headers: { 'user-agent': 'pricelab-npx' } })
  if (!res.ok) throw new Error(`${res.status} for ${url}`)
  return Buffer.from(await res.arrayBuffer())
}

async function install() {
  const base = process.env.PRICELAB_DOWNLOAD_URL || `https://github.com/${REPO}/releases/download/${tag}`
  const asset = `pricelab-${target}.tar.gz`
  process.stderr.write(`pricelab: downloading ${tag} for ${target}\n`)
  const [archive, sums] = await Promise.all([get(`${base}/${asset}`), get(`${base}/SHA256SUMS`)])
  const want = sums.toString().split('\n').find((l) => l.trim().endsWith(asset))?.split(/\s+/)[0]
  const got = createHash('sha256').update(archive).digest('hex')
  if (!want || want !== got) throw new Error(`the download does not match its SHA-256 in SHA256SUMS (${asset}). Nothing was run.`)
  mkdirSync(dir, { recursive: true })
  const tmp = join(tmpdir(), `pricelab-${process.pid}.tar.gz`)
  writeFileSync(tmp, archive)
  const r = spawnSync('tar', ['-xzf', tmp, '-C', dir], { stdio: 'inherit' })
  rmSync(tmp, { force: true })
  if (r.status !== 0 || !existsSync(exe)) {
    rmSync(dir, { recursive: true, force: true })
    throw new Error('could not unpack the download with tar')
  }
}

function open(url) {
  const cmd = process.platform === 'darwin' ? 'open' : process.platform === 'win32' ? 'cmd' : 'xdg-open'
  const a = process.platform === 'win32' ? ['/c', 'start', '', url] : [url]
  try {
    spawn(cmd, a, { stdio: 'ignore', detached: true }).unref()
  } catch {
    /* no browser here: the URL is printed */
  }
}

try {
  if (!existsSync(exe)) await install()
} catch (e) {
  console.error(`pricelab: ${e.message}`)
  process.exit(1)
}

const noOpen = args.includes('--no-open')
const passArgs = args.filter((a) => a !== '--no-open')
const command = passArgs[0] ?? 'serve'
const port = process.env.PORT || '8080'
const dataDir = join(homedir(), '.pricelab')
const env = {
  ...process.env,
  PRICELAB_WEB_DIR: join(dir, 'web'),
  PRICELAB_DB: process.env.PRICELAB_DB || join(dataDir, 'pricelab.db'),
  PORT: port,
  HOST: process.env.HOST || '127.0.0.1',
  PUBLIC_URL: process.env.PUBLIC_URL || `http://localhost:${port}`,
}
const child = spawn(exe, passArgs.length ? passArgs : ['serve'], { stdio: 'inherit', env })
if (command === 'serve') {
  const url = `http://localhost:${port}`
  process.stderr.write(`pricelab: open ${url} (Ctrl+C to stop)\n`)
  if (!noOpen) setTimeout(() => open(url), 1200)
}
for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => child.kill(sig))
child.on('exit', (code) => process.exit(code ?? 0))
