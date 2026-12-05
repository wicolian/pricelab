import { Check, ChevronRight } from 'lucide-react'
import { api } from '../api'
import { useApp } from '../App'
import { Empty, useLoad } from '../ui'
import Bill from '../pages/Bill'
import Crash from '../pages/Crash'
import Finance from '../pages/Finance'
import Invoices from '../pages/Invoices'
import Models from '../pages/Models'
import Replay from '../pages/Replay'
import Sources from '../pages/Sources'
import Switch from '../pages/Switch'
import Workspace from '../pages/Workspace'
import { flagOn, type FlagsResponse } from './flags'
import Keys from './Keys'
import Ontology from './Ontology'
import { ConnectFirst, JobHeader, JobLink, JobTabs, ReadState, unavailable } from './Parts'
import WhatIf from './WhatIf'

type WorkflowProps = { path: string; flags: FlagsResponse | null }

export function Setup({ path, flags, openMcp }: WorkflowProps & { openMcp: () => void }) {
  const ontology = flagOn(flags, 'ontology_approve')
  const sdk = flagOn(flags, 'ledger_check') || flagOn(flags, 'harness_enforce')
  const tabs: [string, string][] = [['/setup', 'Setup'], ['/setup/stripe', 'Stripe'], ['/setup/cost', 'AI cost']]
  if (ontology) tabs.push(['/setup/business-map', 'Business map'])
  if (sdk) tabs.push(['/setup/keys', 'API keys'])
  if (path === '/setup/billing') tabs.push(['/setup/billing', 'Billing'])
  const selected = tabs.some(([to]) => to === path) ? path : '/setup'

  return <>
    <JobTabs label="Connect" path={selected} tabs={tabs} />
    {selected === '/setup/stripe' ? <Workspace />
      : selected === '/setup/cost' ? <Sources />
      : selected === '/setup/business-map' ? <Ontology />
      : selected === '/setup/keys' ? <Keys />
      : selected === '/setup/billing' ? <Bill />
      : <Checklist ontology={ontology} sdk={sdk} openMcp={openMcp} />}
  </>
}

function Checklist({ ontology, sdk, openMcp }: { ontology: boolean; sdk: boolean; openMcp: () => void }) {
  const { state } = useApp()
  const progress = useLoad(async () => {
    if (!state?.connected) return null
    try { return await api<{ steps: { id: string; done: boolean; detail: string }[] }>('/v1/onboarding') } catch (error) {
      if (unavailable(error, [401])) return null
      throw error
    }
  }, [state?.connected, state?.synced_at, state?.has_sources])
  const map = useLoad(async () => {
    if (!state?.connected || !ontology) return null
    return api<{ status: string }>('/v1/ontology')
  }, [state?.connected, ontology])
  const stripe = progress.data?.steps.find((step) => step.id === 'stripe')
  const cost = progress.data?.steps.find((step) => step.id === 'cost')
  const steps = [
    { name: 'Read Stripe', description: stripe?.done ? stripe.detail : 'Connect a sandbox and read your products and invoices.', done: stripe?.done ?? !!state?.synced_at, to: '/setup/stripe' },
    { name: 'Add AI cost', description: cost?.done ? cost.detail : 'Read a cost source or set a cost per unit.', done: cost?.done ?? false, to: '/setup/cost' },
  ]
  if (ontology) steps.push({ name: 'Review your business map', description: 'Check plans, units and the margin target before approving.', done: map.data?.status === 'approved', to: '/setup/business-map' })
  const next = steps.find((step) => !step.done)
  return <div className="page enter job-page">
    <JobHeader title="Set up pricelab" description="Bring in the Stripe billing and AI costs needed to check your margin."
      action={<JobLink primary to={next?.to ?? '/'}>{next?.name ?? 'See margin'}</JobLink>} />
    <ReadState error={progress.error} loading={progress.loading && !!state?.connected} retry={progress.reload} />
    {map.error && <ReadState error={map.error} loading={false} retry={map.reload} />}
    <section className="card pad job-section">
      <h2>Workspace setup</h2>
      <ul className="job-list">{steps.map((step) => <li key={step.to} className="job-row">
        <div><strong>{step.name}</strong><p className="sub">{step.description}</p></div>
        <JobLink to={step.to}>{step.done ? <span className="job-received gain-t"><Check size={16} aria-hidden /> Ready</span> : <span className="job-received">Open <ChevronRight size={16} aria-hidden /></span>}</JobLink>
      </li>)}
      {sdk && <li className="job-row"><div><strong>Connect your app</strong><p className="sub">Issue an SDK key and send a test record.</p></div><JobLink to="/setup/keys">Set up SDK</JobLink></li>}
      </ul>
    </section>
    <div className="job-controls" aria-label="Workspace tools">
      <button className="link job-link" onClick={openMcp}>Add to Claude or ChatGPT</button>
      <JobLink to="/setup/billing">Manage billing</JobLink>
    </div>
  </div>
}

