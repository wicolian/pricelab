import { createElement, useEffect, useRef } from 'react'
import { tags, type EmbedElement } from './elements.js'
import type { CustomerPreview, EmbedConfig, Theme, View } from './types.js'

export type * from './types.js'
export { FLAG_NAMES, flagOn } from './flags.js'
export type { FlagName, FlagsResponse } from './flags.js'

export interface EmbedProps {
  config: EmbedConfig
  theme?: Theme
}

function useElement(view: View, theme: Theme, config?: EmbedConfig, preview?: CustomerPreview) {
  const ref = useRef<EmbedElement>(null)
  useEffect(() => {
    const element = ref.current
    if (!element) return
    if (preview) element.preview = preview
    else element.config = config
  }, [config, preview])
  return createElement(tags[view], { ref, theme })
}

export function Margin({ config, theme = 'auto' }: EmbedProps) { return useElement('margin', theme, config) }
export function Ledger({ config, theme = 'auto' }: EmbedProps) { return useElement('ledger', theme, config) }
export function Ontology({ config, theme = 'auto' }: EmbedProps) { return useElement('ontology', theme, config) }
export function Pricing({ config, theme = 'auto' }: EmbedProps) { return useElement('pricing', theme, config) }
export function Harness({ config, theme = 'auto' }: EmbedProps) { return useElement('harness', theme, config) }
export function CustomerUsage({ config, theme = 'auto' }: EmbedProps) { return useElement('customer', theme, config) }
export function CustomerRehearsal({ preview, theme = 'auto' }: { preview: CustomerPreview; theme?: Theme }) {
  return useElement('customer', theme, undefined, preview)
}
