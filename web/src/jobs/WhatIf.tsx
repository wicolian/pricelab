import { useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { api } from '../api'
import { useApp } from '../App'
import { Empty, ErrorBox, pct, Spin, useLoad } from '../ui'
import { ConnectFirst, JobHeader, JobLink, ReadState } from './Parts'

type Contract = { id: string; customer: string; list: { currency: string; charges: Charge[] } }
type Charge = { id: string; label: string; price: { kind: string; amount?: number } }
type ContractMargin = { revenue_cents: number; margin_pct: number; invoices: number }
type Result = { current: ContractMargin; proposed: ContractMargin; proposed_stripe_native: boolean; change_cents: number; priced_by_words: string }

export default function WhatIf() {
  const { state } = useApp()
  const contracts = useLoad(() => api<{ contracts: Contract[] }>('/v1/contracts'))
  const [current, setCurrent] = useState('')
  const [charge, setCharge] = useState('')
  const [amount, setAmount] = useState('')
  const [cost, setCost] = useState('')
  const [cutoff, setCutoff] = useState('')
  const [usage, setUsage] = useState<unknown[] | null>(null)
  const [busy, setBusy] = useState(false)
  const [attempt, setAttempt] = useState(0)
  const [result, setResult] = useState<Result | null>(null)
  const [error, setError] = useState<string | null>(null)
  const list = contracts.data?.contracts ?? []
  const selected = list.find((item) => item.id === current)
  const editable = selected?.list.charges.filter((item) => item.price.kind === 'flat') ?? []
  const line = editable.find((item) => item.id === charge)
  const money = selected && new Intl.NumberFormat(undefined, { style: 'currency', currency: selected.list.currency.toUpperCase() })
  const formatted = (cents: number) => money?.format(cents / 10 ** (money.resolvedOptions().maximumFractionDigits ?? 2))
  const ready = !!(line && amount && cost && cutoff && usage && Number.isSafeInteger(Number(amount)) && Number(amount) >= 0
    && Number.isSafeInteger(Number(cost)) && Number(cost) >= 0)
  const maxFee = Math.max(100, (line?.price.amount ?? 0) * 2, Number(amount) || 0)

  useEffect(() => {
    if (contracts.data?.contracts.length === 1) setCurrent(contracts.data.contracts[0].id)
  }, [contracts.data])

  async function readUsage(file: File | undefined) {
    setAttempt(0)
    setUsage(null)
    setResult(null)
    setError(null)
    if (!file) return
    try {
      if (file.size > 1024 * 1024) throw new Error('Choose a usage file under 1 MB.')
      const rows: unknown = JSON.parse(await file.text())
      if (!Array.isArray(rows)) throw new Error('Use a JSON array of usage records.')
      setUsage(rows)
    } catch (error) {
      setError(error instanceof SyntaxError ? 'The usage file is not valid JSON.' : (error as Error).message)
    }
  }

  function estimate(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (ready) setAttempt((value) => value + 1)
  }

  useEffect(() => {
    setBusy(false)
    if (!attempt || !ready || !selected || !line) return
    const request = new AbortController()
    setError(null)
    setResult(null)
    setBusy(true)
    const timer = window.setTimeout(() => {
      const proposed = {
        ...selected,
        list: { ...selected.list, charges: selected.list.charges.map((item) => item.id === line.id
          ? { ...item, price: { ...item.price, amount: Number(amount) } } : item) },
      }
      void api<Result>('/v1/whatif', {
        method: 'POST', signal: request.signal,
        body: { current: selected.id, proposed, cost_cents: Number(cost), period: { to: cutoff, usage } },
      }).then((estimate) => {
        if (!request.signal.aborted) setResult(estimate)
      }).catch((error: Error) => {
        if (!request.signal.aborted) setError(error.message)
      }).finally(() => {
        if (!request.signal.aborted) setBusy(false)
      })
    }, 320)
    return () => {
      window.clearTimeout(timer)
      request.abort()
    }
  }, [attempt, ready, selected, line, amount, cost, cutoff, usage])

  return <div className="page enter job-page">
    <JobHeader title="What if" description="Compare a proposed flat fee with the approved contract using the same usage and AI cost." />
    {!state?.connected ? <ConnectFirst /> : <>
      <ReadState error={contracts.error} loading={contracts.loading && !contracts.data} retry={contracts.reload} />
      {contracts.data && !list.length && <Empty title="Add an approved contract first" action={<JobLink to="/setup/business-map" primary>Review business map</JobLink>}>
        Contract estimates start with the price book saved in your business map.
      </Empty>}
      {!!list.length && <form className="card pad job-section" onSubmit={estimate} onChange={() => setResult(null)}>
        <h2>Estimate a fee change</h2>
        <fieldset className="job-fields">
          <label className="job-search"><span>Approved contract</span><select value={current} required onChange={(event) => {
            setAttempt(0); setCurrent(event.target.value); setCharge(''); setAmount('')
          }}>
            <option value="">Select a contract</option>
            {list.map((item) => <option key={item.id} value={item.id}>{item.customer} · {item.id}</option>)}
          </select></label>
          {selected && !editable.length && <p className="note-bar">This contract has no flat fee to adjust. Use the API to compare other price shapes.</p>}
          {!!editable.length && <label className="job-search"><span>Fee to change</span><select value={charge} required onChange={(event) => {
            setAttempt(0)
            setCharge(event.target.value)
            setAmount(String(editable.find((item) => item.id === event.target.value)?.price.amount ?? ''))
          }}>
            <option value="">Select a fee</option>
            {editable.map((item) => <option key={item.id} value={item.id}>{item.label}</option>)}
          </select></label>}
          {line && <div className="job-fee">
            <label className="job-search"><span>New fee in {selected?.list.currency.toUpperCase()} minor units</span><input type="number" min="0" step="1" required value={amount} onChange={(event) => setAmount(event.target.value)} /></label>
            <input aria-label="Adjust fee" aria-valuetext={formatted(Number(amount))} type="range" min="0" max={maxFee} step="1" value={amount || 0} onChange={(event) => setAmount(event.target.value)} />
            <p className="sub">{attempt ? 'The server refreshes your estimate after each adjustment.' : 'Run the first estimate to see the result as you adjust the fee.'}</p>
          </div>}
          <label className="job-search"><span>AI cost in the same minor units</span><input type="number" min="0" step="1" required value={cost} onChange={(event) => setCost(event.target.value)} /></label>
          <label className="job-search"><span>Invoice cutoff</span><input type="date" required value={cutoff} onChange={(event) => setCutoff(event.target.value)} /></label>
          <label className="job-search"><span>Usage history (JSON)</span><input type="file" accept=".json,application/json" required onChange={(event) => void readUsage(event.target.files?.[0])} /></label>
        </fieldset>
        <button className="btn primary job-action" disabled={!ready || busy}>{busy ? <><Spin /> Estimating</> : 'Estimate change'}</button>
      </form>}
      {error && <ErrorBox error={error} />}
      {result && <section className="card pad job-section" aria-live="polite">
        <h2>Estimated difference {formatted(result.change_cents)}</h2>
        <p className="sub">Engine estimate · {result.priced_by_words}</p>
        <dl className="job-estimate">
          <div><dt>Current billed amount</dt><dd>{formatted(result.current.revenue_cents)}</dd><dd>{result.current.revenue_cents > 0 ? pct(result.current.margin_pct) + ' margin' : 'Margin unavailable'}</dd></div>
          <div><dt>Proposed billed amount</dt><dd>{formatted(result.proposed.revenue_cents)}</dd><dd>{result.proposed.revenue_cents > 0 ? pct(result.proposed.margin_pct) + ' margin' : 'Margin unavailable'}</dd></div>
        </dl>
        <p className="sub">{result.proposed_stripe_native
          ? 'Use the saved pricing drafts to run a Stripe replay. This estimate does not save a draft.'
          : 'This price shape needs pricelab pricing and cannot be switched in Stripe.'}</p>
        <JobLink to="/decide/replay" primary>Open replay</JobLink>
      </section>}
    </>}
  </div>
}
