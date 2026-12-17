<script>
  import { data, refresh, statOf } from '../lib/data.svelte.js';
  import { patch } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { health, healthWords, ms, compact, plainError } from '../lib/format.js';
  import Sheet from '../components/Sheet.svelte';
  import ProviderForm from '../components/ProviderForm.svelte';
  import Toggle from '../components/Toggle.svelte';
  import Icon from '../components/Icon.svelte';
  import Found from '../components/Found.svelte';

  let open = $state(false);
  let editing = $state(null);

  function add() {
    editing = null;
    open = true;
  }
  function edit(p) {
    editing = p;
    open = true;
  }
  async function setEnabled(p, v) {
    try {
      await patch(`/providers/${p.id}`, { enabled: v });
      toast(v ? `${p.name} is on` : `${p.name} is off; routes skip it`);
      refresh('providers');
    } catch (e) {
      toast(e.message, 'bad');
    }
  }
  function host(url) {
    try {
      return new URL(url).host;
    } catch {
      return url;
    }
  }
</script>

<header class="pagehead">
  <h1>Providers</h1>
  <button class="btn primary" onclick={add}><Icon name="plus" size={18} />Add</button>
</header>
<p class="intro muted">Where your models live. Hydrai keeps their keys and checks how they answer.</p>

<Found />

{#if data.providers.length}
  <div class="list card">
    {#each data.providers as p (p.id)}
      {@const st = statOf(p.name)}
      {@const h = health(st, p.enabled)}
      <div class="row prov">
        <button class="hit" onclick={() => edit(p)} aria-label="Edit {p.name}"></button>
        <span class="dot {h}"></span>
        <span class="grow">
          <span class="title">{p.name} <span class="kind">{p.kind === 'anthropic' ? 'Anthropic format' : 'OpenAI format'}</span>{#if p.personal}<span class="kind">only your keys</span>{/if}</span>
          {#if (h === 'down' || h === 'shaky') && st?.last_error}
            <span class="sub why">{plainError(st.last_error)}</span>
          {:else}
            <span class="sub">{host(p.base_url)}, {p.models.length ? `${p.models.length} models listed` : 'any model by name'}{p.has_key ? '' : ', no key'}</span>
          {/if}
        </span>
        <span class="health">
          <span class="pill {h === 'idle' || h === 'off' ? '' : h}">{healthWords[h]}</span>
          {#if st && st.ok}<span class="faint small">{compact(st.ok)} answered, {ms(st.p50_ms)}</span>{/if}
        </span>
        <Toggle checked={p.enabled} label="Use {p.name}" onchange={(v) => setEnabled(p, v)} />
      </div>
    {/each}
  </div>
  <p class="foot faint">Health covers the last {data.hours === 24 ? '24 hours' : '7 days'} of real traffic.</p>
{:else}
  <div class="card empty">
    <p>No providers yet. Add one to start.</p>
    <button class="btn primary" onclick={add}><Icon name="plus" size={18} />Add a provider</button>
  </div>
{/if}

<Sheet bind:open title={editing ? editing.name : 'Add a provider'} wide>
  {#key editing}
    <ProviderForm provider={editing} taken={data.providers.map((p) => p.name)}
      onsaved={() => { open = false; refresh('providers', 'stats'); }} />
  {/key}
</Sheet>

<style>
  .prov {
    position: relative;
  }
  .hit {
    position: absolute;
    inset: 0;
    border: 0;
    background: none;
    border-radius: inherit;
  }
  .hit:hover {
    background: color-mix(in srgb, var(--sunk) 55%, transparent);
  }
  .prov > :not(.hit) {
    position: relative;
    pointer-events: none;
  }
  .prov > :global(button[role='switch']) {
    pointer-events: auto;
  }
  .kind {
    font-weight: 500;
    font-size: 12.5px;
    color: var(--faint);
    margin-left: 6px;
  }
  .why {
    color: var(--ember);
  }
  .health {
    display: grid;
    justify-items: end;
    gap: 2px;
  }
  .small {
    font-size: 12.5px;
  }
  .foot {
    font-size: 13px;
    margin: 10px 4px;
  }
  @media (max-width: 620px) {
    /* The dot and the line under the name already say it. */
    .health,
    .kind {
      display: none;
    }
  }
</style>
