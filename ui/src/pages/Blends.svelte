<script>
  import { data } from '../lib/data.svelte.js';
  import { go } from '../lib/state.svelte.js';
  import Sheet from '../components/Sheet.svelte';
  import BlendForm from '../components/BlendForm.svelte';
  import Icon from '../components/Icon.svelte';

  let open = $state(false);
  let editing = $state(null);
  const what = { relay: 'Relay', chain: 'Chain', council: 'Council' };

  function heads(b) {
    const s = b.spec;
    if (s.mode === 'relay') return s.heads ?? [];
    if (s.mode === 'chain') return (s.steps ?? []).map((x) => x.model);
    return [...(s.members ?? []), s.judge].filter(Boolean);
  }
  function sep(b) {
    return b.spec.mode === 'council' ? '+' : '→';
  }
</script>

<header class="pagehead">
  <h1>Blends</h1>
  <button class="btn primary" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />New blend</button>
</header>
<p class="intro muted">
  A blend is one model name that uses several models together. A relay moves on when a model refuses; a chain
  improves an answer step by step; a council asks several models and lets a judge decide.
</p>

{#if data.blend.length}
  <div class="list card">
    {#each data.blend as b (b.name)}
      <button class="row" onclick={() => { editing = b; open = true; }}>
        <span class="grow">
          <span class="title"><span class="mono">{b.name}</span> <span class="pill">{what[b.spec.mode] ?? b.spec.mode}</span>
            {#if !b.enabled}<span class="pill">Off</span>{/if}</span>
          <span class="chain">
            {#each heads(b) as h, i (i)}
              {#if i > 0}<span class="faint">{b.spec.mode === 'council' && i === heads(b).length - 1 ? '⟶ judge' : sep(b)}</span>{/if}
              <span>{h}</span>
            {/each}
          </span>
        </span>
        <Icon name="right" size={18} />
      </button>
    {/each}
  </div>
  <p class="foot faint">Try one in the <a href="/playground" onclick={(e) => { e.preventDefault(); go('/playground'); }}>Playground</a>: blends are listed with the other models.</p>
{:else}
  <div class="card empty">
    <p>No blends yet. Start with a relay: your favourite model first, and one that rarely says no behind it.</p>
    <button class="btn primary" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />New blend</button>
  </div>
{/if}

<Sheet bind:open title={editing ? editing.name : 'New blend'}>
  {#key editing}
    <BlendForm blend={editing} taken={[...data.blend.map((b) => b.name), ...data.routes.map((r) => r.name)]} onsaved={() => (open = false)} />
  {/key}
</Sheet>

<style>
  .chain {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 8px;
    font: 13px var(--mono);
    color: var(--muted);
    margin-top: 3px;
  }
  .title .pill {
    margin-left: 6px;
    vertical-align: 1px;
  }
  .foot {
    font-size: 13px;
    margin: 10px 4px;
  }
</style>
