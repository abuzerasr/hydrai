<script>
  // Shown once, right after a key is made: the key and how to use it.
  import Code from './Code.svelte';
  import Copy from './Copy.svelte';
  import Chips from './Chips.svelte';

  let { secret, model = 'smart', ondone } = $props();
  const origin = location.origin;
  let client = $state('openai');

  const snippets = $derived({
    openai: `Base URL:  ${origin}/v1
API key:   ${secret}
Model:     ${model}`,
    claude: `ANTHROPIC_BASE_URL=${origin} \\
ANTHROPIC_AUTH_TOKEN=${secret} \\
ANTHROPIC_MODEL=${model} \\
claude`,
    curl: `curl ${origin}/v1/chat/completions \\
  -H "Authorization: Bearer ${secret}" \\
  -H "content-type: application/json" \\
  -d '{"model": "${model}", "messages": [{"role": "user", "content": "Hello"}]}'`,
    python: `from openai import OpenAI

client = OpenAI(base_url="${origin}/v1", api_key="${secret}")
answer = client.chat.completions.create(
    model="${model}",
    messages=[{"role": "user", "content": "Hello"}],
)
print(answer.choices[0].message.content)`,
  });
  const notes = {
    openai: 'For n8n, OpenCode, Cursor, Open WebUI and anything with an “OpenAI-compatible” setting.',
    claude: 'Runs Claude Code on any model you route through Hydrai, tools included.',
    curl: 'A quick test from any terminal.',
    python: 'The official OpenAI library works as is. The Anthropic library works too, with the base URL without /v1.',
  };
</script>

<div class="stack">
  <div class="secret">
    <code>{secret}</code>
    <Copy text={secret} label="Copy key" />
  </div>
  <p class="warn">Copy it now. Hydrai keeps only a fingerprint, so it can’t show this key again.</p>

  <h3>Use it</h3>
  <Chips label="App" bind:value={client} options={[
    { value: 'openai', label: 'Most apps' }, { value: 'claude', label: 'Claude Code' },
    { value: 'curl', label: 'curl' }, { value: 'python', label: 'Python' }]} />
  <p class="muted note">{notes[client]}</p>
  <Code text={snippets[client]} />

  <div class="actions"><button class="btn primary" onclick={ondone}>Done</button></div>
</div>

<style>
  .secret {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
    padding: 16px;
    border-radius: var(--r-md);
    background: var(--jade-soft);
  }
  .secret code {
    flex: 1;
    min-width: 0;
    word-break: break-all;
    font-size: 14.5px;
    color: var(--ink);
  }
  .secret :global(.btn) {
    background: var(--jade);
    color: var(--jade-ink);
  }
  .warn {
    font-size: 13.5px;
    color: var(--amber);
    font-weight: 550;
  }
  h3 {
    margin-top: 6px;
  }
  .note {
    font-size: 13.5px;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
  }
</style>
