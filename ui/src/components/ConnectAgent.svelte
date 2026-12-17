<script>
  // Connect an agent that lives elsewhere, so it can use Hydrai's tools and
  // models. Agents in Docker here are found and set up by Hydrai itself; for
  // anything else Hydrai makes a key and shows exactly what to paste.
  import { get, post } from '../lib/api.js';
  import { refresh } from '../lib/data.svelte.js';
  import { toast, go } from '../lib/state.svelte.js';
  import Code from './Code.svelte';
  import { LABELS, settings } from '../lib/connect.js';
  import Icon from './Icon.svelte';

  let { onclose } = $props();

  const ELSEWHERE = [
    { kind: 'claude-desktop', hint: 'The desktop app' },
    { kind: 'claude-code', hint: 'In a terminal' },
    { kind: 'cursor', hint: 'The code editor' },
    { kind: 'nanobot', hint: 'On another machine' },
    { kind: 'hermes', hint: 'On another machine' },
    { kind: 'openclaw', hint: 'On another machine' },
    { kind: 'other', hint: 'Anything that speaks MCP' },
  ];

  let scan = $state(null); // { docker, docker_error, containers, links }
  let showAll = $state(false);
  let busy = $state(''); // what's being connected
  let result = $state(null);
  let seenAt = $state(null);
  let restarting = $state(false);

  async function look() {
    try {
      scan = await get('/connect');
    } catch (e) {
      scan = { docker: false, docker_error: e.message, containers: [], links: [] };
    }
  }
  look();

  const agents = $derived((scan?.containers ?? []).filter((c) => ['nanobot', 'hermes', 'openclaw'].includes(c.kind)));
  const others = $derived((scan?.containers ?? []).filter((c) => !['nanobot', 'hermes', 'openclaw'].includes(c.kind)));

  async function connect(kind, container = null) {
    busy = container ?? kind;
    result = null;
    seenAt = null;
    try {
      result = await post('/connect', { kind, container, origin: location.origin });
      refresh('keys');
    } catch (e) {
      toast(e.message, 'bad');
    } finally {
      busy = '';
    }
  }

  // Wait for the agent to use its key: that's when it's really connected.
  $effect(() => {
    if (!result || seenAt) return;
    const name = result.name;
    const t = setInterval(async () => {
      try {
        const l = (await get('/connect?quick=1')).links.find((l) => l.name === name);
        if (l?.seen) seenAt = l.seen;
      } catch {}
    }, 2000);
    return () => clearInterval(t);
  });

  async function restart() {
    restarting = true;
    try {
      await post(`/connect/${encodeURIComponent(result.name)}/restart`);
      toast(`Restarted ${result.name}`);
    } catch (e) {
      toast(e.message, 'bad');
    } finally {
      restarting = false;
    }
  }

  const display = $derived(result ? (result.container ?? LABELS[result.kind]) : '');

  const how = $derived(result ? settings(result) : null);
</script>

