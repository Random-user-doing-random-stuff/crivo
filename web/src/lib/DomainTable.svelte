<script lang="ts">
  // Domains ranked by count, with a thin bar showing each one's share of the
  // top entry. `blocked` tables use the blocked series color for the bar.
  import type { DomainCount } from './api'
  import { exact } from './format'

  let {
    rows,
    blocked = false,
    showDevices = false,
    empty = 'Nothing in this period.',
  }: { rows: DomainCount[]; blocked?: boolean; showDevices?: boolean; empty?: string } = $props()

  let max = $derived(Math.max(1, ...rows.map((r) => r.queries)))
</script>

{#if rows.length === 0}
  <p class="empty">{empty}</p>
{:else}
  <div class="table-scroll">
    <table>
      <thead>
        <tr>
          <th>Domain</th>
          {#if showDevices}<th class="num">Devices</th>{/if}
          <th class="num">Queries</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as row (row.domain)}
          <tr>
            <td class="domain">
              <span class="name">
                <span class="text" title={row.domain}>{row.domain}</span>
                {#if !blocked && row.blocked > 0}<span class="badge">blocked</span>{/if}
              </span>
              {#if row.company}<span class="company">{row.company}</span>{/if}
              <span class="bar" aria-hidden="true">
                <i style={`width:${(row.queries / max) * 100}%; background: var(${blocked ? '--blocked' : '--allowed'})`}></i>
              </span>
            </td>
            {#if showDevices}<td class="num secondary">{row.devices}</td>{/if}
            <td class="num">{exact(row.queries)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<style>
  .domain {
    width: 100%;
    max-width: 0;
  }
  .name {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .company {
    display: block;
    font-size: 12px;
    color: var(--text-3);
  }
  .bar {
    display: block;
    height: 3px;
    margin-top: 6px;
    border-radius: 2px;
    background: var(--surface-2);
  }
  .bar i {
    display: block;
    height: 100%;
    border-radius: 2px;
  }
  .badge {
    flex: none;
    font-size: 11px;
    font-weight: 500;
    color: var(--text-2);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 0 7px;
  }
  td.num {
    white-space: nowrap;
  }
</style>
