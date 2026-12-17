<script>
  import { post } from '../lib/api.js';
  import { session } from '../lib/state.svelte.js';
  import Logo from '../components/Logo.svelte';

  let token = $state('');
  let error = $state('');
  let busy = $state(false);

  async function signIn(e) {
    e.preventDefault();
    busy = true;
    error = '';
    try {
      await post('/session', { token: token.trim() });
      session.signedIn = true;
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }
</script>

<main>
  <form onsubmit={signIn}>
    <Logo size={52} />
    <h1>Hydrai</h1>
    <p class="muted">Many heads. One mind.</p>
    <label class="field">
      <span>Admin token</span>
      <input class="input mono" type="password" bind:value={token} autocomplete="current-password" required />
      <small>It’s <code>HYDRAI_ADMIN_TOKEN</code> in the <code>.env</code> file next to your compose file.</small>
    </label>
    {#if error}<p class="err">{error}</p>{/if}
    <button class="btn primary block" disabled={busy || !token.trim()}>{busy ? 'Signing in…' : 'Sign in'}</button>
  </form>
</main>

<style>
  main {
    min-height: 100dvh;
    display: grid;
    place-items: center;
    padding: 24px;
  }
  form {
    width: min(380px, 100%);
    display: grid;
    gap: 16px;
    justify-items: start;
  }
  h1 {
    font-size: 34px;
    margin-top: 6px;
  }
  form > p {
    margin-top: -12px;
  }
  .field {
    width: 100%;
  }
  .block {
    margin-top: 4px;
  }
</style>
