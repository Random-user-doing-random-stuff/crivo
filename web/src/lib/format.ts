const compact = new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 })
const whole = new Intl.NumberFormat('en')

/** 1,284 / 12.9K / 4.2M */
export function count(n: number): string {
  return n < 10_000 ? whole.format(n) : compact.format(n)
}

/** Thousands-separated, never compacted, for tables. */
export function exact(n: number): string {
  return whole.format(n)
}

export function percent(part: number, total: number): string {
  if (total === 0 || part === 0) return '0%'
  const p = (part / total) * 100
  return `${p < 10 ? p.toFixed(1) : Math.round(p)}%`
}

/** `unique_identifier` -> `unique identifier` */
export function signal(s: string): string {
  return s.replaceAll('_', ' ')
}

/** Signed percentage change, or null when there is no baseline. */
export function change(now: number, before: number): string | null {
  if (before === 0) return null
  const p = Math.round(((now - before) / before) * 100)
  // From a tiny baseline the exact figure means nothing.
  if (p > 999) return '> +999%'
  return `${p > 0 ? '+' : ''}${p}%`
}

export function day(ms: number): string {
  return new Date(ms).toLocaleDateString([], { day: 'numeric', month: 'short' })
}

export function ago(ms: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ms) / 1000))
  if (s < 60) return 'just now'
  const m = Math.round(s / 60)
  if (m < 60) return `${m} min ago`
  const h = Math.round(m / 60)
  if (h < 24) return `${h} h ago`
  const d = Math.round(h / 24)
  return `${d} day${d === 1 ? '' : 's'} ago`
}

export function time(ms: number): string {
  return new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
}

export function dayTime(ms: number): string {
  return new Date(ms).toLocaleString([], { weekday: 'short', hour: '2-digit', minute: '2-digit' })
}
