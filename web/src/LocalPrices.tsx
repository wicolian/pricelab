// local prices: for one price of the recommended model, what a customer abroad pays if
// stripe converts it at checkout (adaptive pricing), next to the manual currency price
// pricelab suggests from the local price level. every number says where it came from.
import { Check, Copy, FileText, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import { createPortal } from 'react-dom'
import { api, ApiError } from './api'
import { ago, Empty, ErrorBox, Skeleton, usd, useLoad } from './ui'

type Item = { id: string; plan: string; label: string; usd_cents: number; per: string }
type Row = {
  country: string
  iso2: string
  currency: string
  zero_decimal: boolean
  price_level: number
  converted: number
  converted_low: number
  converted_high: number
  suggested: number
  change_pct: number
  at_floor: boolean
}
type Local = {
  model: string
  items: Item[]
  item: Item
  rows: Row[]
  rates_at: number
  rate_source: string
  dataset: { name: string; url: string; updated: string }
  floor: number
  fee: [number, number]
}

const money = (v: number, cur: string, exact = false) => {
  const big = v >= 1000
  return new Intl.NumberFormat('en-US', {
    style: 'currency',
    currency: cur.toUpperCase(),
    currencyDisplay: 'symbol',
    minimumFractionDigits: exact && !big ? 2 : 0,
    maximumFractionDigits: exact && !big ? 2 : 0,
  }).format(v)
}

/** stripe amounts are in the smallest unit, except zero-decimal currencies */
const unitAmount = (r: Row) => Math.round(r.zero_decimal ? r.suggested : r.suggested * 100)

function save(name: string, text: string, type: string) {
  const url = URL.createObjectURL(new Blob([text], { type }))
  const a = document.createElement('a')
  a.href = url
  a.download = name
  document.body.appendChild(a)
  a.click()
  a.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export default function LocalPricesSheet({ onClose, toast, onDraft }: { onClose: () => void; toast: (t: string) => void; onDraft: () => void }) {
  const [item, setItem] = useState<string | null>(null)
  const [copied, setCopied] = useState(false)
  const { data: d, error, loading, reload } = useLoad(
    () =>
      api<Local>('/api/local-prices' + (item ? `?item=${encodeURIComponent(item)}` : '')).catch((e: Error) => {
        if (e instanceof ApiError && e.status === 409) return { empty: e.message } as unknown as Local
        throw new Error(e instanceof TypeError ? 'pricelab did not answer. Check your connection, then try again.' : e.message)
      }),
    [item],
  )
  const empty = (d as unknown as { empty?: string } | null)?.empty

  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    window.addEventListener('keydown', k)
    return () => window.removeEventListener('keydown', k)
  }, [onClose])

  const ready = d && !empty && d.rows
  const options = ready ? Object.fromEntries(d.rows.map((r) => [r.currency, { unit_amount: unitAmount(r) }])) : {}
  const copy = () => {
    const text = JSON.stringify({ currency_options: options }, null, 2)
    navigator.clipboard?.writeText(text).then(
      () => {
        setCopied(true)
        setTimeout(() => setCopied(false), 1600)
      },
      () => toast('Copy did not work in this browser'),
    )
  }
  const csv = () => {
    if (!ready) return
    const q = (s: string | number) => `"${String(s).replace(/"/g, '""')}"`
    const head = 'country,currency,stripe_converts,stripe_converts_with_fee_low,stripe_converts_with_fee_high,pricelab_suggests,change_pct,price_level'
    const lines = d.rows.map((r) => [r.country, r.currency, r.converted.toFixed(2), r.converted_low.toFixed(2), r.converted_high.toFixed(2), r.suggested, r.change_pct, r.price_level].map(q).join(','))
    save(`local-prices-${d.item.plan.toLowerCase().replace(/[^a-z0-9]+/g, '-')}.csv`, [head, ...lines].join('\r\n'), 'text/csv')
  }

  return createPortal(
    <div className="scrim" onClick={onClose}>
      <div className="sheet-modal mcp-sheet lp-sheet" onClick={(e) => e.stopPropagation()} role="dialog" aria-labelledby="lp-h">
        <div className="mail-head">
          <div>
            <h2 id="lp-h">Local prices</h2>
            <p className="sub">What a customer abroad pays. Stripe can convert your US price at checkout, or you can set your own price for each currency.</p>
          </div>
          <button className="btn plain icon" onClick={onClose} aria-label="Close">
            <X size={18} strokeWidth={1.7} />
          </button>
        </div>

        {empty ? (
          <Empty title="No pricing model yet" action={<button className="btn primary" onClick={onDraft}>Draft pricing</button>}>
            {empty}
          </Empty>
        ) : loading && !d ? (
          <Skeleton rows={8} />
        ) : error && !d ? (
          <ErrorBox error={error} retry={reload} />
        ) : ready ? (
          <>
            <section className="mcp-block" aria-label="Price">
              <div className="mcp-label">
                <b>Price</b>
                <span className="sub">{d.model}, the recommended model</span>
              </div>
              <div className="lp-items" role="radiogroup" aria-label="Price to localize">
                {d.items.map((i) => (
                  <button key={i.id} role="radio" aria-checked={i.id === d.item.id} className={i.id === d.item.id ? 'on' : ''} onClick={() => setItem(i.id)}>
                    <span>{i.plan.replace(/ \+ usage$/, '')}</span>
                    <b>
                      {usd(i.usd_cents, 0)} <span className="faint">{i.per}</span>
                    </b>
                  </button>
                ))}
              </div>
            </section>

            <section className="mcp-block" aria-label="Prices by currency" aria-busy={loading}>
              <div className="lp-key">
                <div>
                  <span className="tag blue">Stripe converts</span>
                  <p>Adaptive Pricing turns the US price into the local currency at checkout, at Stripe's live rate. The customer pays a {Math.round(d.fee[0] * 100)} to {Math.round(d.fee[1] * 100)}% conversion fee on top.</p>
                </div>
                <div>
                  <span className="tag gain">pricelab suggests</span>
                  <p>A manual currency price, scaled to local price levels. Never under {Math.round(d.floor * 100)}% of the US price, because AI cost is billed in dollars. It replaces Adaptive Pricing for that currency.</p>
                </div>
              </div>
              <div className="lp-table-wrap">
                <table className="ledger lp-table">
                  <thead>
                    <tr>
                      <th>Country</th>
                      <th className="r">Stripe converts</th>
                      <th className="r">pricelab suggests</th>
                      <th className="r">Change</th>
                      <th className="r">Price level</th>
                    </tr>
                  </thead>
                  <tbody>
                    {d.rows.map((r) => (
                      <tr key={r.currency}>
                        <td className="name">
                          {r.country}
                          <span className="meta">{r.currency.toUpperCase()}</span>
                        </td>
                        <td className="r">
                          {money(r.converted, r.currency, true)}
                          <span className="meta">
                            pays {money(r.converted_low, r.currency, true)} to {money(r.converted_high, r.currency, true)}
                          </span>
                        </td>
                        <td className="r lp-sug">{money(r.suggested, r.currency)}</td>
                        <td className="r">
                          {r.change_pct > 0 ? '+' : ''}
                          {r.change_pct.toFixed(0)}%
                        </td>
                        <td className="r">
                          {Math.round(r.price_level * 100)}
                          <span className="meta">{r.at_floor ? `held at ${Math.round(d.floor * 100)}` : 'US = 100'}</span>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              <p className="mcp-hint lp-src">
                Rates: {d.rate_source}, read {ago(d.rates_at)}. Price levels:{' '}
                <a href={d.dataset.url} target="_blank" rel="noreferrer">
                  {d.dataset.name}
                </a>
                , updated {d.dataset.updated}, divided by Stripe's rate.
              </p>
            </section>

            <div className="sheet-actions">
              <span className="sub">To use them, add the suggested prices as currency options on the Stripe price.</span>
              <div className="al-row">
                <button className="btn" onClick={csv}>
                  <FileText size={15} strokeWidth={1.7} /> Download CSV
                </button>
                <button className="btn primary" onClick={copy}>
                  {copied ? <Check size={15} strokeWidth={1.8} /> : <Copy size={15} strokeWidth={1.7} />} {copied ? 'Copied' : 'Copy currency_options'}
                </button>
              </div>
            </div>
          </>
        ) : null}
      </div>
    </div>,
    document.body,
  )
}
