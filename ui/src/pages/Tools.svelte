<script>
  import { get, post } from '../lib/api.js';
  import { data } from '../lib/data.svelte.js';
  import Sheet from '../components/Sheet.svelte';
  import McpForm from '../components/McpForm.svelte';
  import Code from '../components/Code.svelte';
  import Icon from '../components/Icon.svelte';
  import Chips from '../components/Chips.svelte';

  let open = $state(false);
  let editing = $state(null);
  let tools = $state(null);
  let loadError = $state('');
  let trying = $state(null);
  let tryOpen = $state(false);
  let args = $state('{}');
  let result = $state(null);
  let running = $state(false);
  let client = $state('claude');

  async function load() {
    loadError = '';
    try {
      tools = await get('/tools');
    } catch (e) {
      loadError = e.message;
    }
  }
  $effect(() => {
    data.mcp; // reload when servers change
    load();
  });

  const groups = $derived.by(() => {
    const g = new Map();
    for (const t of tools ?? []) {
      const i = t.name.indexOf('__');
      const server = i > 0 ? t.name.slice(0, i) : 'other';
      if (!g.has(server)) g.set(server, []);
      g.get(server).push(t);
    }
    return [...g.entries()];
  });

  function example(t) {
    const props = t.inputSchema?.properties ?? {};
    const out = {};
    for (const [k, v] of Object.entries(props)) out[k] = v.type === 'number' || v.type === 'integer' ? 0 : v.type === 'boolean' ? false : '';
    return JSON.stringify(out, null, 2);
  }
  function openTry(t) {
    trying = t;
    args = example(t);
    result = null;
    tryOpen = true;
  }
  async function run() {
    running = true;
    result = null;
    try {
      result = await post('/tools/call', { name: trying.name, arguments: JSON.parse(args || '{}') });
    } catch (e) {
      result = { isError: true, content: [{ type: 'text', text: e instanceof SyntaxError ? 'The input is not valid JSON.' : e.message }] };
    } finally {
      running = false;
    }
  }
  const resultText = $derived(
    result ? (result.content ?? []).map((c) => (c.type === 'text' ? c.text : `[${c.type}]`)).join('\n') || JSON.stringify(result, null, 2) : ''
  );

  const mcpUrl = `${location.origin}/mcp`;
  const setup = $derived(
    client === 'claude'
      ? `claude mcp add --transport http hydrai ${mcpUrl} \\\n  --header "Authorization: Bearer hyd_your_key"`
      : client === 'codex'
        ? `# ~/.codex/config.toml\n[mcp_servers.hydrai]\nurl = "${mcpUrl}"\nbearer_token_env_var = "HYDRAI_KEY"`
        : `{\n  "mcpServers": {\n    "hydrai": {\n      "url": "${mcpUrl}",\n      "headers": { "Authorization": "Bearer hyd_your_key" }\n    }\n  }\n}`
  );
</script>

<header class="pagehead">
  <h1>Tools</h1>
  <button class="btn primary" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />Add MCP server</button>
</header>
<p class="intro muted">
  Connect MCP servers once. Hydrai offers all their tools through one MCP address, to any AI app and to your agents,
  and each key can be limited to some of them.
</p>

<section class="card connect">
  <h2>Use these tools from your AI apps</h2>
  <Chips label="App" bind:value={client} options={[
    { value: 'claude', label: 'Claude Code' }, { value: 'codex', label: 'Codex' }, { value: 'json', label: 'Cursor and others' }]} />
  <Code text={setup} />
  <p class="faint small">Use a Hydrai key from Keys. A key that is limited to some tools only sees those.</p>
</section>

<h2 class="sect">MCP servers</h2>
{#if data.mcp.length}
  <div class="list card">
    {#each data.mcp as s (s.name)}
      {@const count = (tools ?? []).filter((t) => t.name.startsWith(s.name + '__')).length}
      <button class="row" onclick={() => { editing = s; open = true; }}>
        <span class="dot {!s.enabled ? '' : tools === null ? '' : count ? 'ok' : 'down'}"></span>
        <span class="grow">
          <span class="title mono">{s.name}</span>
          <span class="sub mono">{s.spec.url}</span>
        </span>
        <span class="pill {s.enabled && tools && !count ? 'down' : ''}">
          {!s.enabled ? 'Off' : tools === null ? '…' : count ? `${count} tools` : 'Not answering'}
        </span>
        <Icon name="right" size={18} />
      </button>
    {/each}
  </div>
{:else}
  <div class="card empty">
    <p>No MCP servers yet. Hydrai’s own tools are below; add a server to bring in more.</p>
  </div>
{/if}

<h2 class="sect">Every tool</h2>
{#if loadError}<p class="err">{loadError}</p>{/if}
{#if tools === null}
  <p class="faint">Asking the servers…</p>
{:else}
  {#each groups as [server, list] (server)}
    <div class="group">
      <h3 class="mono">{server}</h3>
      <div class="list card">
        {#each list as t (t.name)}
          <button class="row" onclick={() => openTry(t)}>
            <Icon name="tool" size={18} />
            <span class="grow">
              <span class="title mono">{t.name}</span>
              {#if t.description}<span class="sub">{t.description}</span>{/if}
            </span>
            <span class="trylabel">Try</span>
          </button>
        {/each}
      </div>
    </div>
  {/each}
{/if}

<Sheet bind:open title={editing ? editing.name : 'Add MCP server'}>
  {#key editing}
    <McpForm server={editing} taken={data.mcp.map((s) => s.name)} onsaved={() => (open = false)} />
  {/key}
</Sheet>

<Sheet bind:open={tryOpen} title={trying?.name ?? ''}>
  {#if trying}
    <div class="stack">
      {#if trying.description}<p class="muted">{trying.description}</p>{/if}
      <label class="field">
        <span>Input</span>
        <textarea class="input mono" rows="6" bind:value={args} spellcheck="false"></textarea>
      </label>
      <button class="btn primary" onclick={run} disabled={running}>{running ? 'Running…' : 'Run tool'}</button>
      {#if result}
        <div class="result" class:bad={result.isError}>
          <strong>{result.isError ? 'The tool said no' : 'Result'}</strong>
          <pre>{resultText}</pre>
        </div>
      {/if}
    </div>
  {/if}
</Sheet>

<style>
  .connect {
    grid-template-columns: minmax(0, 1fr);
    padding: 20px;
    display: grid;
    gap: 12px;
    margin-bottom: 28px;
  }
  h2 {
    font: 650 17px var(--display);
    margin: 0;
  }
  .sect {
    margin: 26px 4px 10px;
  }
  .group {
    margin-bottom: 16px;
  }
  h3 {
    font-size: 13px;
    color: var(--muted);
    margin: 0 6px 8px;
    font-weight: 600;
  }
  .small {
    font-size: 13px;
    margin: 0;
  }
  .trylabel {
    font-size: 13px;
    font-weight: 600;
    color: var(--jade);
  }
  textarea.input {
    resize: vertical;
    line-height: 1.5;
  }
  .result {
    background: var(--surface);
    border-radius: var(--r-md);
    padding: 14px 16px;
    display: grid;
    gap: 6px;
  }
  .result.bad strong {
    color: var(--ember);
  }
  .result pre {
    margin: 0;
    white-space: pre-wrap;
    word-break: break-word;
    font: 13px/1.55 var(--mono);
    max-height: 320px;
    overflow: auto;
  }
</style>
