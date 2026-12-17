<script>
  // An ordered list of models: add from suggestions or by name, reorder, remove.
  import { modelNames, label } from '../lib/data.svelte.js';
  import ModelName from './ModelName.svelte';
  import Icon from './Icon.svelte';
  let { value = $bindable([]), exclude = [], numbered = true } = $props();
  let typed = $state('');
  const names = $derived(modelNames().filter((m) => !exclude.includes(m)));

  function add(m) {
    m = (m ?? typed).trim();
    if (m && !value.includes(m)) value = [...value, m];
    typed = '';
  }
  function move(i, d) {
    const j = i + d;
    if (j < 0 || j >= value.length) return;
    const t = [...value];
    [t[i], t[j]] = [t[j], t[i]];
    value = t;
  }
</script>

{#if value.length}
  <ol class="chain">
    {#each value as t, i (t)}
      <li>
        {#if numbered}<span class="n">{i + 1}</span>{/if}
        <ModelName spec={t} />
        <span class="tools">
          {#if numbered}
            <button type="button" class="mini" onclick={() => move(i, -1)} disabled={i === 0} aria-label="Move up"><Icon name="up" size={16} /></button>
            <button type="button" class="mini" onclick={() => move(i, 1)} disabled={i === value.length - 1} aria-label="Move down"><Icon name="down" size={16} /></button>
          {/if}
          <button type="button" class="mini" onclick={() => (value = value.filter((x) => x !== t))} aria-label="Remove {t}"><Icon name="x" size={16} /></button>
        </span>
      </li>
    {/each}
  </ol>
{/if}
{#if names.length}
  <div class="suggest">
    {#each names.slice(0, 24) as m (m)}
      <button type="button" class="tag" title={label(m) ? m : undefined} onclick={() => add(m)} disabled={value.includes(m)}>{label(m) ?? m}</button>
    {/each}
  </div>
{/if}
<div class="addrow">
  <input class="input mono" bind:value={typed} placeholder="any model name" aria-label="Model name"
    onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), add())} />
  <button type="button" class="btn" onclick={() => add()} disabled={!typed.trim()}>Add</button>
</div>

<style>
  .chain {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 6px;
  }
  .chain li {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 8px 8px 12px;
    background: var(--surface);
    border-radius: var(--r-md);
    min-width: 0;
  }
  .chain code {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .n {
    width: 24px;
    height: 24px;
    border-radius: 50%;
    background: var(--jade-soft);
    color: var(--jade);
    display: grid;
    place-items: center;
    font: 700 12.5px var(--body);
    flex: none;
  }
  .tools {
    display: flex;
    gap: 2px;
  }
  .mini {
    width: 32px;
    height: 32px;
    border-radius: 8px;
    border: 0;
    background: none;
    display: grid;
    place-items: center;
    color: var(--muted);
  }
  .mini:hover:not(:disabled) {
    background: var(--sunk);
    color: var(--ink);
  }
  .mini:disabled {
    opacity: 0.3;
  }
  .suggest {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .tag {
    border: 0;
    border-radius: 999px;
    padding: 6px 12px;
    background: var(--surface);
    font: 13px var(--mono);
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tag:hover:not(:disabled) {
    background: var(--jade-soft);
    color: var(--jade);
  }
  .tag:disabled {
    opacity: 0.4;
  }
  .addrow {
    display: flex;
    gap: 8px;
  }
</style>
