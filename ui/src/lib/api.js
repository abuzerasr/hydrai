// Talks to Hydrai's admin API with the session cookie.
import { session } from './state.svelte.js';

export class ApiError extends Error {
  constructor(message, status) {
    super(message);
    this.status = status;
  }
}

function messageOf(body, status) {
  const e = body?.error;
  if (typeof e === 'string') return e;
  if (e?.message) return e.message;
  return `Hydrai answered ${status}`;
}

export async function api(method, path, body) {
  const headers = {};
  if (body !== undefined) headers['content-type'] = 'application/json';
  if (method !== 'GET') headers['x-hydrai-request'] = '1';
  let r;
  try {
    r = await fetch('/api/v1' + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      credentials: 'same-origin',
    });
  } catch {
    throw new ApiError('Hydrai can’t be reached. Is it running?', 0);
  }
  if (r.status === 401 && path !== '/session') {
    session.signedIn = false;
    throw new ApiError('Signed out', 401);
  }
  if (r.status === 204) return null;
  const data = await r.json().catch(() => null);
  if (!r.ok) throw new ApiError(messageOf(data, r.status), r.status);
  return data;
}

export const get = (p) => api('GET', p);
export const post = (p, b) => api('POST', p, b ?? {});
export const patch = (p, b) => api('PATCH', p, b);
export const put = (p, b) => api('PUT', p, b);
export const del = (p) => api('DELETE', p);
