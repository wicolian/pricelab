import { useState, type FormEvent } from 'react'
import { CheckCircle2, Copy, KeyRound } from 'lucide-react'
import { api } from '../api'
import { useApp } from '../App'
import { Empty, ErrorBox, Spin, useLoad } from '../ui'
import { ConnectFirst, JobHeader, JobLink, ReadState, shortDate, unavailable } from './Parts'

type KeyInfo = { id: string; name: string; prefix: string; scopes: string[]; created_at: number; revoked_at: number | null }
type KeyList = { enabled: boolean; environment: 'test' | 'live'; keys: KeyInfo[] }
type CreatedKey = KeyInfo & { key: string }

const sdkScopes = ['ingest:write', 'policy:read']
const scopeLabels: Record<string, string> = { 'ingest:write': 'Send cost records', 'policy:read': 'Read guard decisions', read: 'Read workspace data' }

export default function Keys() {
  const { state, connect, toast } = useApp()
  const list = useLoad(async () => {
    try { return await api<KeyList>('/v1/keys') } catch (error) {
      if (unavailable(error, [401, 403])) return null
      throw error
    }
  }, [state?.connected])
  const [formOpen, setFormOpen] = useState(false)
  const [name, setName] = useState('')
  const [created, setCreated] = useState<CreatedKey | null>(null)
  const [revoking, setRevoking] = useState<KeyInfo | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || !name.trim() || !list.data?.enabled) return
    setBusy(true)
    setError(null)
    try {
      const data = await api<CreatedKey>('/v1/keys', {
        method: 'POST',
        body: { name: name.trim(), scopes: sdkScopes, environment: list.data.environment },
      })
      setCreated(data)
      setFormOpen(false)
      setName('')
      void list.reload()
    } catch (error) {
      setError((error as Error).message)
    } finally {
      setBusy(false)
    }
  }

  async function revoke() {
    if (!revoking || busy) return
    const key = revoking
    setBusy(true)
    setError(null)
    try {
      await api('/v1/keys/' + encodeURIComponent(key.id), { method: 'DELETE' })
      setRevoking(null)
      if (created?.id === key.id) setCreated(null)
      toast('API key revoked')
      void list.reload()
    } catch (error) {
      setError((error as Error).message)
    } finally {
      setBusy(false)
    }
  }

  const mayCreate = !!list.data?.enabled && !state?.demo
  return <div className="page enter job-page">
    <JobHeader title="API keys" description="Give your app its own key to send AI cost records and ask the harness for a decision."
      action={mayCreate && !created && !formOpen && <button className="btn primary job-action" onClick={() => { setError(null); setFormOpen(true) }}>
        <KeyRound size={16} aria-hidden /> Create key
      </button>} />
    {!state?.connected ? <ConnectFirst /> : <>
      <ReadState error={list.error} loading={list.loading && !list.data} retry={list.reload} />
      {error && <ErrorBox error={error} />}
      {list.data && !list.data.enabled && <Empty title="Keys are disabled">
        Ask the server operator to set PRICELAB_KEY_PEPPER and restart pricelab.
      </Empty>}
      {!list.loading && !list.error && !list.data && <Empty title={state.demo ? 'Try keys in your workspace' : 'Key access required'}
        action={state.demo && <button className="btn primary" onClick={connect}>Connect your sandbox</button>}>
        {state.demo ? 'The demo is view only. Connect your own Stripe sandbox to issue and test keys.' : 'Ask a workspace owner, admin, or developer to create an SDK key.'}
      </Empty>}
      {formOpen && mayCreate && <form onSubmit={create} className="card pad job-section">
        <h2>Create SDK key</h2>
        <p className="sub">This {list.data?.environment} key can send cost records and read guard decisions.</p>
        <label className="job-search"><span>Key name</span><input value={name} required autoFocus maxLength={60}
          placeholder="AI service" onChange={(event) => setName(event.target.value)} /></label>
        <div className="job-controls"><button className="btn primary" disabled={busy || !name.trim()}>{busy ? <Spin /> : 'Create key'}</button>
          <button className="btn" type="button" disabled={busy} onClick={() => setFormOpen(false)}>Cancel</button></div>
      </form>}
      {created && <Quickstart created={created} environment={list.data?.environment} onClose={() => setCreated(null)} />}
      {revoking && <section className="card pad job-section" aria-label="Confirm key revocation">
        <h2>Revoke {revoking.name || 'this key'}?</h2>
        <p>Apps using this key will stop sending cost records as soon as it is revoked.</p>
        <div className="job-controls">
          <button className="btn job-danger" disabled={busy} onClick={revoke}>{busy ? <Spin /> : 'Revoke key'}</button>
          <button className="btn" disabled={busy} onClick={() => setRevoking(null)}>Cancel</button>
        </div>
      </section>}
      {list.data?.enabled && (list.data.keys.length ? <section className="card pad job-section">
        <div className="job-row"><h2>Workspace keys</h2><span className="sub">{list.data.environment === 'test' ? 'Test mode' : 'Live mode'}</span></div>
        <ul className="job-list">{list.data.keys.map((key) => <li key={key.id} className="job-row">
          <div><strong>{key.name || 'SDK key'}</strong><p className="sub">{key.scopes.map((scope) => scopeLabels[scope] ?? scope).join(' · ')}</p>
            <p className="sub">Created {shortDate(key.created_at)}</p></div>
          {key.revoked_at ? <span className="tag">Revoked</span>
            : mayCreate && <button className="btn" disabled={busy || !!revoking} onClick={() => { setError(null); setRevoking(key) }} aria-label={'Revoke ' + (key.name || 'SDK key')}>Revoke</button>}
        </li>)}</ul>
      </section> : !formOpen && !created && <Empty title="No API keys yet">Create an SDK key to set up cost reporting for your app.</Empty>)}
    </>}
    <JobLink to="/setup">Back to setup</JobLink>
  </div>
}

