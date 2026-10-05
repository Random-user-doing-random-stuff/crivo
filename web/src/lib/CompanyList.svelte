<script lang="ts">
  // Tracking companies, busiest first. Each row shows how many queries went
  // to the company and what share Crivo blocked (orange) versus let through
  // (blue), plus what its trackers collect when known.
  import type { CompanyCount } from './api'
  import { exact, percent, signal } from './format'

  let {
    rows,
    showDevices = false,
    empty = 'No known tracking companies in this period.',
  }: { rows: CompanyCount[]; showDevices?: boolean; empty?: string } = $props()

  /** Chips shown before "+N more"; the full list is in the tooltip. */
  const SHOWN = 8
</script>

{#if rows.length === 0}
  <p class="empty">{empty}</p>
{:else}
  <ul class="companies">
    {#each rows as c (c.company)}
      <li>
        <div class="top">
          <span class="name">{c.company}</span>
          <span class="nums">
            {#if showDevices}<span class="muted">{c.devices} {c.devices === 1 ? 'device' : 'devices'} ·</span>{/if}
            <span>{exact(c.queries)}</span>
            <span class="muted">· {percent(c.blocked, c.queries)} blocked</span>
          </span>
        </div>
        <div
          class="share"
          role="img"
          aria-label={`${exact(c.blocked)} of ${exact(c.queries)} queries blocked`}
        >
          {#if c.blocked > 0}<i class="b" style={`flex-grow:${c.blocked}`}></i>{/if}
          {#if c.queries > c.blocked}<i class="a" style={`flex-grow:${c.queries - c.blocked}`}></i>{/if}
        </div>
        <div class="meta">
          <span class="domains">{c.domains.join(', ')}</span>
          {#if c.collects.length}
            <span class="collects" title={c.collects.map(signal).join(', ')}>
              Collects:
              {#each c.collects.slice(0, SHOWN) as s (s)}<span class="chip">{signal(s)}</span>{/each}
              {#if c.collects.length > SHOWN}<span class="more">+{c.collects.length - SHOWN} more</span>{/if}
            </span>
          {/if}
        </div>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .companies {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  li {
    padding: 12px 0;
    border-top: 1px solid var(--grid);
  }
  li:first-child {
    border-top: 0;
    padding-top: 0;
  }
  .top {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 12px;
  }
  .name {
    font-weight: 600;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .nums {
    font-size: 14px;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .share {
    display: flex;
    gap: 2px;
    height: 6px;
    margin: 8px 0 6px;
  }
  .share i {
    border-radius: 3px;
    min-width: 3px;
  }
  .share .b {
    background: var(--blocked);
  }
  .share .a {
    background: var(--allowed);
  }
  .meta {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 12px;
    color: var(--text-3);
  }
  .domains {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .collects {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    align-items: center;
  }
  .more {
    color: var(--text-3);
  }
  .chip {
    color: var(--text-2);
    background: var(--surface-2);
    border-radius: 999px;
    padding: 0 8px;
  }
</style>
