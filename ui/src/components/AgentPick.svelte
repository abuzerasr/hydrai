<script>
  // Which agents may be asked. value: ['*'] = every agent, [] = none, or names.
  import { data } from '../lib/data.svelte.js';
  import Chips from './Chips.svelte';
  import Icon from './Icon.svelte';

  let { value = $bindable([]), everyone = true } = $props();
  const names = $derived([...new Set([...data.agent.map((a) => a.name), ...value.filter((v) => v !== '*')])]);
  let scope = $state(value.includes('*') ? 'all' : 'some');

  function pick(s) {
    if (s === 'all') value = ['*'];
    else if (value.includes('*')) value = [];
  }
  function toggle(n) {
    value = value.includes(n) ? value.filter((x) => x !== n) : [...value, n];
  }
</script>

{#if everyone}
  <Chips label="Agents" bind:value={() => scope, (s) => { scope = s; pick(s); }} options={[{ value: 'all', label: 'Every agent' }, { value: 'some', label: 'Only some' }]} />
{/if}
{#if scope === 'some' || !everyone}
  {#if names.length}
    <div class="agents">
      {#each names as n (n)}
        {@const a = data.agent.find((x) => x.name === n)}
        <button type="button" role="checkbox" aria-checked={value.includes(n)} class:on={value.includes(n)} onclick={() => toggle(n)}>
          <span class="box">{#if value.includes(n)}<Icon name="check" size={13} />{/if}</span>
          <span class="name">{n}</span>
          {#if a?.spec?.role}<span class="role">{a.spec.role}</span>{/if}
        </button>
      {/each}
    </div>
  {:else}
    <p class="muted none">No agents yet. Connect one on the Agents page first.</p>
  {/if}
{/if}

<style>
  .agents {
    background: var(--sunk);
    border-radius: var(--r-md);
    padding: 4px;
  }
  button {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    min-height: 44px;
    padding: 8px 10px;
    border: 0;
    border-radius: 10px;
    background: none;
    text-align: left;
  }
  button:hover {
    background: var(--surface);
  }
  .box {
    width: 20px;
    height: 20px;
    border-radius: 6px;
    background: var(--surface);
    border: 1px solid var(--line);
    display: grid;
    place-items: center;
    flex: none;
  }
  button.on .box {
    background: var(--jade);
    border-color: var(--jade);
    color: var(--jade-ink);
  }
  .name {
    font-weight: 600;
  }
  .role {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
    color: var(--muted);
  }
  .none {
    font-size: 13.5px;
  }
</style>
