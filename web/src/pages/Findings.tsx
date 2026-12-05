import { useEffect, useRef, useState } from 'react'
import { Activity, ArrowDownRight, ArrowUpRight, Check, ChevronRight, Circle, Clock3, FileText, Plug, X } from 'lucide-react'
import { api, ApiError } from '../api'
import { useApp } from '../App'
import { ErrorBox, Skeleton, Spin, usd, useLoad } from '../ui'
import './findings.css'

type Finding = {
  id: string
  title: string
  description: string
  customer_name: string
  period: string
  monthly_cents: number
  kind: 'leak' | 'margin' | 'upside' | 'forecast'
  confidence: 'low' | 'med' | 'high'
  forecast_range: { low_monthly_cents: number; high_monthly_cents: number } | null
  status: 'open' | 'approved' | 'dismissed' | 'resolved'
  next_step: string | null
  switch_proposal_id: string | null
  evidence: {
    kind: 'contract_clause' | 'invoice_line' | 'usage_line' | 'cost_line' | 'quote'
    source: string
    id: string
    label: string
    amount_cents: number | null
  }[]
  action: {
    proposed_change: string
    version: string
    invoice_preview: { period: string; billed_cents: number; proposed_cents: number }
  } | null
}

type FindingsPage = {
  data: Finding[]
  next_cursor: string | null
  can_approve: boolean
  can_dismiss: boolean
  can_sync: boolean
  money_found: {
    monthly_cents: number | null
    open_findings: number
    period: string | null
    as_of: string | null
    complete: boolean
    not_checked: { name: string; reason: string }[]
  }
  connections: Record<'billing' | 'cost' | 'contracts' | 'usage_sdk', boolean>
}

type Approval = {
  finding: Finding
  proposal: { id: string; expires_at: string | null; confirmation_id?: string; next: string }
}

const kinds = {
  leak: { label: 'Billing gap', icon: ArrowDownRight },
  margin: { label: 'Margin', icon: Activity },
  upside: { label: 'Cost saving', icon: ArrowUpRight },
  forecast: { label: 'Forecast', icon: Clock3 },
}

const confidence = { low: 'Low confidence', med: 'Estimated', high: 'High confidence' }
const statuses = { open: 'Open', approved: 'Approved', dismissed: 'Dismissed', resolved: 'Resolved' }
const evidenceKinds = { contract_clause: 'Contract', invoice_line: 'Billing', usage_line: 'Usage', cost_line: 'Cost', quote: 'Quote' }
const date = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' })
const time = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: 'numeric', timeZoneName: 'short' })
const amount = (cents: number) => usd(cents, 2)
const docsBase = 'https://github.com/wicolian/pricelab/blob/7b2c161be43c442e202a4f34afb6241ca7751394/docs/site/pages'
const setup = [
  { source: 'billing', title: 'Billing', hint: 'Customers and invoices', href: '/workspace' },
  { source: 'cost', title: 'AI cost', hint: 'Provider or reported cost', href: '/sources' },
  { source: 'contracts', title: 'Contracts', hint: 'Approved pricing terms', href: docsBase + '/ontology.md' },
  { source: 'usage_sdk', title: 'Usage SDK', hint: 'Usage from your app', href: docsBase + '/audr.md' },
] as const

function ConnectChecklist({ connections }: { connections?: FindingsPage['connections'] }) {
  return (
    <aside className="find-connect" aria-labelledby="find-connect-heading">
      <header><Plug size={17} aria-hidden="true" /><h2 id="find-connect-heading">Connect</h2></header>
      <ul>
        {setup.map(item => {
          const connected = connections?.[item.source]
          return (
            <li key={item.source}>
              <a href={item.href}>
                <span className={connected ? 'find-connect-check done' : 'find-connect-check'}>
                  {connected ? <Check size={15} aria-hidden="true" /> : <Circle size={12} aria-hidden="true" />}
                  {connected != null && <span className="find-sr-only">{connected ? 'Ready' : 'Needs setup'}</span>}
                </span>
                <span><strong>{item.title}</strong><small>{item.hint}</small></span>
                <ChevronRight size={15} aria-hidden="true" />
              </a>
            </li>
          )
        })}
      </ul>
    </aside>
  )
}

