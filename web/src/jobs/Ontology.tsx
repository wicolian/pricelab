import { useState } from 'react'
import { api } from '../api'
import { useApp } from '../App'
import { Empty, ErrorBox, pct, Spin, useLoad } from '../ui'
import { ConnectFirst, JobHeader, JobLink, ReadState, shortDate, unavailable } from './Parts'

type Document = {
  version: number
  drafted_at: number
  approved_at: number | null
  customer: { meaning: string }
  task: { meaning: string }
  plans: { id: string; name: string; customers: number; price_ids: string[] }[]
  features: { event: string; name: string; unit: string; meter_id: string | null }[]
  margin_target: { default_pct: number }
  cost_basis: { include: string[] }
  pricing?: { contracts: { id: string }[] }
}
type OntologyOut = { id: string; status: 'draft' | 'approved' | 'preview'; draft_pending: boolean; ontology: Document }
type Audit = { intact: boolean; entries: { id: string; action: string; at: number; actor: { role: string } }[] }

export default function Ontology() {
  const { state, toast, refresh } = useApp()
  const current = useLoad(() => api<OntologyOut>('/v1/ontology'), [state?.synced_at])
  const mayApprove = useLoad(async () => {
    if (state?.demo || !state?.connected) return false
    try { await api('/api/members'); return true } catch (error) {
      if (unavailable(error, [401, 403])) return false
      throw error
    }
  }, [state?.connected, state?.demo])
  const [draft, setDraft] = useState<OntologyOut | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [confirm, setConfirm] = useState(false)
  const [confirmRebuild, setConfirmRebuild] = useState(false)
  const baseline = current.data?.status === 'approved' ? current.data.ontology : null
  const shown = draft ?? current.data

  async function draftFromStripe() {
    if (busy) return
    setError(null)
    setBusy(true)
    try {
      setDraft(await api<OntologyOut>('/v1/ontology/drafts', { method: 'POST' }))
      setConfirmRebuild(false)
    } catch (error) {
      setError((error as Error).message)
    } finally {
      setBusy(false)
    }
  }

  async function approve() {
    if (!shown || shown.status !== 'draft' || !mayApprove.data || busy) return
    setError(null)
    setBusy(true)
    try {
      const saved = await api<OntologyOut>('/v1/ontology/drafts/' + encodeURIComponent(shown.id) + '/approve', { method: 'POST' })
      current.setData(saved)
      setDraft(null)
      setConfirm(false)
      refresh()
      toast('Business map approved')
    } catch (error) {
      setError((error as Error).message)
      setConfirm(false)
    } finally {
      setBusy(false)
    }
  }

  return <div className="page enter job-page">
    <JobHeader title="Business map" description="Review the plans, meters and margin target that pricing drafts will use."
      action={shown && !!state?.synced_at && !state.demo && (shown.status === 'draft'
        ? mayApprove.data && !confirm && <button className="btn primary job-action" disabled={busy} onClick={() => setConfirm(true)}>Review approval</button>
        : !current.data?.draft_pending && <button className="btn primary job-action" disabled={busy} onClick={draftFromStripe}>
          {busy ? <Spin /> : 'Draft from Stripe'}
        </button>)} />
    {!state?.connected ? <ConnectFirst /> : <>
      <ReadState error={current.error} loading={current.loading && !shown} retry={current.reload} />
      {mayApprove.error && <ErrorBox error={mayApprove.error} retry={mayApprove.reload} />}
      {error && <ErrorBox error={error} />}
      {state.synced_at ? shown && <>
        <Review doc={shown.ontology} baseline={shown.status === 'approved' ? null : baseline} status={shown.status} />
        {current.data?.draft_pending && !draft && !state.demo && <section className="card pad job-section">
          <h2>A draft is awaiting review</h2>
          <p>{confirmRebuild ? 'This replaces the pending draft with the latest Stripe snapshot. The approved version stays in use.'
            : 'Rebuild the pending draft from the last Stripe read to review its changes here.'}</p>
          <div className="job-controls">
            <button className="btn primary" disabled={busy} onClick={() => confirmRebuild ? void draftFromStripe() : setConfirmRebuild(true)}>
              {busy ? <Spin /> : confirmRebuild ? 'Replace draft' : 'Rebuild draft'}
            </button>
            {confirmRebuild && <button className="btn" disabled={busy} onClick={() => setConfirmRebuild(false)}>Cancel</button>}
          </div>
        </section>}
        {shown.status === 'draft' && !mayApprove.loading && !mayApprove.data && <p className="note-bar">A workspace owner or admin can approve this draft.</p>}
        {confirm && <section className="card pad job-section" aria-label="Confirm business map approval">
          <h2>Approve this business map?</h2>
          <p>Future pricing drafts and guard decisions will use these definitions. Stripe prices stay as they are.</p>
          <div className="job-controls"><button className="btn primary" disabled={busy} onClick={approve}>{busy ? <Spin /> : 'Approve business map'}</button>
            <button className="btn" disabled={busy} onClick={() => setConfirm(false)}>Cancel</button></div>
        </section>}
        {!state.demo && <VersionHistory key={current.data?.id} current={baseline} />}
        {(shown.status === 'approved' || state.demo) && <JobLink to="/" primary>See margin</JobLink>}
      </> : <Empty title="Read Stripe to draft your business map" action={<JobLink to="/setup/stripe" primary>Set up Stripe</JobLink>}>
        Your plans and meters will appear here after the first margin check.
      </Empty>}
    </>}
  </div>
}

