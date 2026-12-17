<script>
  // Pick one model: suggestions as chips, or type any name.
  import { modelNames, label as shown } from '../lib/data.svelte.js';
  let { value = $bindable(''), label = 'Model', exclude = [] } = $props();
  const names = $derived(modelNames().filter((m) => !exclude.includes(m)));
  let custom = $state(false);
  const known = $derived(names.includes(value));
</script>

<div class="pick">
  {#if names.length}
    <div class="sugg" role="radiogroup" aria-label={label}>
      {#each names.slice(0, 24) as m (m)}
        <button type="button" role="radio" aria-checked={value === m} class:on={value === m}
          title={shown(m) ? m : undefined} onclick={() => { value = m; custom = false; }}>{shown(m) ?? m}</button>
      {/each}
      <button type="button" class:on={custom || (value && !known)} onclick={() => (custom = true)}>Custom</button>
    </div>
  {/if}
  {#if !names.length || custom || (value && !known)}
    <input class="input mono" bind:value placeholder="provider/model, route or blend" aria-label={label}
      autocomplete="off" spellcheck="false" />
  {/if}
</div>

<style>
  .pick {
    display: grid;
    gap: 8px;
  }
  .sugg {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .sugg button {
    border: 0;
    border-radius: 999px;
    padding: 6px 12px;
    min-height: 34px;
    background: var(--sunk);
    font: 13px var(--mono);
    color: var(--muted);
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sugg button:hover {
    color: var(--ink);
  }
  .sugg button.on {
    background: var(--ink);
    color: var(--bg);
  }
</style>
