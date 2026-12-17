// Everything the pages share, loaded once and refreshed after changes.
import { get } from './api.js';

export const data = $state({
  providers: [],
  routes: [],
  keys: [],
  blend: [],
  mcp: [],
  agent: [],
  channel: [],
  stats: null,
  labels: {},
  hours: 24,
  loaded: false,
  error: '',
});

/** Blends, MCP servers, agents and channels share one admin API. */
export const KINDS = ['blend', 'mcp', 'agent', 'channel'];

export async function refresh(...parts) {
  if (!parts.length) parts = ['providers', 'routes', 'keys', 'stats', 'labels', ...KINDS];
  try {
    const got = await Promise.all(
      parts.map((p) =>
        get(p === 'labels' ? '/model-labels' : p === 'stats' ? `/stats?hours=${data.hours}` : KINDS.includes(p) ? `/resources/${p}` : `/${p}`)
      )
    );
    parts.forEach((p, i) => (data[p] = got[i]));
    data.loaded = true;
    data.error = '';
  } catch (e) {
    if (e.status !== 401) data.error = e.message;
  }
}

/** Every model name an app can use: routes and blends first, then provider/model. */
export function modelNames() {
  return [
    ...data.routes.map((r) => r.name),
    ...data.blend.filter((b) => b.enabled).map((b) => b.name),
    ...data.providers.filter((p) => p.enabled).flatMap((p) => p.models.map((m) => `${p.name}/${m}`)),
  ];
}

/** A model's display name ("DeepSeek V4.1 Flash Uncensored"), when its provider gives one. */
export function label(spec) {
  return data.labels?.[spec] ?? null;
}

export function statOf(name) {
  return data.stats?.providers?.find((s) => s.name === name);
}
