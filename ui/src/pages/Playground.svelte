<script>
  import { data, modelNames, label } from '../lib/data.svelte.js';
  import ModelName from '../components/ModelName.svelte';
  import { compact, ms } from '../lib/format.js';
  import Sheet from '../components/Sheet.svelte';
  import Icon from '../components/Icon.svelte';

  // Claude Code / Codex plans answer only inside those apps, never here.
  const planProviders = $derived(
    new Set(data.providers.filter((p) => !p.has_key && /api\.anthropic\.com|chatgpt\.com\/backend-api\/codex/.test(p.base_url)).map((p) => p.name)),
  );
  const onPlan = (m) => planProviders.has(m.split('/')[0]);
  const all = $derived(modelNames().filter((m) => !onPlan(m)));
  const planFirst = $derived(onPlan(data.blend.find((b) => b.name === model)?.spec?.heads?.[0] ?? ''));
  let model = $state('');
  let picking = $state(false);
  let search = $state('');
  let typed = $state('');
  let messages = $state([]); // { role, content, meta?, error? }
  let busy = $state(false);
  let ctrl = null;
  let scroller = $state();

  $effect(() => {
    if (!model && all.length) model = all[0];
  });
  const quick = $derived(all.slice(0, 4));
  const found = $derived(all.filter((m) => `${m} ${label(m) ?? ''}`.toLowerCase().includes(search.toLowerCase())).slice(0, 200));

  function scrollDown() {
    queueMicrotask(() => scroller?.scrollTo({ top: scroller.scrollHeight, behavior: 'smooth' }));
  }

  async function send() {
    const text = typed.trim();
    if (!text || busy || !model) return;
    typed = '';
    messages.push({ role: 'user', content: text });
    const answer = { role: 'assistant', content: '', meta: null, error: '' };
    messages.push(answer);
    const a = messages[messages.length - 1];
    busy = true;
    scrollDown();
    ctrl = new AbortController();
    const started = performance.now();
    let first = null;
    let usage = null;
    try {
      const r = await fetch('/api/v1/playground', {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'x-hydrai-request': '1' },
        body: JSON.stringify({
          model,
          stream: true,
          stream_options: { include_usage: true },
          messages: messages.slice(0, -1).filter((m) => !m.error).map((m) => ({ role: m.role, content: m.content })),
        }),
        signal: ctrl.signal,
      });
      const provider = r.headers.get('x-hydrai-provider');
      // Blends say what each head did, e.g. "claude refused (judge: refused); deepseek answered".
      const trail = r.headers.get('x-hydrai-blend')?.split('; ') ?? null;
      if (!r.ok) {
        const body = await r.json().catch(() => null);
        throw new Error(body?.error?.message ?? body?.error ?? `Hydrai answered ${r.status}`);
      }
      const reader = r.body.getReader();
      const dec = new TextDecoder();
      let buf = '';
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let cut;
        while ((cut = buf.indexOf('\n\n')) >= 0) {
          const frame = buf.slice(0, cut);
          buf = buf.slice(cut + 2);
          for (const line of frame.split('\n')) {
            if (!line.startsWith('data:')) continue;
            const d = line.slice(5).trim();
            if (d === '[DONE]') continue;
            let j;
            try {
              j = JSON.parse(d);
            } catch {
              continue;
            }
            if (j.error) throw new Error(j.error.message ?? 'The provider stopped with an error');
            if (j.usage) usage = j.usage;
            const piece = j.choices?.[0]?.delta?.content;
            if (piece) {
              first ??= performance.now();
              a.content += piece;
              scrollDown();
            }
          }
        }
      }
      a.meta = { provider, trail, first: first ? first - started : null, total: performance.now() - started, usage };
    } catch (e) {
      a.error = e.name === 'AbortError' ? 'Stopped.' : e.message;
    } finally {
      busy = false;
      ctrl = null;
      scrollDown();
    }
  }

  function metaText(m) {
    const parts = [];
    if (m.provider) parts.push(`Answered by ${m.provider}`);
    if (m.first != null) parts.push(`first words in ${ms(m.first)}`);
    parts.push(`done in ${ms(m.total)}`);
    if (m.usage) parts.push(`${compact(m.usage.prompt_tokens)} + ${compact(m.usage.completion_tokens)} tokens`);
    return parts.join(', ');
  }

  function key(e) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
    }
  }
</script>

