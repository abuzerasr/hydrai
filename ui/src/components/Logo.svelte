<script>
  let { size = 30 } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 32 32" aria-hidden="true">
  <rect width="32" height="32" rx="9" style="fill: var(--jade)" />
  <g fill="none" style="stroke: var(--jade-ink)" stroke-width="2.6" stroke-linecap="round">
    <path d="M16 26c0-6 0-10 0-15" />
    <path d="M16 24c-1-6-4-9-8-11" />
    <path d="M16 24c1-6 4-9 8-11" />
  </g>
  <g style="fill: var(--jade-ink)">
    <circle cx="16" cy="9" r="2.6" />
    <circle cx="7.6" cy="12" r="2.6" />
    <circle cx="24.4" cy="12" r="2.6" />
  </g>
</svg>
