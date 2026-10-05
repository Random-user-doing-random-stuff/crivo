<script lang="ts">
  import { api, type Lists } from './api'
  import { ago, count, exact } from './format'

  const SUGGESTED = 'https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts'

  let lists = $state<Lists | null>(null)
  let error = $state('')
  let url = $state('')
  let domain = $state('')
  let busy = $state<string | null>(null)

  async function load() {
    try {
      lists = await api.lists()
      error = ''
    } catch (e) {
      error = e instanceof Error ? e.message : String(e)
    }
  }

  $effect(() => {
    load()
  })

  /** Runs one change at a time, then reloads, showing any error. */
  async function act(key: string, change: () => Promise<unknown>) {
    busy = key
    error = ''
    try {
      await change()
      await load()
      return true
    } catch (e) {
      error = e instanceof Error ? e.message : String(e)
      return false
    } finally {
      busy = null
    }
  }

  async function addList(e: SubmitEvent) {
    e.preventDefault()
    if (await act('add', () => api.addList(url))) url = ''
  }

  async function allow(e: SubmitEvent) {
    e.preventDefault()
    if (await act('allow', () => api.allow(domain))) domain = ''
  }
</script>

{#if error}<p class="error" role="alert">{error}</p>{/if}

<div class="stack">
  <section class="card hero">
    <div>
      <div class="label">Domains blocked right now</div>
      <div class="value">{lists ? exact(lists.domains) : '–'}</div>
    </div>
    <p class="muted">
      Blocking a domain also blocks all its subdomains. Changes apply immediately, without a restart.
    </p>
  </section>

  <section class="card">
    <div class="card-title"><h2>Blocklists</h2></div>
    <form class="add" onsubmit={addList}>
      <label class="sr-only" for="list-url">Blocklist URL</label>
      <input id="list-url" class="input" type="url" placeholder="https://example.com/hosts.txt" bind:value={url} required />
      <button class="btn primary" type="submit" disabled={busy !== null || !url}>
        {busy === 'add' ? 'Downloading…' : 'Add list'}
      </button>
    </form>
    {#if lists && lists.urls.length === 0}
      <p class="hint muted">
        Lists in hosts format or with one domain per line work. A popular one:
        <button class="link" type="button" onclick={() => (url = SUGGESTED)}>StevenBlack unified hosts</button>.
      </p>
    {/if}

    {#if lists}
      <ul class="rows">
        {#each lists.urls as list (list.id)}
          <li class:off={!list.enabled}>
            <label class="switch">
              <input
                type="checkbox"
                role="switch"
                checked={list.enabled}
                disabled={busy !== null}
                aria-label={`Use ${list.url}`}
                onchange={(e) => act(`toggle-${list.id}`, () => api.setListEnabled(list.id, e.currentTarget.checked))}
              />
              <span aria-hidden="true"></span>
            </label>
            <div class="what">
              <span class="url" title={list.url}>{list.url}</span>
              {#if list.error}
                <span class="row-error">{list.error}</span>
              {:else}
                <span class="muted small">
                  {count(list.domains)} domains{list.updated_at ? ` · updated ${ago(list.updated_at)}` : ''}
                </span>
              {/if}
            </div>
            <div class="actions">
              <button class="btn small" disabled={busy !== null} onclick={() => act(`refresh-${list.id}`, () => api.refreshList(list.id))}>
                {busy === `refresh-${list.id}` ? 'Updating…' : 'Update'}
              </button>
              <button
                class="btn small ghost danger"
                disabled={busy !== null}
                onclick={() => confirm(`Remove ${list.url}?`) && act(`remove-${list.id}`, () => api.removeList(list.id))}
              >Remove</button>
            </div>
          </li>
        {/each}
        {#each lists.files as file (file)}
          <li>
            <span class="tag">config</span>
            <div class="what">
              <span class="url mono" title={file}>{file}</span>
              <span class="muted small">From crivo.toml; edit the config file to change it.</span>
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  </section>

  <section class="card">
    <div class="card-title"><h2>Allowlist</h2></div>
    <p class="muted intro">Allowed domains, and their subdomains, are never blocked, whatever the lists say.</p>
    <form class="add" onsubmit={allow}>
      <label class="sr-only" for="allow-domain">Domain to allow</label>
      <input id="allow-domain" class="input" placeholder="cdn.example.com" bind:value={domain} required />
      <button class="btn primary" type="submit" disabled={busy !== null || !domain}>Allow</button>
    </form>
    {#if lists}
      {#if lists.allowlist.length === 0}
        <p class="empty">Nothing allowed yet.</p>
      {:else}
        <ul class="chips">
          {#each lists.allowlist as entry (entry.domain)}
            <li>
              <span>{entry.domain}</span>
              {#if entry.from_config}
                <span class="tag">config</span>
              {:else}
                <button
                  class="x"
                  aria-label={`Stop allowing ${entry.domain}`}
                  disabled={busy !== null}
                  onclick={() => act(`disallow-${entry.domain}`, () => api.disallow(entry.domain))}
                >×</button>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    {/if}
  </section>
</div>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .hero {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 24px;
    flex-wrap: wrap;
  }
  .hero p {
    margin: 0;
    max-width: 420px;
    font-size: 14px;
  }
  .label {
    color: var(--text-2);
    font-size: 13px;
  }
  .value {
    font-size: 32px;
    font-weight: 600;
    letter-spacing: -0.02em;
  }
  .add {
    display: flex;
    gap: 8px;
  }
  .add .input {
    flex: 1;
  }
  .hint,
  .intro {
    font-size: 14px;
    margin: 10px 0 0;
  }
  .intro {
    margin: -6px 0 12px;
  }
  .link {
    border: 0;
    background: none;
    padding: 0;
    color: var(--accent-ink);
    text-decoration: underline;
    cursor: pointer;
  }
  .rows {
    list-style: none;
    margin: 16px 0 0;
    padding: 0;
  }
  .rows li {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 12px 0;
    border-top: 1px solid var(--grid);
  }
  .rows li.off .what {
    opacity: 0.55;
  }
  .what {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .url {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }
  .small {
    font-size: 13px;
  }
  .row-error {
    color: var(--danger);
    font-size: 13px;
  }
  .actions {
    display: flex;
    gap: 4px;
    flex: none;
  }
  .tag {
    flex: none;
    font-size: 11px;
    font-weight: 500;
    color: var(--text-2);
    background: var(--surface-2);
    border-radius: 999px;
    padding: 1px 8px;
  }
  .switch {
    position: relative;
    flex: none;
    width: 36px;
    height: 20px;
  }
  .switch input {
    position: absolute;
    inset: 0;
    opacity: 0;
    margin: 0;
    cursor: pointer;
  }
  .switch span {
    position: absolute;
    inset: 0;
    border-radius: 999px;
    background: var(--border);
    transition: background 150ms;
    pointer-events: none;
  }
  .switch span::after {
    content: '';
    position: absolute;
    top: 2px;
    left: 2px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: #fff;
    box-shadow: 0 1px 2px rgb(0 0 0 / 0.2);
    transition: transform 150ms;
  }
  .switch input:checked + span {
    background: var(--accent);
  }
  .switch input:checked + span::after {
    transform: translateX(16px);
  }
  .switch input:focus-visible + span {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .chips {
    list-style: none;
    margin: 4px 0 0;
    padding: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .chips li {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 3px 6px 3px 12px;
    font-size: 14px;
    max-width: 100%;
  }
  .chips li span:first-child {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .x {
    border: 0;
    background: none;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    cursor: pointer;
    color: var(--text-3);
    font-size: 16px;
    line-height: 1;
  }
  .x:hover {
    background: var(--surface-2);
    color: var(--text);
  }
  @media (max-width: 560px) {
    .add {
      flex-direction: column;
    }
    .rows li {
      flex-wrap: wrap;
    }
    .actions {
      width: 100%;
      justify-content: flex-end;
    }
  }
</style>
