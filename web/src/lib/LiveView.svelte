<script lang="ts">
  // Every query as it is answered, from the server's event stream. The newest
  // MAX entries are kept; pausing keeps the list still and counts what you
  // miss. Device names come from the devices list.
  import { api } from './api'
  import { exact } from './format'

  interface Entry {
    time: number
    client: string
    domain: string
    qtype: number
    outcome: 'forwarded' | 'cached' | 'blocked' | 'failed'
    latency_us: number
  }

  const MAX = 300
  const TYPES: Record<number, string> = {
    1: 'A', 2: 'NS', 5: 'CNAME', 6: 'SOA', 12: 'PTR', 15: 'MX', 16: 'TXT', 28: 'AAAA', 33: 'SRV', 64: 'SVCB', 65: 'HTTPS',
  }
  const OUTCOME: Record<Entry['outcome'], string> = {
    forwarded: 'Forwarded',
    cached: 'Cache',
    blocked: 'Blocked',
    failed: 'Failed',
  }

  let rows = $state<(Entry & { id: number })[]>([])
  let names = $state<Record<string, string>>({})
  let paused = $state(false)
  let missed = $state(0)
  let status = $state<'connecting' | 'live' | 'reconnecting'>('connecting')
  let device = $state('')
  let blockedOnly = $state(false)
  let nextId = 0

  // Names come from the devices list. A client we have no name for may be
  // new or just named, so look again, at most every 5 seconds.
  let lastNameFetch = 0
  function fetchNames() {
    lastNameFetch = Date.now()
    api
      .devices(24)
      .then((list) => (names = Object.fromEntries(list.filter((d) => d.name).map((d) => [d.client, d.name as string]))))
      .catch(() => {})
  }

  $effect(() => {
    fetchNames()

    let source: EventSource | null = null
    let retry: ReturnType<typeof setTimeout> | undefined
    const connect = () => {
      source = new EventSource('/api/feed')
      source.onopen = () => (status = 'live')
      source.addEventListener('query', (e) => {
        if (paused) {
          missed += 1
          return
        }
        const entry: Entry = JSON.parse((e as MessageEvent).data)
        rows = [{ ...entry, id: nextId++ }, ...rows].slice(0, MAX)
        if (!(entry.client in names) && Date.now() - lastNameFetch > 5000) fetchNames()
      })
      source.addEventListener('missed', (e) => (missed += Number((e as MessageEvent).data)))
      source.onerror = () => {
        status = 'reconnecting'
        // Logged out? This sends the app back to the login screen.
        api.session().catch(() => {})
        // The browser retries dropped connections itself, but gives up on
        // an HTTP error; retry those after a pause.
        if (source?.readyState === EventSource.CLOSED) {
          retry = setTimeout(connect, 3000)
        }
      }
    }
    connect()
    return () => {
      clearTimeout(retry)
      source?.close()
    }
  })

  let clients = $derived([...new Set([...Object.keys(names), ...rows.map((r) => r.client)])].sort())
  let visible = $derived(rows.filter((r) => (!device || r.client === device) && (!blockedOnly || r.outcome === 'blocked')))

  function resume() {
    paused = false
    missed = 0
  }

  function clock(ms: number) {
    return new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' })
  }

  function latency(us: number) {
    return us < 1000 ? `${us} µs` : `${(us / 1000).toFixed(us < 10_000 ? 1 : 0)} ms`
  }
</script>

<section class="card">
  <div class="toolbar">
    <div class="state" aria-live="polite">
      <span class={`dot ${paused ? 'paused' : status}`} aria-hidden="true"></span>
      {#if paused}
        Paused{missed ? ` · ${exact(missed)} new` : ''}
      {:else if status === 'live'}
        Live
      {:else if status === 'connecting'}
        Connecting…
      {:else}
        Reconnecting…
      {/if}
    </div>
    <div class="controls">
      <label class="sr-only" for="feed-device">Device</label>
      <select id="feed-device" class="input" bind:value={device}>
        <option value="">All devices</option>
        {#each clients as c (c)}
          <option value={c}>{names[c] ?? c}</option>
        {/each}
      </select>
      <label class="check">
        <input type="checkbox" bind:checked={blockedOnly} />
        Blocked only
      </label>
      {#if paused}
        <button class="btn primary small" onclick={resume}>Resume</button>
      {:else}
        <button class="btn small" onclick={() => (paused = true)}>Pause</button>
      {/if}
      <button class="btn ghost small" onclick={() => (rows = [])} disabled={rows.length === 0}>Clear</button>
    </div>
  </div>

  {#if visible.length === 0}
    <p class="empty">
      {rows.length === 0 ? 'Waiting for queries… Any device using Crivo will show up here.' : 'No queries match the filters.'}
    </p>
  {:else}
    <div class="table-scroll">
      <table>
        <thead>
          <tr>
            <th class="hide-sm">Time</th>
            <th>Device</th>
            <th>Domain</th>
            <th class="hide-sm">Type</th>
            <th>Result</th>
            <th class="num hide-sm">Took</th>
          </tr>
        </thead>
        <tbody>
          {#each visible as r (r.id)}
            <tr class="row" class:blocked={r.outcome === 'blocked'}>
              <td class="mono muted nowrap hide-sm">{clock(r.time)}</td>
              <td class="nowrap device">{names[r.client] ?? r.client}</td>
              <td class="domain"><span title={r.domain}>{r.domain}</span></td>
              <td class="mono muted hide-sm">{TYPES[r.qtype] ?? `TYPE${r.qtype}`}</td>
              <td class="nowrap">
                <span class="outcome">
                  <i style={`background: var(${r.outcome === 'blocked' ? '--blocked' : r.outcome === 'failed' ? '--danger' : '--allowed'})`}></i>
                  {OUTCOME[r.outcome]}
                </span>
              </td>
              <td class="num muted hide-sm nowrap">{latency(r.latency_us)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>

<style>
  .toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    margin-bottom: 12px;
  }
  .state {
    display: flex;
    align-items: center;
    gap: 8px;
    font-weight: 600;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--text-3);
  }
  .dot.live {
    background: var(--good);
    box-shadow: 0 0 0 3px color-mix(in srgb, var(--good) 25%, transparent);
  }
  .controls {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  select.input {
    height: 30px;
    padding: 0 8px;
    font-size: 13px;
    max-width: 180px;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    color: var(--text-2);
    padding: 0 4px;
  }
  .nowrap {
    white-space: nowrap;
  }
  .device {
    max-width: 160px;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .domain {
    width: 100%;
    max-width: 0;
  }
  .domain span {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .mono {
    font-size: 12px;
  }
  .outcome {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
  }
  .outcome i {
    width: 8px;
    height: 8px;
    border-radius: 2px;
  }
  .row {
    animation: arrive 1.2s ease-out;
  }
  @keyframes arrive {
    from {
      background: var(--accent-wash);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .row {
      animation: none;
    }
  }
  @media (max-width: 560px) {
    .hide-sm {
      display: none;
    }
    .device {
      max-width: 84px;
    }
    td,
    th {
      padding-left: 4px;
      padding-right: 4px;
    }
  }
</style>