export function Decide({ path, flags }: WorkflowProps) {
  const tabs: [string, string][] = [['/decide', 'Drafts']]
  if (flagOn(flags, 'what_if')) tabs.push(['/decide/what-if', 'What if'])
  tabs.push(['/decide/replay', 'Replay'], ['/decide/context', 'Context'])
  const selected = tabs.some(([to]) => to === path) ? path : '/decide'
  return <>
    <JobTabs label="Decide" path={selected} tabs={tabs} />
    {selected === '/decide/replay' ? <Replay />
      : selected === '/decide/context' ? <Finance />
      : selected === '/decide/what-if' ? <WhatIf />
      : <Models />}
  </>
}

export function Act({ path, flags }: WorkflowProps) {
  const tabs: [string, string][] = [['/act', 'Switch']]
  if (flagOn(flags, 'harness_enforce')) tabs.push(['/act/rules', 'Rules'])
  tabs.push(['/act/invoices', 'Invoices'])
  const selected = path === '/act/crash' ? '/act' : tabs.some(([to]) => to === path) ? path : '/act'
  return <>
    <JobTabs label="Act" path={selected} tabs={tabs} />
    {selected === '/act/invoices' ? <Invoices />
      : selected === '/act/rules' ? <Rules />
      : path === '/act/crash' ? <Crash />
      : <><Switch />{flagOn(flags, 'harness_enforce') && <div className="page job-switch-next">
        <JobLink to="/act/rules">Review the harness rule</JobLink>
        <JobLink to="/act/crash">Open the sandbox crash test</JobLink>
      </div>}</>}
  </>
}

function Rules() {
  const { state } = useApp()
  const rule = useLoad(() => api<{ action: 'allow' | 'cap' | 'downgrade'; cheaper_model: string | null; source_models: string[] }>('/api/harness/rule'))
  const data = rule.data
  return <div className="page enter job-page">
    <JobHeader title="Harness rules" description="See how the harness responds when a customer's AI cost exceeds what Stripe billed." />
    {!state?.connected ? <ConnectFirst /> : <>
      <ReadState error={rule.error} loading={rule.loading} retry={rule.reload} />
      {data && <section className="card pad job-section">
        <div className="job-row"><h2>Workspace rule</h2><span className="tag">{data.action === 'allow' ? 'Log only' : 'Enforced'}</span></div>
        <p>{data.action === 'allow' ? 'Calls go ahead. The harness reports when a customer loses money.'
          : data.action === 'cap' ? 'The harness can block calls for customers losing money.'
          : 'The harness can substitute ' + data.cheaper_model + ' on eligible calls.'}</p>
        {!!data.source_models.length && <p className="sub">Eligible models · {data.source_models.join(', ')}</p>}
        <JobLink to="/setup/keys" primary>Connect your SDK</JobLink>
      </section>}
      {!rule.loading && !rule.error && !data && <Empty title="No rule configured">Connect the SDK to check decisions from your app.</Empty>}
    </>}
  </div>
}