function reviewRows(doc: Document) {
  return [
    { id: 'customer', label: 'Customer', value: doc.customer.meaning },
    { id: 'task', label: 'Task', value: doc.task.meaning },
    { id: 'target', label: 'Target margin', value: pct(doc.margin_target.default_pct) },
    { id: 'basis', label: 'Cost basis', value: doc.cost_basis.include.join(', ') },
    ...doc.plans.map((plan) => ({ id: 'plan:' + plan.id, label: 'Plan · ' + plan.name, value: [plan.customers + ' customers', ...plan.price_ids.toSorted()].join(' · ') })),
    ...doc.features.map((feature) => ({ id: 'meter:' + feature.event, label: 'Unit · ' + feature.name, value: feature.unit + ' · ' + (feature.meter_id ?? 'Cost records') })),
  ]
}

function Review({ doc, baseline, status }: { doc: Document; baseline: Document | null; status: OntologyOut['status'] }) {
  const next = reviewRows(doc)
  const previous = baseline ? reviewRows(baseline) : []
  const byId = new Map(previous.map((row) => [row.id, row]))
  const ids = new Set(next.map((row) => row.id))

  return <section className="card pad job-section">
    <div className="job-row"><h2>{status === 'approved' ? 'Version ' + doc.version : 'Stripe draft'}</h2>
      <span className="tag">{status === 'approved' ? 'Approved' : status === 'draft' ? 'Awaiting approval' : 'Preview'}</span></div>
    <ul className="job-list">{next.map(({ id, label, value }) => {
      const old = byId.get(id)
      const changed = old && (old.label !== label || old.value !== value)
      return <li key={id} className="job-row">
        <div><strong>{label}</strong>{changed && <p className="sub">Current · {old.label} · {old.value}</p>}<p>{value}</p></div>
        {status !== 'approved' && <span className="tag">{!old ? 'New' : changed ? 'Updated' : 'Same'}</span>}
      </li>
    })}
    {previous.filter((row) => !ids.has(row.id)).map((row) =>
      <li key={row.id} className="job-row"><div><strong>{row.label}</strong><p>{row.value}</p></div><span className="tag">Removed</span></li>)}</ul>
  </section>
}

function VersionHistory({ current }: { current: Document | null }) {
  const log = useLoad(async () => {
    try { return await api<Audit>('/api/audit') } catch (error) {
      if (unavailable(error, [401, 403])) return null
      throw error
    }
  })
  const entries = log.data?.entries.filter((row) => row.action === 'ontology.approved') ?? []
  return <section className="card pad job-section">
    <h2>Approval history</h2>
    <ReadState error={log.error} loading={log.loading} retry={log.reload} />
    {current?.approved_at && <p className="sub">Current version {current.version}, approved {shortDate(current.approved_at)}.</p>}
    {log.data && !log.data.intact && <p className="note-bar">The audit log could not be verified.</p>}
    {entries.length > 0 && <ol className="job-list">{entries.map((row) =>
      <li key={row.id} className="job-row"><span>Approved by a workspace {row.actor.role}</span><time dateTime={new Date(row.at * 1000).toISOString()}>{shortDate(row.at)}</time></li>)}</ol>}
    {!log.loading && !log.error && !entries.length && <p className="sub">{log.data ? 'Future approvals will appear here.' : 'Ask a workspace owner for approval history.'}</p>}
  </section>
}
