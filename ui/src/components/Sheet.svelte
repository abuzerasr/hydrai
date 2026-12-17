<script>
  // A panel that slides up on phones and in from the right on wide screens.
  import Icon from './Icon.svelte';
  let { open = $bindable(false), title = '', wide = false, children, footer } = $props();
  let panel = $state();

  function close() {
    open = false;
  }
  function onkey(e) {
    if (open && e.key === 'Escape') close();
  }
  $effect(() => {
    if (open) {
      document.body.style.overflow = 'hidden';
      queueMicrotask(() => panel?.querySelector('input,textarea,button')?.focus());
      return () => (document.body.style.overflow = '');
    }
  });
</script>

<svelte:window onkeydown={onkey} />

{#if open}
  <div class="scrim" onclick={close} role="presentation"></div>
  <div class="sheet" class:wide bind:this={panel} role="dialog" aria-modal="true" aria-label={title}>
    <header>
      <h2>{title}</h2>
      <button class="iconbtn" onclick={close} aria-label="Close"><Icon name="x" size={18} /></button>
    </header>
    <div class="body">{@render children?.()}</div>
    {#if footer}<footer>{@render footer()}</footer>{/if}
  </div>
{/if}

<style>
  .scrim {
    position: fixed;
    inset: 0;
    background: rgba(8, 14, 12, 0.38);
    z-index: 40;
    animation: fade 0.18s ease-out;
  }
  .sheet {
    position: fixed;
    z-index: 41;
    background: var(--bg);
    display: flex;
    flex-direction: column;
    inset: auto 0 0 0;
    max-height: 92dvh;
    border-radius: 24px 24px 0 0;
    animation: rise 0.24s cubic-bezier(0.2, 0.8, 0.2, 1);
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 18px 20px 8px;
  }
  header .iconbtn {
    box-shadow: none;
    background: var(--sunk);
    width: 36px;
    height: 36px;
  }
  .body {
    overflow-y: auto;
    padding: 12px 20px 20px;
    flex: 1;
  }
  footer {
    padding: 12px 20px calc(16px + env(safe-area-inset-bottom));
    display: flex;
    gap: 10px;
    justify-content: flex-end;
    border-top: 1px solid var(--line);
  }
  @media (min-width: 760px) {
    .sheet {
      inset: 12px 12px 12px auto;
      width: 460px;
      max-height: none;
      border-radius: 24px;
      animation-name: slide;
    }
    .sheet.wide {
      width: 620px;
    }
  }
  @keyframes fade {
    from {
      opacity: 0;
    }
  }
  @keyframes rise {
    from {
      transform: translateY(40px);
      opacity: 0;
    }
  }
  @keyframes slide {
    from {
      transform: translateX(30px);
      opacity: 0;
    }
  }
</style>
