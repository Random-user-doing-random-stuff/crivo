<script lang="ts">
  import { api } from './api'
  import { session } from './session.svelte'

  let password = $state('')
  let error = $state('')
  let busy = $state(false)

  async function submit(e: SubmitEvent) {
    e.preventDefault()
    busy = true
    error = ''
    try {
      await api.login(password)
      password = ''
      session.status = 'in'
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      busy = false
    }
  }
</script>

<main>
  <form class="card" onsubmit={submit}>
    <div class="brand">
      <img src="/favicon.svg" alt="" width="36" height="36" />
      <div>
        <h1>Crivo</h1>
        <p class="muted">DNS filter and privacy report</p>
      </div>
    </div>
    <label for="password">Password</label>
    <!-- svelte-ignore a11y_autofocus -->
    <input
      id="password"
      class="input"
      type="password"
      autocomplete="current-password"
      bind:value={password}
      required
      autofocus
    />
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    <button class="btn primary" type="submit" disabled={busy || !password}>
      {busy ? 'Signing in…' : 'Sign in'}
    </button>
  </form>
</main>

<style>
  main {
    min-height: 100vh;
    display: grid;
    place-items: center;
    padding: 16px;
  }
  form {
    width: min(360px, 100%);
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 28px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-bottom: 12px;
  }
  .brand img {
    border-radius: 9px;
  }
  h1 {
    font-size: 20px;
  }
  .brand p {
    margin: 0;
    font-size: 13px;
  }
  label {
    font-size: 13px;
    font-weight: 500;
    color: var(--text-2);
    margin-bottom: -6px;
  }
  .error {
    margin: 0;
  }
</style>