function Quickstart({ created, environment, onClose }: { created: CreatedKey; environment: KeyList['environment'] | undefined; onClose: () => void }) {
  const { toast } = useApp()
  const [language, setLanguage] = useState<'TypeScript' | 'Python'>('TypeScript')
  const [status, setStatus] = useState<'idle' | 'sending' | 'received'>('idle')
  const [error, setError] = useState<string | null>(null)
  const base = JSON.stringify(location.origin)
  const key = JSON.stringify(created.key)
  const code = language === 'TypeScript'
    ? 'import { createClient } from "@pricelab/sdk"\nconst pricelab = createClient({ url: ' + base + ', apiKey: ' + key + ' })'
    : 'from pricelab import Client\npricelab = Client(url=' + base + ', api_key=' + key + ')'

  async function send() {
    setStatus('sending')
    setError(null)
    try {
      const id = crypto.randomUUID()
      const result = await api<{ stored: number }>('/api/audr', {
        method: 'POST',
        headers: { authorization: 'Bearer ' + created.key },
        body: {
          spec_version: '1.0.0', record_id: id,
          emitter: { component: 'harness', name: 'pricelab-setup-check', version: '1' },
          timing: { event_time: new Date().toISOString() },
          resource: { provider: 'setup', type: 'tool', name: 'connection-check', operation: 'tool_execution', modality: 'text' },
          run: { run_id: id, span_id: 'check' },
          attribution: { environment: 'test', account_id: 'pricelab-sdk-check', labels: { feature: 'connection-check' } },
          usage: { tool: { calls: 1 } },
        },
      })
      if (result.stored !== 1) throw new Error('The server did not store the test record. Try again.')
      setStatus('received')
    } catch (error) {
      setStatus('idle')
      setError((error as Error).message)
    }
  }

  return <section className="card pad job-section">
    <div className="job-row"><div><h2>Save your key now</h2><p className="sub">Keep it in your server's secret store. This is the only time pricelab shows it.</p></div>
      <button className="btn" onClick={onClose} disabled={status === 'sending'}>Done</button></div>
    <div className="job-controls" role="group" aria-label="Quickstart language">
      {(['TypeScript', 'Python'] as const).map((item) => <button key={item} className="chip" aria-pressed={language === item} onClick={() => setLanguage(item)}>{item}</button>)}
    </div>
    <p className="sub">Use the SDK from the repository checkout. Copy this setup into your server-side app.</p>
    <pre className="code"><code>{code}</code></pre>
    <div className="job-controls">
      <button className="btn" onClick={async () => {
        try { await navigator.clipboard.writeText(code); toast('Quickstart copied') } catch { setError('Clipboard unavailable. Select and copy the snippet.') }
      }}><Copy size={14} aria-hidden /> Copy quickstart</button>
      {environment === 'test' && status !== 'received' && <button className="btn primary" disabled={status === 'sending'} onClick={send}>
        {status === 'sending' ? <><Spin /> Sending</> : 'Send a test record'}
      </button>}
      {status === 'received' && <span className="gain-t job-received" role="status"><CheckCircle2 size={16} aria-hidden /> Test record received</span>}
    </div>
    {error && <ErrorBox error={error} />}
  </section>
}
