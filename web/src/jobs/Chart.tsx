import { useState, type ReactElement } from 'react'
import { Bar, BarChart, CartesianGrid, Line, LineChart, ReferenceLine, ResponsiveContainer, Tooltip, XAxis, YAxis } from 'recharts'
import { usd, usdK } from '../ui'

// shadcn chart container and series config adapted to the app's CSS tokens.
export type ChartConfig = Record<string, { label: string; color: string }>
type ChartRow = { name: string; [key: string]: number | string | null }

function ChartContainer({ children }: { children: ReactElement }) {
  return <div className="job-chart"><ResponsiveContainer width="100%" height="100%" minWidth={0}>{children}</ResponsiveContainer></div>
}

export default function SpendChart({ title, description, rows, config, trend = false }: {
  title: string
  description: string
  rows: ChartRow[]
  config: ChartConfig
  trend?: boolean
}) {
  const series = Object.entries(config)
  const [hidden, setHidden] = useState<string[]>([])
  const data = trend ? rows : rows.slice(0, 8)
  const Chart = trend ? LineChart : BarChart
  const mark = (name: string) => name.length > 17 ? name.slice(0, 15) + '…' : name

  return <section className="card pad job-chart-card">
    <h2>{title}</h2>
    <p className="sub">{description}</p>
    {data.some((row) => series.some(([key]) => typeof row[key] === 'number')) ? <>
      {series.length > 1 && <div className="job-legend" role="group" aria-label={title + ' series'}>
        {series.map(([key, item]) => <button key={key} className="chip" type="button" aria-pressed={!hidden.includes(key)}
          disabled={!hidden.includes(key) && hidden.length === series.length - 1}
          onClick={() => setHidden((current) => current.includes(key) ? current.filter((id) => id !== key) : [...current, key])}>
          <span className="job-swatch" style={{ background: item.color }} aria-hidden />{item.label}
        </button>)}
      </div>}
      <ChartContainer>
        <Chart accessibilityLayer title={title} data={data} layout={trend ? 'horizontal' : 'vertical'} margin={{ top: 8, right: 12, bottom: 0, left: 4 }}>
          <CartesianGrid stroke="var(--hairline)" vertical={!trend} horizontal={trend} />
          {trend ? <>
            <XAxis dataKey="name" tickLine={false} axisLine={false} tick={{ fill: 'var(--ink-3)', fontSize: 11 }} />
            <YAxis tickFormatter={usdK} width={52} tickLine={false} axisLine={false} tick={{ fill: 'var(--ink-3)', fontSize: 11 }} />
            <ReferenceLine y={0} stroke="var(--hairline)" />
          </> : <>
            <XAxis type="number" tickFormatter={usdK} tickLine={false} axisLine={false} tick={{ fill: 'var(--ink-3)', fontSize: 11 }} />
            <YAxis type="category" dataKey="name" tickFormatter={mark} width={96} tickLine={false} axisLine={false} tick={{ fill: 'var(--ink-3)', fontSize: 11 }} />
            <ReferenceLine x={0} stroke="var(--hairline)" />
          </>}
          <Tooltip formatter={(value) => typeof value === 'number' ? usd(value) : 'No record'}
            contentStyle={{ background: 'var(--sheet)', border: '1px solid var(--hairline)', borderRadius: 12, color: 'var(--ink)' }}
            cursor={trend ? { stroke: 'var(--ink-4)' } : { fill: 'var(--inset)' }} />
          {series.map(([key, item]) => trend
            ? <Line key={key} dataKey={key} name={item.label} stroke={item.color} strokeWidth={2} dot={{ r: 3 }} hide={hidden.includes(key)} connectNulls={false} isAnimationActive={false} />
            : <Bar key={key} dataKey={key} name={item.label} fill={item.color} radius={3} maxBarSize={24} hide={hidden.includes(key)} isAnimationActive={false} />)}
        </Chart>
      </ChartContainer>
      <details className="job-chart-data">
        <summary>View chart data</summary>
        <div className="table-wrap" tabIndex={0} aria-label={title + ' data'}>
          <table className="ledger">
            <thead><tr><th scope="col">{trend ? 'Period' : 'Name'}</th>{series.map(([key, item]) => <th className="r" scope="col" key={key}>{item.label}</th>)}</tr></thead>
            <tbody>{data.map((row, index) => <tr key={row.name + index}>
              <th scope="row">{row.name}</th>
              {series.map(([key]) => <td className="r num" key={key}>{typeof row[key] === 'number' ? usd(row[key]) : 'No record'}</td>)}
            </tr>)}</tbody>
          </table>
        </div>
      </details>
    </> : <p className="job-chart-empty">No cost or billing records for this view yet.</p>}
  </section>
}
