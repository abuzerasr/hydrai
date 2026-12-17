<script>
  import Copy from './Copy.svelte';
  let { text } = $props();
</script>

<div class="code">
  <div class="c"><Copy {text} /></div>
  <pre>{text}</pre>
</div>

<style>
  .code {
    background: var(--sunk);
    border-radius: var(--r-md);
  }
  pre {
    margin: 0;
    padding: 0 16px 14px;
    overflow-x: auto;
    font: 13px/1.6 var(--mono);
    white-space: pre;
  }
  .c {
    display: flex;
    justify-content: flex-end;
    padding: 8px 8px 0;
  }
  .c :global(.btn) {
    min-height: 32px;
    background: var(--surface);
    font-size: 13px;
    padding: 0 12px;
  }
</style>