{#if !result}
  <div class="stack">
    {#if busy}
      <div class="working"><span class="spin"></span>Connecting {busy}…</div>
    {/if}

    {#if scan === null}
      <p class="muted">Looking for agents on this server…</p>
    {:else if scan.docker}
      <section>
        <h3 class="section-title">Found on this server</h3>
        {#if agents.length}
          <div class="list card">
            {#each agents as c (c.name)}
              <div class="row">
                <div class="grow">
                  <span class="title">{c.name}<span class="pill">{LABELS[c.kind]}</span>{#if c.connected}<span class="pill ok">Connected</span>{/if}</span>
                  <span class="sub">{!c.running ? 'Stopped' : c.kind === 'nanobot' ? 'Nothing to paste: Hydrai sets it up' : 'Running in Docker'}</span>
                </div>
                <button class="btn {c.connected ? '' : 'primary'}" disabled={!!busy || !c.running} onclick={() => connect(c.kind, c.name)}>
                  {c.connected ? 'Connect again' : 'Connect'}
                </button>
              </div>
            {/each}
          </div>
        {:else}
          <p class="muted small">No nanobot, Hermes or OpenClaw running in Docker here.</p>
        {/if}
        {#if others.length}
          <button class="btn ghost small more" onclick={() => (showAll = !showAll)}>
            {showAll ? 'Hide' : 'Show'} the other {others.length} apps in Docker
          </button>
          {#if showAll}
            <div class="list card">
              {#each others as c (c.name)}
                <div class="row">
                  <div class="grow">
                    <span class="title">{c.name}{#if c.connected}<span class="pill ok">Connected</span>{/if}</span>
                    <span class="sub mono">{c.image}</span>
                  </div>
                  <button class="btn small" disabled={!!busy || !c.running} onclick={() => connect('other', c.name)}>Connect</button>
                </div>
              {/each}
            </div>
          {/if}
        {/if}
      </section>
    {:else}
      <p class="note small">
        {#if scan.docker_error}Agents in Docker can’t be looked for right now: {scan.docker_error}.
        {:else}Finding agents in Docker is turned off for this Hydrai, so agents here are set up by pasting, like the ones below.{/if}
      </p>
    {/if}

    <section>
      <h3 class="section-title">Somewhere else</h3>
      <p class="muted small" style="margin-bottom: 10px">
        Claude, Duet, ChatGPT, Dots or Gemini? They connect on the
        <a href="/apps" onclick={(e) => { e.preventDefault(); onclose?.(); go('/apps'); }}>Apps page</a>.
      </p>
      <div class="grid">
        {#each ELSEWHERE as e (e.kind)}
          <button class="choice" disabled={!!busy} onclick={() => connect(e.kind)}>
            <strong>{LABELS[e.kind]}</strong>
            <span>{e.hint}</span>
          </button>
        {/each}
      </div>
    </section>
  </div>
{:else}
  <div class="stack">
    <ul class="steps">
      {#if result.network}<li><Icon name="check" size={16} />Hydrai joined {display}’s network</li>{/if}
      <li><Icon name="check" size={16} />Made a key for {display}, with every tool</li>
      {#if result.configured}<li><Icon name="check" size={16} />Added Hydrai to {display}’s settings (the old file is kept as a backup)</li>{/if}
      {#if result.restarted}<li><Icon name="check" size={16} />Restarted {display}</li>{/if}
    </ul>
    {#if result.note}<p class="note small">{result.note}</p>{/if}

    {#if !result.configured}
      <section class="paste">
        <h3 class="section-title">Last step: paste this into {display}</h3>
        <p class="small">{how.where}</p>
        <Code text={how.text} />
        {#if result.container}
          <button class="btn" disabled={restarting} onclick={restart}>{restarting ? 'Restarting…' : `I’ve pasted it, restart ${display}`}</button>
        {:else if !result.mcp_url.startsWith('http://hydrai')}
          <p class="small faint">{result.mcp_url.replace('/mcp', '')} is the address you opened this dashboard with; {display} must be able to open it too.</p>
        {/if}
      </section>
    {/if}

    <div class="status {seenAt ? 'on' : ''}">
      {#if seenAt}
        <Icon name="check" size={22} /><span><strong>{display} is connected.</strong> It can use Hydrai’s tools now. Try asking it to list them.</span>
      {:else}
        <span class="spin"></span><span>Waiting for {display} to connect…</span>
      {/if}
    </div>

    <details>
      <summary>Use Hydrai’s models in {display} too</summary>
      <p class="small muted">Any app that works with OpenAI or Anthropic can use the models from Hydrai. Give it this address and the same key.</p>
      <Code text={`Address:  ${result.models_url}\nKey:      ${result.key}`} />
    </details>
    <p class="small faint">The key is shown only now. Connecting again makes a new one.</p>

    <div class="actions">
      <button class="btn ghost" onclick={() => { result = null; look(); }}><Icon name="back" size={16} />Connect another</button>
      <span class="spacer"></span>
      <button class="btn primary" onclick={() => onclose?.()}>Done</button>
    </div>
  </div>
{/if}

<style>
  section,
  details[open] {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
    min-width: 0;
  }
  .row .sub {
    white-space: normal;
  }
  .small {
    font-size: 13.5px;
    margin: 0;
  }
  .title .pill {
    margin-left: 6px;
    vertical-align: 1px;
  }
  .more {
    justify-self: start;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
    gap: 10px;
  }
  .choice {
    display: grid;
    gap: 2px;
    text-align: left;
    padding: 12px 14px;
    border: 0;
    border-radius: var(--r-md);
    background: var(--surface);
    box-shadow: var(--shadow);
    min-width: 0;
  }
  .choice:hover:not(:disabled) {
    outline: 2px solid var(--jade);
  }
  .choice strong {
    font: 650 15px var(--display);
  }
  .choice span {
    font-size: 12.5px;
    color: var(--muted);
  }
  .working,
  .status {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 14px 16px;
    border-radius: var(--r-md);
    background: var(--surface);
  }
  .status.on {
    background: var(--jade-soft);
    color: var(--jade);
  }
  .status.on strong {
    color: inherit;
  }
  .spin {
    width: 16px;
    height: 16px;
    flex: none;
    border-radius: 50%;
    border: 2px solid var(--sunk);
    border-top-color: var(--jade);
    animation: spin 0.9s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .spin {
      animation-duration: 3s;
    }
  }
  .steps {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 8px;
  }
  .steps li {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    line-height: 1.4;
  }
  .steps :global(svg) {
    color: var(--jade);
    flex: none;
    margin-top: 2px;
  }
  .note {
    padding: 12px 14px;
    border-radius: var(--r-md);
    background: var(--sunk);
  }
  .paste {
    min-width: 0;
  }
  details summary {
    cursor: pointer;
    font-weight: 600;
    padding: 4px 0;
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
