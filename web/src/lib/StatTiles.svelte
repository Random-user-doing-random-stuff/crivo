<script lang="ts">
  // A row of headline numbers: label, value, and an optional note.
  let { items }: { items: { label: string; value: string; note?: string }[] } = $props()
</script>

<div class="tiles">
  {#each items as item (item.label)}
    <div class="card tile">
      <div class="label">{item.label}</div>
      <div class="value">{item.value}</div>
      {#if item.note}<div class="note">{item.note}</div>{/if}
    </div>
  {/each}
</div>

<style>
  .tiles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
    gap: 16px;
  }
  .tile {
    padding: 16px 20px;
  }
  .label {
    color: var(--text-2);
    font-size: 13px;
  }
  .value {
    font-size: 30px;
    font-weight: 600;
    letter-spacing: -0.02em;
    line-height: 1.2;
    margin-top: 4px;
  }
  .note {
    color: var(--text-3);
    font-size: 13px;
    margin-top: 2px;
  }
</style>
