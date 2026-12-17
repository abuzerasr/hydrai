<script>
  // "Found on this server": AI next to Hydrai, added in one tap.
  import { get, post } from '../lib/api.js';
  import { refresh } from '../lib/data.svelte.js';
  import { toast } from '../lib/state.svelte.js';
  import Copy from './Copy.svelte';
  import Icon from './Icon.svelte';

  let { onadded } = $props();
  let found = $state(null);
  let looking = $state(false);
  let busy = $state('');

  async function look() {
    looking = true;
    try {
      found = (await get('/discover')).found;
    } catch {
      found = [];
    } finally {
      looking = false;
    }
  }
  $effect(() => {
    look();
  });

  // When copying is blocked, select the command so it can be copied by hand.
  function selectText(id) {
    const el = document.getElementById(id);
    if (!el) return;
    const r = document.createRange();
    r.selectNodeContents(el);
    const sel = getSelection();
    sel.removeAllRanges();
    sel.addRange(r);
  }

  // Sign in from here: the runner starts the CLI's own sign-in and we show
  // its link (and Codex's one-time code); Claude then wants the code back.
  let signin = $state(null); // { cli, url, code, paste_code }
  let pasted = $state('');
  let signing = $state('');
  async function startSignIn(cli) {
    signing = cli;
    signin = null;
    pasted = '';
    try {
      signin = await post(`/discover/subscriptions/signin/${cli}`);
    } catch (e) {
      toast(e.message, 'bad');
    } finally {
      signing = '';
    }
  }
  async function finishSignIn() {
    signing = signin.cli;
    try {
      const r = await post(`/discover/subscriptions/signin/${signin.cli}/code`, { code: pasted });
      if (r.done) toast('Signed in');
      signin = null;
      await look();
    } catch (e) {
      toast(e.message, 'bad');
    } finally {
      signing = '';
    }
  }
  async function checkSignIn() {
    await look();
    const c = found?.flatMap((f) => f.clis).find((c) => c.name === signin?.cli);
    if (c?.signed_in) {
      toast('Signed in');
      signin = null;
    } else toast('Not signed in yet: finish on the sign-in page first.', 'bad');
  }

  // A model server in Docker may turn out to want a key: ask for it then.
  let keyFor = $state('');
  let key = $state('');
  async function add(f) {
    busy = f.id;
    try {
      const r = await post(`/discover/${encodeURIComponent(f.id)}`, keyFor === f.id && key.trim() ? { key: key.trim() } : {});
      keyFor = '';
      key = '';
      toast(r.updated ? `Added the new models to ${r.provider}` : `Added ${r.provider}`);
      await Promise.all([look(), refresh('providers')]);
      onadded?.();
    } catch (e) {
      if (e.status === 401 && f.docker) keyFor = f.id;
      toast(e.message, 'bad');
    } finally {
      busy = '';
    }
  }
</script>

