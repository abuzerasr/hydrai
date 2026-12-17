<script>
  import { get, post, patch, del } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { data } from '../lib/data.svelte.js';
  import Chips from './Chips.svelte';
  import AgentPick from './AgentPick.svelte';
  import Toggle from './Toggle.svelte';
  import Icon from './Icon.svelte';

  /** key: existing key to edit, or null. models: every model name the pickers can offer. */
  let { key = null, models = [], oncreated, onsaved } = $props();
  const editing = !!key;

  function choiceOf(v, presets) {
    if (v == null) return 'none';
    return presets.includes(v) ? String(v) : 'custom';
  }

  let name = $state(key?.name ?? '');
  let enabled = $state(key?.enabled ?? true);
  let rpm = $state(choiceOf(key?.rpm_limit, [10, 60, 300]));
  let rpmCustom = $state(key?.rpm_limit ?? 120);
  let tpd = $state(choiceOf(key?.daily_token_limit, [100000, 1000000, 10000000]));
  let tpdCustom = $state(key?.daily_token_limit ?? 500000);
  let scope = $state(key?.allowed_models?.length ? 'some' : 'all');
  let allowed = $state([...(key?.allowed_models ?? [])]);
  let personal = $state(key?.personal ?? false);
  const hasSubs = $derived(data.providers.some((p) => p.personal));
  let pattern = $state('');
  let toolScope = $state(!key?.allowed_tools?.length ? 'none' : key.allowed_tools.includes('*') ? 'all' : 'some');
  let tools = $state((key?.allowed_tools ?? []).filter((t) => t !== '*'));
  let agents = $state([...(key?.allowed_agents ?? ['*'])]);
  const asksAgents = $derived(
    toolScope === 'all' || (toolScope === 'some' && tools.some((t) => (t.endsWith('*') ? 'hydrai__ask_agent'.startsWith(t.slice(0, -1)) : t === 'hydrai__ask_agent')))
  );
  let toolPattern = $state('');
  let toolNames = $state([]);
  get('/tools').then((t) => (toolNames = [...new Set(t.flatMap((x) => [x.name.split('__')[0] + '__*', x.name]))])).catch(() => {});
  let expiry = $state(key?.expires_at ? 'date' : 'never');
  let date = $state(key?.expires_at ? key.expires_at.slice(0, 10) : '');
  let saving = $state(false);
  let error = $state('');
  let confirmDelete = $state(false);

  const limit = (choice, custom) => (choice === 'none' ? null : choice === 'custom' ? Number(custom) : Number(choice));

  function expiresAt() {
    if (expiry === 'never') return null;
    if (expiry === 'date') return date ? new Date(date + 'T23:59:59').toISOString() : null;
    return new Date(Date.now() + Number(expiry) * 86400000).toISOString();
  }

  function toggle(m) {
    allowed = allowed.includes(m) ? allowed.filter((x) => x !== m) : [...allowed, m];
  }
  function toggleTool(t) {
    tools = tools.includes(t) ? tools.filter((x) => x !== t) : [...tools, t];
  }
  function addToolPattern() {
    const p = toolPattern.trim();
    if (p && !tools.includes(p)) tools = [...tools, p];
    toolPattern = '';
  }
  function addPattern() {
    const p = pattern.trim();
    if (p && !allowed.includes(p)) allowed = [...allowed, p];
    pattern = '';
  }

  const valid = $derived(
    name.trim().length > 0 &&
      (rpm !== 'custom' || Number(rpmCustom) >= 1) &&
      (tpd !== 'custom' || Number(tpdCustom) >= 1) &&
      (scope === 'all' || allowed.length > 0) &&
      (toolScope !== 'some' || tools.length > 0) &&
      (expiry !== 'date' || !!date)
  );

  async function save() {
    error = '';
    saving = true;
    const body = {
      name: name.trim(),
      rpm_limit: limit(rpm, rpmCustom),
      daily_token_limit: limit(tpd, tpdCustom),
      allowed_models: scope === 'all' ? [] : allowed,
      allowed_tools: toolScope === 'none' ? [] : toolScope === 'all' ? ['*'] : tools,
      allowed_agents: agents,
      expires_at: expiresAt(),
      personal,
    };
    try {
      if (editing) {
        await patch(`/keys/${key.id}`, { ...body, enabled });
        toast(`Saved ${body.name}`);
        onsaved?.();
      } else {
        const r = await post('/keys', body);
        oncreated?.(r);
      }
    } catch (e) {
      error = e.message;
    } finally {
      saving = false;
    }
  }

  async function remove() {
    try {
      await del(`/keys/${key.id}`);
      toast(`Deleted ${key.name}. Apps using it stop working now.`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="stack">
  {#if editing}
    <div class="onoff">
      <div>
        <strong>Key works</strong>
        <p class="muted small">Turn it off to stop an app right away. You can turn it back on.</p>
      </div>
      <Toggle checked={enabled} label="Key works" onchange={(v) => (enabled = v)} />
    </div>
  {/if}

  <label class="field">
    <span>Name</span>
    <input class="input" bind:value={name} placeholder="n8n, telegram bot, laptop…" maxlength="100" />
    <small>Who will use this key. It shows up on the map and in activity.</small>
  </label>

  {#if hasSubs || personal}
    <div class="onoff">
      <div>
        <strong>This key is mine</strong>
        <p class="muted small">
          Lets it use your subscriptions (Claude, ChatGPT, Gemini). Only for your own apps: never for other people or
          agents running all day.
        </p>
      </div>
      <Toggle checked={personal} label="This key is mine" onchange={(v) => (personal = v)} />
    </div>
  {/if}

  <div class="field">
    <span>Requests a minute</span>
    <Chips label="Requests a minute" bind:value={rpm} options={[
      { value: 'none', label: 'No limit' }, { value: '10', label: '10' }, { value: '60', label: '60' },
      { value: '300', label: '300' }, { value: 'custom', label: 'Custom' }]} />
    {#if rpm === 'custom'}<input class="input" type="number" min="1" bind:value={rpmCustom} />{/if}
  </div>

  <div class="field">
    <span>Tokens a day</span>
    <Chips label="Tokens a day" bind:value={tpd} options={[
      { value: 'none', label: 'No limit' }, { value: '100000', label: '100k' }, { value: '1000000', label: '1M' },
      { value: '10000000', label: '10M' }, { value: 'custom', label: 'Custom' }]} />
    {#if tpd === 'custom'}<input class="input" type="number" min="1" bind:value={tpdCustom} />{/if}
    <small>Counted after each answer, so a long answer can go a little over.</small>
  </div>

  <div class="field">
    <span>Models</span>
    <Chips label="Models" bind:value={scope} options={[{ value: 'all', label: 'Every model' }, { value: 'some', label: 'Only some' }]} />
    {#if scope === 'some'}
      <div class="models">
        {#each [...new Set([...models, ...allowed])] as m (m)}
          <button class:on={allowed.includes(m)} onclick={() => toggle(m)}>
            <span class="box">{#if allowed.includes(m)}<Icon name="check" size={13} />{/if}</span>{m}
          </button>
        {/each}
      </div>
      <div class="addrow">
        <input class="input mono" bind:value={pattern} placeholder="openrouter/*" onkeydown={(e) => e.key === 'Enter' && addPattern()} />
        <button class="btn" onclick={addPattern} disabled={!pattern.trim()}>Add</button>
      </div>
      <small>End a name with <code>*</code> to allow everything that starts with it.</small>
    {/if}
  </div>

  <div class="field">
    <span>Tools (MCP)</span>
    <Chips label="Tools" bind:value={toolScope} options={[{ value: 'none', label: 'None' }, { value: 'all', label: 'Every tool' }, { value: 'some', label: 'Only some' }]} />
    {#if toolScope === 'some'}
      <div class="models">
        {#each [...new Set([...toolNames, ...tools])] as t (t)}
          <button class:on={tools.includes(t)} onclick={() => toggleTool(t)}>
            <span class="box">{#if tools.includes(t)}<Icon name="check" size={13} />{/if}</span>{t}
          </button>
        {/each}
      </div>
      <div class="addrow">
        <input class="input mono" bind:value={toolPattern} placeholder="github__*" onkeydown={(e) => e.key === 'Enter' && addToolPattern()} />
        <button class="btn" onclick={addToolPattern} disabled={!toolPattern.trim()}>Add</button>
      </div>
    {/if}
    <small>What this key can use through Hydrai’s MCP address, including agents (<code>hydrai__ask_agent</code>).</small>
  </div>

  {#if asksAgents}
    <div class="field">
      <span>Agents it may ask</span>
      <AgentPick bind:value={agents} />
    </div>
  {/if}

  <div class="field">
    <span>Stops working</span>
    <Chips label="Expiry" bind:value={expiry} options={[
      { value: 'never', label: 'Never' }, { value: '30', label: 'In 30 days' }, { value: '90', label: 'In 90 days' },
      { value: 'date', label: 'Custom' }]} />
    {#if expiry === 'date'}<input class="input" type="date" bind:value={date} />{/if}
  </div>

  {#if error}<p class="err">{error}</p>{/if}

  <div class="actions">
    {#if editing}
      {#if confirmDelete}
        <button class="btn danger" onclick={remove}>Yes, delete it</button>
        <button class="btn ghost" onclick={() => (confirmDelete = false)}>Keep it</button>
      {:else}
        <button class="btn danger" onclick={() => (confirmDelete = true)}><Icon name="trash" size={16} />Delete</button>
      {/if}
    {/if}
    <span class="spacer"></span>
    <button class="btn primary" onclick={save} disabled={!valid || saving}>
      {saving ? 'Saving…' : editing ? 'Save changes' : 'Create key'}
    </button>
  </div>
</div>

<style>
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
  .models {
    max-height: 220px;
    overflow-y: auto;
    background: var(--surface);
    border-radius: var(--r-md);
    padding: 4px;
  }
  .models button {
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
  .models button:hover {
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
  .models button.on .box {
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
  }
  .spacer {
    flex: 1;
  }
</style>
