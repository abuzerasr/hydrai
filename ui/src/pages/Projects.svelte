<script>
  import { get, post } from '../lib/api.js';
  import { refresh } from '../lib/data.svelte.js';
  import { toast, go } from '../lib/state.svelte.js';
  import Sheet from '../components/Sheet.svelte';
  import ProjectForm from '../components/ProjectForm.svelte';
  import ModelPick from '../components/ModelPick.svelte';
  import Code from '../components/Code.svelte';
  import Icon from '../components/Icon.svelte';

  let all = $state(null);
  let loadError = $state('');
  let open = $state(false);
  let editing = $state(null);
  let look = $state(false);
  let shown = $state(null);
  let busy = $state(false);
  let stepError = $state('');
  let sure = $state(false);
  let model = $state('');
  let agentError = $state('');

  async function load() {
    try {
      all = await get('/projects');
      loadError = '';
    } catch (e) {
      loadError = e.message;
    }
  }
  $effect(() => {
    load();
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
  });

  const WORDS = {
    testing: ['Testing', 'shaky'],
    ready: ['Waiting for you', 'ok'],
    failed: ['Tests failed', 'down'],
    publishing: ['Putting it live', 'shaky'],
    watching: ['Live, watching it', 'shaky'],
    live: ['Live', 'ok'],
    undone: ['Taken back', 'down'],
  };
  const open_ = (c) => !['live', 'undone'].includes(c.state);
  const now_ = $derived((all?.changes ?? []).filter(open_));
  const past = $derived((all?.changes ?? []).filter((c) => !open_(c)));
  const size = (c) => {
    const n = c.files?.length ?? 0;
    return `${n} ${n === 1 ? 'file' : 'files'}`;
  };
  const current = $derived(shown ? { ...shown, ...(all?.changes ?? []).find((c) => c.id === shown.id) } : null);

  async function show(c) {
    shown = c;
    sure = false;
    stepError = '';
    look = true;
    try {
      const d = await get(`/changes/${c.id}`);
      if (shown?.id === c.id) shown = d;
    } catch (e) {
      stepError = e.message;
    }
  }
  async function step(what, done) {
    busy = true;
    stepError = '';
    try {
      await post(`/changes/${shown.id}/${what}`);
      toast(done);
      look = false;
      await load();
    } catch (e) {
      stepError = e.message;
    } finally {
      busy = false;
    }
  }
  async function addAgent() {
    agentError = '';
    try {
      await post('/projects/agent', { model });
      toast('The code helper is ready');
      await refresh('agent');
      await load();
    } catch (e) {
      agentError = e.message;
    }
  }
</script>

