<script>
  // Apps → one body → provider heads. Neck width = traffic, colour = health.
  import { compact, ms, health, appName, appKey, plainError } from '../lib/format.js';

  /** heads: [{ name, enabled, stat }], apps: [{ key_id, key_name, requests }] */
  let { heads = [], apps = [], requests = 0 } = $props();
  let width = $state(0);
  const reduced = typeof matchMedia !== 'undefined' && matchMedia('(prefers-reduced-motion: reduce)').matches;

  const wide = $derived(width >= 680);
  const maxT = $derived(Math.max(1, ...heads.map((h) => (h.stat?.ok ?? 0) + (h.stat?.failed ?? 0))));
  const maxA = $derived(Math.max(1, ...apps.map((a) => a.requests)));
  const shownApps = $derived(apps.slice(0, 6));

  function neckWidth(h) {
    const t = (h.stat?.ok ?? 0) + (h.stat?.failed ?? 0);
    return t === 0 ? 1.5 : 2.5 + 9 * Math.sqrt(t / maxT);
  }
  function sub(h) {
    const s = health(h.stat, h.enabled);
    if (s === 'off') return 'Turned off';
    if (s === 'idle') return 'No traffic yet';
    if (s === 'down') return h.stat.last_error ? plainError(h.stat.last_error) : `Failing, ${h.stat.failed} tries`;
    const parts = [`${compact(h.stat.ok)} answered`, ms(h.stat.p50_ms)];
    if (s === 'shaky') parts.push(`${h.stat.failed} failed`);
    return parts.join(', ');
  }
  function dots(h) {
    if (reduced) return 0;
    const t = (h.stat?.ok ?? 0) + (h.stat?.failed ?? 0);
    if (!h.enabled || t === 0) return 0;
    return t / maxT > 0.5 ? 3 : t / maxT > 0.15 ? 2 : 1;
  }

  // Wide layout
  const rowH = 62;
  const H = $derived(Math.max(240, Math.max(shownApps.length, heads.length) * rowH + 40));
  const appX = 168;
  const bodyX = $derived(Math.round(width * 0.4));
  const headX = $derived(width - 230);
  const ys = (n, i) => (n <= 1 ? H / 2 : 40 + ((H - 80) * i) / (n - 1));

  function wideNeck(i) {
    const y = ys(heads.length, i);
    const mid = bodyX + (headX - bodyX) * 0.55;
    return `M ${bodyX + 26} ${H / 2} C ${mid} ${H / 2}, ${mid - 30} ${y}, ${headX - 12} ${y}`;
  }
  function wideFeed(i) {
    const y = ys(shownApps.length, i);
    const mid = appX + (bodyX - appX) * 0.5;
    return `M ${appX + 6} ${y} C ${mid} ${y}, ${mid} ${H / 2}, ${bodyX - 26} ${H / 2}`;
  }

  // Narrow layout: body on top, heads below like a tree.
  const nTop = 64;
  const nRow = 58;
  const nH = $derived(nTop + 30 + Math.max(0, heads.length - 1) * nRow + nRow / 2 + 16);
  function narrowNeck(i) {
    const y = nTop + 30 + i * nRow + nRow / 2 - 10;
    return `M 34 ${nTop - 8} C 34 ${y - 20}, 34 ${y}, 64 ${y}`;
  }
</script>

