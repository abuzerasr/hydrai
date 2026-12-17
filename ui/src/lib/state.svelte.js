// App-wide state: session, current page, toasts.

export const session = $state({ checked: false, signedIn: false, version: '' });

export const nav = $state({ path: location.pathname });

export function go(path) {
  if (path === nav.path) return;
  history.pushState({}, '', path);
  nav.path = path;
  window.scrollTo({ top: 0 });
}

addEventListener('popstate', () => (nav.path = location.pathname));

export const toasts = $state([]);
let seq = 0;

export function toast(text, kind = 'ok') {
  const id = ++seq;
  toasts.push({ id, text, kind });
  setTimeout(() => {
    const i = toasts.findIndex((t) => t.id === id);
    if (i >= 0) toasts.splice(i, 1);
  }, 3200);
}
