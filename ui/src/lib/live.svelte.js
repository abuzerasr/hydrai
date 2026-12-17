// The Live view's feed: Hydrai's events over Server-Sent Events, kept while the dashboard is open.
export const live = $state({ events: [], connected: false });

let source = null;
let seq = 0;

export function connect() {
  if (source) return;
  source = new EventSource('/api/v1/events', { withCredentials: true });
  source.onopen = () => (live.connected = true);
  source.onerror = () => (live.connected = false); // EventSource retries by itself
  source.onmessage = (m) => {
    try {
      const e = JSON.parse(m.data);
      e.id = ++seq;
      live.events.unshift(e);
      if (live.events.length > 300) live.events.length = 300;
    } catch {
      /* not an event */
    }
  };
}

export function disconnect() {
  source?.close();
  source = null;
  live.connected = false;
}
