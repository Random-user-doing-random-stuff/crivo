<script lang="ts">
  import { api, type DeviceDetail } from './api'
  import ActivityChart from './ActivityChart.svelte'
  import CompanyList from './CompanyList.svelte'
  import DomainTable from './DomainTable.svelte'
  import StatTiles from './StatTiles.svelte'
  import { ago, count, percent } from './format'
  import { view } from './session.svelte'

  let { client }: { client: string } = $props()

  let detail = $state<DeviceDetail | null>(null)
  let error = $state('')
  let editing = $state(false)
  let name = $state('')
  let saving = $state(false)

  async function load(hours: number) {
    try {
      detail = await api.device(client, hours)
      error = ''
    } catch (e) {
      detail = null
      error = e instanceof Error ? e.message : String(e)
    }
  }

  $effect(() => {
    load(view.hours)
  })

  function startEdit() {
    name = detail?.device.name ?? ''
    editing = true
  }

  async function save(e: SubmitEvent) {
    e.preventDefault()
    saving = true
    try {
      if (name.trim()) await api.renameDevice(client, name)
      else await api.clearDeviceName(client)
      editing = false
      await load(view.hours)
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      saving = false
    }
  }

  let tiles = $derived(
    detail
      ? [
          { label: 'Queries', value: count(detail.device.queries) },
          { label: 'Blocked', value: percent(detail.device.blocked, detail.device.queries), note: `${count(detail.device.blocked)} queries` },
          { label: 'Last seen', value: ago(detail.device.last_seen) },
        ]
      : [],
  )
</script>

<a class="back" href="#/devices">← All devices</a>

<header>
  {#if editing}
    <form class="rename" onsubmit={save}>
      <label class="sr-only" for="device-name">Device name</label>
      <!-- svelte-ignore a11y_autofocus -->
      <input id="device-name" class="input" bind:value={name} maxlength="64" placeholder="e.g. Living room TV" autofocus />
      <button class="btn primary" type="submit" disabled={saving}>Save</button>
      <button class="btn ghost" type="button" onclick={() => (editing = false)}>Cancel</button>
    </form>
  {:else}
    <div class="title">
      <h1>{detail?.device.name ?? 'Unnamed device'}</h1>
      <button class="btn small" onclick={startEdit}>{detail?.device.name ? 'Rename' : 'Name it'}</button>
      <a class="btn small primary" href={`#/devices/${encodeURIComponent(client)}/report`}>Weekly report</a>
    </div>
  {/if}
  <p class="mono muted">{client}</p>
</header>

{#if error}<p class="error" role="alert">{error}</p>{/if}

{#if detail}
  <div class="stack">
    <StatTiles items={tiles} />
    <section class="card">
      <div class="card-title"><h2>Activity</h2></div>
      <ActivityChart series={detail.series} />
    </section>
    <section class="card">
      <div class="card-title"><h2>Who tracks this device</h2></div>
      <CompanyList rows={detail.companies} />
    </section>
    <div class="split">
      <section class="card">
        <div class="card-title"><h2>Trackers and ads blocked</h2></div>
        <DomainTable rows={detail.top_blocked} blocked empty="Nothing blocked for this device." />
      </section>
      <section class="card">
        <div class="card-title"><h2>Most queried domains</h2></div>
        <DomainTable rows={detail.top_domains} />
      </section>
    </div>
  </div>
{/if}

<style>
  .back {
    display: block;
    width: max-content;
    font-size: 14px;
    text-decoration: none;
    margin-bottom: 12px;
  }
  header {
    margin-bottom: 20px;
  }
  header p {
    margin: 4px 0 0;
  }
  .title {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  h1 {
    font-size: 24px;
  }
  .rename {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .rename .input {
    flex: 1 1 220px;
    max-width: 360px;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .split {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
    gap: 16px;
  }
</style>
