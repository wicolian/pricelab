// The playground's SQL engine and editor. Loaded only on the playground page:
// SQLite runs in the browser (sql.js), so a query never reaches the server.
import initSqlJs, { type Database } from 'sql.js'
import wasmUrl from 'sql.js/dist/sql-wasm.wasm?url'
import { EditorView, keymap, lineNumbers, highlightActiveLine, placeholder } from '@codemirror/view'
import { EditorState } from '@codemirror/state'
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands'
import { HighlightStyle, syntaxHighlighting, bracketMatching } from '@codemirror/language'
import { sql, SQLite } from '@codemirror/lang-sql'
import { tags } from '@lezer/highlight'
import type { Tables } from './data'

const SCHEMA = `
create table customers (id text primary key, name text not null, plan text not null, seats integer not null default 1);
create table bills (customer text not null, month integer not null, billed_usd real not null, paid_usd real);
create table usage (customer text not null, month integer not null, meter text not null, units real not null, ai_cost_usd real not null);
`

let engine: Promise<Awaited<ReturnType<typeof initSqlJs>>> | null = null

export async function openDb(t: Tables): Promise<Database> {
  engine ??= initSqlJs({ locateFile: () => wasmUrl })
  const SQL = await engine
  const db = new SQL.Database()
  db.run(SCHEMA)
  db.run('begin')
  const c = db.prepare('insert into customers values (?, ?, ?, ?)')
  for (const r of t.customers) c.run([r.id, r.name, r.plan, r.seats])
  c.free()
  const b = db.prepare('insert into bills values (?, ?, ?, ?)')
  for (const r of t.bills) b.run([r.customer, r.month, r.billed_usd, r.paid_usd])
  b.free()
  const u = db.prepare('insert into usage values (?, ?, ?, ?, ?)')
  for (const r of t.usage) u.run([r.customer, r.month, r.meter, r.units, r.ai_cost_usd])
  u.free()
  db.run('commit')
  return db
}

export type RunResult = { columns: string[]; rows: unknown[][]; changed: number; statements: number }

/** runs every statement; returns the last result set and how many rows changed */
export function runSql(db: Database, text: string): RunResult {
  const before = Number(db.exec('select total_changes()')[0].values[0][0])
  const results = db.exec(text)
  const after = Number(db.exec('select total_changes()')[0].values[0][0])
  const last = results.at(-1)
  return {
    columns: last?.columns ?? [],
    rows: (last?.values ?? []).slice(0, 500),
    changed: after - before,
    statements: results.length,
  }
}

function rows<T>(db: Database, q: string): T[] {
  const r = db.exec(q)[0]
  if (!r) return []
  return r.values.map((v) => Object.fromEntries(r.columns.map((c, i) => [c, v[i]])) as T)
}

/** reads the three tables back, in the shape the server checks */
export function readTables(db: Database, meters?: Record<string, string>): Tables {
  try {
    return {
      customers: rows(db, 'select id, coalesce(name, id) as name, plan, max(1, coalesce(seats, 1)) as seats from customers'),
      bills: rows(db, 'select customer, month, coalesce(billed_usd, 0) as billed_usd, paid_usd from bills'),
      usage: rows(db, 'select customer, month, meter, coalesce(units, 0) as units, coalesce(ai_cost_usd, 0) as ai_cost_usd from usage'),
      meters,
    }
  } catch (e) {
    throw new Error(`pricelab reads the customers, bills and usage tables, and one of them is gone or changed shape (${(e as Error).message}). Press Reset to start again.`)
  }
}

const highlight = HighlightStyle.define([
  { tag: tags.keyword, color: 'var(--code-keyword)' },
  { tag: [tags.string, tags.special(tags.string)], color: 'var(--code-string)' },
  { tag: [tags.number, tags.bool, tags.null], color: 'var(--code-number)' },
  { tag: tags.comment, color: 'var(--code-comment)', fontStyle: 'italic' },
  { tag: [tags.typeName, tags.standard(tags.name)], color: 'var(--code-type)' },
  { tag: tags.operator, color: 'var(--ink-3)' },
])

const theme = EditorView.theme({
  '&': { fontSize: '13px', backgroundColor: 'transparent', color: 'var(--ink)' },
  '.cm-content': { fontFamily: 'var(--mono)', padding: '12px 0', caretColor: 'var(--blue)' },
  '.cm-gutters': { backgroundColor: 'transparent', color: 'var(--ink-4)', border: 'none', fontFamily: 'var(--mono)' },
  '.cm-activeLine, .cm-activeLineGutter': { backgroundColor: 'var(--hover)' },
  '&.cm-focused': { outline: 'none' },
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection': { backgroundColor: 'var(--blue-wash) !important' },
  '.cm-cursor': { borderLeftColor: 'var(--blue)' },
  '.cm-scroller': { lineHeight: '1.6' },
})

export function mountEditor(parent: HTMLElement, doc: string, onRun: () => void, onChange: (v: string) => void, schema: Record<string, string[]>) {
  return new EditorView({
    parent,
    state: EditorState.create({
      doc,
      extensions: [
        lineNumbers(),
        highlightActiveLine(),
        history(),
        bracketMatching(),
        placeholder('select * from customers'),
        keymap.of([{ key: 'Mod-Enter', run: () => (onRun(), true) }, ...defaultKeymap, ...historyKeymap]),
        sql({ dialect: SQLite, schema, upperCaseKeywords: false }),
        syntaxHighlighting(highlight),
        theme,
        EditorView.lineWrapping,
        EditorView.updateListener.of((u) => {
          if (u.docChanged) onChange(u.state.doc.toString())
        }),
      ],
    }),
  })
}
