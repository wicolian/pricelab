import type { InvLine } from './api'

const ZERO = new Set(['jpy', 'krw', 'vnd'])
export const money = (cents: number, cur = 'usd') =>
  new Intl.NumberFormat('en-US', {
    style: 'currency',
    currency: cur.toUpperCase(),
    minimumFractionDigits: ZERO.has(cur) || cents % 100 === 0 ? 0 : 2,
    maximumFractionDigits: ZERO.has(cur) ? 0 : 2,
  }).format(ZERO.has(cur) ? cents : cents / 100)

export const longDay = (t: number) => (t ? new Date(t * 1000).toLocaleDateString('en-US', { month: 'long', day: 'numeric' }) : '')
const short = (t: number) => new Date(t * 1000).toLocaleDateString('en-US', { month: 'short', day: 'numeric' })
export const span = (l: InvLine) => (l.period_start && l.period_end > l.period_start ? `${short(l.period_start)} to ${short(l.period_end)}` : '')

export const KIND: Record<string, string> = { plan: 'Plan', usage: 'Usage', proration: 'Plan change', credit: 'Credit', other: 'One-off' }

/** the totals block under the lines, the same on both pages */
export function Totals({ subtotal, discount, tax, total, currency }: { subtotal: number; discount: number; tax: number; total: number; currency: string }) {
  return (
    <dl className="inv-totals">
      {(discount > 0 || tax > 0) && (
        <>
          <dt>Subtotal</dt>
          <dd>{money(subtotal, currency)}</dd>
        </>
      )}
      {discount > 0 && (
        <>
          <dt>Discount</dt>
          <dd>-{money(discount, currency)}</dd>
        </>
      )}
      {tax > 0 && (
        <>
          <dt>Tax</dt>
          <dd>{money(tax, currency)}</dd>
        </>
      )}
      <dt className="total">Total</dt>
      <dd className="total">{money(total, currency)}</dd>
    </dl>
  )
}
