<script>
  // One change the helper proposed. Nothing happens until "Do it"; keys are
  // typed here, go straight to Hydrai, and never into the chat.
  import { post } from '../lib/api.js';
  import { refresh } from '../lib/data.svelte.js';
  import { settings, LABELS } from '../lib/connect.js';
  import Code from './Code.svelte';
  import Icon from './Icon.svelte';

  let { card, ondone, onchange } = $props();
  let values = $state({});
  let busy = $state(false);
  let error = $state('');

  const needs = $derived(card.needs ?? []);
  const missing = $derived(needs.some((n) => !n.optional && !(values[n.name] ?? '').trim()));

  async function doIt() {
    busy = true;
    error = '';
    try {
      const secrets = Object.fromEntries(Object.entries(values).filter(([, v]) => v?.trim()));
      const r = await post('/helper/do', { id: card.id, secrets, origin: location.origin });
      if (r.needs) {
        // It turned out to need a key after all: ask for it here.
        card.needs = r.needs;
        error = r.text;
      } else {
        card.status = 'done';
        card.result = r.text;
        if (r.connect) card.connect = r.connect;
        if (r.key) card.key = r.key;
        values = {};
        refresh();
        ondone?.(r.text);
      }
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
      onchange?.();
    }
  }

  function skip() {
    card.status = 'skipped';
    onchange?.();
  }

  const how = $derived(card.connect && !card.connect.configured ? settings(card.connect) : null);
</script>

<article class="pcard" class:done={card.status === 'done'} class:skipped={card.status === 'skipped'}>
  <p class="what">{card.title}</p>

  {#if card.status === 'done'}
    <p class="result"><Icon name="check" size={16} /><span>{card.result}</span></p>
    {#if how}
      <p class="small">{how.where}</p>
      <Code text={how.text} />
      <p class="small faint">The key is in there and shown only now. Connecting {LABELS[card.connect.kind] ?? card.connect.name} again makes a new one.</p>
    {/if}
    {#if card.key}
      <Code text={`Key:            ${card.key.key}\nModels address: ${card.key.models_url}\nTools address:  ${card.key.mcp_url}`} />
      <p class="small faint">Copy it now: it isn’t shown again.</p>
    {/if}
  {:else if card.status === 'skipped'}
    <p class="small faint">Not done.</p>
  {:else}
    {#each needs as n (n.name)}
      <label class="need">
        <span class="small">{n.label}{n.optional ? ' (if it asks)' : ''}</span>
        <input class="input mono" type="password" autocomplete="off" spellcheck="false" bind:value={values[n.name]}
          placeholder={n.optional ? 'Leave empty first' : 'Paste it here'} />
        {#if n.hint}<span class="small faint">{n.hint}</span>{/if}
        {#if n.link}<a class="small" href={n.link} target="_blank" rel="noopener noreferrer">Get it here</a>{/if}
      </label>
    {/each}
    {#if error}<p class="small err">{error}</p>{/if}
    <div class="row-actions">
      <button class="btn primary" disabled={busy || missing} onclick={doIt}>{busy ? 'Working…' : 'Do it'}</button>
      <button class="btn ghost" disabled={busy} onclick={skip}>Not now</button>
    </div>
  {/if}
</article>

<style>
  .pcard {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
    min-width: 0;
    padding: 14px 16px;
    border-radius: var(--r-md);
    background: var(--surface);
    box-shadow: var(--shadow);
    border: 1px solid var(--line);
  }
  .pcard.done {
    background: var(--jade-soft);
    border-color: transparent;
    box-shadow: none;
  }
  .pcard.skipped {
    opacity: 0.6;
    box-shadow: none;
  }
  .what {
    margin: 0;
    font: 600 15px/1.35 var(--display);
  }
  .result {
    margin: 0;
    display: flex;
    gap: 8px;
    align-items: flex-start;
    color: var(--jade);
    font-weight: 550;
    line-height: 1.4;
  }
  .result :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  .need {
    display: grid;
    gap: 4px;
  }
  .small {
    font-size: 13px;
    margin: 0;
  }
  .need a {
    color: var(--jade);
    font-weight: 600;
    justify-self: start;
  }
  .row-actions {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
</style>
