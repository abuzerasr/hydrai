<script>
  import { get, post, del } from '../lib/api.js';
  import { toast } from '../lib/state.svelte.js';
  import { ago } from '../lib/format.js';
  import ConnectAgent from '../components/ConnectAgent.svelte';
  import { data } from '../lib/data.svelte.js';
  import { go } from '../lib/state.svelte.js';
  import Sheet from '../components/Sheet.svelte';
  import AgentForm from '../components/AgentForm.svelte';
  import Icon from '../components/Icon.svelte';
  import Code from '../components/Code.svelte';

  let open = $state(false);
  let editing = $state(null);
  let runOpen = $state(false);
  let running = $state(null);
  let task = $state('');
  let session = $state('');
  let busy = $state(false);
  let answer = $state('');
  let failed = $state('');

  function startRun(a) {
    running = a;
    task = '';
    answer = '';
    failed = '';
    runOpen = true;
  }
  async function run() {
    busy = true;
    answer = '';
    failed = '';
    try {
      answer = (await post(`/agents/${encodeURIComponent(running.name)}/run`, { task, session: session.trim() })).text;
    } catch (e) {
      failed = e.message;
    } finally {
      busy = false;
    }
  }
  const shared = $derived(data.agent.filter((a) => a.enabled && a.spec.a2a));

  // Agents elsewhere that use Hydrai (Connect an agent).
  let connectOpen = $state(false);
  let links = $state([]);
  let removing = $state('');
  let confirmRemove = $state('');
  async function loadLinks() {
    try {
      links = (await get('/connect?quick=1')).links;
    } catch {}
  }
  $effect(() => {
    loadLinks();
    const t = setInterval(loadLinks, 15000);
    return () => clearInterval(t);
  });
  $effect(() => {
    if (!connectOpen) loadLinks();
  });
  async function disconnect(l) {
    removing = l.name;
    try {
      const r = await del(`/connect/${encodeURIComponent(l.name)}`);
      toast(r?.note ?? `Disconnected ${l.name}`, r?.note ? 'bad' : undefined);
      confirmRemove = '';
      await loadLinks();
    } catch (e) {
      toast(e.message, 'bad');
    } finally {
      removing = '';
    }
  }
</script>

<header class="pagehead">
  <h1>Agents</h1>
  <div class="headbtns">
    <button class="btn" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />New agent</button>
    <button class="btn primary" onclick={() => (connectOpen = true)}><Icon name="agent" size={18} />Connect an agent</button>
  </div>
</header>
<p class="intro muted">
  Agents work through a job with tools until it’s done. Connect the agents you already use (a nanobot, Hermes,
  OpenClaw, Claude Desktop…) so they get Hydrai’s tools and models, or make a new one here. Watch every step in
  <a href="/live" onclick={(e) => { e.preventDefault(); go('/live'); }}>Live</a>.
</p>