<header class="pagehead">
  <h1>Projects</h1>
  {#if all?.on}
    <button class="btn primary" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />Add project</button>
  {/if}
</header>
<p class="intro muted">
  Your agents can read these projects and prepare changes. A change is tested apart from your project, and goes live
  only after you approve it.
</p>
{#if loadError}<p class="err">{loadError}</p>{/if}

{#if all && !all.on}
  <section class="card off">
    <h2>Turn this on first</h2>
    <p class="muted">Working on projects is a separate part of Hydrai. Run this in the folder where Hydrai is installed:</p>
    <Code text={'sed -i "/^HYDRAI_CODE=/d" .env && HYDRAI_CODE=yes ./install.sh'} />
  </section>
{:else if all}
  {#if now_.length}
    <h2 class="sect">Changes</h2>
    <div class="list card">
      {#each now_ as c (c.id)}
        <button class="row" onclick={() => show(c)}>
          <span class="grow">
            <span class="title wrap">{c.about}</span>
            <span class="sub">{c.project}, {size(c)}</span>
          </span>
          <span class="pill {WORDS[c.state]?.[1]}">{WORDS[c.state]?.[0] ?? c.state}</span>
          <Icon name="right" size={18} />
        </button>
      {/each}
    </div>
  {/if}

  {#if all.projects.length && !all.agent}
    <section class="card off">
      <h2>Who should work on them?</h2>
      <p class="muted">Pick a model for the code helper. A strong one makes better changes. Your other agents and apps can then ask it, if you allow them to.</p>
      <ModelPick bind:value={model} label="Model for the code helper" />
      {#if agentError}<p class="err">{agentError}</p>{/if}
      <div><button class="btn primary" onclick={addAgent} disabled={!model.trim()}>Add the code helper</button></div>
    </section>
  {/if}

  <h2 class="sect">Your projects</h2>
  {#if all.projects.length}
    <div class="list card">
      {#each all.projects as p (p.name)}
        <button class="row" onclick={() => { editing = p; open = true; }}>
          <span class="dot {!p.enabled ? '' : p.sync?.error ? 'down' : p.sync?.commit ? 'ok' : ''}"></span>
          <span class="grow">
            <span class="title mono">{p.name}</span>
            <span class="sub">{p.enabled && p.sync?.error ? p.sync.error : p.spec.url}</span>
          </span>
          <span class="pill">{!p.enabled ? 'Off' : p.spec.test ? 'Tested' : 'No tests'}</span>
          <Icon name="right" size={18} />
        </button>
      {/each}
    </div>
    {#if !all.telegram}
      <p class="faint small">
        Want to approve from your phone? Add your own private Telegram bot in
        <button class="link" onclick={() => go('/channels')}>Channels</button> and write it “hi” once.
      </p>
    {/if}
  {:else}
    <div class="card empty">
      <p>No projects yet. Add one by its git address, and your agents can answer questions about it and prepare changes.</p>
    </div>
  {/if}

  {#if past.length}
    <h2 class="sect">Done</h2>
    <div class="list card">
      {#each past as c (c.id)}
        <button class="row" onclick={() => show(c)}>
          <span class="grow">
            <span class="title wrap">{c.about}</span>
            <span class="sub">{c.project}, {new Date(c.at * 1000).toLocaleString()}</span>
          </span>
          <span class="pill {WORDS[c.state]?.[1]}">{WORDS[c.state]?.[0]}</span>
          <Icon name="right" size={18} />
        </button>
      {/each}
    </div>
  {/if}
{/if}

<Sheet bind:open title={editing ? editing.name : 'Add project'}>
  {#key editing}
    <ProjectForm project={editing} box={all?.box} taken={(all?.projects ?? []).map((p) => p.name)}
      onsaved={(close) => { if (close) open = false; load(); }} />
  {/key}
</Sheet>

<Sheet bind:open={look} title={current?.project ?? ''}>
  {#if current}
    <div class="stack">
      <p class="about">{current.about}</p>
      <div><span class="pill {WORDS[current.state]?.[1]}">{WORDS[current.state]?.[0] ?? current.state}</span>
        {#if current.state === 'ready'}<span class="pill {current.tested ? 'ok' : 'shaky'}">{current.tested ? 'Tests passed' : 'Not tested'}</span>{/if}</div>
      {#if current.note}<p class="muted">{current.note}</p>{/if}
      {#if current.careful?.length && open_(current)}
        <p class="warn">This touches important files: <span class="mono">{current.careful.join(', ')}</span>. Look at the change below before you approve it.</p>
      {/if}
      {#if current.diff}
        <div class="box" role="region" aria-label="What changes">
          {#each current.diff.split('\n') as l, i (i)}{@const head = /^(@@|diff |index |\+\+\+ |--- )/.test(l)}<div class:at={head} class:add={!head && l[0] === '+'} class:del={!head && l[0] === '-'}>{l || ' '}</div>{/each}
        </div>
      {/if}
      {#if current.output}
        <details open={current.state === 'failed'}>
          <summary>What the tests said</summary>
          <pre class="box">{current.output.slice(-8000)}</pre>
        </details>
      {/if}
      {#if stepError}<p class="err">{stepError}</p>{/if}
      <div class="actions">
        {#if ['ready', 'failed', 'testing'].includes(current.state)}
          <button class="btn danger" disabled={busy} onclick={() => step('drop', 'Thrown away')}><Icon name="trash" size={16} />Throw away</button>
        {/if}
        <span class="spacer"></span>
        {#if current.state === 'failed'}
          <button class="btn" disabled={busy} onclick={() => step('test', 'Testing again')}>Test again</button>
        {/if}
        {#if current.state === 'ready'}
          {#if sure || (current.tested && !current.careful?.length)}
            <button class="btn primary" disabled={busy} onclick={() => step('approve', 'Putting it live')}>{sure ? 'Yes, put it live' : 'Approve'}</button>
          {:else}
            <button class="btn primary" onclick={() => (sure = true)}>Approve…</button>
          {/if}
        {/if}
      </div>
    </div>
  {/if}
</Sheet>

<style>
  h2 {
    font: 650 17px var(--display);
    margin: 0;
  }
  .sect {
    margin: 26px 4px 10px;
  }
  .off {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 12px;
    padding: 20px;
    margin: 20px 0;
  }
  .off p,
  .about,
  .small {
    margin: 0;
  }
  .small {
    font-size: 14px;
    margin: 12px 4px;
  }
  .row .wrap {
    white-space: normal;
  }
  .about {
    font-size: 17px;
    line-height: 1.45;
  }
  .link {
    border: 0;
    background: none;
    padding: 0;
    font: inherit;
    color: var(--jade);
    text-decoration: underline;
  }
  .warn {
    margin: 0;
    padding: 12px 14px;
    border-radius: var(--r-md);
    background: var(--surface);
    box-shadow: inset 3px 0 0 var(--ember);
    overflow-wrap: anywhere;
  }
  .box {
    margin: 0;
    padding: 12px 0;
    max-height: 420px;
    overflow: auto;
    background: var(--surface);
    border-radius: var(--r-md);
    font: 12.5px/1.6 var(--mono);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .box > div,
  pre.box {
    padding-inline: 14px;
  }
  .add {
    background: color-mix(in srgb, var(--jade) 16%, transparent);
  }
  .del {
    background: color-mix(in srgb, var(--ember) 16%, transparent);
  }
  .at {
    color: var(--muted);
  }
  summary {
    cursor: pointer;
    font-weight: 600;
    padding: 6px 0;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    align-items: center;
  }
  .spacer {
    flex: 1;
  }
</style>
