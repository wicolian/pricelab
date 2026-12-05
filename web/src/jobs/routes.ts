export const aliases: Record<string, string> = {
  '/workspace': '/setup/stripe',
  '/sources': '/setup/cost',
  '/models': '/decide',
  '/finance': '/decide/context',
  '/replay': '/decide/replay',
  '/switch': '/act',
  '/crash': '/act/crash',
  '/invoices': '/act/invoices',
  '/billing': '/setup/billing',
  '/bill': '/setup/billing',
}

export function jobUrl(url: string) {
  const parsed = new URL(url, location.origin)
  return (aliases[parsed.pathname] || parsed.pathname) + parsed.search + parsed.hash
}

export function jobRoot(path: string) {
  if (path === '/setup' || path.startsWith('/setup/')) return '/setup'
  if (path === '/decide' || path.startsWith('/decide/')) return '/decide'
  if (path === '/act' || path.startsWith('/act/')) return '/act'
  return '/'
}
