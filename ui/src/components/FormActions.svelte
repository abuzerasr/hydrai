<script>
  import Icon from './Icon.svelte';
  let { editing = false, saving = false, valid = true, createLabel = 'Create', onsave, onremove, error = '' } = $props();
  let confirm = $state(false);
</script>

{#if error}<p class="err">{error}</p>{/if}
<div class="actions">
  {#if editing}
    {#if confirm}
      <button type="button" class="btn danger" onclick={onremove}>Yes, remove it</button>
      <button type="button" class="btn ghost" onclick={() => (confirm = false)}>Keep it</button>
    {:else}
      <button type="button" class="btn danger" onclick={() => (confirm = true)}><Icon name="trash" size={16} />Remove</button>
    {/if}
  {/if}
  <span class="spacer"></span>
  <button type="button" class="btn primary" onclick={onsave} disabled={!valid || saving}>
    {saving ? 'Saving…' : editing ? 'Save changes' : createLabel}
  </button>
</div>

<style>
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .spacer {
    flex: 1;
  }
</style>