<header class="pagehead">
  <h1>Playground</h1>
  {#if messages.length}<button class="btn ghost" onclick={() => (messages = [])} disabled={busy}>New chat</button>{/if}
</header>

{#if !all.length}
  <div class="card empty"><p>Add a provider with at least one model, or make a route, to try it here.</p></div>
{:else}
  <div class="pick">
    {#each quick as m (m)}
      <button class:on={model === m} title={label(m) ? m : undefined} onclick={() => (model = m)}>{label(m) ?? m}</button>
    {/each}
    {#if !quick.includes(model)}<button class="on">{label(model) ?? model}</button>{/if}
    <button class="more" onclick={() => (picking = true)}><Icon name="search" size={15} />All models</button>
  </div>
  {#if planFirst}
    <p class="muted small">{model} starts with your Claude Code or Codex plan, which only answers inside that app. Here, the next model answers.</p>
  {/if}

  <div class="chat card" bind:this={scroller}>
    {#if !messages.length}
      <div class="hello">
        <p>Ask <code>{model}</code> anything. The answer goes through Hydrai like any app’s would: routes, fallback and the activity log included.</p>
      </div>
    {/if}
    {#each messages as m, i (i)}
      <div class="msg {m.role}">
        {#if m.content}<div class="bubble">{m.content}</div>{/if}
        {#if m.role === 'assistant' && !m.content && !m.error && busy}<div class="bubble wait"><span></span><span></span><span></span></div>{/if}
        {#if m.error}<p class="err">{m.error}</p>{/if}
        {#if m.meta}
          {#if m.meta.trail}
            <ol class="trail" aria-label="What each model did">
              {#each m.meta.trail as step, i (i)}<li class:no={/ refused| failed/.test(step) && !step.includes("stopped")}>{step}</li>{/each}
            </ol>
          {/if}
          <p class="meta">{metaText(m.meta)}</p>
        {/if}
      </div>
    {/each}
  </div>

  <div class="composer card">
    <textarea class="input" rows="2" bind:value={typed} onkeydown={key} placeholder="Type a message" title="Enter sends, Shift+Enter adds a line"></textarea>
    {#if busy}
      <button class="btn" onclick={() => ctrl?.abort()}><Icon name="stop" size={16} />Stop</button>
    {:else}
      <button class="btn primary" onclick={send} disabled={!typed.trim()}><Icon name="send" size={16} />Send</button>
    {/if}
  </div>
{/if}

<Sheet bind:open={picking} title="Choose a model">
  <div class="stack">
    <input class="input" bind:value={search} placeholder="Search or type provider/model" />
    {#if search.includes('/') && !all.includes(search)}
      <button class="btn" onclick={() => { model = search.trim(); picking = false; }}>Use <code>{search}</code></button>
    {/if}
    <div class="list card">
      {#each found as m (m)}
        <button class="row" onclick={() => { model = m; picking = false; }}>
          <span class="grow"><ModelName spec={m} /></span>
          {#if data.routes.some((r) => r.name === m)}<span class="pill">route</span>{/if}
          {#if m === model}<Icon name="check" size={16} />{/if}
        </button>
      {/each}
    </div>
  </div>
</Sheet>

<style>
  .pick {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-bottom: 12px;
  }
  .pick button {
    border: 0;
    border-radius: 999px;
    padding: 7px 14px;
    background: var(--surface);
    font: 13.5px var(--mono);
    color: var(--muted);
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .pick button.on {
    background: var(--ink);
    color: var(--bg);
  }
  .pick .more {
    font-family: var(--body);
    display: inline-flex;
    gap: 6px;
    align-items: center;
  }
  .chat {
    height: min(58dvh, 560px);
    overflow-y: auto;
    padding: 20px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .hello {
    margin: auto;
    max-width: 46ch;
    text-align: center;
    color: var(--muted);
  }
  .msg {
    display: grid;
    gap: 4px;
    max-width: 78%;
  }
  .msg.user {
    align-self: flex-end;
    justify-items: end;
  }
  .bubble {
    padding: 10px 14px;
    border-radius: 18px;
    background: var(--sunk);
    white-space: pre-wrap;
    word-break: break-word;
    line-height: 1.5;
  }
  .user .bubble {
    background: var(--jade);
    color: var(--jade-ink);
    border-bottom-right-radius: 6px;
  }
  .assistant .bubble {
    border-bottom-left-radius: 6px;
  }
  .wait {
    display: flex;
    gap: 4px;
    padding: 14px 16px;
  }
  .wait span {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--faint);
    animation: blink 1.2s infinite;
  }
  .wait span:nth-child(2) {
    animation-delay: 0.2s;
  }
  .wait span:nth-child(3) {
    animation-delay: 0.4s;
  }
  @keyframes blink {
    50% {
      opacity: 0.25;
    }
  }
  .meta {
    font-size: 12.5px;
    color: var(--faint);
  }
  .trail {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 6px;
    font-size: 12.5px;
    color: var(--muted);
  }
  .trail li + li::before {
    content: '›';
    margin-right: 6px;
    color: var(--faint);
  }
  .trail li.no {
    color: var(--faint);
    text-decoration: line-through;
    text-decoration-color: color-mix(in srgb, currentColor 50%, transparent);
  }
  .composer {
    display: flex;
    gap: 10px;
    align-items: flex-end;
    padding: 10px;
    margin-top: 12px;
  }
  .composer textarea {
    min-height: 48px;
    background: transparent;
    border: 0;
  }
  @media (max-width: 620px) {
    .msg {
      max-width: 92%;
    }
    .chat {
      padding: 14px;
      height: max(240px, calc(100dvh - 340px));
    }
    /* Phones: just the chosen model and the full list. */
    .pick button:not(.on):not(.more) {
      display: none;
    }
    .pick {
      flex-wrap: nowrap;
    }
    .pick .on {
      flex: 0 1 auto;
      min-width: 0;
    }
    .pick .more {
      flex: none;
    }
  }
</style>
