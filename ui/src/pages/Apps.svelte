<script>
  // Cloud AI apps (Claude, ChatGPT…) that may ask this Hydrai's agents.
  import { get, post, put, patch, del } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { ago } from '../lib/format.js';
  import { data, refresh } from '../lib/data.svelte.js';
  import { saveResource, removeResource, validName } from '../lib/resources.js';
  import Sheet from '../components/Sheet.svelte';
  import AgentPick from '../components/AgentPick.svelte';
  import Toggle from '../components/Toggle.svelte';
  import DeskSwitch from '../components/DeskSwitch.svelte';
  import Copy from '../components/Copy.svelte';
  import Icon from '../components/Icon.svelte';

  let door = $state(null);
  let error = $state('');
  let address = $state('');
  let editingAddress = $state(false);
  let picks = $state({});
  let deskPicks = $state({});
  let busy = $state('');
  let open = $state(false);
  let app = $state(null);
  let agents = $state([]);
  let works = $state(true);
  let confirmRemove = $state(false);
  let askable = $state(false);
  let askName = $state('');

  const WATCH =
    "Use Hydrai to watch for message.created. When a message arrives, answer it right away with Hydrai's answer_message tool. Keep watching until I say stop.";
  const agentOf = (a) => data.agent.find((g) => g.spec.connect === 'app' && g.spec.key === a.key_id);
  // The list reloads every few seconds, so this shows the chat as soon as it listens.
  const listens = $derived(door?.apps.find((a) => a.key_id === app?.key_id)?.listening > 0);
  const nameOk = $derived(!askable || (validName(askName) && !data.agent.some((g) => g.name === askName && g !== agentOf(app))));

  async function load() {
    try {
      door = await get('/door');
      error = '';
      for (const a of door.asks) {
        picks[a.code] ??= [];
        deskPicks[a.code] ??= true;
      }
    } catch (e) {
      if (e.status !== 401) error = e.message;
    }
  }
  $effect(() => {
    load();
    const t = setInterval(load, 3000);
    return () => clearInterval(t);
  });

  async function run(what, job) {
    busy = what;
    error = '';
    try {
      await job();
      await load();
    } catch (e) {
      error = e.message;
    } finally {
      busy = '';
    }
  }
  const saveAddress = (url) =>
    run('address', async () => {
      await put('/door', { url });
      editingAddress = false;
      toast(url ? 'The front door is open' : 'The front door is shut');
    });
  const allow = (a) =>
    run(a.code, async () => {
      await post(`/door/asks/${a.code}/allow`, { agents: picks[a.code], desks: deskPicks[a.code] });
      toast(`${a.app} is connected`);
      refresh('keys');
    });
  const deny = (a) => run(a.code, () => post(`/door/asks/${a.code}/deny`));

  function edit(a) {
    app = a;
    agents = [...a.allowed_agents];
    works = a.enabled;
    askable = !!agentOf(a);
    askName = agentOf(a)?.name ?? a.name.toLowerCase().replace(/[^a-z0-9._-]+/g, '-');
    confirmRemove = false;
    error = '';
    open = true;
  }
  const save = () =>
    run('app', async () => {
      await patch(`/keys/${app.key_id}`, { allowed_agents: agents, enabled: works });
      const old = agentOf(app);
      if (old && (!askable || old.name !== askName)) await removeResource('agent', old.name);
      if (askable && old?.name !== askName)
        await saveResource('agent', askName, { connect: 'app', key: app.key_id, role: old?.spec.role || `the owner's ${app.app} chat; it may be slow to answer` });
      open = false;
      toast(`Saved ${app.name}`);
    });
  const remove = () =>
    run('app', async () => {
      if (agentOf(app)) await removeResource('agent', agentOf(app).name);
      await del(`/keys/${app.key_id}`);
      open = false;
      toast(`${app.name} is disconnected`);
      refresh('keys');
    });
  const can = (l) => (l.includes('*') ? 'every agent' : l.length ? l.join(', ') : 'no agents');
