<script>
  import { live, connect } from '../lib/live.svelte.js';
  import { go } from '../lib/state.svelte.js';
  import Chips from '../components/Chips.svelte';
  import Icon from '../components/Icon.svelte';

  connect();
  let show = $state('all');

  const shown = $derived(
    live.events.filter((e) => show === 'all' || (show === 'agents' ? e.type === 'agent' : show === 'tools' ? e.type === 'tool' : e.type === 'channel'))
  );
  const time = (ts) => new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const ms = (n) => (n == null ? '' : n < 1000 ? `${n} ms` : `${(n / 1000).toFixed(1)} s`);

  function line(e) {
    if (e.type === 'agent') {
      if (e.phase === 'start') return { who: e.from, verb: 'gave a job to', to: e.agent, tone: '' };
      if (e.phase === 'done') return { who: e.agent, verb: 'finished', to: '', tone: 'ok' };
      if (e.phase === 'blocked') return { who: e.from, verb: 'was stopped from giving a job to', to: e.agent, tone: 'bad', after: e.text };
      return { who: e.agent, verb: 'got stuck', to: '', tone: 'bad' };
    }
    if (e.type === 'tool') return { who: e.by, verb: e.ok ? 'used' : 'tried', to: e.tool, tone: e.ok ? '' : 'bad', after: ms(e.ms) };
    if (e.type === 'channel') {
      if (e.phase === 'in') return { who: e.who, verb: 'wrote to', to: e.channel, tone: '', after: e.via };
      if (e.phase === 'out') return { who: e.channel, verb: `answered on ${e.via}`, to: '', tone: 'ok', after: ms(e.ms) };
      return { who: e.channel, verb: 'could not answer', to: '', tone: 'bad' };
    }
    return { who: e.type, verb: '', to: '' };
  }
  const icon = { agent: 'agent', tool: 'tool', channel: 'chat' };
</script>

<header class="pagehead">
  <h1>Live</h1>
  <span class="status" class:on={live.connected}><span class="beat"></span>{live.connected ? 'Watching' : 'Connecting…'}</span>
</header>
<p class="intro muted">What your agents, tools and channels are doing, as it happens.</p>

<Chips label="Show" bind:value={show} options={[
  { value: 'all', label: 'Everything' }, { value: 'agents', label: 'Agents' }, { value: 'tools', label: 'Tools' }, { value: 'channels', label: 'Channels' }]} />

{#if shown.length}
  <ol class="feed">
    {#each shown as e (e.id)}
      {@const l = line(e)}
      <li class="ev {l.tone}">
        <span class="ic"><Icon name={icon[e.type] ?? 'pulse'} size={16} /></span>
        <div class="body">
          <p class="what">
            <strong>{l.who}</strong> <span class="muted">{l.verb}</span>
            {#if l.to}<strong class="mono to">{l.to}</strong>{/if}
            {#if l.after}<span class="faint">· {l.after}</span>{/if}
          </p>
          {#if e.text}<p class="text">{e.text}</p>{/if}
        </div>
        <time class="faint mono">{time(e.ts)}</time>
      </li>
    {/each}
  </ol>
{:else}
  <div class="card empty live-empty">
    <p>Nothing yet. Give an agent a job, try a tool, or send a message to a channel, and it shows up here.</p>
    <button class="btn" onclick={() => go('/agents')}><Icon name="agent" size={16} />Go to agents</button>
  </div>
{/if}

<style>
  .status {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-size: 13.5px;
    font-weight: 600;
    color: var(--faint);
  }
  .status.on {
    color: var(--jade);
  }
  .beat {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: currentColor;
  }
  .status.on .beat {
    animation: beat 2s ease-in-out infinite;
  }
  @keyframes beat {
    50% {
      box-shadow: 0 0 0 5px color-mix(in srgb, var(--jade) 20%, transparent);
    }
  }
  .live-empty {
    margin-top: 18px;
  }
  .feed {
    list-style: none;
    margin: 18px 0 0;
    padding: 0;
    display: grid;
    gap: 2px;
    position: relative;
  }
  .ev {
    display: grid;
    grid-template-columns: 32px minmax(0, 1fr) auto;
    gap: 12px;
    align-items: start;
    padding: 12px 14px;
    border-radius: var(--r-md);
    background: var(--surface);
    animation: in 0.25s ease-out;
  }
  @keyframes in {
    from {
      opacity: 0;
      transform: translateY(-4px);
    }
  }
  .ic {
    width: 32px;
    height: 32px;
    border-radius: 10px;
    display: grid;
    place-items: center;
    background: var(--sunk);
    color: var(--muted);
  }
  .ok .ic {
    background: var(--jade-soft);
    color: var(--jade);
  }
  .bad .ic {
    background: var(--ember-soft);
    color: var(--ember);
  }
  .what {
    margin: 5px 0 0;
    line-height: 1.4;
    overflow-wrap: anywhere;
  }
  .to {
    font-size: 13.5px;
  }
  .text {
    margin: 4px 0 0;
    color: var(--muted);
    font-size: 14px;
    line-height: 1.45;
    overflow-wrap: anywhere;
  }
  time {
    font-size: 12px;
    padding-top: 7px;
  }
  @media (max-width: 560px) {
    .ev {
      grid-template-columns: 32px minmax(0, 1fr);
    }
    time {
      grid-column: 2;
      padding: 0;
    }
  }
</style>
