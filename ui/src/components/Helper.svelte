<script>
  // "Ask Hydrai": the setup helper, on every page. You say what you want; it
  // looks, tests and proposes changes as cards. Only "Do it" changes anything.
  import { get, post } from '../lib/api.js';
  import { data } from '../lib/data.svelte.js';
  import { nav, go } from '../lib/state.svelte.js';
  import Icon from './Icon.svelte';
  import HelperCard from './HelperCard.svelte';
  import Found from './Found.svelte';
  import ConnectAgent from './ConnectAgent.svelte';

  const STORE = 'hydrai.helper.v1';
  const PAGES = {
    providers: 'Providers', tools: 'Tools', agents: 'Agents', blends: 'Blends', channels: 'Channels', keys: 'Keys',
    live: 'Live', activity: 'Activity', playground: 'Playground', routes: 'Backup orders', apps: 'Apps', projects: 'Projects', desks: 'Desks',
  };
  const STARTERS = [
    'Use my ChatGPT or Claude subscription',
    'Add an AI with an API key',
    'Connect Claude or ChatGPT',
    'Connect my own agent',
    'Let AI change my code, with my OK',
    'Make a Telegram bot',
    'Something isn’t working',
    'What can Hydrai do?',
  ];

  let open = $state(false);
  let items = $state(load());
  let text = $state('');
  let thinking = $state(false);
  let models = $state([]);
  let model = $state(localStorage.getItem('hydrai.helper.model') ?? '');
  let showModel = $state(false);
  let list = $state();
  let input = $state();

  function load() {
    try {
      return JSON.parse(localStorage.getItem(STORE)) ?? [];
    } catch {
      return [];
    }
  }
  function save() {
    // Keep it small; a key shown on a card is never kept.
    const keep = items.slice(-60).map((i) => ({ ...i, cards: i.cards?.map(({ key, connect, ...c }) => c) }));
    localStorage.setItem(STORE, JSON.stringify(keep));
  }

  async function loadModels() {
    try {
      models = (await get('/helper')).models ?? [];
    } catch {
      models = [];
    }
  }
  $effect(() => {
    if (open) loadModels();
  });

  // A brand-new Hydrai: open once by itself, since this is where to start.
  $effect(() => {
    if (data.loaded && !data.providers.length && !localStorage.getItem('hydrai.helper.welcomed')) {
      localStorage.setItem('hydrai.helper.welcomed', '1');
      open = true;
    }
  });

  function scrollDown() {
    queueMicrotask(() => list?.scrollTo({ top: list.scrollHeight, behavior: 'smooth' }));
  }
  $effect(() => {
    if (open) {
      scrollDown();
      queueMicrotask(() => input?.focus());
    }
  });

  // What the model sees: the words, plus what was done.
  function history() {
    return items.flatMap((i) => {
      if (i.role === 'user') return [{ role: 'user', content: i.text }];
      if (i.role === 'done') return [{ role: 'assistant', content: `(Done: ${i.text})` }];
      if (i.role === 'assistant' && i.text) return [{ role: 'assistant', content: i.text }];
      return [];
    });
  }

  async function send(t = text) {
    t = t.trim();
    if (!t || thinking) return;
    text = '';
    items.push({ role: 'user', text: t });
    save();
    scrollDown();
    thinking = true;
    try {
      const r = await post('/helper/chat', { messages: history(), model: model || null, page: nav.path });
      if (r.need_model) {
        items.push({ role: 'assistant', text: '', needModel: true });
      } else {
        const note = r.switched_from ? `\n\n_(${r.switched_from} didn’t answer, so ${r.model} answered.)_` : '';
        items.push({ role: 'assistant', text: (r.reply ?? '') + note, cards: r.cards ?? [], screens: r.screens ?? [], hidden: r.hidden });
      }
    } catch (e) {
      items.push({ role: 'assistant', text: '', error: e.message });
    } finally {
      thinking = false;
      save();
      scrollDown();
    }
  }

  function onkey(e) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
    }
  }

  function fresh() {
    items = [];
    save();
    input?.focus();
  }

  function pickModel(m) {
    model = m;
    localStorage.setItem('hydrai.helper.model', m);
  }

  // A little markdown: **bold**, `code`, links, lists, paragraphs. Escaped first.
  function md(s) {
    const esc = (x) => x.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    const inline = (x) =>
      esc(x)
        .replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')
        .replace(/`([^`]+)`/g, '<code>$1</code>')
        .replace(/(^|\s)_\((.+?)\)_(?=\s|$)/g, '$1<em class="faint">($2)</em>')
        .replace(/(https?:\/\/[^\s<)]+)/g, '<a href="$1" target="_blank" rel="noopener noreferrer">$1</a>');
    const out = [];
    let ul = null;
    for (const line of (s ?? '').split('\n')) {
      const li = line.match(/^\s*(?:[-*•]|\d+\.)\s+(.*)$/);
      if (li) {
        ul ??= [];
        ul.push(`<li>${inline(li[1])}</li>`);
        continue;
      }
      if (ul) {
        out.push(`<ul>${ul.join('')}</ul>`);
        ul = null;
      }
      if (line.trim()) out.push(`<p>${inline(line)}</p>`);
    }
    if (ul) out.push(`<ul>${ul.join('')}</ul>`);
    return out.join('');
  }

  const auto = $derived(models[0] ?? '');
</script>

{#if !open}
  <button class="bubble" onclick={() => (open = true)} aria-label="Ask Hydrai for help">
    <Icon name="chat" size={20} /><span>Ask Hydrai</span>
  </button>
{:else}
  <div class="scrim" onclick={() => (open = false)} role="presentation"></div>
  <aside class="panel" aria-label="Hydrai Helper">
    <header>
      <div class="grow">
        <h2>Ask Hydrai</h2>
        <button class="thinks" onclick={() => (showModel = !showModel)}>
          Thinks with {model || auto || 'no AI yet'} <Icon name={showModel ? 'up' : 'down'} size={13} />
        </button>
      </div>
      {#if items.length}<button class="btn ghost small" onclick={fresh}>New chat</button>{/if}
      <button class="icon-btn" onclick={() => (open = false)} aria-label="Close"><Icon name="x" size={20} /></button>
    </header>

    {#if showModel}
      <div class="modelpick">
        <select class="input" value={model} onchange={(e) => pickModel(e.currentTarget.value)}>
          <option value="">Automatic{auto ? ` (${auto})` : ''}</option>
          {#each models as m (m)}<option value={m}>{m}</option>{/each}
        </select>
        <p class="small faint">Fast API models answer in seconds; subscriptions are slower but cost nothing extra.</p>
      </div>
    {/if}

    <div class="scroll" bind:this={list}>
      {#if !items.length}
        <div class="welcome">
          <p class="hello">Tell me what you want, in your own words. I’ll set it up and show you each change before it happens.</p>
          <div class="starters">
            {#each STARTERS as s (s)}
              <button class="chip" onclick={() => send(s)}>{s}</button>
            {/each}
          </div>
        </div>
      {/if}

      {#each items as item, i (i)}
        {#if item.role === 'user'}
          <div class="you">{item.text}</div>
        {:else if item.role === 'done'}
          <!-- shown on its card -->
        {:else}
          <div class="me">
            {#if item.error}
              <p class="err">{item.error}</p>
              <button class="btn small" onclick={() => send(items.findLast((x) => x.role === 'user')?.text ?? '')}>Try again</button>
            {:else if item.needModel}
              <p>First I need an AI to think with. Add one of these, then ask me again:</p>
              <Found />
              <button class="btn small" onclick={() => { open = false; go('/providers'); }}>Add an AI with an API key</button>
            {:else}
              <div class="words">{@html md(item.text)}</div>
              {#if item.hidden}<p class="small warn">Something that looked like a key was hidden from me. Type keys into a card’s box instead.</p>{/if}
              {#each item.cards ?? [] as c (c.id)}
                <HelperCard card={c} onchange={() => { save(); scrollDown(); }} ondone={(t) => { items.push({ role: 'done', text: t }); save(); }} />
              {/each}
              {#each item.screens ?? [] as s (s)}
                {#if s === 'sign_in'}
                  <div class="screen"><Found /></div>
                {:else if s === 'connect_agent'}
                  <div class="screen card"><ConnectAgent onclose={() => {}} /></div>
                {:else if PAGES[s]}
                  <button class="btn small" onclick={() => { open = false; go(`/${s}`); }}>Open {PAGES[s]}<Icon name="right" size={14} /></button>
                {/if}
              {/each}
            {/if}
          </div>
        {/if}
      {/each}

      {#if thinking}
        <div class="me typing" aria-live="polite"><span></span><span></span><span></span><em>Looking at your setup…</em></div>
      {/if}
    </div>

    <form class="ask" onsubmit={(e) => { e.preventDefault(); send(); }}>
      <textarea class="input" rows="1" bind:this={input} bind:value={text} onkeydown={onkey}
        placeholder="Type what you want…" aria-label="Message"></textarea>
      <button class="btn primary send" disabled={!text.trim() || thinking} aria-label="Send"><Icon name="send" size={18} /></button>
    </form>
  </aside>
{/if}

<style>
  .bubble {
    position: fixed;
    right: 24px;
    bottom: 24px;
    z-index: 40;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 18px 12px 15px;
    border: 0;
    border-radius: 999px;
    background: var(--jade);
    color: var(--jade-ink);
    font: 650 15px var(--display);
    box-shadow: 0 6px 22px rgba(11, 122, 104, 0.35);
    cursor: pointer;
  }
  .bubble:hover {
    filter: brightness(1.08);
  }
  .scrim {
    position: fixed;
    inset: 0;
    z-index: 45;
    background: rgba(19, 32, 28, 0.18);
  }
  .panel {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    z-index: 50;
    width: min(460px, 100vw);
    display: flex;
    flex-direction: column;
    background: var(--bg);
    box-shadow: -12px 0 40px rgba(19, 32, 28, 0.14);
    animation: slide 0.22s ease-out;
  }
  @keyframes slide {
    from {
      transform: translateX(24px);
      opacity: 0;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .panel {
      animation: none;
    }
  }
  header {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: calc(16px + env(safe-area-inset-top)) 16px 12px 20px;
    border-bottom: 1px solid var(--line);
  }
  header .grow {
    flex: 1;
    min-width: 0;
  }
  h2 {
    margin: 0;
    font: 700 20px var(--display);
    letter-spacing: -0.01em;
  }
  .thinks {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--muted);
    font-size: 12.5px;
    cursor: pointer;
    max-width: 300px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .icon-btn {
    display: grid;
    place-items: center;
    width: 38px;
    height: 38px;
    border: 0;
    border-radius: 50%;
    background: none;
    color: var(--muted);
    cursor: pointer;
  }
  .icon-btn:hover {
    background: var(--sunk);
    color: var(--ink);
  }
  .modelpick {
    display: grid;
    gap: 6px;
    padding: 12px 20px;
    border-bottom: 1px solid var(--line);
  }
  .scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 18px 20px 24px;
    display: flex;
    flex-direction: column;
    gap: 14px;
    overscroll-behavior: contain;
  }
  .welcome {
    display: grid;
    gap: 16px;
    margin-top: 6px;
  }
  .hello {
    margin: 0;
    font: 550 17px/1.45 var(--display);
  }
  .starters {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .chip {
    padding: 9px 14px;
    border-radius: 999px;
    border: 1px solid var(--line);
    background: var(--surface);
    color: var(--ink);
    font-size: 14px;
    text-align: left;
    cursor: pointer;
  }
  .chip:hover {
    border-color: var(--jade);
    color: var(--jade);
  }
  .you {
    align-self: flex-end;
    max-width: 85%;
    padding: 10px 14px;
    border-radius: 18px 18px 4px 18px;
    background: var(--jade);
    color: var(--jade-ink);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    line-height: 1.45;
  }
  .me {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
    min-width: 0;
    line-height: 1.5;
  }
  .me > p {
    margin: 0;
  }
  .words :global(p) {
    margin: 0 0 8px;
  }
  .words :global(p:last-child) {
    margin-bottom: 0;
  }
  .words :global(ul) {
    margin: 0 0 8px;
    padding-left: 20px;
  }
  .words :global(code) {
    font: 13px var(--mono);
    background: var(--sunk);
    padding: 1px 5px;
    border-radius: 6px;
    overflow-wrap: anywhere;
  }
  .words :global(a) {
    color: var(--jade);
    overflow-wrap: anywhere;
  }
  .screen {
    min-width: 0;
  }
  .screen.card {
    padding: 14px;
  }
  .screen :global(.found) {
    margin: 0;
  }
  .small {
    font-size: 13px;
    margin: 0;
  }
  .typing {
    display: flex;
    align-items: center;
    gap: 5px;
    color: var(--muted);
  }
  .typing span {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--jade);
    animation: blink 1.2s infinite ease-in-out;
  }
  .typing span:nth-child(2) {
    animation-delay: 0.15s;
  }
  .typing span:nth-child(3) {
    animation-delay: 0.3s;
  }
  .typing em {
    font-style: normal;
    font-size: 13.5px;
    margin-left: 6px;
  }
  @keyframes blink {
    0%,
    80%,
    100% {
      opacity: 0.25;
    }
    40% {
      opacity: 1;
    }
  }
  .ask {
    display: flex;
    gap: 8px;
    align-items: flex-end;
    padding: 12px 16px calc(12px + env(safe-area-inset-bottom));
    border-top: 1px solid var(--line);
    background: var(--surface);
  }
  .ask textarea {
    flex: 1;
    resize: none;
    min-height: 44px;
    max-height: 140px;
    field-sizing: content;
  }
  .send {
    width: 44px;
    height: 44px;
    padding: 0;
    display: grid;
    place-items: center;
  }

  @media (max-width: 860px) {
    .bubble {
      right: 16px;
      bottom: calc(84px + env(safe-area-inset-bottom));
      padding: 14px;
    }
    .bubble span {
      display: none;
    }
    .panel {
      width: 100vw;
      animation-name: rise;
    }
    @keyframes rise {
      from {
        transform: translateY(24px);
        opacity: 0;
      }
    }
  }
</style>