<div class="map" bind:clientWidth={width}>
  {#if width > 0}
    {#if wide}
      <svg viewBox="0 0 {width} {H}" width={width} height={H} role="img"
        aria-label="Map of apps, Hydrai and providers">
        {#each shownApps as a, i (appKey(a))}
          {@const y = ys(shownApps.length, i)}
          <path d={wideFeed(i)} class="feed" style="stroke-width: {1.2 + 4 * Math.sqrt(a.requests / maxA)}" />
          <circle cx={appX} cy={y} r="5" class="appdot" />
          <text x={appX - 14} y={y - 2} text-anchor="end" class="name">{appName(a.key_id, a.key_name)}</text>
          <text x={appX - 14} y={y + 15} text-anchor="end" class="sub">{compact(a.requests)} requests</text>
        {/each}
        {#if shownApps.length === 0}
          <text x={appX - 14} y={H / 2 + 4} text-anchor="end" class="sub">No apps yet</text>
        {/if}

        {#each heads as h, i (h.name)}
          {@const y = ys(heads.length, i)}
          {@const s = health(h.stat, h.enabled)}
          {@const d = wideNeck(i)}
          <path {d} class="neck {s}" style="stroke-width: {neckWidth(h)}" />
          {#each Array(dots(h)) as _, k}
            <circle r="3" class="spark {s}">
              <animateMotion dur="{2.4 + k * 0.3}s" begin="{k * 0.8}s" repeatCount="indefinite" path={d} />
            </circle>
          {/each}
          <circle cx={headX} cy={y} r="11" class="head {s}" />
          <text x={headX + 22} y={y - 1} class="name big">{h.name}</text>
          <text x={headX + 22} y={y + 16} class="sub {s}">{sub(h)}</text>
        {/each}

        <circle cx={bodyX} cy={H / 2} r="30" class="body" />
        <g transform="translate({bodyX - 14} {H / 2 - 14}) scale(0.875)">
          <path d="M16 26c0-6 0-10 0-15M16 24c-1-6-4-9-8-11M16 24c1-6 4-9 8-11" class="mark" />
          <circle cx="16" cy="9" r="2.6" class="markdot" /><circle cx="7.6" cy="12" r="2.6" class="markdot" />
          <circle cx="24.4" cy="12" r="2.6" class="markdot" />
        </g>
        <text x={bodyX} y={H / 2 + 52} text-anchor="middle" class="sub">{compact(requests)} through Hydrai</text>
      </svg>
    {:else}
      <svg viewBox="0 0 {width} {nH}" width={width} height={nH} role="img" aria-label="Map of Hydrai and providers">
        <circle cx="34" cy={nTop / 2 + 2} r="24" class="body" />
        <g transform="translate(23 {nTop / 2 - 9}) scale(0.7)">
          <path d="M16 26c0-6 0-10 0-15M16 24c-1-6-4-9-8-11M16 24c1-6 4-9 8-11" class="mark" />
          <circle cx="16" cy="9" r="2.6" class="markdot" /><circle cx="7.6" cy="12" r="2.6" class="markdot" />
          <circle cx="24.4" cy="12" r="2.6" class="markdot" />
        </g>
        <text x="70" y={nTop / 2 - 2} class="name big">Hydrai</text>
        <text x="70" y={nTop / 2 + 16} class="sub">
          {compact(requests)} requests from {apps.length} {apps.length === 1 ? 'app' : 'apps'}
        </text>
        {#each heads as h, i (h.name)}
          {@const y = nTop + 30 + i * nRow + nRow / 2 - 10}
          {@const s = health(h.stat, h.enabled)}
          {@const d = narrowNeck(i)}
          <path {d} class="neck {s}" style="stroke-width: {Math.min(neckWidth(h), 7)}" />
          {#each Array(dots(h)) as _, k}
            <circle r="2.5" class="spark {s}">
              <animateMotion dur="{1.8 + k * 0.3}s" begin="{k * 0.6}s" repeatCount="indefinite" path={d} />
            </circle>
          {/each}
          <circle cx="72" cy={y} r="9" class="head {s}" />
          <text x="92" y={y - 1} class="name">{h.name}</text>
          <text x="92" y={y + 15} class="sub {s}">{sub(h)}</text>
        {/each}
      </svg>
    {/if}
  {/if}
</div>

<style>
  .map {
    width: 100%;
    min-height: 120px;
  }
  svg {
    display: block;
    overflow: visible;
  }
  .feed {
    fill: none;
    stroke: var(--faint);
    opacity: 0.45;
    stroke-linecap: round;
  }
  .appdot {
    fill: var(--surface);
    stroke: var(--faint);
    stroke-width: 2;
  }
  .neck {
    fill: none;
    stroke-linecap: round;
    stroke: var(--faint);
    opacity: 0.5;
    transition: stroke-width 0.4s;
  }
  .neck.ok {
    stroke: var(--jade);
    opacity: 0.85;
  }
  .neck.shaky {
    stroke: var(--amber);
    opacity: 0.85;
  }
  .neck.down {
    stroke: var(--ember);
    opacity: 0.7;
    stroke-dasharray: 2 7;
  }
  .neck.off {
    stroke-dasharray: 1 6;
  }
  .spark {
    fill: var(--surface);
  }
  .spark.down {
    fill: var(--ember);
  }
  .head {
    fill: var(--surface);
    stroke: var(--faint);
    stroke-width: 3;
  }
  .head.ok {
    fill: var(--jade);
    stroke: var(--jade-soft);
    stroke-width: 5;
  }
  .head.shaky {
    fill: var(--amber);
    stroke: var(--amber-soft);
    stroke-width: 5;
  }
  .head.down {
    fill: var(--ember-soft);
    stroke: var(--ember);
  }
  .body {
    fill: var(--ink);
  }
  .mark {
    fill: none;
    stroke: var(--bg);
    stroke-width: 2.6;
    stroke-linecap: round;
  }
  .markdot {
    fill: var(--bg);
  }
  text {
    fill: var(--ink);
  }
  .name {
    font: 600 14px var(--body);
  }
  .name.big {
    font: 650 16px var(--display);
  }
  .sub {
    font: 12.5px var(--body);
    fill: var(--muted);
  }
  .sub.down {
    fill: var(--ember);
  }
  .sub.shaky {
    fill: var(--amber);
  }
</style>
