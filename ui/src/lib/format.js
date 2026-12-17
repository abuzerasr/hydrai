const nf = new Intl.NumberFormat('en');

export function num(n) {
  return nf.format(n ?? 0);
}

/** 1234 → "1.2k", 3400000 → "3.4M" */
export function compact(n) {
  n = n ?? 0;
  if (n < 1000) return String(n);
  if (n < 1e6) return (n / 1e3).toFixed(n < 1e4 ? 1 : 0).replace(/\.0$/, '') + 'k';
  if (n < 1e9) return (n / 1e6).toFixed(n < 1e7 ? 1 : 0).replace(/\.0$/, '') + 'M';
  return (n / 1e9).toFixed(1).replace(/\.0$/, '') + 'B';
}

export function ms(v) {
  if (v == null) return '—';
  if (v < 1000) return Math.round(v) + ' ms';
  return (v / 1000).toFixed(v < 10000 ? 1 : 0) + ' s';
}

export function ago(iso) {
  const s = Math.max(0, (Date.now() - new Date(iso).getTime()) / 1000);
  if (s < 45) return 'just now';
  if (s < 3600) return Math.round(s / 60) + ' min ago';
  if (s < 86400) return Math.round(s / 3600) + ' h ago';
  return Math.round(s / 86400) + ' d ago';
}

export function clock(iso) {
  return new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
}

export const NIL = '00000000-0000-0000-0000-000000000000';

/** The app a request came from, in words. */
/** Who made a request: a key's name, or Hydrai's own work ("blend brave", "channel support"). */
export function appName(keyId, keyName) {
  if (keyName) return keyName;
  return keyId === NIL ? 'Playground' : 'Deleted key';
}

/** A stable list key for an app row: Hydrai's own work shares the empty key id. */
export const appKey = (a) => `${a.key_id ?? ''}|${a.key_name ?? ''}`;

/** Health of a provider from its stats. */
export function health(stat, enabled = true) {
  if (!enabled) return 'off';
  if (!stat || stat.ok + stat.failed === 0) return 'idle';
  if (stat.ok === 0) return 'down';
  // It failed earlier but has answered fine since: show how it is now.
  if (stat.failed > 0 && stat.last_ok && stat.last_failed && new Date(stat.last_ok) > new Date(stat.last_failed)) return 'ok';
  if (stat.failed > 0) return 'shaky';
  return 'ok';
}

export const healthWords = {
  ok: 'Healthy',
  shaky: 'Some failures',
  down: 'Failing',
  idle: 'No traffic yet',
  off: 'Turned off',
};

/** A provider error in plain words. The raw text stays available for details. */
export function plainError(e) {
  if (!e) return '';
  const s = e.toLowerCase();
  const code = s.match(/answered (\d{3})/);
  if (code) {
    const c = Number(code[1]);
    if (c === 401 || c === 403) return `The key was refused (${c})`;
    if (c === 404) return 'Address or model not found (404)';
    if (c === 429) return 'Rate limited (429)';
    if (c >= 500) return `The provider had an error (${c})`;
    return `It answered ${c}`;
  }
  if (s.includes('connect') && (s.includes('deadline') || s.includes('timed out'))) return 'Can’t connect: no answer in time';
  if (s.includes('connection refused')) return 'Can’t connect: connection refused';
  if (s.includes('dns') || s.includes('lookup') || s.includes('name or service')) return 'Can’t find that address';
  if (s.includes('certificate')) return 'HTTPS certificate problem';
  if (s.includes('timed out') || s.includes('sent nothing')) return 'Took too long to answer';
  if (s.includes('closed') || s.includes('stream broke')) return 'The connection dropped';
  return e.length > 120 ? e.slice(0, 117) + '…' : e;
}
