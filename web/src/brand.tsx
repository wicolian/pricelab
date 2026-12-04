import { siAnthropic, siClaude, siCursor, siGooglecloud, siOpenrouter, siStripe, siVercel } from 'simple-icons'

/**
 * official brand marks for every provider pricelab names. no redrawn logos:
 * - simple-icons (CC0, simpleicons.org): Stripe, Anthropic, Claude, OpenRouter, Vercel, Cursor, Google Cloud
 * - OpenAI: the blossom from openai.com's own site icon
 * - Metronome: metronome.com's site icon
 * - Slack: the 2019 mark from Slack's brand assets (full colour, as Slack asks)
 * - LiteLLM: the monogram from the BerriAI/litellm repository
 * single-colour marks draw in currentColor, so they follow the light and dark themes
 */
type Mark = { path: string; box?: string } | { img: string; mono?: boolean }
export type Brand = { name: string; mark: Mark }

const OPENAI = 'M75.91 73.628V62.232c0-.96.36-1.68 1.199-2.16l22.912-13.194c3.119-1.8 6.838-2.639 10.676-2.639 14.394 0 23.511 11.157 23.511 23.032 0 .839 0 1.799-.12 2.758l-23.752-13.914c-1.439-.84-2.879-.84-4.318 0L75.91 73.627Zm53.499 44.383v-27.23c0-1.68-.72-2.88-2.159-3.719L97.142 69.55l9.836-5.638c.839-.48 1.559-.48 2.399 0l22.912 13.195c6.598 3.839 11.035 11.995 11.035 19.912 0 9.116-5.397 17.513-13.915 20.992v.001Zm-60.577-23.99-9.836-5.758c-.84-.48-1.2-1.2-1.2-2.16v-26.39c0-12.834 9.837-22.55 23.152-22.55 5.039 0 9.716 1.679 13.676 4.678L70.993 55.516c-1.44.84-2.16 2.039-2.16 3.719v34.787-.002Zm21.173 12.234L75.91 98.339V81.546l14.095-7.917 14.094 7.917v16.793l-14.094 7.916Zm9.056 36.467c-5.038 0-9.716-1.68-13.675-4.678l23.631-13.676c1.439-.839 2.159-2.038 2.159-3.718V85.863l9.956 5.757c.84.48 1.2 1.2 1.2 2.16v26.389c0 12.835-9.957 22.552-23.27 22.552v.001Zm-28.43-26.75L47.72 102.778c-6.599-3.84-11.036-11.996-11.036-19.913 0-9.236 5.518-17.513 14.034-20.992v27.35c0 1.68.72 2.879 2.16 3.718l29.989 17.393-9.837 5.638c-.84.48-1.56.48-2.399 0Zm-1.318 19.673c-13.555 0-23.512-10.196-23.512-22.792 0-.959.12-1.919.24-2.879l23.63 13.675c1.44.84 2.88.84 4.32 0l30.108-17.392v11.395c0 .96-.361 1.68-1.2 2.16l-22.912 13.194c-3.119 1.8-6.837 2.639-10.675 2.639Zm29.748 14.274c14.515 0 26.63-10.316 29.39-23.991 13.434-3.479 22.071-16.074 22.071-28.91 0-8.396-3.598-16.553-10.076-22.43.6-2.52.96-5.039.96-7.557 0-17.153-13.915-29.99-29.989-29.99-3.239 0-6.358.48-9.477 1.56-5.398-5.278-12.835-8.637-20.992-8.637-14.515 0-26.63 10.316-29.39 23.991-13.434 3.48-22.07 16.074-22.07 28.91 0 8.396 3.598 16.553 10.075 22.431-.6 2.519-.96 5.038-.96 7.556 0 17.154 13.915 29.989 29.99 29.989 3.238 0 6.357-.479 9.476-1.559 5.397 5.278 12.835 8.637 20.992 8.637Z'

