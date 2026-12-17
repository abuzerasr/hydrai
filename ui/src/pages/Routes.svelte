<script>
  import { data, refresh } from '../lib/data.svelte.js';
  import Sheet from '../components/Sheet.svelte';
  import RouteForm from '../components/RouteForm.svelte';
  import Icon from '../components/Icon.svelte';

  let open = $state(false);
  let editing = $state(null);
  function add() {
    editing = null;
    open = true;
  }
  function edit(r) {
    editing = r;
    open = true;
  }
  const enabled = $derived(new Set(data.providers.filter((p) => p.enabled).map((p) => p.name)));
</script>

<header class="pagehead">
  <h1>Backup orders</h1>
  <button class="btn primary" onclick={add}><Icon name="plus" size={18} />New backup order</button>
</header>
<p class="intro muted">
  A backup order is a model name you make up, like <code>smart</code>. Hydrai tries its models in order: when one
  is down, busy or errors, the next one answers. It doesn’t catch refusals: for that, make a relay blend.
</p>

{#if data.routes.length}
  <div class="list card">
    {#each data.routes as r (r.name)}
      <button class="row" onclick={() => edit(r)}>
        <span class="grow">
          <span class="title mono">{r.name}</span>
          <span class="chain">
            {#each r.targets as t, i (t)}
              {#if i > 0}<Icon name="right" size={13} />{/if}
              <span class:gone={!enabled.has(t.split('/')[0])}>{t}</span>
            {/each}
          </span>
        </span>
        <Icon name="right" size={18} />
      </button>
    {/each}
  </div>
  <p class="foot faint">Crossed-out models belong to a provider that is off or removed; it skips them.</p>
{:else}
  <div class="card empty">
    <p>No backup orders yet. Make one called <code>smart</code> with your best model first and a cheaper one behind it.</p>
    <button class="btn primary" onclick={add}><Icon name="plus" size={18} />New backup order</button>
  </div>
{/if}

<Sheet bind:open title={editing ? editing.name : 'New backup order'}>
  {#key editing}
    <RouteForm route={editing} providers={data.providers} taken={data.routes.map((r) => r.name)}
      onsaved={() => { open = false; refresh('routes'); }} />
  {/key}
</Sheet>

<style>
  .chain {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 6px;
    font: 13px var(--mono);
    color: var(--muted);
    margin-top: 2px;
  }
  .chain :global(svg) {
    color: var(--faint);
  }
  .gone {
    text-decoration: line-through;
    color: var(--faint);
  }
  .foot {
    font-size: 13px;
    margin: 10px 4px;
  }
</style>