{#if found?.length}
  <section class="found">
    <div class="head">
      <h3 class="section-title">Found on this server</h3>
      <button class="btn ghost small" onclick={look} disabled={looking}>{looking ? 'Looking…' : 'Look again'}</button>
    </div>
    <div class="cards">
      {#each found as f (f.id)}
        {@const ready = f.models.length > 0 || f.docker}
        <article class="card item">
          <div class="top">
            <div class="grow">
              <strong>{f.label}</strong>
              <p class="muted small">{f.hint}</p>
            </div>
            {#if f.provider && !f.new_models.length}
              <span class="pill ok"><Icon name="check" size={14} />Added</span>
            {:else if f.provider}
              <button class="btn primary" disabled={busy === f.id} onclick={() => add(f)}>
                Add {f.new_models.length} new {f.new_models.length === 1 ? 'model' : 'models'}
              </button>
            {:else if ready && !f.error}
              <button class="btn primary" disabled={busy === f.id} onclick={() => add(f)}>
                <Icon name="plus" size={16} />{busy === f.id ? 'Adding…' : 'Add'}
              </button>
            {/if}
          </div>

          {#if f.error}
            <p class="small err">{f.error}</p>
          {:else if f.clis.length}
            <p class="small warn">
              For your own use. Using a subscription to power other apps, agents running all day, or other
              people can break Anthropic’s, OpenAI’s or Google’s terms and get the account limited. Only keys you
              mark as yours can use these models.
            </p>
            <ul class="clis">
              {#each f.clis as c (c.name)}
                <li>
                  <span class="dot {c.signed_in ? 'ok' : 'idle'}"></span>
                  <span class="grow">{c.label}</span>
                  {#if c.signed_in}
                    <span class="faint small">Signed in</span>
                  {:else if signin?.cli === c.name}
                    <button class="btn ghost small" onclick={() => (signin = null)}>Cancel</button>
                  {:else}
                    <button class="btn small" disabled={signing === c.name} onclick={() => startSignIn(c.name)}>
                      {signing === c.name && !signin ? 'Starting…' : 'Sign in'}
                    </button>
                  {/if}
                </li>
                {#if signin?.cli === c.name}
                  <li class="how signin">
                    <p class="small">1. Open the sign-in page and approve with your {c.label} account.</p>
                    <a class="btn primary" href={signin.url} target="_blank" rel="noopener noreferrer">Open sign-in page</a>
                    {#if signin.code}
                      <p class="small">2. Enter this code there:</p>
                      <div class="bigcode"><code id="code-{c.name}">{signin.code}</code><Copy text={signin.code} onfail={() => selectText(`code-${c.name}`)} /></div>
                      <p class="small">3. Then come back:</p>
                      <button class="btn" onclick={checkSignIn}>I’ve approved it</button>
                    {:else if signin.paste_code}
                      <p class="small">2. Copy the code the page shows, paste it here:</p>
                      <div class="paste">
                        <input class="input mono" bind:value={pasted} placeholder="Paste the code" autocomplete="off" spellcheck="false" />
                        <button class="btn primary" disabled={!pasted.trim() || signing === c.name} onclick={finishSignIn}>
                          {signing === c.name ? 'Signing in…' : 'Finish'}
                        </button>
                      </div>
                    {/if}
                  </li>
                {/if}
              {/each}
            </ul>
            {#if !ready}<p class="small muted">Sign in to at least one to add it.</p>{/if}
          {:else if f.docker}
            {#if keyFor === f.id}
              <div class="paste">
                <input class="input mono" type="password" bind:value={key} placeholder="Its key" autocomplete="off" spellcheck="false" />
                <button class="btn primary" disabled={!key.trim() || busy === f.id} onclick={() => add(f)}>{busy === f.id ? 'Adding…' : 'Add'}</button>
              </div>
            {:else if !f.provider}
              <p class="small faint">Hydrai joins its network and finds its models when you add it.</p>
            {/if}
          {:else}
            <p class="small faint">{f.models.length} {f.models.length === 1 ? 'model' : 'models'}{f.models.length ? `: ${f.models.slice(0, 4).join(', ')}${f.models.length > 4 ? '…' : ''}` : ''}</p>
          {/if}
        </article>
      {/each}
    </div>
  </section>
{/if}

<style>
  .found {
    margin-bottom: 22px;
    max-width: 760px;
  }
  .item > p {
    margin: 0;
  }
  .head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
  }
  .small {
    font-size: 13.5px;
  }
  .btn.small {
    min-height: 32px;
    font-size: 13px;
    padding: 0 10px;
  }
  .cards {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
  }
  .item {
    min-width: 0;
    padding: 16px 18px;
    display: grid;
    gap: 10px;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .top p {
    margin: 2px 0 0;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .clis {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 8px;
  }
  .clis li {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .clis li.how {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    min-width: 0;
    gap: 6px;
    padding-left: 18px;
  }
  .how p {
    margin: 0;
  }
  .cmd {
    display: flex;
    align-items: center;
    gap: 8px;
    background: var(--sunk);
    border-radius: var(--r-md);
    padding: 6px 6px 6px 12px;
  }
  .cmd code {
    user-select: all;
    flex: 1;
    min-width: 0;
    overflow-x: auto;
    white-space: nowrap;
    font: 12.5px/1.5 var(--mono);
  }
  .cmd :global(.btn) {
    min-height: 30px;
    font-size: 12.5px;
    padding: 0 10px;
    background: var(--surface);
  }
  .warn {
    margin: 0;
    padding: 10px 12px;
    border-radius: var(--r-md);
    background: var(--sunk);
    color: var(--muted);
  }
  .signin {
    gap: 8px;
    padding: 12px 0 4px 18px;
    justify-items: start;
  }
  .signin p {
    margin: 0;
  }
  .signin a.btn {
    text-decoration: none;
  }
  .bigcode {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .bigcode code {
    font: 650 24px/1.2 var(--mono);
    letter-spacing: 0.08em;
    user-select: all;
  }
  .paste {
    display: flex;
    gap: 8px;
    width: 100%;
  }
  .paste .input {
    flex: 1;
    min-width: 0;
  }
  .err {
    color: var(--bad, #e5484d);
    margin: 0;
  }
</style>
