<script>
  // A secret: never shown again once saved. Empty means "keep what is saved".
  let { label, hint = '', saved = false, value = $bindable(''), placeholder = '' } = $props();
</script>

<label class="field">
  <span>{label}</span>
  <input class="input mono" type="password" bind:value autocomplete="off" spellcheck="false"
    placeholder={saved ? 'Saved. Type to replace it.' : placeholder} />
  {#if hint}<small>{hint}</small>{/if}
</label>
