<script lang="ts">
  // Required credit for DuckDuckGo's tracker data (CC BY-NC-SA 4.0).
  let { duckduckgo }: { duckduckgo: boolean } = $props()
</script>

<p class="credit">
  {#if duckduckgo}
    Tracker company data:
    <a href="https://github.com/duckduckgo/tracker-blocklists" target="_blank" rel="noreferrer">DuckDuckGo Tracker Blocklists</a>,
    licensed
    <a href="https://creativecommons.org/licenses/by-nc-sa/4.0/" target="_blank" rel="noreferrer">CC BY-NC-SA 4.0</a>,
    plus Crivo's own list of app and TV trackers.
  {:else}
    Tracker company data: Crivo's built-in list only. DuckDuckGo's lists will be used once they have downloaded.
  {/if}
</p>

<style>
  .credit {
    font-size: 12px;
    color: var(--text-3);
    margin: 16px 0 0;
  }
</style>
