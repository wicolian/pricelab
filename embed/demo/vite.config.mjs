import { readFile } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'

const root = fileURLToPath(new URL('.', import.meta.url))

// Local development middleware. The built demo never contains an API key.
function demoTokens() {
  return {
    name: 'pricelab-local-demo-tokens',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const route = new URL(req.url ?? '/', 'http://127.0.0.1').pathname
        if (req.method !== 'POST' || !['/session/admin', '/session/customer'].includes(route)) return next()
        res.setHeader('content-type', 'application/json')
        res.setHeader('cache-control', 'no-store')
        const origin = `http://127.0.0.1:${server.httpServer?.address()?.port}`
        if (req.headers.origin !== origin || req.headers.host !== new URL(origin).host) {
          res.statusCode = 403
          return res.end(JSON.stringify({ error: 'Open the demo on its loopback origin.' }))
        }
        try {
          const file = process.env.PRICELAB_EMBED_FIXTURE_FILE
          const local = file ? JSON.parse(await readFile(file, 'utf8')) : {
            apiBase: process.env.EMBED_DEMO_API_BASE,
            key: process.env.EMBED_DEMO_API_KEY,
            customer: process.env.EMBED_DEMO_CUSTOMER,
          }
          const endpoint = new URL('/v1/embed/tokens', local.apiBase)
          if (!['127.0.0.1', 'localhost', '[::1]'].includes(endpoint.hostname) || endpoint.protocol !== 'http:') {
            throw new Error('Use a local pricelab API')
          }
          const customer = route === '/session/customer'
          if (!local.key || customer && !local.customer) throw new Error('Set up an embed demo workspace first')
          const upstream = await fetch(endpoint, {
            method: 'POST',
            headers: { Authorization: `Bearer ${local.key}`, 'Content-Type': 'application/json' },
            body: JSON.stringify({ audience: origin, customer: customer ? local.customer : null,
              'question:create': customer && (Boolean(file) || process.env.EMBED_DEMO_QUESTIONS === '1') }),
            redirect: 'error',
            signal: AbortSignal.timeout(10_000),
          })
          res.statusCode = upstream.status
          if (!upstream.ok) return res.end(JSON.stringify({ error: 'The local workspace refused an embed token.' }))
          const credential = await upstream.json()
          return res.end(JSON.stringify({ ...credential, apiBase: endpoint.origin }))
        } catch {
          res.statusCode = 503
          return res.end(JSON.stringify({ error: 'The local demo workspace is unavailable.' }))
        }
      })
    },
  }
}

export default defineConfig({
  root,
  server: { host: '127.0.0.1', strictPort: true, fs: { allow: [new URL('..', import.meta.url).pathname] } },
  build: {
    rolldownOptions: {
      input: {
        html: fileURLToPath(new URL('./index.html', import.meta.url)),
        react: fileURLToPath(new URL('./react.html', import.meta.url)),
      },
    },
  },
  plugins: [demoTokens()],
})
