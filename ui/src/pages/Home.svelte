<script>
  import { data, refresh, statOf } from '../lib/data.svelte.js';
  import { go } from '../lib/state.svelte.js';
  import { compact, num, ms, health, healthWords, plainError, appName, appKey } from '../lib/format.js';
  import HydraMap from '../components/HydraMap.svelte';
  import Bars from '../components/Bars.svelte';
  import Sheet from '../components/Sheet.svelte';
  import ProviderForm from '../components/ProviderForm.svelte';
  import Icon from '../components/Icon.svelte';
  import Found from '../components/Found.svelte';

  let adding = $state(false);

  // Live: refresh the numbers every 15 s while this page is open.
  $effect(() => {
    const t = setInterval(() => refresh('stats'), 15000);
    return () => clearInterval(t);
  });

  async function setHours(h) {
    data.hours = h;
    await refresh('stats');
  }

  const s = $derived(data.stats);
  const heads = $derived(
    [...data.providers]
      .map((p) => ({ name: p.name, enabled: p.enabled, stat: statOf(p.name) }))
      .sort((a, b) => ((b.stat?.ok ?? 0) + (b.stat?.failed ?? 0)) - ((a.stat?.ok ?? 0) + (a.stat?.failed ?? 0)))
  );
  const change = $derived(
    s && s.prev_requests > 0 ? Math.round(((s.requests - s.prev_requests) / s.prev_requests) * 100) : null
  );
  const trouble = $derived(heads.filter((h) => ['down', 'shaky'].includes(health(h.stat, h.enabled))));
  const period = $derived(data.hours === 24 ? 'today' : 'this week');
  // "Tried" sticks once there has been any request, so a quiet day later
  // doesn't bring the guide back.
  let tried = $state(localStorage.getItem('hydrai.tried') === '1');
  $effect(() => {
    if ((s?.requests ?? 0) > 0 && !tried) {
      tried = true;
      localStorage.setItem('hydrai.tried', '1');
    }
  });
  // The three first steps; the guide stays until all are done.
  const steps = $derived([
    { done: data.providers.length > 0, title: 'Add a model', text: 'Tap Add on something found below, or connect any provider.' },
    { done: data.keys.length > 0, title: 'Make a key for your app', text: 'Each app or agent gets its own key, with its own limits.' },
    { done: tried, title: 'Try it', text: 'Ask something in the Playground, or point an app at Hydrai.' },
  ]);
  const next = $derived(steps.findIndex((x) => !x.done));
</script>

