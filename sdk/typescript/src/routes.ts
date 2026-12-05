// where the sdk talks to pricelab: the only place a url path is written down.
// To point the sdk at another api (for example a versioned /v1), change this file.

export const ROUTES = {
  /** POST: one AUDR record, a JSON array, or NDJSON */
  records: '/api/audr',
  /** POST {customer, model}: allow, downgrade or cap */
  check: '/api/harness/check',
} as const

export type RouteName = keyof typeof ROUTES

/** the full url of a route under the base url the app configured */
export const endpoint = (base: string, route: RouteName): string => `${base.replace(/\/+$/, '')}${ROUTES[route]}`
