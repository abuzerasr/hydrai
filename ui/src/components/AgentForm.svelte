<script>
  import { get } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { data } from '../lib/data.svelte.js';
  import { saveResource, removeResource, validName } from '../lib/resources.js';
  import Chips from './Chips.svelte';
  import Toggle from './Toggle.svelte';
  import ModelPick from './ModelPick.svelte';
  import SecretField from './SecretField.svelte';
  import FormActions from './FormActions.svelte';
  import Icon from './Icon.svelte';

  let { agent = null, taken = [], onsaved } = $props();
  const editing = !!agent;
  const s = agent?.spec ?? {};
  // A listening chat of a connected app: made and removed on the Apps page.
  const isApp = s.connect === 'app';

  let name = $state(agent?.name ?? '');
  let enabled = $state(agent?.enabled ?? true);
  let where = $state(s.url ? 'remote' : 'here');
  // Which door an outside agent has. Older remote agents are A2A.
  let connect = $state(s.connect ?? (s.url ? 'a2a' : 'openai'));
  let remoteModel = $state(s.remote_model ?? '');
  let memory = $state(s.memory ?? 'hydrai');
  let takesFiles = $state(s.files === true);
  let callerKey = $state(s.caller_key ?? '');
  let secret = $state('');
  let role = $state(s.role ?? '');
  let model = $state(s.model ?? '');
  let instructions = $state(s.instructions ?? '');
  let picked = $state([...(s.tools ?? [])]);
  let steps = $state([4, 8, 15].includes(s.max_steps ?? 8) ? String(s.max_steps ?? 8) : 'custom');
  let stepsCustom = $state(s.max_steps ?? 20);
  let a2a = $state(!!s.a2a);
  let url = $state(s.url ?? '');
  let pattern = $state('');
  let tools = $state([]);
  let saving = $state(false);
  let error = $state('');

  get('/tools').then((t) => (tools = t)).catch(() => {});

  // Offer whole servers ("github__*") and single tools.
  const servers = $derived([...new Set(tools.map((t) => t.name.split('__')[0]))]);
  const nameOk = $derived(validName(name) && (editing || !taken.includes(name)));
  const KINDS = {
    openai: { label: 'OpenAI-style API', scheme: /^https?:\/\/\S+$/, placeholder: 'http://hermes:8642/v1',
      help: 'Hermes, OpenClaw and other agents that answer at …/chat/completions. Give the address up to /v1.',
      secret: 'api_key', secretLabel: 'API key' },
    nanobot: { label: 'nanobot', scheme: /^wss?:\/\/\S+$/, placeholder: 'ws://matrix:8765/',
      help: 'A nanobot (like Matrix) through its WebSocket channel. It keeps each conversation itself.',
      secret: 'token', secretLabel: 'Channel token' },
    a2a: { label: 'A2A', scheme: /^https?:\/\/\S+$/, placeholder: 'https://other.example/a2a/agent',
      help: 'Any agent that speaks the A2A protocol. Hydrai sends jobs there and passes back the answer.',
      secret: 'token', secretLabel: 'Access token' },
  };
  const kind = $derived(KINDS[connect]);
  // Known agents: one tap fills the kind, the usual address and the memory setting.
  const KNOWN = [
    { id: 'hermes', label: 'Hermes', connect: 'openai', url: 'http://hermes:8642/v1', model: 'hermes-agent', memory: 'hydrai',
      secret: 'API_SERVER_KEY from its .env' },
    { id: 'openclaw', label: 'OpenClaw', connect: 'openai', url: 'http://openclaw:18789/v1', model: 'openclaw/default', memory: 'agent',
      secret: 'its gateway token (gateway.auth.token)' },
    { id: 'nanobot', label: 'nanobot', connect: 'nanobot', url: 'ws://nanobot:8765/', model: '', memory: 'agent',
      secret: 'its WebSocket channel token' },
  ];
  let known = $state(null);
  function fill(k) {
    known = k;
    connect = k.connect;
    url = k.url;
    remoteModel = k.model;
    memory = k.memory;
    if (!name) name = k.id;
  }
  const valid = $derived(
    isApp ? nameOk : nameOk && (where === 'remote' ? kind.scheme.test(url.trim()) : !!model.trim() && (steps !== 'custom' || (stepsCustom >= 1 && stepsCustom <= 30)))
  );

  function toggle(t) {
    picked = picked.includes(t) ? picked.filter((x) => x !== t) : [...picked, t];
  }
  function addPattern() {
    const p = pattern.trim();
    if (p && !picked.includes(p)) picked = [...picked, p];
    pattern = '';
  }

  async function save() {
    saving = true;
    error = '';
    const spec = isApp
      ? { ...s, role: role.trim() }
      : where === 'remote'
        ? {
            connect,
            url: url.trim(),
            role: role.trim(),
            ...(connect === 'openai' ? { remote_model: remoteModel.trim(), memory, ...(takesFiles ? { files: true } : {}) } : {}),
            ...(callerKey ? { caller_key: callerKey } : {}),
          }
        : {
            role: role.trim(),
            model: model.trim(),
            instructions: instructions.trim(),
            tools: picked,
            max_steps: steps === 'custom' ? Number(stepsCustom) : Number(steps),
            a2a,
          };
    try {
      const secrets = where === 'remote' && secret ? { [kind.secret]: secret } : {};
      await saveResource('agent', name, spec, secrets, enabled);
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
      await removeResource('agent', agent.name);
      toast(`Removed ${agent.name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="stack">
  {#if editing}
    <div class="onoff">
      <div><strong>Agent works</strong><p class="muted small">Off: no one can hand it a job.</p></div>
      <Toggle checked={enabled} label="Agent works" onchange={(v) => (enabled = v)} />
    </div>
  {:else}
    <label class="field">
      <span>Name</span>
      <input class="input mono" bind:value={name} placeholder="researcher" autocomplete="off" spellcheck="false" />
      {#if name && !nameOk}<small class="err">{taken.includes(name) ? 'That name is taken.' : 'Use letters, digits, “.”, “-” or “_”.'}</small>{/if}
    </label>
  {/if}

  <label class="field">
    <span>What it does</span>
    <input class="input" bind:value={role} placeholder="Finds sources and sums them up" maxlength="200" />
    <small>Other agents read this to decide when to hand it work.</small>
  </label>

  {#if isApp}
  <p class="muted">This is a chat in a connected app. Its settings are on the Apps page.</p>
  {:else}
  <div class="field">
    <span>Runs</span>
    <Chips label="Runs" bind:value={where} options={[{ value: 'here', label: 'On this Hydrai' }, { value: 'remote', label: 'Somewhere else' }]} />
    <small>{where === 'here' ? 'Hydrai runs it: a model, instructions and tools.' : 'An agent that lives elsewhere joins the hub. Other agents hand it jobs like any other.'}</small>
  </div>

  {#if where === 'remote'}
    {#if !editing}
      <div class="field">
        <span>Is it one of these?</span>
        <div class="known">
          {#each KNOWN as k (k.id)}
            <button type="button" class="btn" class:on={known?.id === k.id} onclick={() => fill(k)}>{k.label}</button>
          {/each}
        </div>
        <small>{known ? `Filled in. Change the address if its container has another name. Secret: ${known.secret}.` : 'Tap one to fill in the settings, or set them below.'}</small>
      </div>
    {/if}
    <div class="field">
      <span>Kind of agent</span>
      <Chips label="Kind of agent" bind:value={connect} options={Object.entries(KINDS).map(([value, k]) => ({ value, label: k.label }))} />
      <small>{kind.help}</small>
    </div>
    <label class="field">
      <span>Address</span>
      <input class="input mono" bind:value={url} placeholder={kind.placeholder} autocomplete="off" spellcheck="false" />
      {#if url.trim() && !kind.scheme.test(url.trim())}<small class="err">{connect === 'nanobot' ? 'Starts with ws:// or wss://' : 'Starts with http:// or https://'}</small>{/if}
    </label>
    {#if connect === 'openai'}
      <label class="field">
        <span>Model name it expects</span>
        <input class="input mono" bind:value={remoteModel} placeholder="hermes-agent, or openclaw:main" autocomplete="off" spellcheck="false" />
        <small>OpenClaw picks its agent from this name. Leave empty if the agent ignores it.</small>
      </label>
    {/if}
    {#key connect}
      <SecretField label={kind.secretLabel} saved={agent?.secrets_set?.includes(kind.secret)} bind:value={secret} placeholder="Optional" hint={connect === 'nanobot' ? 'The token from its WebSocket channel settings.' : 'Sent as a Bearer token.'} />
    {/key}
    {#if connect === 'openai'}
      <div class="field">
        <span>Who remembers a conversation</span>
        <Chips label="Memory" bind:value={memory} options={[{ value: 'hydrai', label: 'Hydrai' }, { value: 'agent', label: 'The agent itself' }]} />
        <small>{memory === 'hydrai' ? 'Hydrai sends the last 20 messages of the session along. Works with any agent.' : 'Hydrai sends only the new message, with the session name as the user. For agents that keep sessions, like OpenClaw.'}</small>
      </div>
      <div class="onoff">
        <div><strong>Takes files</strong><p class="muted small">On: pictures and documents go along with the job. Off: the agent gets links to them.</p></div>
        <Toggle checked={takesFiles} label="Takes files" onchange={(v) => (takesFiles = v)} />
      </div>
    {/if}
    <label class="field">
      <span>The key it uses to call Hydrai</span>
      <select class="input" bind:value={callerKey}>
        <option value="">None, or I don’t know</option>
        {#each data.keys as k (k.id)}<option value={k.id}>{k.name}</option>{/each}
      </select>
      <small>If this agent also calls Hydrai (for tools or other agents), pick its key. Then Hydrai knows those calls belong to the job it gave it, and stops agents from handing a job round in circles.</small>
    </label>
  {:else}
    <div class="field">
      <span>Model</span>
      <ModelPick bind:value={model} label="Model" />
      <small>It must handle tool calls. A route or blend works too.</small>
    </div>
    <label class="field">
      <span>Instructions</span>
      <textarea class="input" rows="4" bind:value={instructions} placeholder="How it should work, and what a good result looks like."></textarea>
    </label>
    <div class="field">
      <span>Tools it may use</span>
      {#if tools.length}
        <div class="pickbox">
          {#each servers as sv (sv)}
            <button type="button" class:on={picked.includes(`${sv}__*`)} onclick={() => toggle(`${sv}__*`)}>
              <span class="box">{#if picked.includes(`${sv}__*`)}<Icon name="check" size={13} />{/if}</span>
              <span class="mono">{sv}__*</span><span class="faint">every {sv} tool</span>
            </button>
            {#each tools.filter((t) => t.name.startsWith(sv + '__')) as t (t.name)}
              <button type="button" class="one" class:on={picked.includes(t.name) || picked.includes(`${sv}__*`)}
                disabled={picked.includes(`${sv}__*`)} onclick={() => toggle(t.name)}>
                <span class="box">{#if picked.includes(t.name) || picked.includes(`${sv}__*`)}<Icon name="check" size={13} />{/if}</span>
                <span class="mono">{t.name}</span>
              </button>
            {/each}
          {/each}
        </div>
      {/if}
      <div class="addrow">
        <input class="input mono" bind:value={pattern} placeholder="server__tool or server__*" onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), addPattern())} />
        <button type="button" class="btn" onclick={addPattern} disabled={!pattern.trim()}>Add</button>
      </div>
      <small>None picked: it only thinks and writes. Pick <code>hydrai__ask_agent</code> to let it hand work to other agents.</small>
    </div>
    <div class="field">
      <span>Most steps per job</span>
      <Chips label="Most steps" bind:value={steps} options={[
        { value: '4', label: '4' }, { value: '8', label: '8' }, { value: '15', label: '15' }, { value: 'custom', label: 'Custom' }]} />
      {#if steps === 'custom'}<input class="input" type="number" min="1" max="30" bind:value={stepsCustom} />{/if}
      <small>Each step is one model call. It stops there, even if it is not done.</small>
    </div>
    <div class="onoff">
      <div><strong>Share over A2A</strong><p class="muted small">Other agent systems can send it jobs with a Hydrai key.</p></div>
      <Toggle checked={a2a} label="Share over A2A" onchange={(v) => (a2a = v)} />
    </div>
  {/if}
  {/if}

  <FormActions {editing} {saving} {valid} {error} createLabel="Create agent" onsave={save} onremove={remove} />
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
  textarea.input {
    resize: vertical;
    font: inherit;
    line-height: 1.45;
  }
  .pickbox {
    max-height: 260px;
    overflow-y: auto;
    background: var(--surface);
    border-radius: var(--r-md);
    padding: 4px;
  }
  .pickbox button {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    text-align: left;
    border: 0;
    background: none;
    padding: 8px 10px;
    border-radius: 8px;
    font-size: 13.5px;
    min-width: 0;
  }
  .pickbox button .mono {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pickbox button.one {
    padding-left: 34px;
  }
  .pickbox button:hover:not(:disabled) {
    background: var(--sunk);
  }
  .pickbox button:disabled {
    opacity: 0.55;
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
  button.on .box {
    background: var(--jade);
    color: var(--jade-ink);
  }
  .addrow {
    display: flex;
    gap: 8px;
  }
  .known {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .known .btn.on {
    outline: 1.5px solid var(--ink);
  }
</style>
