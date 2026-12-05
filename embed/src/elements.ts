import { EmbedClient, EmbedError, safeLink } from './client.js'
import { styles } from './styles.js'
import { node, section, show } from './views.js'
import type { CustomerPreview, EmbedConfig, EmbedToken, View } from './types.js'

export type * from './types.js'
export { FLAG_NAMES, flagOn } from './flags.js'
export type { FlagName, FlagsResponse } from './flags.js'

export interface EmbedElement extends HTMLElement {
  config?: EmbedConfig
  preview?: CustomerPreview
}

export const tags = {
  margin: 'pricelab-margin', ledger: 'pricelab-ledger', ontology: 'pricelab-ontology',
  pricing: 'pricelab-pricing', harness: 'pricelab-harness', customer: 'pricelab-customer',
} as const

const emptyText: Record<View, string> = {
  margin: 'Run a margin check in pricelab to see billed revenue and AI cost.',
  ledger: 'Run a ledger check in pricelab to see billing gaps.',
  ontology: 'Sync your billing account in pricelab to map plans and usage.',
  pricing: 'Save a pricing draft in pricelab to compare options.',
  harness: 'Set up your harness in pricelab to see policy activity.',
  customer: 'Your billing details aren’t available yet.',
}

/** What a failed load says. It reads the final error: "expired" only when renewal failed or
 * the renewed token was refused too, never for a later outage or missing data. */
export function failureText(view: View, error: unknown, renewalFailed: boolean, renewed: boolean) {
  const code = error instanceof EmbedError ? error.code : ''
  const expired = renewalFailed || (renewed && error instanceof EmbedError && error.status === 401)
  const empty = !expired && code === 'not_ready'
  const text = expired ? 'This billing link has expired.' : empty ? emptyText[view] :
    code === 'flag_off' || code === 'disabled' ? 'This view hasn’t been enabled for your workspace.' :
      'We couldn’t load this view.'
  return { text, empty, expired }
}

/** Point an element at live data or at a rehearsal. Leaving a rehearsal clears it first. */
export function assign(element: EmbedElement, config?: EmbedConfig, preview?: CustomerPreview) {
  if (preview) {
    element.preview = preview
    return
  }
  if (element.preview) element.preview = undefined
  element.config = config
}

function elementFor(view: View) {
  return class extends HTMLElement implements EmbedElement {
    #config?: EmbedConfig
    #preview?: CustomerPreview
    #job?: AbortController
    #mount = node('div')

    constructor() {
      super()
      const style = node('style')
      style.textContent = styles
      this.attachShadow({ mode: 'open' }).append(style, this.#mount)
    }

    set config(config: EmbedConfig | undefined) {
      this.#config = config
      if (this.isConnected) void this.#load()
    }

    get config() { return this.#config }

    set preview(preview: CustomerPreview | undefined) {
      if (view !== 'customer') return
      this.#preview = preview
      if (this.isConnected) void this.#load()
    }

    get preview() { return this.#preview }

    connectedCallback() {
      void this.#load()
    }

    disconnectedCallback() {
      this.#job?.abort()
      this.#mount.replaceChildren()
    }

    async #load() {
      this.#job?.abort()
      const { signal } = this.#job = new AbortController()
      const config = this.#config
      const preview = this.#preview
      if (preview && view === 'customer') {
        this.#mount.replaceChildren(show('customer', preview.data, preview, undefined, true))
        return
      }
      const surface = section(view)
      if (!config) {
        surface.append(node('p', 'muted', 'Waiting for the host to connect pricelab.'))
        this.#mount.replaceChildren(surface)
        return
      }
      const loading = node('p', 'status', 'Loading billing data…')
      loading.setAttribute('role', 'status')
      surface.append(loading)
      this.#mount.replaceChildren(surface)
      const client = new EmbedClient(config, window.location.origin)
      let token: EmbedToken | undefined
      let refresh: Promise<EmbedToken> | undefined
      let attemptedRefresh = false
      let renewalFailed = false
      const getToken = async (reason: 'initial' | 'expired') => {
        const result = await config.getToken({ reason, signal })
        if (signal.aborted) throw signal.reason
        token = result
        return result
      }
      const renewed = () => {
        if (!refresh) {
          attemptedRefresh = true
          loading.textContent = 'Updating your billing view…'
          this.dispatchEvent(new CustomEvent('pricelab-token-expired', { bubbles: true, composed: true }))
          refresh = getToken('expired')
            .catch((failure: unknown) => { renewalFailed = !signal.aborted; throw failure })
            .finally(() => { refresh = undefined })
        }
        return refresh
      }
      const request = async <T>(operation: (credential: EmbedToken) => Promise<T>) => {
        const credential = token ?? await getToken('initial')
        try {
          if (credential.expires_at <= Date.now() / 1000) throw new EmbedError(401, 'expired')
          return await operation(credential)
        } catch (error) {
          if (!(error instanceof EmbedError) || error.status !== 401 || signal.aborted) throw error
          return operation(token && token !== credential ? token : await renewed())
        }
      }
      try {
        const data = await request(auth => client.get(view, auth, signal))
        if (signal.aborted) return
        const ask = (invoice: string, line: string, text: string) =>
          request(auth => client.ask(auth, invoice, line, text, signal))
        this.#mount.replaceChildren(show(view, data, config, ask))
      } catch (error) {
        if (signal.aborted) return
        const { text, empty, expired } = failureText(view, error, renewalFailed, attemptedRefresh)
        loading.textContent = text
        loading.setAttribute('role', empty ? 'status' : 'alert')
        const retry = node('button', 'align-start', 'Retry')
        retry.type = 'button'
        retry.onclick = () => { void this.#load() }
        surface.append(retry)
        const href = safeLink(config.appUrl, document.baseURI)
        const support = safeLink(config.supportUrl, document.baseURI, true)
        if (expired && support) {
          const contact = node('a', 'align-start', 'Contact billing support')
          contact.href = support
          surface.append(contact)
        }
        if (href && empty) {
          const open = node('a', 'align-start', 'Open in pricelab')
          open.href = href
          surface.append(open)
        }
      }
    }
  }
}

if (typeof customElements !== 'undefined') {
  for (const [view, tag] of Object.entries(tags)) {
    if (!customElements.get(tag)) customElements.define(tag, elementFor(view as View))
  }
}

declare global {
  interface HTMLElementTagNameMap {
    'pricelab-margin': EmbedElement
    'pricelab-ledger': EmbedElement
    'pricelab-ontology': EmbedElement
    'pricelab-pricing': EmbedElement
    'pricelab-harness': EmbedElement
    'pricelab-customer': EmbedElement
  }
}
