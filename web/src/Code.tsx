import { useEffect, useState } from 'react'
import { Check, Copy } from 'lucide-react'
import type { HighlighterCore } from 'shiki/core'

export type Lang = 'ts' | 'python' | 'bash' | 'json' | 'text'

// one highlighter for the whole app, loaded on first use with only the grammars we show.
// the theme is css variables, so every colour comes from the --code-* tokens in styles.css
let loading: Promise<HighlighterCore> | null = null
function highlighter() {
  loading ??= (async () => {
    const [{ createHighlighterCore, createCssVariablesTheme }, { createJavaScriptRegexEngine }] = await Promise.all([
      import('shiki/core'),
      import('shiki/engine/javascript'),
    ])
    return createHighlighterCore({
      themes: [createCssVariablesTheme({ name: 'pricelab', variablePrefix: '--shiki-' })],
      langs: [
        import('shiki/langs/typescript.mjs'),
        import('shiki/langs/python.mjs'),
        import('shiki/langs/shellscript.mjs'),
        import('shiki/langs/json.mjs'),
      ],
      engine: createJavaScriptRegexEngine(),
    })
  })()
  return loading
}

const grammar: Record<Exclude<Lang, 'text'>, string> = { ts: 'typescript', python: 'python', bash: 'shellscript', json: 'json' }

/** a good guess when the caller does not say: json, a shell command, python, else typescript */
export function guessLang(code: string): Lang {
  const t = code.trim()
  if (/^[{[]/.test(t)) {
    try {
      JSON.parse(t)
      return 'json'
    } catch {
      /* not json */
    }
  }
  if (/^(#|\$ |curl |npx |npm |pnpm |claude |export )/m.test(t) && !/\b(const|await|import)\b/.test(t)) return 'bash'
  if (/^(from \S+ import|import \w+$|def |\s*print\()/m.test(t)) return 'python'
  if (/\b(const|let|await|import|export|function)\b|=>/.test(t)) return 'ts'
  return 'text'
}

export function CopyButton({ text, label = 'code' }: { text: string; label?: string }) {
  const [done, setDone] = useState(false)
  useEffect(() => {
    if (!done) return
    const t = setTimeout(() => setDone(false), 1600)
    return () => clearTimeout(t)
  }, [done])
  return (
    <button
      type="button"
      className={'btn plain small code-copy' + (done ? ' done' : '')}
      aria-label={done ? 'Copied' : `Copy ${label}`}
      onClick={() => navigator.clipboard?.writeText(text).then(() => setDone(true), () => {})}
    >
      {done ? <Check size={13} strokeWidth={1.8} aria-hidden /> : <Copy size={13} strokeWidth={1.6} aria-hidden />}
      {done ? 'Copied' : 'Copy'}
    </button>
  )
}

/** the code as coloured spans. plain text shows at once, colours arrive when the highlighter has loaded */
export function Tokens({ code, lang }: { code: string; lang?: Lang }) {
  const l = lang ?? guessLang(code)
  const [lines, setLines] = useState<[string, string][][] | null>(null)
  useEffect(() => {
    let live = true
    setLines(null)
    if (l === 'text') return
    highlighter()
      .then((h) => {
        if (!live) return
        // codeToTokens, not codeToHtml: we render spans ourselves, so no raw html goes into the page
        const { tokens } = h.codeToTokens(code, { lang: grammar[l], theme: 'pricelab' })
        setLines(tokens.map((line) => line.map((t): [string, string] => [t.content, t.color ?? ''])))
      })
      .catch(() => {})
    return () => {
      live = false
    }
  }, [code, l])
  if (!lines) return <>{code}</>
  return (
    <>
      {lines.map((line, i) => (
        <span className="line" key={i}>
          {line.map(([text, color], j) => (
            <span key={j} style={color ? { color } : undefined}>
              {text}
            </span>
          ))}
          {i < lines.length - 1 ? '\n' : null}
        </span>
      ))}
    </>
  )
}

/** a code block in the design tokens, with a copy button */
export default function Code({ code, lang, label, style, copy = true }: { code: string; lang?: Lang; label?: string; style?: React.CSSProperties; copy?: boolean }) {
  const l = lang ?? guessLang(code)
  return (
    <div className="code-wrap" style={style}>
      <pre className="code" data-lang={l}>
        <Tokens code={code} lang={l} />
      </pre>
      {copy && <CopyButton text={code} label={label} />}
    </div>
  )
}
