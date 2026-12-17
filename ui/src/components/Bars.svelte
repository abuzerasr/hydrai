<script>
  // Requests per hour; failed ones on top in ember.
  import { clock, num } from '../lib/format.js';
  let { series = [] } = $props();
  let width = $state(0);
  const H = 96;
  const max = $derived(Math.max(1, ...series.map((p) => p.requests)));
  const bw = $derived(series.length ? width / series.length : 0);
</script>

<div class="bars" bind:clientWidth={width}>
  {#if width}
    <svg width={width} height={H + 22} role="img" aria-label="Requests per hour">
      {#each series as p, i (p.t)}
        {@const h = p.requests ? Math.max(3, (p.requests / max) * H) : 0}
        {@const eh = p.requests ? (p.errors / p.requests) * h : 0}
        <g>
          <title>{clock(p.t)}: {num(p.requests)} requests{p.errors ? `, ${p.errors} failed` : ''}</title>
          <rect x={i * bw + 1.5} y={0} width={Math.max(1, bw - 3)} height={H} class="hit" />
          {#if p.requests === 0}
            <rect x={i * bw + 1.5} y={H - 2} width={Math.max(1, bw - 3)} height="2" rx="1" class="zero" />
          {:else}
            <rect x={i * bw + 1.5} y={H - h} width={Math.max(1, bw - 3)} height={h} rx="3" class="bar" />
            {#if eh > 0}<rect x={i * bw + 1.5} y={H - h} width={Math.max(1, bw - 3)} height={Math.max(2, eh)} rx="3" class="errbar" />{/if}
          {/if}
          {#if i % 6 === 0}<text x={i * bw + 2} y={H + 17} class="lbl">{clock(p.t)}</text>{/if}
        </g>
      {/each}
    </svg>
  {/if}
</div>

<style>
  .bars {
    width: 100%;
  }
  svg {
    display: block;
  }
  .hit {
    fill: transparent;
  }
  .zero {
    fill: var(--sunk);
  }
  .bar {
    fill: var(--jade);
    opacity: 0.85;
  }
  g:hover .bar {
    opacity: 1;
  }
  .errbar {
    fill: var(--ember);
  }
  .lbl {
    font: 11.5px var(--body);
    fill: var(--faint);
  }
</style>
