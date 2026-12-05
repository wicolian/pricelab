import { useEffect, useRef, type ReactNode } from 'react'
import { ArrowRight } from 'lucide-react'
import { useApp } from '../App'
import { ApiError } from '../api'
import { Empty, ErrorBox, Skeleton } from '../ui'

export function JobLink({ to, children, primary = false }: { to: string; children: ReactNode; primary?: boolean }) {
  const { go } = useApp()
  return <a className={primary ? 'btn primary job-action' : 'link job-link'} href={to} onClick={(event) => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    go(to)
  }}>{children}{primary && <ArrowRight size={16} aria-hidden />}</a>
}

export function JobTabs({ label, path, tabs }: { label: string; path: string; tabs: [string, string][] }) {
  const { go } = useApp()
  const bar = useRef<HTMLElement>(null)
  useEffect(() => {
    const nav = bar.current
    const active = nav?.querySelector('[aria-current]')
    if (!nav || !active) return
    let current = true
    void document.fonts.ready.then(() => {
      if (!current) return
      const { left, right } = active.getBoundingClientRect()
      const bounds = nav.getBoundingClientRect()
      if (left < bounds.left) nav.scrollLeft += Math.floor(left - bounds.left - 8)
      if (right > bounds.right) nav.scrollLeft += Math.ceil(right - bounds.right + 8)
    })
    return () => { current = false }
  }, [path])
  return (
    <nav className="job-tabs" aria-label={label} ref={bar}>
      {tabs.map(([to, title]) => (
        <a key={to} aria-current={path === to ? 'page' : undefined} href={to} onClick={(event) => {
          if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
          event.preventDefault()
          go(to)
        }}>{title}</a>
      ))}
    </nav>
  )
}

export function JobHeader({ title, description, action }: { title: string; description: string; action?: ReactNode }) {
  return <header className="job-header">
    <div><h1>{title}</h1><p>{description}</p></div>
    {action}
  </header>
}

export function ReadState({ error, loading, retry }: { error: string | null; loading: boolean; retry: () => void }) {
  if (error) return <ErrorBox error={error} retry={retry} />
  return loading ? <Skeleton rows={4} /> : null
}

export function ConnectFirst() {
  return <Empty title="Connect Stripe first" action={<JobLink to="/setup/stripe" primary>Connect Stripe</JobLink>}>
    Add a Stripe sandbox so pricelab can read your customers, prices and invoices.
  </Empty>
}

export function unavailable(error: unknown, statuses = [409, 428]): boolean {
  return error instanceof ApiError && statuses.includes(error.status)
}

export const shortDate = (timestamp: number) => new Date(timestamp * 1000).toLocaleDateString(undefined, { dateStyle: 'medium' })
