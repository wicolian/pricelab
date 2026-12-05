import type { EmbedConfig, EmbedToken, InvoiceQuestion, View, ViewData } from './types.js'

export class EmbedError extends Error {
  constructor(readonly status: number, readonly code: string) {
    super(code)
    this.name = 'EmbedError'
  }
}

function pathFor(view: View, auth: EmbedToken) {
  const workspace = encodeURIComponent(auth.workspace)
  if (view !== 'customer') return `/v1/embed/${workspace}/${view}`
  if (!auth.customer) throw new EmbedError(403, 'forbidden')
  return `/v1/embed/${workspace}/customers/${encodeURIComponent(auth.customer)}`
}

export function safeLink(raw: string | undefined, base: string, allowEmail = false): string | undefined {
  if (!raw) return undefined
  try {
    const url = new URL(raw, base)
    if (allowEmail && url.protocol === 'mailto:') return url.href
    if (['https:', 'http:'].includes(url.protocol) && !url.username && !url.password) return url.href
  } catch {
    return undefined
  }
}

export class EmbedClient {
  constructor(
    private config: EmbedConfig,
    private audience: string,
  ) {}

  async get<ViewName extends View>(view: ViewName, auth: EmbedToken, signal: AbortSignal): Promise<ViewData[ViewName]> {
    return this.request(pathFor(view, auth), auth, signal)
  }

  ask(auth: EmbedToken, invoice: string, line: string, text: string, signal: AbortSignal): Promise<InvoiceQuestion> {
    return this.request(`/v1/invoices/${encodeURIComponent(invoice)}/questions`, auth, signal, { line_id: line, text })
  }

  private async request<Result>(path: string, auth: EmbedToken, signal: AbortSignal, body?: object): Promise<Result> {
    const api = new URL(this.config.apiBase)
    const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(api.hostname)
    if (api.username || api.password || (api.protocol !== 'https:' && !(api.protocol === 'http:' && loopback))) {
      throw new EmbedError(400, 'invalid_api_base')
    }
    if (auth.audience !== this.audience) throw new EmbedError(403, 'forbidden')
    const headers = new Headers({
      'Accept': 'application/json',
      'Authorization': `Bearer ${auth.token}`,
      'x-pricelab-embed-audience': this.audience,
      'x-pricelab-workspace': auth.workspace,
    })
    if (body) headers.set('Content-Type', 'application/json')
    const response = await fetch(new URL(path, api), {
      method: body ? 'POST' : 'GET',
      headers,
      body: body ? JSON.stringify(body) : undefined,
      signal,
      credentials: 'omit',
      cache: 'no-store',
      redirect: 'error',
      referrerPolicy: 'no-referrer',
    })
    if (!response.ok) {
      const payload = await response.json().catch(() => null)
      throw new EmbedError(response.status, payload?.error?.code ?? 'unavailable')
    }
    return response.json() as Promise<Result>
  }
}