export const BRANDS: Record<string, Brand> = {
  stripe: { name: 'Stripe', mark: { path: siStripe.path } },
  metronome: { name: 'Metronome', mark: { img: '/brand/metronome.png' } },
  openai: { name: 'OpenAI', mark: { path: OPENAI, box: '29.5 30 121 120' } },
  chatgpt: { name: 'ChatGPT', mark: { path: OPENAI, box: '29.5 30 121 120' } },
  codex: { name: 'Codex', mark: { path: OPENAI, box: '29.5 30 121 120' } },
  anthropic: { name: 'Anthropic', mark: { path: siAnthropic.path } },
  claude: { name: 'Claude', mark: { path: siClaude.path } },
  claude_code: { name: 'Claude Code', mark: { path: siClaude.path } },
  openrouter: { name: 'OpenRouter', mark: { path: siOpenrouter.path } },
  vercel_ai_gateway: { name: 'Vercel AI Gateway', mark: { path: siVercel.path } },
  litellm: { name: 'LiteLLM', mark: { img: '/brand/litellm.svg' } },
  vertex: { name: 'Google Vertex AI', mark: { path: siGooglecloud.path } },
  cursor: { name: 'Cursor', mark: { path: siCursor.path } },
  slack: { name: 'Slack', mark: { img: '/brand/slack.svg' } },
}

const ALIAS: Record<string, string> = {
  ai: 'openai',
  vercel: 'vercel_ai_gateway',
  vercel_ai_sdk: 'vercel_ai_gateway',
  code: 'claude_code',
}

export const brandOf = (kind: string): [string, Brand | undefined] => {
  const id = ALIAS[kind] ?? kind
  return [id, BRANDS[id]]
}

/** just the mark, sized by the parent */
export function Mark({ kind }: { kind: string }) {
  const [, b] = brandOf(kind)
  if (!b) return null
  if ('path' in b.mark)
    return (
      <svg viewBox={b.mark.box ?? '0 0 24 24'} role="img" aria-label={b.name} fill="currentColor">
        <path d={b.mark.path} />
      </svg>
    )
  return <img src={b.mark.img} alt={b.name} />
}

export type Chip = { id: string; name?: string; state?: 'on' | 'off' | 'demo'; note?: string }
export type Group = { title: string; items: Chip[] }

/** every provider pricelab works with, by what it does */
export const WORKS_WITH: Group[] = [
  { title: 'Billing', items: [{ id: 'stripe' }, { id: 'metronome' }] },
  { title: 'AI providers', items: [{ id: 'openai' }, { id: 'anthropic' }, { id: 'openrouter' }, { id: 'vercel_ai_gateway' }, { id: 'litellm' }] },
  { title: 'Coding agents and AI apps', items: [{ id: 'claude_code' }, { id: 'codex' }, { id: 'claude' }, { id: 'chatgpt' }, { id: 'cursor' }] },
  { title: 'Finance context', items: [{ id: 'slack' }] },
]

const stateLabel = { on: 'Connected', off: 'Not connected', demo: 'Example data' }

/** providers grouped under a heading, each a logo chip with its name and, where it matters, its state */
export function ProviderGroups({ groups, compact }: { groups: Group[]; compact?: boolean }) {
  return (
    <div className={'pgroups' + (compact ? ' compact' : '')}>
      {groups.map((g) => (
        <div className="pgroup" key={g.title}>
          <div className="pgroup-h">{g.title}</div>
          <ul>
            {g.items.map((c) => {
              const [, b] = brandOf(c.id)
              return (
                <li key={c.id} className="pchip">
                  <span className="pchip-mark">
                    <Mark kind={c.id} />
                  </span>
                  <span className="pchip-name">
                    {c.name ?? b?.name ?? c.id}
                    {c.note && <span className="pchip-note">{c.note}</span>}
                  </span>
                  {c.state && <span className={'status sm ' + (c.state === 'on' ? 'on' : c.state === 'demo' ? 'demo' : '')}>{stateLabel[c.state]}</span>}
                </li>
              )
            })}
          </ul>
        </div>
      ))}
    </div>
  )
}