function FindingRow({ finding, open }: { finding: Finding; open: () => void }) {
  const { icon: Icon, label } = kinds[finding.kind]
  return (
    <li>
      <button className="find-row" type="button" onClick={open} aria-haspopup="dialog">
        <span className="find-kind" data-kind={finding.kind}><Icon size={18} strokeWidth={1.7} aria-hidden="true" /></span>
        <span className="find-row-name">
          <strong>{finding.customer_name}</strong>
          <span>{label} <span aria-hidden="true">/</span> {finding.title}</span>
        </span>
        <span className="find-row-value">
          <strong className="find-num">{amount(finding.monthly_cents)}</strong>
          <span>{finding.status === 'open' ? confidence[finding.confidence] : statuses[finding.status]}</span>
        </span>
        <ChevronRight className="find-row-chevron" size={17} aria-hidden="true" />
      </button>
    </li>
  )
}

function FindingPanel({ id, canApprove, canDismiss, close, reviewed }: {
  id: string; canApprove: boolean; canDismiss: boolean; close: () => void; reviewed: () => void
}) {
  const { go, toast } = useApp()
  const dialog = useRef<HTMLDialogElement>(null)
  const closeButton = useRef<HTMLButtonElement>(null)
  const mounted = useRef(false)
  const url = '/v1/findings/' + encodeURIComponent(id)
  const { data, error, loading, reload, setData } = useLoad(() => api<Finding>(url), [id])
  const [working, setWorking] = useState<'approve' | 'dismiss' | null>(null)
  const [writeError, setWriteError] = useState<string | null>(null)
  const [receipt, setReceipt] = useState<Approval['proposal'] | null>(null)
  const approvalKey = useRef<{ version: string; key: string } | null>(null)

  useEffect(() => {
    mounted.current = true
    const panel = dialog.current
    const trigger = document.activeElement
    panel?.showModal()
    closeButton.current?.focus()
    return () => {
      mounted.current = false
      panel?.close()
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus()
    }
  }, [])

  const review = async (intent: 'approve' | 'dismiss') => {
    if (!data || working) return
    setWorking(intent)
    setWriteError(null)
    try {
      if (intent === 'approve' && data.action) {
        const version = data.action.version
        if (approvalKey.current?.version !== version) {
          approvalKey.current = { version, key: crypto.randomUUID() }
        }
        const result = await api<Approval>(url + '/approve', {
          method: 'POST', body: { version }, headers: { 'Idempotency-Key': approvalKey.current.key },
        })
        if (mounted.current) {
          setData(result.finding)
          setReceipt(result.proposal)
        }
      } else if (intent === 'dismiss') {
        const result = await api<Finding>(url + '/dismiss', { method: 'POST' })
        if (mounted.current) {
          setData(result)
          toast('Finding dismissed')
        }
      }
      reviewed()
    } catch (err) {
      if (mounted.current) {
        setWriteError((err as Error).message)
        if (err instanceof ApiError && err.status === 409) {
          reload()
          reviewed()
        }
      }
    } finally {
      if (mounted.current) setWorking(null)
    }
  }

  const preview = data?.action?.invoice_preview
  const open = data?.status === 'open'
  const closePanel = () => { if (working !== 'approve') close() }
  return (
    <dialog
      ref={dialog}
      className="find-panel"
      aria-labelledby="find-panel-title"
      onCancel={event => { event.preventDefault(); closePanel() }}
      onClick={event => { if (event.target === event.currentTarget) closePanel() }}
    >
      <div className="find-panel-content">
        <header className="find-panel-header">
          <div>
            <p>{data?.customer_name ?? 'Finding details'}</p>
            <h2 id="find-panel-title">{data?.title ?? 'Finding'}</h2>
          </div>
          <button ref={closeButton} type="button" onClick={closePanel} disabled={working === 'approve'} className="btn plain find-close" aria-label="Close finding"><X size={20} /></button>
        </header>
        <div className="find-panel-body">
          {loading && !data && <p role="status"><Spin /> Loading evidence…</p>}
          {error && <ErrorBox error={error} retry={reload} />}
          {data && (
            <>
              <div className="find-panel-impact">
                <strong className="find-num">{amount(data.monthly_cents)}</strong>
                <span> per month</span>
                <small>{data.period} / {confidence[data.confidence]} / {statuses[data.status]}</small>
              </div>
              <p>{data.description}</p>
              {data.forecast_range && (
                <p>Monthly range {amount(data.forecast_range.low_monthly_cents)} to {amount(data.forecast_range.high_monthly_cents)}</p>
              )}
              <section aria-labelledby="find-action">
                <h3 id="find-action">Proposed change</h3>
                {preview && data.action ? (
                  <>
                    <p>{data.action.proposed_change}</p>
                    <div className="find-preview">
                      <h4>Stripe invoice preview</h4>
                      <p>{preview.period}</p>
                      <dl>
                        <div><dt>Billed</dt><dd>{amount(preview.billed_cents)}</dd></div>
                        <div><dt>On the draft</dt><dd>{amount(preview.proposed_cents)}</dd></div>
                      </dl>
                    </div>
                  </>
                ) : <p>{data.next_step ?? 'There is no proposed change for this finding.'}</p>}
                {receipt ? (
                  <div className="find-receipt" role="status">
                    <strong>Switch proposal created</strong>
                    <p>An owner or admin must confirm separately. {receipt.expires_at && `The confirmation expires at ${time.format(new Date(receipt.expires_at))}.`}</p>
                    {receipt.confirmation_id && <code>{receipt.next.replace('<id>', receipt.confirmation_id)}</code>}
                  </div>
                ) : data.switch_proposal_id ? (
                  <p>Switch proposal <code>{data.switch_proposal_id}</code></p>
                ) : null}
                {open && preview && (
                  <p className="find-muted">{canApprove
                    ? 'Approval creates a switch proposal. An owner or admin confirms it separately in pricelab.'
                    : 'Approval needs switch proposals enabled and an authorized finance, admin or owner account.'}</p>
                )}
              </section>
              <section aria-labelledby="find-evidence">
                <h3 id="find-evidence">Evidence</h3>
                {data.evidence.length > 0 ? (
                  <ul className="find-evidence">
                    {data.evidence.map((item, index) => (
                      <li key={item.source + item.id + index}>
                        <FileText size={17} aria-hidden="true" />
                        <span><strong>{item.label}</strong><small>{evidenceKinds[item.kind]} / {item.source}</small></span>
                        {item.amount_cents != null && <strong className="find-num">{amount(item.amount_cents)}</strong>}
                        <details><summary>Source reference</summary><code>{item.id}</code></details>
                      </li>
                    ))}
                  </ul>
                ) : <p>There are no source records to show for this finding.</p>}
              </section>
            </>
          )}
          {writeError && <ErrorBox error={writeError} />}
        </div>
        {open && data && (canDismiss || (canApprove && preview)) && (
          <footer className="find-panel-footer">
            {canDismiss && <button type="button" className="btn plain" disabled={!!working} onClick={() => void review('dismiss')}>
              {working === 'dismiss' ? 'Dismissing…' : 'Dismiss'}
            </button>}
            {canApprove && (preview ? (
              <button type="button" className="btn primary" disabled={!!working || loading || !!error} onClick={() => void review('approve')}>
                {working === 'approve' ? 'Creating proposal…' : 'Approve'}
              </button>
            ) : data.kind === 'margin' && data.monthly_cents > 0 ? (
              <button type="button" className="btn" onClick={() => go('/replay')} disabled={!!working}>Open replay</button>
            ) : null)}
          </footer>
        )}
      </div>
    </dialog>
  )
}

