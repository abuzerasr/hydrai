/* Hydrai web chat. One <script> tag; no cookies, no tracking. */
(function () {
  var C = __CONFIG__;
  var me = document.currentScript;
  var full = !!(me && me.hasAttribute('data-full'));
  if (window['__hydrai_' + C.key]) return;
  window['__hydrai_' + C.key] = true;

  function sessionId() {
    try {
      var s = localStorage.getItem(C.key);
      if (!s) {
        s = (crypto.randomUUID ? crypto.randomUUID() : String(Date.now()) + '-' + Math.random().toString(36).slice(2, 12));
        localStorage.setItem(C.key, s);
      }
      return s;
    } catch (e) {
      return 'anon-' + Math.random().toString(36).slice(2, 14);
    }
  }

  var css =
    '.hyd-root{all:initial;font:15px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif;color:#13201c}' +
    '.hyd-root *{box-sizing:border-box;font:inherit}' +
    '.hyd-btn{position:fixed;right:20px;bottom:20px;width:56px;height:56px;border-radius:50%;border:0;cursor:pointer;' +
    'background:' + C.color + ';color:#fff;box-shadow:0 6px 20px rgba(19,32,28,.25);display:grid;place-items:center;z-index:2147483646}' +
    '.hyd-btn:focus-visible,.hyd-send:focus-visible{outline:3px solid #13201c;outline-offset:2px}' +
    '.hyd-panel{position:fixed;right:20px;bottom:88px;width:min(380px,calc(100vw - 24px));height:min(560px,calc(100vh - 120px));' +
    'background:#fff;border-radius:18px;box-shadow:0 18px 50px rgba(19,32,28,.25);display:none;flex-direction:column;overflow:hidden;z-index:2147483647}' +
    '.hyd-open .hyd-panel{display:flex}' +
    '.hyd-full .hyd-panel{display:flex;position:static;width:100%;max-width:720px;height:100vh;height:100dvh;margin:0 auto;border-radius:0;box-shadow:none}' +
    '.hyd-full .hyd-btn{display:none}' +
    '.hyd-head{padding:16px 18px;background:' + C.color + ';color:#fff;font-weight:650;font-size:16px;display:flex;justify-content:space-between;align-items:center}' +
    '.hyd-x{background:none;border:0;color:#fff;cursor:pointer;font-size:22px;line-height:1;padding:0 4px}' +
    '.hyd-full .hyd-x{display:none}' +
    '.hyd-log{flex:1;overflow-y:auto;padding:16px;display:flex;flex-direction:column;gap:10px;background:#f6f8f7}' +
    '.hyd-msg{max-width:85%;padding:10px 13px;border-radius:14px;white-space:pre-wrap;word-wrap:break-word}' +
    '.hyd-bot{background:#fff;border:1px solid #dfe5e2;align-self:flex-start;border-bottom-left-radius:4px}' +
    '.hyd-you{background:' + C.color + ';color:#fff;align-self:flex-end;border-bottom-right-radius:4px}' +
    '.hyd-wait{color:#5d6d67;font-style:italic}' +
    '.hyd-form{display:flex;gap:8px;padding:12px;border-top:1px solid #e3e8e6;background:#fff}' +
    '.hyd-in{flex:1;border:1px solid #cfd8d4;border-radius:12px;padding:10px 12px;resize:none;max-height:120px;outline:none;color:#13201c;background:#fff}' +
    '.hyd-in:focus{border-color:' + C.color + '}' +
    '.hyd-send{border:0;border-radius:12px;padding:0 16px;background:' + C.color + ';color:#fff;font-weight:600;cursor:pointer}' +
    '.hyd-send:disabled{opacity:.5;cursor:default}' +
    '@media (prefers-reduced-motion:no-preference){.hyd-panel{transition:opacity .15s}}';

  var root = document.createElement('div');
  root.className = 'hyd-root' + (full ? ' hyd-full' : '');
  var style = document.createElement('style');
  style.textContent = css;

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }

  var btn = el('button', 'hyd-btn');
  btn.setAttribute('aria-label', 'Open chat');
  btn.innerHTML = '<svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12a8 8 0 0 1-11.6 7.1L4 20l1-4.6A8 8 0 1 1 21 12z"/></svg>';
  var panel = el('div', 'hyd-panel');
  panel.setAttribute('role', 'dialog');
  panel.setAttribute('aria-label', C.title);
  var head = el('div', 'hyd-head');
  head.appendChild(el('span', '', C.title));
  var x = el('button', 'hyd-x', '×');
  x.setAttribute('aria-label', 'Close chat');
  head.appendChild(x);
  var log = el('div', 'hyd-log');
  log.setAttribute('aria-live', 'polite');
  var form = el('form', 'hyd-form');
  var input = el('textarea', 'hyd-in');
  input.rows = 1;
  input.placeholder = 'Write a message';
  input.setAttribute('aria-label', 'Message');
  var send = el('button', 'hyd-send', 'Send');
  send.type = 'submit';
  form.appendChild(input);
  form.appendChild(send);
  panel.appendChild(head);
  panel.appendChild(log);
  panel.appendChild(form);
  root.appendChild(style);
  root.appendChild(btn);
  root.appendChild(panel);

  function add(text, who) {
    var m = el('div', 'hyd-msg ' + who, text);
    log.appendChild(m);
    log.scrollTop = log.scrollHeight;
    return m;
  }
  add(C.greeting, 'hyd-bot');

  function toggle(open) {
    root.classList.toggle('hyd-open', open);
    btn.setAttribute('aria-label', open ? 'Close chat' : 'Open chat');
    if (open) input.focus();
  }
  btn.onclick = function () { toggle(!root.classList.contains('hyd-open')); };
  x.onclick = function () { toggle(false); btn.focus(); };

  var busy = false;
  form.onsubmit = function (e) {
    e.preventDefault();
    var text = input.value.trim();
    if (!text || busy) return;
    busy = true;
    send.disabled = true;
    add(text, 'hyd-you');
    input.value = '';
    var wait = add('Typing…', 'hyd-bot hyd-wait');
    fetch(C.endpoint, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ session: sessionId(), text: text })
    })
      .then(function (r) { return r.json(); })
      .then(function (d) { wait.className = 'hyd-msg hyd-bot'; wait.textContent = d.reply || d.error || 'No answer.'; })
      .catch(function () { wait.className = 'hyd-msg hyd-bot'; wait.textContent = 'Could not reach the chat. Check your connection and try again.'; })
      .then(function () { busy = false; send.disabled = false; log.scrollTop = log.scrollHeight; input.focus(); });
  };
  input.onkeydown = function (e) {
    if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); form.requestSubmit ? form.requestSubmit() : form.onsubmit(e); }
  };

  function mount() { document.body.appendChild(root); if (full) input.focus(); }
  if (document.body) mount(); else document.addEventListener('DOMContentLoaded', mount);
})();
