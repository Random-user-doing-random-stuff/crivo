// Typed client for Crivo's dashboard API. A 401 from any call sends the app
// back to the login screen.

import { session } from './session.svelte'

export interface Bucket {
  start: number
  queries: number
  blocked: number
}

export interface Summary {
  queries: number
  blocked: number
  cached: number
  failed: number
  devices: number
  series: Bucket[]
}

export interface Device {
  client: string
  name: string | null
  queries: number
  blocked: number
  last_seen: number
}

export interface DomainCount {
  domain: string
  queries: number
  blocked: number
  devices: number
  company: string | null
}

export interface CompanyCount {
  company: string
  queries: number
  blocked: number
  devices: number
  domains: string[]
  /** What its trackers collect, e.g. `device_model`. */
  collects: string[]
}

export interface Totals {
  queries: number
  blocked: number
  tracker_queries: number
  companies: number
}

export interface Report {
  client: string
  name: string | null
  start: number
  end: number
  this_week: Totals
  last_week: Totals
  companies: CompanyCount[]
  top_blocked: DomainCount[]
}

export interface DeviceDetail {
  device: Device
  top_domains: DomainCount[]
  top_blocked: DomainCount[]
  series: Bucket[]
  companies: CompanyCount[]
}

export interface UrlList {
  id: number
  url: string
  enabled: boolean
  domains: number
  updated_at: number | null
  error: string | null
}

export interface AllowEntry {
  domain: string
  from_config: boolean
}

export interface Lists {
  domains: number
  files: string[]
  urls: UrlList[]
  allowlist: AllowEntry[]
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(path, {
    method,
    headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
  if (res.status === 401 && path !== '/api/login') {
    session.status = 'out'
  }
  if (!res.ok) {
    let message = res.statusText
    try {
      message = (await res.json()).error ?? message
    } catch {
      // Not JSON; keep the status text.
    }
    throw new Error(message)
  }
  return res.status === 204 ? (undefined as T) : res.json()
}

const enc = encodeURIComponent

export const api = {
  login: (password: string) => request<void>('POST', '/api/login', { password }),
  logout: () => request<void>('POST', '/api/logout'),
  session: () => request<void>('GET', '/api/session'),
  summary: (hours: number) => request<Summary>('GET', `/api/summary?hours=${hours}`),
  devices: (hours: number) => request<Device[]>('GET', `/api/devices?hours=${hours}`),
  device: (client: string, hours: number) =>
    request<DeviceDetail>('GET', `/api/devices/${enc(client)}?hours=${hours}&limit=15`),
  renameDevice: (client: string, name: string) =>
    request<void>('PUT', `/api/devices/${enc(client)}`, { name }),
  clearDeviceName: (client: string) => request<void>('DELETE', `/api/devices/${enc(client)}`),
  topBlocked: (hours: number, limit = 10) =>
    request<DomainCount[]>('GET', `/api/top-blocked?hours=${hours}&limit=${limit}`),
  companies: (hours: number) =>
    request<{ companies: CompanyCount[]; duckduckgo: boolean }>('GET', `/api/companies?hours=${hours}&limit=50`),
  report: (client: string) =>
    request<{ report: Report; duckduckgo: boolean }>('GET', `/api/devices/${enc(client)}/report`),
  trackerData: () => request<{ duckduckgo: boolean }>('GET', '/api/tracker-data'),
  lists: () => request<Lists>('GET', '/api/lists'),
  addList: (url: string) => request<UrlList>('POST', '/api/lists', { url }),
  setListEnabled: (id: number, enabled: boolean) =>
    request<UrlList>('PATCH', `/api/lists/${id}`, { enabled }),
  refreshList: (id: number) => request<UrlList>('POST', `/api/lists/${id}/refresh`),
  removeList: (id: number) => request<void>('DELETE', `/api/lists/${id}`),
  allow: (domain: string) => request<{ domain: string }>('POST', '/api/allowlist', { domain }),
  disallow: (domain: string) => request<void>('DELETE', `/api/allowlist/${enc(domain)}`),
}