export default function Findings() {
  const { state, refresh } = useApp()
  const [cursors, setCursors] = useState<string[]>([])
  const cursor = cursors.at(-1)
  const [selected, setSelected] = useState<string | null>(null)
  const [syncing, setSyncing] = useState(false)
  const [syncError, setSyncError] = useState<string | null>(null)
  const query = cursor ? '?cursor=' + encodeURIComponent(cursor) : ''
  const { data, loading, error, reload } = useLoad(() => api<FindingsPage>('/v1/findings' + query), [cursor, state?.synced_at])
  const money = data?.money_found
  const monthlyCents = money?.monthly_cents
  const missing = monthlyCents == null

  const checkBilling = async () => {
    setSyncing(true)
    setSyncError(null)
    try {
      await api('/v1/sync', { method: 'POST' })
      refresh()
      if (cursor) setCursors([])
      else reload()
    } catch (err) {
      setSyncError((err as Error).message)
    } finally {
      setSyncing(false)
    }
  }

  return (
    <div className="page find-home">
      <header className="find-head">
        <div>
          <h1>Money found</h1>
          <div className="find-total" aria-busy={loading && !data}>
            {loading && !data ? <span className="find-total-loading" role="status">Reading findings…</span>
              : missing ? <span className="find-total-loading">{error ? 'Unavailable' : 'Waiting for data'}</span>
              : <><strong className="find-num">{amount(monthlyCents)}</strong><span>per month</span></>}
          </div>
          <p>{money?.period ? `Open findings based on ${money.period}` : 'From billing, usage and cost records'}</p>
        </div>
        {money?.as_of && <p className="find-as-of">
          <Clock3 size={15} aria-hidden="true" />
          {money.complete ? 'Billing synced' : 'Billing sync in progress'} {money.complete && date.format(new Date(money.as_of))}
        </p>}
      </header>
      <div className="find-grid">
        <section className="find-feed" aria-labelledby="find-feed-heading">
          <div className="find-feed-header">
            <div>
              <h2 id="find-feed-heading">Findings</h2>
              <p>{money ? `${money.open_findings.toLocaleString()} open / Highest monthly impact first` : 'Ranked by monthly impact'}</p>
            </div>
            {data && (data.can_sync ? (
              <button type="button" className={missing ? 'btn primary' : 'btn plain'} onClick={() => void checkBilling()} disabled={syncing}>
                {syncing ? 'Checking billing…' : 'Check billing'}
              </button>
            ) : <button type="button" className="btn plain" onClick={reload} disabled={loading}>{loading ? 'Refreshing…' : 'Refresh'}</button>)}
          </div>
          {error && <ErrorBox error={error} retry={reload} />}
          {syncError && <ErrorBox error={syncError} retry={() => void checkBilling()} />}
          {loading && !data && <Skeleton rows={5} />}
          {data && (
            <>
              {data.data.length > 0 ? (
                <ul className="find-rows" aria-busy={loading}>
                  {data.data.map(f => <FindingRow key={f.id} finding={f} open={() => setSelected(f.id)} />)}
                </ul>
              ) : (
                <div className="find-empty">
                  <h3>{cursor ? 'No more findings' : missing ? 'Connect data to find money' : 'No findings in the latest checks'}</h3>
                  <p>{cursor ? 'Go back to see the earlier findings.' : missing ? 'Use the checklist to bring in billing and AI cost.' : 'Check coverage below for sources that still need attention.'}</p>
                </div>
              )}
              {(cursor || data.next_cursor) && (
                <nav className="find-pages" aria-label="Finding pages">
                  <button type="button" className="btn" disabled={loading || !cursor} onClick={() => setCursors(c => c.slice(0, -1))}>Previous</button>
                  <button type="button" className="btn" disabled={loading || !data.next_cursor} onClick={() => { const next = data.next_cursor; if (next) setCursors(c => [...c, next]) }}>Next</button>
                </nav>
              )}
              {money && money.not_checked.length > 0 && (
                <details className="find-coverage">
                  <summary>{money.not_checked.length} {money.not_checked.length === 1 ? 'check needs' : 'checks need'} attention</summary>
                  <ul>{money.not_checked.map(check => <li key={check.name}><strong>{check.name}</strong><p>{check.reason}</p></li>)}</ul>
                </details>
              )}
            </>
          )}
        </section>
        <ConnectChecklist connections={data?.connections} />
      </div>
      {selected && data && (
        <FindingPanel key={selected} id={selected} canApprove={data.can_approve} canDismiss={data.can_dismiss} close={() => setSelected(null)} reviewed={reload} />
      )}
    </div>
  )
}
