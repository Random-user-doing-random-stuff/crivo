<script lang="ts">
  import { api, type CompanyCount } from './api'
  import CompanyList from './CompanyList.svelte'
  import Credit from './Credit.svelte'
  import StatTiles from './StatTiles.svelte'
  import { count, percent } from './format'
  import { view } from './session.svelte'

  let rows = $state<CompanyCount[]>([])
  let duckduckgo = $state(false)
  let loaded = $state(false)
  let error = $state('')

  async function load(hours: number) {
    try {
      const res = await api.companies(hours)
      rows = res.companies
      duckduckgo = res.duckduckgo
      loaded = true
      error = ''
    } catch (e) {
      error = e instanceof Error ? e.message : String(e)
    }
  }

  $effect(() => {
    load(view.hours)
  })

  let total = $derived(rows.reduce((s, c) => s + c.queries, 0))
  let blocked = $derived(rows.reduce((s, c) => s + c.blocked, 0))
  let tiles = $derived([
    { label: 'Tracking companies', value: count(rows.length), note: 'contacted in this period' },
    { label: 'Queries to trackers', value: count(total) },
    { label: 'Blocked', value: percent(blocked, total), note: `${count(blocked)} queries` },
  ])
</script>

{#if error}<p class="error" role="alert">{error}</p>{/if}

{#if loaded}
  <div class="stack">
    <StatTiles items={tiles} />
    <section class="card">
      <div class="card-title">
        <h2>Who your devices talk to</h2>
        <span class="legend" aria-hidden="true">
          <span><i style="background: var(--blocked)"></i>Blocked</span>
          <span><i style="background: var(--allowed)"></i>Allowed</span>
        </span>
      </div>
      <CompanyList {rows} showDevices />
      <Credit {duckduckgo} />
    </section>
  </div>
{:else if !error}
  <p class="empty">Loading…</p>
{/if}

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .legend {
    display: flex;
    gap: 14px;
    font-size: 13px;
    color: var(--text-2);
  }
  .legend span {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .legend i {
    width: 10px;
    height: 10px;
    border-radius: 3px;
  }
</style>
