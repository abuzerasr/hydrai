<script>
  // "Can use desks" for one key: an app at the front door, an agent's key, any key.
  import { get, put } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import Toggle from './Toggle.svelte';
  let { keyId, name } = $props();
  let on = $state(false);
  let error = $state('');

  $effect(() => {
    get('/desks/keys').then((r) => (on = r.keys.includes(keyId)), (e) => (error = e.message));
  });
  async function set(v) {
    error = '';
    try {
      await put(`/desks/keys/${keyId}`, { on: v });
      on = v;
      toast(v ? `${name} can use desks` : `${name} can’t use desks now`);
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="onoff">
  <div>
    <strong>Can use desks</strong>
    <p class="muted">It can read and add to your work desks, so you can go on in another app. Leave it off for agents that shouldn’t see your other work.</p>
    {#if error}<p class="err">{error}</p>{/if}
  </div>
  <Toggle checked={on} label="Can use desks" onchange={set} />
</div>

<style>
  .onoff {
    display: flex;
    gap: 14px;
    align-items: flex-start;
    justify-content: space-between;
  }
  p {
    margin: 4px 0 0;
  }
</style>
