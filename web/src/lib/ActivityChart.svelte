<script lang="ts">
  // Stacked columns of allowed and blocked queries over time. Marks follow
  // the dataviz specs: columns at most 24px wide, a 2px surface gap between
  // the two segments, a 4px rounded data-end and a square baseline,
  // hairline grid. Hover or focus a column for its numbers; the table view
  // holds every value without hovering.
  import type { Bucket } from './api'
  import { exact, time, dayTime } from './format'

  let { series }: { series: Bucket[] } = $props()

  const height = 220
  const m = { top: 10, right: 2, bottom: 26, left: 46 }
  const HOUR = 3_600_000

  let width = $state(0)
  let active = $state<number | null>(null)
  let showTable = $state(false)

  let innerW = $derived(Math.max(0, width - m.left - m.right))
  const innerH = height - m.top - m.bottom
  let step = $derived(series.length > 1 ? series[1].start - series[0].start : HOUR)
  let scale = $derived(niceScale(Math.max(0, ...series.map((b) => b.queries))))
  let band = $derived(series.length ? innerW / series.length : 0)
  let barW = $derived(Math.max(2, Math.min(24, band * 0.62)))
  let labelEvery = $derived(Math.max(1, Math.ceil(64 / Math.max(band, 1))))

  /** Round tick steps (1, 2, 5 × 10^n) and a top that is a whole step. */
  function niceScale(max: number) {
    const raw = Math.max(max, 1) / 4
    const exp = 10 ** Math.floor(Math.log10(raw))
    const f = raw / exp
    const tick = Math.max(1, (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * exp)
    const top = Math.max(tick, Math.ceil(Math.max(max, 1) / tick) * tick)
    const ticks: number[] = []
    for (let t = 0; t <= top; t += tick) ticks.push(t)
    return { top, ticks }
  }

  const y = (v: number) => innerH - (v / scale.top) * innerH

  /** A column segment with a rounded top and a square bottom. */
  function roundedTop(x: number, top: number, w: number, h: number) {
    const r = Math.min(4, h, w / 2)
    return `M${x},${top + h}V${top + r}Q${x},${top} ${x + r},${top}H${x + w - r}Q${x + w},${top} ${x + w},${top + r}V${top + h}Z`
  }

  function segments(b: Bucket, i: number) {
    const x = i * band + (band - barW) / 2
    const allowed = b.queries - b.blocked
    const minH = (v: number, h: number) => (v > 0 ? Math.max(h, 1.5) : 0)
    const allowedH = minH(allowed, (allowed / scale.top) * innerH)
    let blockedH = minH(b.blocked, (b.blocked / scale.top) * innerH)
    const allowedTop = innerH - allowedH
    // The 2px surface gap comes out of the upper segment.
    const gap = allowedH > 0 && blockedH > 0 ? 2 : 0
    blockedH = Math.max(blockedH - gap, b.blocked > 0 ? 1 : 0)
    const blockedTop = allowedTop - gap - blockedH
    return {
      allowed:
        allowedH > 0
          ? blockedH > 0
            ? `M${x},${innerH}V${allowedTop}H${x + barW}V${innerH}Z`
            : roundedTop(x, allowedTop, barW, allowedH)
          : '',
      blocked: blockedH > 0 ? roundedTop(x, blockedTop, barW, blockedH) : '',
    }
  }

  function xLabel(b: Bucket, i: number): string | null {
    const d = new Date(b.start)
    if (step >= 6 * HOUR) {
      // One label per day, on its first bucket.
      return d.getHours() < step / HOUR ? d.toLocaleDateString([], { weekday: 'short' }) : null
    }
    return i % labelEvery === 0 ? time(b.start) : null
  }

  function rangeLabel(b: Bucket) {
    return step >= 6 * HOUR
      ? `${dayTime(b.start)} – ${time(b.start + step)}`
      : `${time(b.start)} – ${time(b.start + step)}`
  }

  let total = $derived(series.reduce((s, b) => s + b.queries, 0))
  let totalBlocked = $derived(series.reduce((s, b) => s + b.blocked, 0))
  let tipLeft = $derived(
    active === null ? 0 : Math.min(Math.max(m.left + (active + 0.5) * band, 90), Math.max(width - 90, 90)),
  )
</script>

<div class="head">
  <div class="legend" aria-hidden="true">
    <span><i class="swatch" style="background: var(--allowed)"></i>Allowed</span>
    <span><i class="swatch" style="background: var(--blocked)"></i>Blocked</span>
  </div>
  <button class="btn ghost small" onclick={() => (showTable = !showTable)} aria-pressed={showTable}>
    {showTable ? 'Chart' : 'Table'}
  </button>
</div>

{#if showTable}
  <div class="table-scroll tablebox">
    <table>
      <thead>
        <tr><th>Time</th><th class="num">Allowed</th><th class="num">Blocked</th><th class="num">Total</th></tr>
      </thead>
      <tbody>
        {#each series.toReversed() as b (b.start)}
          <tr>
            <td>{rangeLabel(b)}</td>
            <td class="num">{exact(b.queries - b.blocked)}</td>
            <td class="num">{exact(b.blocked)}</td>
            <td class="num">{exact(b.queries)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{:else}
  <div class="chart" bind:clientWidth={width}>
    {#if width > 0}
      <svg
        {width}
        {height}
        role="img"
        aria-label={`${exact(total)} queries in this period, ${exact(totalBlocked)} blocked`}
      >
        <g transform={`translate(${m.left},${m.top})`}>
          {#each scale.ticks as t (t)}
            <line class="grid" x1="0" x2={innerW} y1={y(t)} y2={y(t)} />
            <text class="tick" x="-10" y={y(t)} dy="0.32em" text-anchor="end">{exact(t)}</text>
          {/each}
          {#each series as b, i (b.start)}
            {@const s = segments(b, i)}
            <g class="col" class:dim={active !== null && active !== i}>
              {#if s.allowed}<path d={s.allowed} fill="var(--allowed)" />{/if}
              {#if s.blocked}<path d={s.blocked} fill="var(--blocked)" />{/if}
            </g>
            {@const label = xLabel(b, i)}
            {#if label}
              <text class="tick" x={(i + 0.5) * band} y={innerH + 18} text-anchor="middle">{label}</text>
            {/if}
          {/each}
          {#each series as b, i (b.start)}
            <rect
              class="hit"
              x={i * band}
              y="0"
              width={band}
              height={innerH}
              role="button"
              tabindex="0"
              aria-label={`${rangeLabel(b)}: ${b.queries - b.blocked} allowed, ${b.blocked} blocked`}
              onpointerenter={() => (active = i)}
              onpointerleave={() => (active = null)}
              onfocus={() => (active = i)}
              onblur={() => (active = null)}
            />
          {/each}
        </g>
      </svg>
      {#if active !== null && series[active]}
        {@const b = series[active]}
        <div class="tip" style={`left:${tipLeft}px`}>
          <div class="tip-head">{rangeLabel(b)}</div>
          <div class="row"><i class="key" style="background: var(--blocked)"></i><strong>{exact(b.blocked)}</strong><span>Blocked</span></div>
          <div class="row"><i class="key" style="background: var(--allowed)"></i><strong>{exact(b.queries - b.blocked)}</strong><span>Allowed</span></div>
          <div class="row total"><strong>{exact(b.queries)}</strong><span>Total</span></div>
        </div>
      {/if}
    {/if}
  </div>
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin: -4px 0 8px;
  }
  .legend {
    display: flex;
    gap: 16px;
    font-size: 13px;
    color: var(--text-2);
  }
  .legend span {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .swatch {
    width: 10px;
    height: 10px;
    border-radius: 3px;
  }
  .chart {
    position: relative;
    height: 220px;
  }
  svg {
    display: block;
    overflow: visible;
  }
  .grid {
    stroke: var(--grid);
    stroke-width: 1;
    shape-rendering: crispEdges;
  }
  .tick {
    fill: var(--text-3);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
  }
  .col {
    transition: opacity 120ms;
  }
  .col.dim {
    opacity: 0.4;
  }
  .hit {
    fill: transparent;
    cursor: default;
  }
  .hit:focus-visible {
    outline: none;
    stroke: var(--accent);
    stroke-width: 1.5;
  }
  .tip {
    position: absolute;
    top: 0;
    transform: translateX(-50%);
    pointer-events: none;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 8px;
    box-shadow: 0 4px 16px rgb(0 0 0 / 0.12);
    padding: 8px 12px;
    font-size: 13px;
    min-width: 150px;
    z-index: 2;
  }
  .tip-head {
    color: var(--text-3);
    font-size: 12px;
    margin-bottom: 4px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .row strong {
    font-variant-numeric: tabular-nums;
    min-width: 3ch;
  }
  .row span {
    color: var(--text-2);
  }
  .row.total {
    border-top: 1px solid var(--grid);
    margin-top: 4px;
    padding-top: 4px;
    padding-left: 20px;
  }
  .key {
    width: 12px;
    height: 2px;
    border-radius: 1px;
  }
  .tablebox {
    max-height: 220px;
    overflow-y: auto;
  }
</style>
