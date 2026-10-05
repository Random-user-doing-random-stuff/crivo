<script lang="ts">
  import { api } from './lib/api'
  import DeviceView from './lib/DeviceView.svelte'
  import Devices from './lib/Devices.svelte'
  import ListsView from './lib/ListsView.svelte'
  import Credit from './lib/Credit.svelte'
  import ReportView from './lib/ReportView.svelte'
  import TrackersView from './lib/TrackersView.svelte'
  import LiveView from './lib/LiveView.svelte'
  import Login from './lib/Login.svelte'
  import Overview from './lib/Overview.svelte'
  import { parseRoute, ranges, session, view } from './lib/session.svelte'

  let route = $state(parseRoute(location.hash))
  $effect(() => {
    const onHash = () => (route = parseRoute(location.hash))
    window.addEventListener('hashchange', onHash)
    return () => window.removeEventListener('hashchange', onHash)
  })

  // Is there already a session cookie?
  api.session().then(
    () => (session.status = 'in'),
    () => (session.status = 'out'),
  )

  // Company names on every page may come from DuckDuckGo's data, which must
  // be credited (CC BY-NC-SA); the footer does that on every page.
  let duckduckgo = $state(false)
  $effect(() => {
    if (session.status === 'in') api.trackerData().then((d) => (duckduckgo = d.duckduckgo), () => {})
  })

  // Theme: follow the system unless the viewer picked one. Remembered in
  // this browser only.
  type Theme = 'system' | 'light' | 'dark'
  let theme: Theme = $state(readTheme())
  function readTheme(): Theme {
    try {
      const t = localStorage.getItem('crivo-theme')
      return t === 'light' || t === 'dark' ? t : 'system'
    } catch {
      return 'system'
    }
  }
  $effect(() => {
    if (theme === 'system') document.documentElement.removeAttribute('data-theme')
    else document.documentElement.setAttribute('data-theme', theme)
    try {
      localStorage.setItem('crivo-theme', theme)
    } catch {
      // Storage unavailable (private window); the choice lasts this visit.
    }
  })
  const nextTheme: Record<Theme, Theme> = { system: 'light', light: 'dark', dark: 'system' }
  const themeLabel: Record<Theme, string> = { system: 'Theme: system', light: 'Theme: light', dark: 'Theme: dark' }

  async function logout() {
    await api.logout().catch(() => {})
    session.status = 'out'
  }

  const tabs = [
    { page: 'overview', href: '#/', label: 'Overview' },
    { page: 'live', href: '#/live', label: 'Live' },
    { page: 'devices', href: '#/devices', label: 'Devices' },
    { page: 'trackers', href: '#/trackers', label: 'Trackers' },
    { page: 'lists', href: '#/lists', label: 'Lists' },
  ] as const
  let current = $derived(route.page === 'device' || route.page === 'report' ? 'devices' : route.page)
</script>

{#if session.status === 'out'}
  <Login />
{:else if session.status === 'in'}
  <header class="top no-print">
    <div class="bar">
      <a class="brand" href="#/">
        <img src="/favicon.svg" alt="" width="28" height="28" />
        <span>Crivo</span>
      </a>
      <nav aria-label="Main">
        {#each tabs as tab (tab.page)}
          <a href={tab.href} aria-current={current === tab.page ? 'page' : undefined}>{tab.label}</a>
        {/each}
      </nav>
      <div class="end">
        <button class="btn ghost small" onclick={() => (theme = nextTheme[theme])} title={themeLabel[theme]}>
          <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            {#if theme === 'light'}
              <circle cx="12" cy="12" r="4" /><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
            {:else if theme === 'dark'}
              <path d="M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8Z" />
            {:else}
              <rect x="3" y="4" width="18" height="12" rx="2" /><path d="M8 20h8M12 16v4" />
            {/if}
          </svg>
          <span class="sr-only">{themeLabel[theme]}</span>
        </button>
        <button class="btn ghost small" onclick={logout} title="Sign out">
          <svg class="icon-sm" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9" />
          </svg>
          <span class="label-lg">Sign out</span>
        </button>
      </div>
    </div>
  </header>

  <main>
    {#if route.page !== 'lists' && route.page !== 'live' && route.page !== 'report'}
      <div class="filters" role="group" aria-label="Time range">
        {#each ranges as r (r.hours)}
          <button class:selected={view.hours === r.hours} aria-pressed={view.hours === r.hours} onclick={() => (view.hours = r.hours)}>
            Last {r.label}
          </button>
        {/each}
      </div>
    {/if}

    {#if route.page === 'overview'}
      <Overview />
    {:else if route.page === 'trackers'}
      <TrackersView />
    {:else if route.page === 'report'}
      {#key route.client}
        <ReportView client={route.client} />
      {/key}
    {:else if route.page === 'live'}
      <LiveView />
    {:else if route.page === 'devices'}
      <Devices />
    {:else if route.page === 'device'}
      {#key route.client}
        <DeviceView client={route.client} />
      {/key}
    {:else}
      <ListsView />
    {/if}
    {#if route.page !== 'report'}
      <footer class="no-print"><Credit {duckduckgo} /></footer>
    {/if}
  </main>
{/if}

<style>
  .top {
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    position: sticky;
    top: 0;
    z-index: 10;
  }
  .bar {
    max-width: 1120px;
    margin: 0 auto;
    padding: 0 16px;
    height: 56px;
    display: flex;
    align-items: center;
    gap: 24px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    font-weight: 650;
    font-size: 17px;
    color: inherit;
    text-decoration: none;
  }
  .brand img {
    border-radius: 7px;
  }
  nav {
    display: flex;
    gap: 4px;
    height: 100%;
  }
  nav a {
    display: flex;
    align-items: center;
    padding: 0 10px;
    color: var(--text-2);
    text-decoration: none;
    font-weight: 500;
    font-size: 14px;
    border-bottom: 2px solid transparent;
    margin-bottom: -1px;
  }
  nav a:hover {
    color: var(--text);
  }
  nav a[aria-current='page'] {
    color: var(--text);
    border-bottom-color: var(--accent);
  }
  .end {
    margin-left: auto;
    display: flex;
    gap: 4px;
  }
  main {
    max-width: 1120px;
    margin: 0 auto;
    padding: 20px 16px 48px;
  }
  .filters {
    display: flex;
    width: max-content;
    background: var(--surface-2);
    border-radius: 9px;
    padding: 3px;
    margin-bottom: 16px;
  }
  .filters button {
    border: 0;
    background: transparent;
    padding: 5px 12px;
    border-radius: 7px;
    font-size: 13px;
    font-weight: 500;
    color: var(--text-2);
    cursor: pointer;
  }
  .filters button.selected {
    background: var(--surface);
    color: var(--text);
    box-shadow: 0 1px 2px rgb(0 0 0 / 0.08);
  }
  .icon-sm {
    display: none;
  }
  @media (max-width: 560px) {
    .icon-sm {
      display: block;
    }
    .label-lg {
      position: absolute;
      width: 1px;
      height: 1px;
      overflow: hidden;
      clip: rect(0 0 0 0);
    }
    .bar {
      gap: 8px;
    }
    .brand span {
      display: none;
    }
    nav a {
      padding: 0 6px;
      white-space: nowrap;
    }
    /* Five tabs don't fit a phone; let them scroll sideways. */
    nav {
      gap: 0;
      flex: 1;
      min-width: 0;
      overflow-x: auto;
      scrollbar-width: none;
    }
    .end :global(.btn) {
      padding: 0 6px;
    }
  }
</style>
