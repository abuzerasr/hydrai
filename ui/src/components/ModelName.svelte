<script>
  // A model as people know it: its display name, with the id it is called by underneath.
  import { label } from '../lib/data.svelte.js';
  let { spec } = $props();
  const name = $derived(label(spec));
</script>

{#if name}<span class="mn"><span>{name}</span><span class="id">{spec}</span></span>{:else}<span class="mono">{spec}</span>{/if}

<style>
  .mn {
    display: inline-flex;
    flex-direction: column;
    line-height: 1.25;
  }
  .id {
    font: 11.5px var(--mono);
    color: var(--faint);
  }
</style>
