import { pct, plural, usd, usdK } from './ui'

/**
 * billed against AI cost, one pair of bars per billing month.
 * plain html bars: they size with the card, read in both themes from the color tokens, and stay tabular.
 */
export function MonthBars({ labels, billed, cost }: { labels: string[]; billed: number[]; cost: number[] }) {
  const top = Math.max(1, ...billed, ...cost)
  const h = (v: number) => `${Math.max(1.5, (v / top) * 100)}%`
  return (
    <figure className="mchart" aria-label="Billed and AI cost by month">
      <div className="mchart-legend" aria-hidden>
        <span><i className="sw billed" /> Billed</span>
        <span><i className="sw cost" /> AI cost</span>
      </div>
      <div className="mchart-plot" role="list">
        {labels.map((label, i) => {
          const b = billed[i] ?? 0
          const c = cost[i] ?? 0
          const m = b ? ((b - c) / b) * 100 : 0
          return (
            <div className="mchart-col" role="listitem" key={label} title={`${label}: billed ${usd(b, 0)}, AI cost ${usd(c, 0)}, margin ${pct(m)}`}>
              <div className="mchart-bars">
                <div className="mchart-bar billed" style={{ height: h(b) }}>
                  <span className="v">{usdK(b)}</span>
                </div>
                <div className={'mchart-bar cost' + (c > b ? ' over' : '')} style={{ height: h(c) }}>
                  <span className="v">{usdK(c)}</span>
                </div>
              </div>
              <div className="mchart-x">
                <span className="l">{label.split(' to ')[0]}</span>
                <span className={'m' + (m < 60 ? ' loss-t' : '')}>{pct(m)} margin</span>
              </div>
            </div>
          )
        })}
      </div>
      <figcaption className="sr-only">
        {labels.map((l, i) => `${l}: billed ${usd(billed[i] ?? 0, 0)}, AI cost ${usd(cost[i] ?? 0, 0)}`).join('. ')}
      </figcaption>
    </figure>
  )
}

export type ModelRow = { id: string; name: string; margin: number; losing: number; current?: boolean }

/**
 * gross margin today and under each drafted pricing model, on one 0 to 100% scale, with the 70% software norm marked.
 * the picked model is solid, the others faded; a row is a button that picks it.
 */
export function ModelMargins({ rows, picked, onPick, norm = 70 }: { rows: ModelRow[]; picked: string; onPick: (id: string) => void; norm?: number }) {
  const w = (v: number) => `${Math.min(100, Math.max(1, v))}%`
  return (
    <figure className="mm" aria-label="Gross margin by pricing model">
      <div className="mm-head" aria-hidden>
        <span>Gross margin, same 90 days</span>
        <span className="mm-loss-h">Losing money</span>
      </div>
      {rows.map((r) => {
        const on = !r.current && r.id === picked
        const body = (
          <>
            <span className="mm-name">
              {r.current ? 'Today' : r.name}
              {r.current && <span className="mm-sub">what Stripe invoiced</span>}
            </span>
            <span className="mm-track">
              <span className={'mm-bar' + (r.current ? ' now' : on ? ' on' : '')} style={{ width: w(r.margin) }} />
              <span className="mm-norm" style={{ left: `${norm}%` }} />
            </span>
            <span className={'mm-v' + (r.margin < 60 ? ' loss-t' : on ? ' gain-t' : '')}>{pct(r.margin)}</span>
            <span className={'mm-loss' + (r.losing ? ' loss-t' : '')}>{plural(r.losing, 'customer')}</span>
          </>
        )
        return r.current ? (
          <div className="mm-row now" key={r.id}>
            {body}
          </div>
        ) : (
          <button type="button" className={'mm-row' + (on ? ' on' : '')} key={r.id} aria-pressed={on} onClick={() => onPick(r.id)}>
            {body}
          </button>
        )
      })}
      <div className="mm-foot" aria-hidden>
        <span className="mm-name" />
        <span className="mm-track mm-axis">
          <span style={{ left: 0 }}>0%</span>
          <span className="mm-norm-l" style={{ left: `${norm}%` }}>
            {norm}% software norm
          </span>
          <span style={{ right: 0 }}>100%</span>
        </span>
      </div>
    </figure>
  )
}
