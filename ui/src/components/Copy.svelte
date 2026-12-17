<script>
  import Icon from './Icon.svelte';
  import { toast } from '../lib/state.svelte.js';
  let { text, label = 'Copy', onfail } = $props();
  let done = $state(false);
  // Plain-HTTP pages (a server's IP, Tailscale) have no clipboard API, and the
  // old way only works straight inside the click, so it runs first there.
  function oldWay() {
    const t = document.createElement('textarea');
    t.value = text;
    t.setAttribute('readonly', '');
    t.style.cssText = 'position:fixed;top:0;left:0;opacity:0;';
    document.body.append(t);
    t.focus();
    t.select();
    t.setSelectionRange(0, text.length);
    let ok = false;
    try {
      ok = document.execCommand('copy');
    } catch {
      ok = false;
    }
    t.remove();
    return ok;
  }
  function copied() {
    done = true;
    toast('Copied');
    setTimeout(() => (done = false), 1500);
  }
  function failed() {
    // Leave it selected so a long-press or Cmd+C still works.
    onfail?.();
    toast('Your browser blocked copying. The text is selected: press Cmd+C (or Ctrl+C).', 'bad');
  }
  function copy() {
    if (navigator.clipboard && window.isSecureContext) {
      navigator.clipboard.writeText(text).then(copied, () => (oldWay() ? copied() : failed()));
    } else if (oldWay()) {
      copied();
    } else {
      failed();
    }
  }
</script>

<button type="button" class="btn" onclick={copy}>
  <Icon name={done ? 'check' : 'copy'} size={16} />{done ? 'Copied' : label}
</button>
