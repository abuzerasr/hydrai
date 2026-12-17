<script>
  // What the owner pastes into the platform, and whether it works.
  import { get } from '../lib/api.js';
  import Copy from './Copy.svelte';
  let { name } = $props();
  let st = $state(null);
  let error = $state('');
  async function load() {
    error = '';
    try {
      st = await get(`/channels/${encodeURIComponent(name)}/status`);
    } catch (e) {
      error = e.message;
    }
  }
  load();
</script>

<div class="setup">
  <div class="top">
    <strong>Setup</strong>
    {#if st}<span class="pill {st.ok ? 'ok' : 'shaky'}">{st.ok ? 'Ready' : 'Needs a step'}</span>{/if}
    <span class="spacer"></span>
    <button type="button" class="btn ghost small" onclick={load}>Check again</button>
  </div>
  {#if error}<p class="err">{error}</p>{/if}
  {#if st?.problem}<p class="problem">{st.problem}</p>{/if}
  {#each st?.items ?? [] as it (it.label)}
    <div class="item">
      <span class="label">{it.label}</span>
      <div class="val">
        <code>{it.value}</code>
        {#if it.copy}<Copy text={it.value} />{/if}
      </div>
    </div>
  {/each}
  {#if !st && !error}<p class="faint">Checking…</p>{/if}
</div>

<style>
  .setup {
    background: var(--surface);
    border-radius: var(--r-md);
    padding: 14px 16px;
    display: grid;
    gap: 12px;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .spacer {
    flex: 1;
  }
  .small {
    min-height: 32px;
    font-size: 13px;
    padding: 0 10px;
  }
  .problem {
    margin: 0;
    padding: 10px 12px;
    border-radius: var(--r-sm);
    background: var(--amber-soft);
    color: var(--ink);
    font-size: 14px;
  }
  .item {
    display: grid;
    gap: 4px;
  }
  .label {
    font-size: 13px;
    color: var(--muted);
    font-weight: 600;
  }
  .val {
    display: flex;
    gap: 8px;
    align-items: center;
    min-width: 0;
  }
  .val code {
    flex: 1;
    min-width: 0;
    background: var(--sunk);
    padding: 8px 10px;
    border-radius: 8px;
    font-size: 12.5px;
    overflow-wrap: anywhere;
    max-height: 120px;
    overflow-y: auto;
  }
  .val :global(.btn) {
    min-height: 34px;
    font-size: 13px;
    padding: 0 10px;
  }
</style>