</script>

<header class="pagehead"><h1>Apps</h1></header>
<p class="intro muted">
  Let Claude, ChatGPT, Gemini and other AI apps ask your agents. They only see the agents you choose, never your keys,
  models or this dashboard.
</p>

{#if error && !open}<p class="err gap">{error}</p>{/if}

{#if door}
  {#each door.asks as a (a.code)}
    <section class="card ask" aria-label="{a.app} wants to connect">
      <div class="top">
        <div>
          <h2>{a.app} wants to ask your agents</h2>
          <p class="muted">From {a.host}. Allow it only if your screen shows this same code right now.</p>
        </div>
        <span class="code">{a.code}</span>
      </div>
      <div class="field">
        <span>It may ask</span>
        <AgentPick bind:value={picks[a.code]} everyone={false} />
      </div>
      <div class="onoff">
        <div>
          <strong>Can use desks</strong>
          <p class="muted">So you can say “continue my Hydrai desk” there and go on with work from your other apps.</p>
        </div>
        <Toggle checked={deskPicks[a.code]} label="Can use desks" onchange={(v) => (deskPicks[a.code] = v)} />
      </div>
      <div class="acts">
        <button class="btn" onclick={() => deny(a)} disabled={busy === a.code}>Don’t allow</button>
        <button class="btn primary" onclick={() => allow(a)} disabled={busy === a.code || !picks[a.code]?.length}>Allow</button>
      </div>
    </section>
  {/each}

  {#if !door.url || editingAddress}
    <form class="card setup" onsubmit={(e) => { e.preventDefault(); saveAddress(address); }}>
      <h2>{door.url ? 'Change the public address' : 'Give Hydrai a public address'}</h2>
      <p class="muted">
        These apps run in the cloud, so they need an address they can reach. Point a tunnel or HTTPS proxy at
        Hydrai’s front door, port <code>7744</code>. Never at 7733: that’s this dashboard.
      </p>
      <label class="field">
        <span>Public address</span>
        <input class="input" type="url" bind:value={address} placeholder="https://hydrai.example.com" autocomplete="off" />
      </label>
      <div class="acts">
        {#if door.url}
          <button type="button" class="btn danger" onclick={() => saveAddress('')} disabled={busy === 'address'}>Shut the door</button>
          <button type="button" class="btn ghost" onclick={() => (editingAddress = false)}>Cancel</button>
        {/if}
        <button class="btn primary" disabled={!address.trim() || busy === 'address'}>{door.url ? 'Save address' : 'Open the front door'}</button>
      </div>
    </form>
  {:else}
    <section class="card setup">
      <h2>Connect an app</h2>
      <p class="muted">
        In Claude: Customize, Connectors, Add custom connector. In ChatGPT on the web: Settings, Developer mode,
        Create app. In Gemini on the web: Connectors, add a custom app. Paste this link, then come back here to allow it.
      </p>
      <div class="link"><code>{door.url}/mcp</code><Copy text="{door.url}/mcp" /></div>
      <button class="btn small ghost change" onclick={() => { address = door.url; editingAddress = true; }}>Change address</button>
    </section>
  {/if}

  {#if door.apps.length}
    <h3 class="section-title apps">Connected</h3>
    <div class="list card">
      {#each door.apps as a (a.key_id)}
        <button class="row" onclick={() => edit(a)}>
          <span class="dot {a.enabled ? 'ok' : ''}"></span>
          <span class="grow">
            <span class="title">{a.name}</span>
            <span class="sub">May ask {can(a.allowed_agents)}</span>
          </span>
          {#if !a.enabled}<span class="pill">Off</span>{:else if a.last_used}<span class="faint when">used {ago(a.last_used)}</span>{/if}
          <Icon name="right" size={18} />
        </button>
      {/each}
    </div>
  {/if}
{/if}

<Sheet bind:open title={app?.name ?? ''}>
  {#if app}
    {#key app.key_id}
      <div class="stack">
        <div class="onoff">
          <div>
            <strong>Connected</strong>
            <p class="muted">Turn it off to stop {app.name} right away. You can turn it back on.</p>
          </div>
          <Toggle checked={works} label="Connected" onchange={(v) => (works = v)} />
        </div>
        <div class="field">
          <span>It may ask</span>
          <AgentPick bind:value={agents} />
        </div>
        <DeskSwitch keyId={app.key_id} name={app.name} />
        {#if app.can_wake}
          <div class="onoff">
            <div>
              <strong>Your agents can ask it</strong>
              <p class="muted">Hydrai sends their questions to one chat in {app.app}, and that chat answers.</p>
            </div>
            <Toggle checked={askable} label="Your agents can ask it" onchange={(v) => (askable = v)} />
          </div>
          {#if askable}
            <label class="field">
              <span>Name your agents use</span>
              <input class="input mono" bind:value={askName} autocomplete="off" spellcheck="false" />
              {#if !nameOk}<small class="err">Use a free name with letters, digits, “.”, “-” or “_”.</small>
              {:else}<small>Then choose who may ask it: in Keys, or here for your other apps.</small>{/if}
            </label>
            {#if listens}
              <p class="listens"><span class="dot ok"></span>A chat is listening.</p>
            {:else}
              <div class="field">
                <span>Paste this in the chat that should answer</span>
                <div class="link"><span class="say">{WATCH}</span><Copy text={WATCH} /></div>
                <small>If the app says it can’t, refresh Hydrai in its app settings first.</small>
              </div>
            {/if}
          {/if}
        {/if}
        {#if error}<p class="err">{error}</p>{/if}
        <div class="acts">
          {#if confirmRemove}
            <button class="btn danger" onclick={remove} disabled={busy === 'app'}>Yes, disconnect it</button>
            <button class="btn ghost" onclick={() => (confirmRemove = false)}>Keep it</button>
          {:else}
            <button class="btn danger" onclick={() => (confirmRemove = true)}><Icon name="trash" size={16} />Disconnect</button>
          {/if}
          <button class="btn primary" onclick={save} disabled={busy === 'app' || !nameOk}>Save changes</button>
        </div>
      </div>
    {/key}
  {/if}
</Sheet>

<style>
  .gap {
    margin-bottom: 14px;
  }
  .ask,
  .setup {
    padding: 22px;
    display: grid;
    gap: 16px;
    margin-bottom: 16px;
    max-width: 720px;
  }
  .ask {
    box-shadow: 0 0 0 2px var(--jade), var(--shadow);
  }
  .top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
  }
  .top > div {
    flex: 1 1 260px;
    display: grid;
    gap: 4px;
  }
  .code {
    font: 700 26px/1 var(--mono);
    letter-spacing: 0.05em;
    background: var(--jade-soft);
    color: var(--jade);
    border-radius: var(--r-md);
    padding: 14px 18px;
  }
  .setup {
    gap: 12px;
  }
  .setup p {
    max-width: 62ch;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 8px;
  }
  .link {
    display: flex;
    align-items: center;
    gap: 8px;
    background: var(--sunk);
    border-radius: var(--r-md);
    padding: 6px 6px 6px 14px;
  }
  .link code {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .link :global(.btn) {
    background: var(--surface);
  }
  .say {
    flex: 1;
    min-width: 0;
    font-size: 14px;
    line-height: 1.45;
    padding: 6px 0;
  }
  .listens {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .change {
    justify-self: start;
    margin-left: -10px;
    color: var(--muted);
  }
  .apps {
    margin-top: 26px;
  }
  .list {
    max-width: 720px;
  }
  .when {
    font-size: 14px;
    white-space: nowrap;
  }
  .onoff {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  .onoff p {
    font-size: 14px;
  }
  .field small {
    font-size: 13.5px;
  }
  .field :global(.none) {
    font-size: 14.5px;
  }
</style>
