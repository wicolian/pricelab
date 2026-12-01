import { useState } from 'react'
import { api } from './api'
import { useApp } from './App'
import { Logo, Spin } from './ui'

/** paste sandbox keys and try pricelab on your own stripe data */
export default function Connect({ onClose }: { onClose: () => void }) {
  const { state, refresh, go, toast } = useApp()
  const [stripe, setStripe] = useState('')
  const [metronome, setMetronome] = useState('')
  const [llm, setLlm] = useState('')
  const [demo, setDemo] = useState(false)
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  const submit = async (e: React.FormEvent) => {
    e.preventDefault()
    setBusy(true)
    setErr(null)
    try {
      const r = await api<{ account: string }>('/api/connect', {
        method: 'POST',
        body: { stripe_key: stripe, metronome_key: metronome, llm_key: llm, demo_scope: demo },
      })
      refresh()
      onClose()
      go('/workspace')
      toast(`connected to ${r.account}. reading your catalogue.`)
    } catch (e) {
      setErr((e as Error).message)
    } finally {
      setBusy(false)
    }
  }
  const disconnect = async () => {
    await api('/api/disconnect', { method: 'POST' })
    refresh()
    onClose()
    go('/workspace')
  }

  return (
    <div className="scrim" onClick={onClose}>
      <form className={'sheet-modal' + (err ? ' shake' : '')} key={err ?? ''} onClick={(e) => e.stopPropagation()} onSubmit={submit}>
        <h2>Connect your Stripe sandbox</h2>
        <p>pricelab reads your catalogue, customers, invoices and meters, then shows where ai eats your margin. your prices and subscriptions only change when you press switch.</p>

        <div className="field">
          <label htmlFor="sk">
            <Logo kind="stripe" sm /> Stripe secret key
          </label>
          <input id="sk" type="password" autoComplete="off" placeholder="sk_test_..." value={stripe} onChange={(e) => setStripe(e.target.value)} required />
          <span className="hint">sandbox or test keys only. live keys are refused.</span>
        </div>
        <div className="field">
          <label htmlFor="mk">
            <Logo kind="metronome" sm /> Metronome API key <span className="opt">optional</span>
          </label>
          <input id="mk" type="password" autoComplete="off" placeholder="for the cost ledger and rate cards" value={metronome} onChange={(e) => setMetronome(e.target.value)} />
        </div>
        <div className="field">
          <label htmlFor="ok">
            <Logo kind="ai" sm /> OpenAI API key <span className="opt">optional</span>
          </label>
          <input
            id="ok"
            type="password"
            autoComplete="off"
            placeholder={state?.llm_shared || state?.llm ? 'leave empty to use this server’s model' : 'without it, models are drafted without ai'}
            value={llm}
            onChange={(e) => setLlm(e.target.value)}
          />
        </div>
        <label className="check">
          <input type="checkbox" checked={demo} onChange={(e) => setDemo(e.target.checked)} />
          <span>only look at the tutorly demo data in this sandbox (customers tagged app=tutorly)</span>
        </label>

        {err && (
          <div className="err" style={{ marginBottom: 16 }}>
            <div>{err}</div>
          </div>
        )}
        <div className="sheet-actions">
          <span className="sub">keys stay in this server's memory for your browser only. never saved to disk.</span>
          <button className="btn primary big" disabled={busy || !stripe.trim()}>
            {busy ? <Spin /> : null}
            {busy ? 'Checking' : 'Connect'}
          </button>
        </div>
        {(state?.has_default || state?.visitor) && (
          <div style={{ marginTop: 24, paddingTop: 20, borderTop: '1px solid var(--hairline-2)', display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12 }}>
            <span className="sub">{state?.visitor ? 'using your own keys now.' : 'or keep exploring the demo workspace.'}</span>
            {state?.visitor ? (
              <button type="button" className="btn plain" onClick={disconnect}>
                Disconnect and forget keys
              </button>
            ) : (
              <button type="button" className="btn plain" onClick={onClose}>
                Use the demo
              </button>
            )}
          </div>
        )}
      </form>
    </div>
  )
}
