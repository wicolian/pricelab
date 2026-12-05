// where the sdk talks to pricelab: the only place a url path is written down.
// AUDR and the guard use the original routes until the server versions them.

export const ROUTES = {
  /** POST: one AUDR record, a JSON array, or NDJSON */
  records: '/api/audr',
  /** POST {customer, model}: allow, downgrade or cap */
  check: '/api/harness/check',
  contracts: '/v1/contracts',
  whatIf: '/v1/whatif',
  quote: '/v1/quotes',
  paid: '/v1/paid-requests',
} as const

export type RouteName = keyof typeof ROUTES

/** the full url of a route under the base url the app configured */
export const endpoint = (base: string, route: RouteName): string => `${base.replace(/\/+$/, '')}${ROUTES[route]}`
