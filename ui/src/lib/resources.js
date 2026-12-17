// Blends, MCP servers, agents and channels: one small API.
import { put, del } from './api.js';
import { refresh } from './data.svelte.js';

/** secrets: { name: 'value' } sets, { name: null } removes; missing names stay as they are. */
export async function saveResource(kind, name, spec, secrets = {}, enabled = true) {
  const clean = Object.fromEntries(Object.entries(secrets).filter(([, v]) => v !== '' && v !== undefined));
  const r = await put(`/resources/${kind}/${encodeURIComponent(name)}`, { spec, secrets: clean, enabled });
  await refresh(kind);
  return r;
}

export async function removeResource(kind, name) {
  await del(`/resources/${kind}/${encodeURIComponent(name)}`);
  await refresh(kind);
}

export const validName = (n) => /^[A-Za-z0-9._-]{1,64}$/.test(n);
