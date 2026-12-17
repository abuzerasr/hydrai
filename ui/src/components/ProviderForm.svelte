<script>
  import { post, patch, del } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { PRESETS } from '../lib/presets.js';
  import { ms } from '../lib/format.js';
  import Chips from './Chips.svelte';
  import Toggle from './Toggle.svelte';
  import Icon from './Icon.svelte';

  /** provider: an existing provider to edit, or null to add one */
  let { provider = null, taken = [], onsaved, onclose } = $props();

  const editing = !!provider;
  let preset = $state(editing ? 'custom' : null);
  let name = $state(provider?.name ?? '');
  let kind = $state(provider?.kind ?? 'openai');
  let base = $state(provider?.base_url ?? '');
  let key = $state('');
  let removeKey = $state(false);
  let enabled = $state(provider?.enabled ?? true);
  let personal = $state(provider?.personal ?? false);
  let models = $state([...(provider?.models ?? [])]);
  let found = $state([]);
  let filter = $state('');
  let extra = $state('');
  let check = $state(null); // { ok, latency_ms, error, models }
  let checking = $state(false);
  let saving = $state(false);
  let error = $state('');
  let confirmDelete = $state(false);

  function pick(p) {
    preset = p.id;
    kind = p.kind;
    base = p.base;
    if (!name && p.id !== 'custom') name = p.id;
    if (p.id === 'runner') personal = true;
    if (p.models) models = [...p.models];
    check = null;
  }

  // Names go into model names: spaces become "-", other odd characters go.
  function tidyName(v) {
    return v.replace(/\s+/g, '-').replace(/[^A-Za-z0-9._-]/g, '').slice(0, 64);
  }
  const nameOk = $derived(/^[A-Za-z0-9._-]{1,64}$/.test(name) && (editing || !taken.includes(name)));
  const baseOk = $derived(/^https?:\/\/\S+$/.test(base));
  const shown = $derived(found.filter((m) => m.toLowerCase().includes(filter.toLowerCase())).slice(0, 200));

  async function test() {
    checking = true;
    check = null;
    try {
      check = await post('/probe', { kind, base_url: base.trim(), api_key: key || undefined, provider_id: provider?.id });
      if (check.ok) {
        found = check.models ?? [];
        if (!models.length && found.length && found.length <= 30) models = [...found];
      }
    } catch (e) {
      check = { ok: false, error: e.message };
    } finally {
      checking = false;
    }
  }

  function toggleModel(m) {
    models = models.includes(m) ? models.filter((x) => x !== m) : [...models, m];
  }
  function addExtra() {
    const m = extra.trim();
    if (m && !models.includes(m)) models = [...models, m];
    extra = '';
  }

  async function save() {
    error = '';
    saving = true;
    try {
      if (editing) {
        const body = { base_url: base.trim(), models, enabled, personal };
        if (key) body.api_key = key;
        else if (removeKey) body.api_key = null;
        await patch(`/providers/${provider.id}`, body);
        toast(`Saved ${name}`);
      } else {
        await post('/providers', { name, kind, base_url: base.trim(), api_key: key || null, models, personal });
        toast(`Added ${name}`);
      }
      onsaved?.();
    } catch (e) {
      error = e.message;
    } finally {
      saving = false;
    }
  }

  async function remove() {
    try {
      await del(`/providers/${provider.id}`);
      toast(`Removed ${provider.name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    }
  }
</script>

{#if !preset}
  <p class="muted lead">Where do your models come from?</p>
  <div class="presets">
    {#each PRESETS as p (p.id)}
      <button class="preset" onclick={() => pick(p)}>
        <strong>{p.label}</strong>
        <span>{p.hint}</span>
      </button>
    {/each}
  </div>
{:else}
  <div class="stack">
    {#if editing}
      <div class="onoff">
        <div>
          <strong>Use this provider</strong>
          <p class="muted small">When it’s off, routes skip it.</p>
        </div>
        <Toggle checked={enabled} label="Use this provider" onchange={(v) => (enabled = v)} />
      </div>
    {/if}

    {#if !editing}
      <label class="field">
        <span>Name</span>
        <input class="input" value={name} oninput={(e) => { name = tidyName(e.currentTarget.value); e.currentTarget.value = name; }} placeholder="openrouter" autocomplete="off" spellcheck="false" />
        {#if taken.includes(name)}<small class="err">That name is taken.</small>
        {:else}<small>Apps ask for its models as <code>{name || 'name'}/model</code>.</small>{/if}
      </label>
      <div class="field">
        <span>It speaks</span>
        <Chips label="API format" bind:value={kind}
          options={[{ value: 'openai', label: 'OpenAI format' }, { value: 'anthropic', label: 'Anthropic format' }]} />
        <small>Most providers use the OpenAI format. Your apps can use either; Hydrai translates.</small>
      </div>
    {/if}

    <label class="field">
      <span>Address</span>
      <input class="input mono" bind:value={base} placeholder="https://api.example.com/v1" autocomplete="off" spellcheck="false" />
      <small>The base URL, usually ending in <code>/v1</code>.</small>
    </label>

    <label class="field">
      <span>API key</span>
      <input class="input mono" type="password" bind:value={key} autocomplete="new-password"
        placeholder={editing && provider.has_key ? 'Saved. Type a new one to replace it.' : PRESETS.find((p) => p.id === preset)?.nokey ? 'Not needed' : 'sk-…'} />
      <small>Stored encrypted. Apps never see it.</small>
      {#if editing && provider.has_key && !key}
        <label class="tick"><input type="checkbox" bind:checked={removeKey} /> Remove the saved key</label>
      {/if}
    </label>

    {#if preset === 'claude-plan' || preset === 'codex-plan'}
    <p class="muted small">Nothing to check here: it works when {preset === 'claude-plan' ? 'Claude Code' : 'Codex'} sends its requests through Hydrai. It only works inside that app, not in Telegram or the Playground.</p>
    {:else}
    <div class="checkrow">
      <button class="btn" onclick={test} disabled={!baseOk || checking}>
        <Icon name="pulse" size={16} />{checking ? 'Checking…' : 'Check connection'}
      </button>
      {#if check}
        {#if check.ok}
          <span class="pill ok"><Icon name="check" size={14} />Answered in {ms(check.latency_ms)}</span>
        {:else}
          <span class="err">{check.error}</span>
        {/if}
      {/if}
    </div>
    {/if}

    <div class="onoff">
      <div>
        <strong>Only my own keys</strong>
        <p class="muted small">For a personal subscription: other keys can’t use or even see its models.</p>
      </div>
      <Toggle checked={personal} label="Only my own keys" onchange={(v) => (personal = v)} />
    </div>

    <div class="field">
      <span>Models to list {models.length ? `(${models.length})` : ''}</span>
      <small>
        Apps can always ask for <code>{name || 'name'}/any-model</code>. Models listed here also work by their bare name
        and show up in pickers.
      </small>
      {#if models.length}
        <div class="picked">
          {#each models as m (m)}
            <button class="tag" onclick={() => toggleModel(m)} title="Remove">{m}<Icon name="x" size={12} /></button>
          {/each}
        </div>
      {/if}
      {#if found.length}
        <input class="input" bind:value={filter} placeholder="Search {found.length} models" />
        <div class="found">
          {#each shown as m (m)}
            <button class:on={models.includes(m)} onclick={() => toggleModel(m)}>
              <span class="box">{#if models.includes(m)}<Icon name="check" size={13} />{/if}</span>{m}
            </button>
          {/each}
        </div>
      {/if}
      <div class="addrow">
        <input class="input" bind:value={extra} placeholder="Add a model name" onkeydown={(e) => e.key === 'Enter' && addExtra()} />
        <button class="btn" onclick={addExtra} disabled={!extra.trim()}>Add</button>
      </div>
    </div>

    {#if error}<p class="err">{error}</p>{/if}

    <div class="actions">
      {#if editing}
        {#if confirmDelete}
          <button class="btn danger" onclick={remove}>Yes, remove {provider.name}</button>
          <button class="btn ghost" onclick={() => (confirmDelete = false)}>Keep it</button>
        {:else}
          <button class="btn danger" onclick={() => (confirmDelete = true)}><Icon name="trash" size={16} />Remove</button>
        {/if}
      {:else}
        <button class="btn ghost" onclick={() => (preset = null)}><Icon name="back" size={16} />Other provider</button>
      {/if}
      <span class="spacer"></span>
      <button class="btn primary" onclick={save} disabled={saving || !nameOk || !baseOk}>
        {saving ? 'Saving…' : editing ? 'Save changes' : 'Add provider'}
      </button>
    </div>
  </div>
{/if}

<style>
  .lead {
    margin-bottom: 14px;
  }
  .presets {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px;
  }
  .preset {
    display: grid;
    gap: 2px;
    text-align: left;
    padding: 14px;
    border: 0;
    border-radius: var(--r-md);
    background: var(--surface);
    box-shadow: var(--shadow);
    min-height: 76px;
    align-content: start;
  }
  .preset:hover {
    outline: 2px solid var(--jade);
  }
  .preset strong {
    font-family: var(--display);
    font-size: 16px;
    font-weight: 650;
  }
  .preset span {
    font-size: 13px;
    color: var(--muted);
    line-height: 1.35;
  }
  .onoff {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 16px;
    background: var(--surface);
    border-radius: var(--r-md);
  }
  .small {
    font-size: 13px;
  }
  .tick {
    display: flex;
    gap: 8px;
    align-items: center;
    font-size: 13.5px;
    color: var(--muted);
  }
  .checkrow {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    align-items: center;
  }
  .picked {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .tag {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 0;
    border-radius: 999px;
    padding: 5px 10px 5px 12px;
    background: var(--jade-soft);
    color: var(--jade);
    font: 600 13px var(--mono);
  }
  .found {
    max-height: 220px;
    overflow-y: auto;
    background: var(--surface);
    border-radius: var(--r-md);
    padding: 4px;
  }
  .found button {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    text-align: left;
    border: 0;
    background: none;
    padding: 8px 10px;
    border-radius: 8px;
    font: 13.5px var(--mono);
  }
  .found button:hover {
    background: var(--sunk);
  }
  .box {
    width: 18px;
    height: 18px;
    border-radius: 5px;
    background: var(--sunk);
    display: grid;
    place-items: center;
    flex: none;
  }
  .found button.on .box {
    background: var(--jade);
    color: var(--jade-ink);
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
    padding-top: 4px;
  }
  .spacer {
    flex: 1;
  }
</style>