{#if data.loaded && next !== -1}
  <section class="welcome">
    <h1>{data.providers.length ? 'Almost there' : 'Connect your first AI'}</h1>
    <p>One address for all your AI: your apps and agents talk to Hydrai, and Hydrai picks the model.</p>
    <ol class="steps">
      {#each steps as st, i (i)}
        <li class:done={st.done} class:now={i === next}>
          <span class="num">{#if st.done}<Icon name="check" size={16} />{:else}{i + 1}{/if}</span>
          <div class="grow">
            <strong>{st.title}</strong>
            {#if i === next}<p class="muted">{st.text}</p>{/if}
          </div>
          {#if i === next}
            {#if i === 0}
              <button class="btn" onclick={() => (adding = true)}>Other provider</button>
            {:else if i === 1}
              <button class="btn primary" onclick={() => go('/keys')}>Make a key</button>
            {:else}
              <button class="btn primary" onclick={() => go('/playground')}>Open Playground</button>
            {/if}
          {/if}
        </li>
      {/each}
    </ol>
  </section>
  {#if next === 0}<Found />{/if}
{:else if s}
  <header class="top">
    <div class="hero">
      <div class="big">
        <span class="n">{num(s.requests)}</span>
        {#if change !== null}
          <span class="pill {change >= 0 ? 'ok' : 'down'}">{change >= 0 ? '▲' : '▼'} {Math.abs(change)}%</span>
        {/if}
      </div>
      <p class="muted">requests {period}</p>
    </div>
    <div class="tabs" role="tablist">
      <button role="tab" aria-selected={data.hours === 24} class:on={data.hours === 24} onclick={() => setHours(24)}>24 hours</button>
      <button role="tab" aria-selected={data.hours === 168} class:on={data.hours === 168} onclick={() => setHours(168)}>7 days</button>
    </div>
  </header>

  <div class="facts">
    <div><strong>{compact(s.input_tokens + s.output_tokens)}</strong><span>tokens</span></div>
    <div><strong>{ms(s.p50_ms)}</strong><span>typical answer</span></div>
    <div><strong class:bad={s.errors > 0}>{num(s.errors)}</strong><span>failed</span></div>
    <div><strong class:good={s.rescued > 0}>{num(s.rescued)}</strong><span>saved by fallback</span></div>
  </div>

  {#if trouble.length}
    <button class="alert" onclick={() => go('/providers')}>
      <span class="dot {health(trouble[0].stat, true)}"></span>
      <span class="grow">
        <strong>{trouble.map((h) => h.name).join(', ')}</strong>
        {trouble.length === 1 ? 'is' : 'are'}
        {health(trouble[0].stat, true) === 'down' ? 'failing' : 'failing sometimes'}.
        <span class="muted">
          {#if trouble[0].stat?.last_error}{plainError(trouble[0].stat.last_error)}.
          {:else if health(trouble[0].stat, true) === 'down'}It failed {trouble[0].stat.failed} {trouble[0].stat.failed === 1 ? 'time' : 'times'}; fallback answered instead.
          {:else}{trouble[0].stat.failed} of {trouble[0].stat.ok + trouble[0].stat.failed} tries failed.{/if}
        </span>
      </span>
      <Icon name="right" size={18} />
    </button>
  {/if}

  <section class="card mapcard">
    <HydraMap {heads} apps={s.apps} requests={s.requests} />
  </section>

  <section class="card chart">
    <div class="charthead">
      <h3>Requests per hour</h3>
      <span class="legend"><i class="ok"></i>answered <i class="bad"></i>failed</span>
    </div>
    <Bars series={data.hours === 24 ? s.series : s.series.slice(-48)} />
    {#if data.hours !== 24}<p class="faint small">Last 48 hours shown.</p>{/if}
  </section>

  <div class="two">
    <section>
      <h3 class="section-title">Providers</h3>
      <div class="list card">
        {#each heads as h (h.name)}
          {@const st = health(h.stat, h.enabled)}
          <button class="row" onclick={() => go('/providers')}>
            <span class="dot {st}"></span>
            <span class="grow"><span class="title">{h.name}</span><span class="sub">{st === 'down' || st === 'shaky' ? plainError(h.stat?.last_error) || healthWords[st] : healthWords[st]}</span></span>
            <span class="faint">{h.stat ? ms(h.stat.p50_ms) : ''}</span>
          </button>
        {/each}
      </div>
    </section>
    <section>
      <h3 class="section-title">Busiest apps</h3>
      <div class="list card">
        {#each s.apps.slice(0, 5) as a (appKey(a))}
          <div class="row">
            <span class="grow">
              <span class="title">{appName(a.key_id, a.key_name)}</span>
              <span class="sub">{compact(a.tokens)} tokens{a.errors ? `, ${a.errors} failed` : ''}</span>
            </span>
            <span class="faint">{num(a.requests)}</span>
          </div>
        {:else}
          <div class="empty"><p>No requests {period} yet. Make a key and point an app at Hydrai.</p>
            <button class="btn" onclick={() => go('/keys')}>Make a key</button></div>
        {/each}
      </div>
    </section>
  </div>
{/if}

<Sheet bind:open={adding} title="Add a provider" wide>
  <ProviderForm taken={[]} onsaved={() => { adding = false; refresh(); }} />
</Sheet>

<style>
  .welcome {
    max-width: 760px;
    padding: 48px 4px;
    display: grid;
    gap: 16px;
    justify-items: start;
  }
  .welcome h1 {
    font-size: 40px;
  }
  .steps {
    list-style: none;
    margin: 8px 0 0;
    padding: 0;
    display: grid;
    gap: 10px;
    width: 100%;
  }
  .steps li {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 14px 16px;
    border-radius: var(--r-md);
    background: var(--surface);
    color: var(--muted);
  }
  .steps li.now {
    color: var(--ink);
    outline: 1.5px solid var(--ink);
  }
  .steps li.done strong {
    text-decoration: line-through;
    text-decoration-thickness: 1px;
  }
  .steps .num {
    width: 28px;
    height: 28px;
    flex: none;
    display: grid;
    place-items: center;
    border-radius: 50%;
    background: var(--sunk);
    font-weight: 650;
  }
  .steps li.now .num {
    background: var(--ink);
    color: var(--bg, #fff);
  }
  .steps .grow {
    flex: 1;
    min-width: 0;
  }
  @media (max-width: 560px) {
    .steps li.now {
      flex-wrap: wrap;
    }
    .steps li.now .grow {
      flex: 1 1 calc(100% - 50px);
    }
    .steps li.now .btn {
      margin-left: 42px;
    }
  }
  .steps p {
    margin: 2px 0 0;
    font-size: 14px;
  }
  .welcome p {
    color: var(--muted);
    font-size: 16.5px;
  }
  .top {
    display: flex;
    justify-content: space-between;
    align-items: flex-end;
    gap: 16px;
    flex-wrap: wrap;
    margin-bottom: 18px;
  }
  .big {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .n {
    font: 650 56px/1 var(--display);
    letter-spacing: -0.03em;
  }
  .tabs {
    display: flex;
    gap: 18px;
  }
  .tabs button {
    border: 0;
    background: none;
    padding: 6px 0;
    color: var(--muted);
    font-weight: 600;
    border-bottom: 2px solid transparent;
  }
  .tabs button.on {
    color: var(--ink);
    border-color: var(--ink);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 10px;
    margin-bottom: 16px;
  }
  .facts div {
    display: grid;
    padding: 12px 16px;
    background: var(--surface);
    border-radius: var(--r-md);
  }
  .facts strong {
    font: 650 22px var(--display);
  }
  .facts strong.bad {
    color: var(--ember);
  }
  .facts strong.good {
    color: var(--jade);
  }
  .facts span {
    font-size: 13px;
    color: var(--muted);
  }
  .alert {
    display: flex;
    align-items: center;
    gap: 12px;
    width: 100%;
    text-align: left;
    border: 0;
    padding: 14px 18px;
    margin-bottom: 16px;
    border-radius: var(--r-md);
    background: var(--ember-soft);
  }
  .alert .grow {
    flex: 1;
    min-width: 0;
    line-height: 1.4;
  }
  .mapcard {
    padding: 22px 24px;
    margin-bottom: 16px;
  }
  .chart {
    padding: 18px 22px 14px;
    margin-bottom: 24px;
  }
  .charthead {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    margin-bottom: 12px;
  }
  .legend {
    font-size: 12.5px;
    color: var(--muted);
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .legend i {
    display: inline-block;
    width: 9px;
    height: 9px;
    border-radius: 3px;
    margin-left: 8px;
  }
  .legend i.ok {
    background: var(--jade);
  }
  .legend i.bad {
    background: var(--ember);
  }
  .small {
    font-size: 12.5px;
    margin-top: 4px;
  }
  .two {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 20px;
  }
  @media (max-width: 760px) {
    .n {
      font-size: 44px;
    }
    .facts {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .two {
      grid-template-columns: minmax(0, 1fr);
    }
    .mapcard {
      padding: 16px 14px;
    }
  }
</style>
