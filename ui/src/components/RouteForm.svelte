<script>
  import { put, del } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import Icon from './Icon.svelte';
  import Chips from './Chips.svelte';

  /** route: existing route or null; providers: provider list (for the picker) */
  let { route = null, providers = [], taken = [], onsaved } = $props();
  const editing = !!route;

  let name = $state(route?.name ?? '');
  let targets = $state([...(route?.targets ?? [])]);
  let pickProvider = $state(providers[0]?.name ?? '');
  let model = $state('');
  let error = $state('');
  let saving = $state(false);
  let confirmDelete = $state(false);

  const nameOk = $derived(/^[A-Za-z0-9._-]{1,64}$/.test(name) && (editing || !taken.includes(name)));
  const prov = $derived(providers.find((p) => p.name === pickProvider));

  function add(m) {
    const t = `${pickProvider}/${(m ?? model).trim()}`;
    if (!t.endsWith('/') && !targets.includes(t)) targets = [...targets, t];
    model = '';
  }
  function move(i, d) {
    const j = i + d;
    if (j < 0 || j >= targets.length) return;
    const t = [...targets];
    [t[i], t[j]] = [t[j], t[i]];
    targets = t;
  }

  async function save() {
    error = '';
    saving = true;
    try {
      await put(`/routes/${encodeURIComponent(name)}`, { targets });
      toast(`Saved ${name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    } finally {
      saving = false;
    }
  }
  async function remove() {
    try {
      await del(`/routes/${encodeURIComponent(route.name)}`);
      toast(`Removed ${route.name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="stack">
  {#if !editing}
    <label class="field">
      <span>Name</span>
      <input class="input mono" bind:value={name} placeholder="smart" autocomplete="off" spellcheck="false" />
      <small>Apps use this as the model name.</small>
      {#if name && !nameOk}<small class="err">{taken.includes(name) ? 'That name is taken.' : 'Use letters, digits, “.”, “-” or “_”.'}</small>{/if}
    </label>
  {/if}

  <div class="field">
    <span>Try in this order</span>
    <small>If one fails, times out or hits a rate limit, the next one answers. Apps never notice.</small>
    {#if targets.length}
      <ol class="chain">
        {#each targets as t, i (t)}
          <li>
            <span class="n">{i + 1}</span>
            <code>{t}</code>
            <span class="tools">
              <button class="mini" onclick={() => move(i, -1)} disabled={i === 0} aria-label="Move up"><Icon name="up" size={16} /></button>
              <button class="mini" onclick={() => move(i, 1)} disabled={i === targets.length - 1} aria-label="Move down"><Icon name="down" size={16} /></button>
              <button class="mini" onclick={() => (targets = targets.filter((x) => x !== t))} aria-label="Remove"><Icon name="x" size={16} /></button>
            </span>
          </li>
        {/each}
      </ol>
    {:else}
      <p class="none">Add at least one model below.</p>
    {/if}
  </div>

  <div class="field add">
    <span>Add a model</span>
    {#if providers.length}
      <Chips label="Provider" bind:value={pickProvider} options={providers.map((p) => ({ value: p.name, label: p.name }))} />
      {#if prov?.models?.length}
        <div class="suggest">
          {#each prov.models as m (m)}
            <button class="tag" onclick={() => add(m)} disabled={targets.includes(`${pickProvider}/${m}`)}>{m}</button>
          {/each}
        </div>
      {/if}
      <div class="addrow">
        <input class="input mono" bind:value={model} placeholder="model name" onkeydown={(e) => e.key === 'Enter' && add()} />
        <button class="btn" onclick={() => add()} disabled={!model.trim()}>Add</button>
      </div>
    {:else}
      <p class="muted">Add a provider first.</p>
    {/if}
  </div>

  {#if error}<p class="err">{error}</p>{/if}

  <div class="actions">
    {#if editing}
      {#if confirmDelete}
        <button class="btn danger" onclick={remove}>Yes, remove it</button>
        <button class="btn ghost" onclick={() => (confirmDelete = false)}>Keep it</button>
      {:else}
        <button class="btn danger" onclick={() => (confirmDelete = true)}><Icon name="trash" size={16} />Remove</button>
      {/if}
    {/if}
    <span class="spacer"></span>
    <button class="btn primary" onclick={save} disabled={!nameOk || !targets.length || saving}>
      {saving ? 'Saving…' : editing ? 'Save changes' : 'Create backup order'}
    </button>
  </div>
</div>

<style>
  .chain {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 6px;
  }
  .chain li {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 8px 8px 12px;
    background: var(--surface);
    border-radius: var(--r-md);
    min-width: 0;
  }
  .chain code {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .n {
    width: 24px;
    height: 24px;
    border-radius: 50%;
    background: var(--jade-soft);
    color: var(--jade);
    display: grid;
    place-items: center;
    font: 700 12.5px var(--body);
    flex: none;
  }
  .tools {
    display: flex;
    gap: 2px;
  }
  .mini {
    width: 32px;
    height: 32px;
    border-radius: 8px;
    border: 0;
    background: none;
    display: grid;
    place-items: center;
    color: var(--muted);
  }
  .mini:hover:not(:disabled) {
    background: var(--sunk);
    color: var(--ink);
  }
  .mini:disabled {
    opacity: 0.3;
  }
  .none {
    color: var(--faint);
    font-size: 14px;
  }
  .suggest {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .tag {
    border: 0;
    border-radius: 999px;
    padding: 6px 12px;
    background: var(--surface);
    font: 13px var(--mono);
  }
  .tag:hover:not(:disabled) {
    background: var(--jade-soft);
    color: var(--jade);
  }
  .tag:disabled {
    opacity: 0.4;
  }
  .addrow {
    display: flex;
    gap: 8px;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .spacer {
    flex: 1;
  }
</style>
