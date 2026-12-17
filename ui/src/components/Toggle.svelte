<script>
  let { checked = false, label, onchange } = $props();
</script>

<button type="button" role="switch" aria-checked={checked} aria-label={label} class:on={checked}
  onclick={(e) => { e.stopPropagation(); onchange?.(!checked); }}>
  <span></span>
</button>

<style>
  button {
    flex: none;
    width: 44px;
    height: 26px;
    border-radius: 999px;
    border: 0;
    padding: 3px;
    background: var(--sunk);
    transition: background 0.18s;
    box-shadow: inset 0 0 0 1px var(--line);
  }
  span {
    display: block;
    width: 20px;
    height: 20px;
    border-radius: 50%;
    background: var(--surface);
    box-shadow: 0 1px 3px rgba(0, 0, 0, 0.2);
    transition: transform 0.18s;
  }
  button.on {
    background: var(--jade);
  }
  button.on span {
    transform: translateX(18px);
  }
</style>
