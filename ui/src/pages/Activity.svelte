<script>
  import { get } from '../lib/api.js';
  import { appName, clock, ms, num, plainError } from '../lib/format.js';
  import Icon from '../components/Icon.svelte';

  let rows = $state([]);
  let loading = $state(true);
  let more = $state(true);
  let open = $state(null);
  let error = $state('');

  async function load(before) {
    loading = true;
    try {
      const got = await get(`/requests?limit=50${before ? `&before=${before}` : ''}`);
      rows = before ? [...rows, ...got] : got;
      more = got.length === 50;
    } catch (e) {
      error = e.message;
    } finally {
      loading = false;
    }
  }
  load();
  $effect(() => {
    const t = setInterval(async () => {
      if (open !== null) return; // don't move rows under the reader
      const got = await get('/requests?limit=50').catch(() => null);
      if (got) rows = [...got, ...rows.filter((r) => r.id < (got.at(-1)?.id ?? 0))];
    }, 10000);
    return () => clearInterval(t);
  });

  function kind(r) {
    if (r.status === 499) return { cls: '', text: 'Hung up' };
    if (r.status >= 400) return { cls: 'down', text: String(r.status) };
    if (r.tried.length) return { cls: 'shaky', text: 'Saved' };
    return { cls: 'ok', text: 'OK' };
  }
  function day(iso) {
    return new Date(iso).toLocaleDateString([], { weekday: 'short', day: 'numeric', month: 'short' });
  }
</script>

<header class="pagehead"><h1>Activity</h1></header>
<p class="intro muted">Every request, newest first. Prompts and answers are never stored, only who, which model and how it went.</p>

{#if error}<p class="err">{error}</p>{/if}

{#if rows.length}
  <div class="list card">
    {#each rows as r, i (r.id)}
      {@const k = kind(r)}
      {#if i === 0 || day(r.ts) !== day(rows[i - 1].ts)}
        <div class="day">{day(r.ts)}</div>
      {/if}
      <button class="row req" onclick={() => (open = open === r.id ? null : r.id)} aria-expanded={open === r.id}>
        <span class="time faint">{clock(r.ts)}</span>
        <span class="grow">
          <span class="title">{appName(r.key_id, r.key_name)}<span class="model mono"> {r.model}</span></span>
          <span class="sub">
            {#each r.tried as t (t)}<s>{t}</s> <Icon name="right" size={11} /> {/each}{r.provider ?? 'no provider'}
          </span>
        </span>
        <span class="right">
          <span class="pill {k.cls}">{k.text}</span>
          <span class="faint small">{ms(r.latency_ms)}</span>
        </span>
      </button>
      {#if open === r.id}
        <div class="detail">
          <dl>
            <dt>Format</dt><dd>{r.outlet === 'anthropic' ? 'Anthropic' : 'OpenAI'}</dd>
            <dt>Answered by</dt><dd class="mono">{r.provider ?? '—'}{r.upstream_model ? ` / ${r.upstream_model}` : ''}</dd>
            <dt>Tokens</dt><dd>{num(r.input_tokens)} in, {num(r.output_tokens)} out</dd>
            <dt>Tries</dt><dd>{r.attempts}</dd>
            {#each r.tried as t, j (j)}
              <dt>{t} failed</dt><dd><span class="err">{plainError(r.tried_errors?.[j]) || 'No answer'}</span>
                {#if r.tried_errors?.[j]}<span class="raw">{r.tried_errors[j]}</span>{/if}</dd>
            {/each}
            {#if r.error}<dt>Error</dt><dd><span class="err">{plainError(r.error)}</span><span class="raw">{r.error}</span></dd>{/if}
          </dl>
        </div>
      {/if}
    {/each}
  </div>
  {#if more}
    <div class="moreline"><button class="btn" onclick={() => load(rows.at(-1).id)} disabled={loading}>{loading ? 'Loading…' : 'Show older'}</button></div>
  {/if}
{:else if !loading}
  <div class="card empty"><p>No requests yet. Try a model in the Playground, or point an app at Hydrai with a key.</p></div>
{/if}

<style>
  .day {
    padding: 14px 18px 6px;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--muted);
  }
  .day + .row {
    border-top: 0;
  }
  .time {
    min-width: 62px;
    font-size: 13px;
    flex: none;
    white-space: nowrap;
  }
  .raw {
    display: block;
    font: 12px var(--mono);
    color: var(--faint);
    margin-top: 2px;
  }
  .model {
    margin-left: 8px;
    font-weight: 400;
    color: var(--muted);
    font-size: 13px;
  }
  .sub s {
    color: var(--ember);
  }
  .sub :global(svg) {
    vertical-align: -1px;
    color: var(--faint);
  }
  .right {
    display: grid;
    justify-items: end;
    gap: 2px;
  }
  .small {
    font-size: 12.5px;
  }
  .detail {
    padding: 4px 18px 16px 92px;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 6px 16px;
    margin: 0;
    font-size: 13.5px;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    word-break: break-word;
  }
  .moreline {
    display: flex;
    justify-content: center;
    padding: 16px;
  }
  @media (max-width: 620px) {
    .detail {
      padding-left: 18px;
    }
    .model {
      display: block;
    }
  }
</style>
