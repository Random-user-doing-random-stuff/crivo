<script lang="ts">
  import { api, type Device } from './api'
  import { ago, exact, percent } from './format'
  import { view } from './session.svelte'

  let devices: Device[] = $state([])
  let loaded = $state(false)
  let error = $state('')

  async function load(hours: number) {
    try {
      devices = await api.devices(hours)
      loaded = true
      error = ''
    } catch (e) {
      error = e instanceof Error ? e.message : String(e)
    }
  }

  $effect(() => {
    load(view.hours)
  })
</script>

{#if error}<p class="error" role="alert">{error}</p>{/if}

<section class="card">
  <div class="card-title">
    <h2>Devices</h2>
    <span class="muted">{devices.length} seen</span>
  </div>
  {#if loaded && devices.length === 0}
    <p class="empty">No device has made a query in this period.</p>
  {:else}
    <div class="table-scroll">
      <table>
        <thead>
          <tr>
            <th>Device</th>
            <th class="num">Queries</th>
            <th class="num">Blocked</th>
            <th class="num hide-sm">Last seen</th>
          </tr>
        </thead>
        <tbody>
          {#each devices as d (d.client)}
            <tr>
              <td>
                <a class="device" href={`#/devices/${encodeURIComponent(d.client)}`}>
                  <span class="name">{d.name ?? 'Unnamed device'}</span>
                  <span class="mono muted">{d.client}</span>
                </a>
              </td>
              <td class="num">{exact(d.queries)}</td>
              <td class="num">
                {percent(d.blocked, d.queries)}
                <span class="muted small">({exact(d.blocked)})</span>
              </td>
              <td class="num hide-sm muted">{ago(d.last_seen)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>

<style>
  .device {
    display: flex;
    flex-direction: column;
    text-decoration: none;
    color: inherit;
  }
  .device:hover .name {
    color: var(--accent-ink);
  }
  .name {
    font-weight: 500;
  }
  .device .mono {
    font-size: 12px;
  }
  .small {
    font-size: 12px;
  }
  td.num {
    white-space: nowrap;
  }
  @media (max-width: 560px) {
    .hide-sm {
      display: none;
    }
  }
</style>
