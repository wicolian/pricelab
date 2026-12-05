import { createRequire } from 'node:module'
import type { OfflineBinding } from './offline.ts'

const requireNative = createRequire(import.meta.url)
let binding: OfflineBinding | null | undefined

export function nodeOffline(): OfflineBinding | null {
  if (binding === undefined) {
    try {
      binding = requireNative('@pricelab/sdk-node') as OfflineBinding
    } catch {
      // The optional package or its host-specific binary may be unavailable.
      binding = null
    }
  }
  return binding
}
