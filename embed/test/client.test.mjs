import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { test } from 'node:test'
import { EmbedClient, EmbedError, safeLink } from '../dist/client.js'

const host = 'https://billing.example'
const token = {
  workspace: 'wsh_fixture',
  customer: 'cus_owl',
  token: 'opaque-browser-token',
  expires_at: 9999999999,
  audience: host,
}

test('the framework-free entry point imports in an SSR environment', async () => {
  const { tags } = await import('../dist/elements.js')
  assert.equal(tags.customer, 'pricelab-customer')
  assert.equal(Object.keys(tags).length, 6)
  assert.equal(typeof (await import('../dist/index.js')).CustomerUsage, 'function')
})

test('customer reads and questions use only the short-lived bearer', async t => {
  const requests = []
  const server = createServer(async (req, res) => {
    let body = ''
    for await (const part of req) body += part
    requests.push({ method: req.method, url: req.url, headers: req.headers, body })
    res.setHeader('Content-Type', 'application/json')
    res.end(JSON.stringify({ id: 'fixture-receipt' }))
  }).listen(0, '127.0.0.1')
  t.after(() => server.close())
  await once(server, 'listening')
  const apiBase = `http://127.0.0.1:${server.address().port}`
  const client = new EmbedClient({ apiBase, getToken: () => token }, host)
  const { signal } = new AbortController()
  await client.get('customer', token, signal)
  assert.deepEqual(await client.ask(token, 'in_1', 'il_1', 'Where did this charge come from?', signal),
    { id: 'fixture-receipt' })
  assert.deepEqual(requests.map(req => [req.method, req.url]), [
    ['GET', '/v1/embed/wsh_fixture/customers/cus_owl'], ['POST', '/v1/invoices/in_1/questions'],
  ])
  for (const req of requests) {
    assert.equal(req.headers.authorization, `Bearer ${token.token}`)
    assert.equal(req.headers['x-pricelab-embed-audience'], host)
    assert.equal(req.headers['x-pricelab-workspace'], token.workspace)
    assert.equal(req.headers.cookie, undefined)
  }
  assert.deepEqual(JSON.parse(requests[1].body), { line_id: 'il_1', text: 'Where did this charge come from?' })
})

test('the client refuses invalid destinations and mismatched audiences before I/O', async () => {
  const { signal } = new AbortController()
  const opts = { apiBase: 'http://billing.example', getToken: () => token }
  await assert.rejects(new EmbedClient(opts, host).get('margin', token, signal),
    { name: 'EmbedError', status: 400 })
  await assert.rejects(new EmbedClient({ ...opts, apiBase: 'https://example.test' }, 'https://other.example')
    .get('margin', token, signal), { name: 'EmbedError', status: 403 })
  await assert.rejects(new EmbedClient(opts, host).get('customer', { ...token, customer: null }, signal),
    { name: 'EmbedError', status: 403 })
  assert.equal(safeLink('javascript:alert(0)', host, true), undefined)
  assert.equal(safeLink('mailto:billing@example.com', host, true), 'mailto:billing@example.com')
})

test('an expired response keeps the status and code for host recovery', async t => {
  const server = createServer((_req, res) => {
    res.writeHead(401, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ error: { code: 'invalid_key' } }))
  }).listen(0, '127.0.0.1')
  t.after(() => server.close())
  await once(server, 'listening')
  const apiBase = `http://127.0.0.1:${server.address().port}`
  const client = new EmbedClient({ apiBase, getToken: () => token }, host)
  await assert.rejects(client.get('customer', token, new AbortController().signal), error =>
    error instanceof EmbedError && error.status === 401 && error.code === 'invalid_key')
})
