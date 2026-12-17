<script>
  import { data, refresh, modelNames } from '../lib/data.svelte.js';
  import { compact, num, ago } from '../lib/format.js';
  import Sheet from '../components/Sheet.svelte';
  import KeyForm from '../components/KeyForm.svelte';
  import KeyReveal from '../components/KeyReveal.svelte';
  import Icon from '../components/Icon.svelte';
  import DeskSwitch from '../components/DeskSwitch.svelte';

  let open = $state(false);
  let editing = $state(null);
  let created = $state(null);

  function add() {
    editing = null;
    created = null;
    open = true;
  }
  function edit(k) {
    editing = k;
    created = null;
    open = true;
  }
  function limits(k) {
    const parts = [];
    if (k.rpm_limit) parts.push(`${num(k.rpm_limit)} a minute`);
    if (k.daily_token_limit) parts.push(`${compact(k.daily_token_limit)} tokens a day`);
    if (k.allowed_models.length) parts.push(`${k.allowed_models.length} ${k.allowed_models.length === 1 ? 'model' : 'models'}`);
    return parts.length ? parts.join(', ') : 'No limits';
  }
  function keyStatus(k) {
    if (!k.enabled) return { cls: '', text: 'Off' };
    if (k.expires_at && new Date(k.expires_at) < new Date()) return { cls: 'down', text: 'Expired' };
    return null;
  }
  const usage = $derived(Object.fromEntries((data.stats?.apps ?? []).map((a) => [a.key_id, a])));
  const firstModel = $derived(modelNames()[0] ?? 'provider/model');
</script>

<header class="pagehead">
  <h1>Keys</h1>
  <button class="btn primary" onclick={add}><Icon name="plus" size={18} />New key</button>
</header>
<p class="intro muted">One key per app. Each has its own limits and can be turned off without touching the others.</p>

{#if data.keys.length}
  <div class="list card">
    {#each data.keys as k (k.id)}
      {@const st = keyStatus(k)}
      {@const u = usage[k.id]}
      <button class="row" onclick={() => edit(k)}>
        <span class="grow">
          <span class="title">{k.name}</span>
          <span class="sub"><code>{k.prefix}…</code> {limits(k)}</span>
        </span>
        {#if st}<span class="pill {st.cls}">{st.text}</span>{/if}
        <span class="use">
          <strong>{u ? num(u.requests) : '0'}</strong>
          <span class="faint">{data.hours === 24 ? 'today' : 'this week'}</span>
        </span>
      </button>
    {/each}
  </div>
  <p class="foot faint">Keys are shown only once, when they’re made. Lost one? Make a new key and delete the old one.</p>
{:else}
  <div class="card empty">
    <p>No keys yet. Make one for each app that should use Hydrai: n8n, a bot, Claude Code on your laptop.</p>
    <button class="btn primary" onclick={add}><Icon name="plus" size={18} />Make a key</button>
  </div>
{/if}

<Sheet bind:open title={created ? 'Your new key' : editing ? editing.name : 'New key'}>
  {#if created}
    <KeyReveal secret={created.key} model={firstModel} ondone={() => (open = false)} />
  {:else}
    {#key editing}
      {#if editing}<div class="desk"><DeskSwitch keyId={editing.id} name={editing.name} /></div>{/if}
      <KeyForm key={editing} models={modelNames()}
        oncreated={(r) => { created = r; refresh('keys'); }}
        onsaved={() => { open = false; refresh('keys'); }} />
    {/key}
  {/if}
</Sheet>

<style>
  .use {
    display: grid;
    justify-items: end;
    font-size: 12.5px;
    min-width: 64px;
  }
  .use strong {
    font: 650 17px var(--display);
  }
  .sub code {
    margin-right: 6px;
  }
  .desk {
    margin-bottom: 18px;
  }
  .foot {
    font-size: 13px;
    margin: 10px 4px;
  }
</style>
