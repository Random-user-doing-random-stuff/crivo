// App-wide state: login status, the selected time range, and the current
// route (from the URL hash, so views can be bookmarked and the back button
// works).

export const session = $state({ status: 'checking' as 'checking' | 'in' | 'out' })

export const ranges = [
  { hours: 24, label: '24 hours' },
  { hours: 168, label: '7 days' },
] as const

export const view = $state({ hours: 24 as number })

export type Route =
  | { page: 'overview' }
  | { page: 'live' }
  | { page: 'devices' }
  | { page: 'device'; client: string }
  | { page: 'report'; client: string }
  | { page: 'trackers' }
  | { page: 'lists' }

export function parseRoute(hash: string): Route {
  const [page, arg, sub] = hash.replace(/^#\/?/, '').split('/')
  if (page === 'devices' && arg && sub === 'report') return { page: 'report', client: decodeURIComponent(arg) }
  if (page === 'trackers') return { page: 'trackers' }
  if (page === 'devices' && arg) return { page: 'device', client: decodeURIComponent(arg) }
  if (page === 'devices') return { page: 'devices' }
  if (page === 'live') return { page: 'live' }
  if (page === 'lists') return { page: 'lists' }
  return { page: 'overview' }
}
