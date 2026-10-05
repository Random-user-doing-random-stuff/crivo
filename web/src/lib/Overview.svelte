<script lang="ts">
  import { api, type Device, type DomainCount, type Summary } from './api'
  import ActivityChart from './ActivityChart.svelte'
  import DomainTable from './DomainTable.svelte'
  import StatTiles from './StatTiles.svelte'
  import { count, percent } from './format'
  import { view } from './session.svelte'

  let summary = $state<Summary | null>(null)
  let blocked: DomainCount[] = $state([])
  let devices: Device[] = $state([])
  let loading = $state(false)
  let error = $state('')

  async function load(hours: number) {
    loading = true
    try {
      ;[summary, blocked, devices] = await Promise.all([
        api.summary(hours),
        api.topBlocked(hours, 10),
        api.devices(hours),
      ])
      error = ''
    } catch (e) {
      error = e instanceof Error ? e.message : String(e)
    } finally {
      loading = false
    }
  }

  // Reload when the range changes, and every 30 seconds.
  $effect(() => {
    const hours = view.hours
    load(hours)
    const timer = setInterval(() => load(hours), 30_000)
    return () => clearInterval(timer)
  })

  let tiles = $derived(
    summary
      ? [
          { label: 'Queries', value: count(summary.queries), note: `${count(summary.failed)} failed upstream` },
          { label: 'Blocked', value: percent(summary.blocked, summary.queries), note: `${count(summary.blocked)} queries` },
          { label: 'Answered from cache', value: percent(summary.cached, summary.queries), note: `${count(summary.cached)} queries` },
          { label: 'Devices', value: count(summary.devices), note: 'seen in this period' },
        ]
      : [],
  )
</script>

{#if error}<p class="error" role="alert">{error}</p>{/if}

{#if summary}
  <div class="stack" class:refreshing={loading}>
    <StatTiles items={tiles} />

    <section class="card">
      <div class="card-title"><h2>Activity</h2></div>
      <ActivityChart series={summary.series} />
    </section>

    <div class="split">
      <section class="card">
        <div class="card-title"><h2>Top blocked domains</h2></div>
        <DomainTable rows={blocked} blocked showDevices empty="Nothing blocked in this period." />
      </section>

      <section class="card">
        <div class="card-title">
          <h2>Most active devices</h2>
          <a href="#/devices">All devices</a>
        </div>
        {#if devices.length === 0}
          <p class="empty">No queries in this period.</p>
        {:else}
          <ul class="devices">
            {#each devices.slice(0, 6) as d (d.client)}
              <li>
                <a href={`#/devices/${encodeURIComponent(d.client)}`}>
                  <span class="who">
                    <span class="name">{d.name ?? d.client}</span>
                    {#if d.name}<span class="mono muted">{d.client}</span>{/if}
                  </span>
                  <span class="nums">
                    <span>{count(d.queries)}</span>
                    <span class="muted">{percent(d.blocked, d.queries)} blocked</span>
                  </span>
                </a>
              </li>
            {/each}
          </ul>
        {/if}
      </section>
    </div>
  </div>
{:else if !error}
  <p class="empty">Loading…</p>
{/if}

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 16px;
    transition: opacity 150ms;
  }
  .refreshing {
    opacity: 0.85;
  }
  .split {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
    gap: 16px;
  }
  .devices {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .devices li + li {
    border-top: 1px solid var(--grid);
  }
  .devices a {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    padding: 10px 0;
    color: inherit;
    text-decoration: none;
  }
  .devices a:hover .name {
    color: var(--accent-ink);
  }
  .who,
  .nums {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .nums {
    align-items: flex-end;
    font-variant-numeric: tabular-nums;
    font-size: 14px;
    white-space: nowrap;
  }
  .name {
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .who .mono {
    font-size: 12px;
  }
  .nums .muted {
    font-size: 12px;
  }
</style>
