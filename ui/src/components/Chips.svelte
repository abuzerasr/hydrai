<script>
  // A row of choices (never a dropdown). options: [{ value, label }]
  let { options, value = $bindable(), label = '' } = $props();
</script>

<div class="chips" role="radiogroup" aria-label={label}>
  {#each options as o (o.value)}
    <button type="button" role="radio" aria-checked={value === o.value} class:on={value === o.value}
      onclick={() => (value = o.value)}>{o.label}</button>
  {/each}
</div>

<style>
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  button {
    border: 0;
    border-radius: 999px;
    padding: 7px 14px;
    min-height: 36px;
    background: var(--sunk);
    font-size: 14px;
    font-weight: 550;
    color: var(--muted);
  }
  button:hover {
    color: var(--ink);
  }
  button.on {
    background: var(--ink);
    color: var(--bg);
  }
</style>