{#if links.length}
  <section class="linked">
    <h3 class="section-title">Connected to Hydrai</h3>
    <div class="list card">
      {#each links as l (l.name)}
        <div class="row">
          <span class="dot {l.seen ? 'ok' : 'idle'}"></span>
          <div class="grow">
            <span class="title">{l.name}</span>
            <span class="sub">{l.seen ? `Used Hydrai ${ago(l.seen)}` : 'Not seen yet. It shows up here once it uses Hydrai.'}</span>
          </div>
          {#if confirmRemove === l.name}
            <button class="btn danger small" disabled={removing === l.name} onclick={() => disconnect(l)}>{removing === l.name ? 'Disconnecting…' : 'Yes, disconnect'}</button>
            <button class="btn ghost small" onclick={() => (confirmRemove = '')}>Keep</button>
          {:else}
            <button class="btn ghost small" onclick={() => (confirmRemove = l.name)}>Disconnect</button>
          {/if}
        </div>
      {/each}
    </div>
  </section>
{/if}

{#if data.agent.length}
  <div class="list card">
    {#each data.agent as a (a.name)}
      <div class="row">
        <button class="grow open" onclick={() => { editing = a; open = true; }}>
          <span class="title">{a.name}
            {#if a.spec.connect === 'app'}<span class="pill">App chat</span>{:else if a.spec.url}<span class="pill">{({ openai: 'OpenAI API', nanobot: 'nanobot', a2a: 'A2A' })[a.spec.connect ?? 'a2a']}</span>{/if}
            {#if a.spec.a2a}<span class="pill ok">Shared</span>{/if}
            {#if !a.enabled}<span class="pill">Off</span>{/if}
          </span>
          <span class="sub">{a.spec.role || (a.spec.url || a.spec.model || 'A chat in a connected app')}{#if a.spec.tools?.length} · {a.spec.tools.length} tool{a.spec.tools.length > 1 ? 's' : ''}{/if}</span>
        </button>
        <button class="btn" onclick={() => startRun(a)} disabled={!a.enabled}><Icon name="play" size={16} />Run</button>
      </div>
    {/each}
  </div>
{:else}
  <div class="card empty">
    <p>{links.length ? 'Make an agent of your own here: give it a model, a job and some tools.' : 'No agents yet. Connect one you already use, or make one: give it a model, a job and some tools.'}</p>
    <button class="btn primary" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />New agent</button>
  </div>
{/if}

{#if shared.length}
  <section class="card a2a">
    <h2>Shared with other agent systems</h2>
    <p class="muted small">Any A2A client can find these agents and send them jobs with a Hydrai key.</p>
    <Code text={`${location.origin}/.well-known/agent-card.json`} />
  </section>
{/if}

<Sheet bind:open title={editing ? editing.name : 'New agent'}>
  {#key editing}
    <AgentForm agent={editing} taken={data.agent.map((a) => a.name)} onsaved={() => (open = false)} />
  {/key}
</Sheet>

<Sheet bind:open={connectOpen} title="Connect an agent">
  {#if connectOpen}
    <ConnectAgent onclose={() => (connectOpen = false)} />
  {/if}
</Sheet>

<Sheet bind:open={runOpen} title={running ? `Run ${running.name}` : ''}>
  {#if running}
    <div class="stack">
      <label class="field">
        <span>The job</span>
        <textarea class="input" rows="4" bind:value={task} placeholder="Everything it needs to know"></textarea>
      </label>
      <label class="field">
        <span>Conversation</span>
        <input class="input mono" bind:value={session} placeholder="Optional, e.g. trip-plan" autocomplete="off" spellcheck="false" />
        <small>Use the same name again and the agent remembers the earlier jobs. Empty: a fresh start each time.</small>
      </label>
      <div class="runrow">
        <button class="btn primary" onclick={run} disabled={busy || !task.trim()}>{busy ? 'Working…' : 'Start'}</button>
        <a href="/live" class="btn ghost" onclick={(e) => { e.preventDefault(); runOpen = false; go('/live'); }}><Icon name="live" size={16} />Watch live</a>
      </div>
      {#if failed}<p class="err">{failed}</p>{/if}
      {#if answer}<div class="answer">{answer}</div>{/if}
    </div>
  {/if}
</Sheet>

<style>
  .headbtns {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  @media (max-width: 600px) {
    .pagehead {
      flex-wrap: wrap;
    }
    .headbtns {
      width: 100%;
    }
  }
  .linked {
    display: grid;
    gap: 10px;
    margin-bottom: 24px;
  }
  .linked .dot {
    flex: none;
  }
  .open {
    border: 0;
    background: none;
    text-align: left;
    padding: 0;
    min-width: 0;
  }
  .row:hover {
    background: color-mix(in srgb, var(--sunk) 55%, transparent);
  }
  .title .pill {
    margin-left: 6px;
    vertical-align: 1px;
  }
  .a2a {
    grid-template-columns: minmax(0, 1fr);
    margin-top: 24px;
    padding: 20px;
    display: grid;
    gap: 10px;
  }
  h2 {
    font: 650 17px var(--display);
    margin: 0;
  }
  .small {
    font-size: 13.5px;
    margin: 0;
  }
  textarea.input {
    resize: vertical;
    font: inherit;
    line-height: 1.45;
  }
  .runrow {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .runrow a {
    text-decoration: none;
  }
  .answer {
    background: var(--surface);
    border-radius: var(--r-md);
    padding: 14px 16px;
    white-space: pre-wrap;
    line-height: 1.55;
  }
</style>
