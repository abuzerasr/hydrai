<script>
  // Work desks: one place for a piece of work that moves between your AI apps.
  import { get, post, patch, del } from '../lib/api.js';
  import { toast, go } from '../lib/state.svelte.js';
  import { ago } from '../lib/format.js';
  import Sheet from '../components/Sheet.svelte';
  import Icon from '../components/Icon.svelte';

  let all = $state(null);
  let loadError = $state('');
  let look = $state(false);
  let desk = $state(null);
  let error = $state('');
  let busy = $state(false);
  let adding = $state(false);
  let newTitle = $state('');
  let renaming = $state(false);
  let title = $state('');
  let sure = $state(false);
  let over = $state(false);

  async function load() {
    try {
      all = await get('/desks');
      loadError = '';
    } catch (e) {
      if (e.status !== 401) loadError = e.message;
    }
  }
  $effect(() => {
    load();
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
  });

  const openDesks = $derived((all?.desks ?? []).filter((d) => d.status === 'open'));
  const doneDesks = $derived((all?.desks ?? []).filter((d) => d.status === 'done'));
  const latest = $derived(desk?.entries?.length ? desk.entries[desk.entries.length - 1] : null);
  const history = $derived(desk?.entries ? [...desk.entries].reverse() : []);
  const mb = (n) => (n / 1e6 < 10 ? (n / 1e6).toFixed(1) : Math.round(n / 1e6)) + ' MB';
  const gb = (n) => (n / 1e9).toFixed(0) + ' GB';
  const isPic = (n) => /\.(png|jpe?g|gif|webp)$/i.test(n);
  const isVideo = (n) => /\.(mp4|webm|mov)$/i.test(n);

  async function show(d) {
    error = '';
    sure = false;
    renaming = false;
    desk = d;
    look = true;
    try {
      desk = await get(`/desks/${d.id}`);
    } catch (e) {
      error = e.message;
    }
  }
  async function run(job, done) {
    busy = true;
    error = '';
    try {
      await job();
      if (done) toast(done);
      await load();
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }
  const create = () =>
    run(async () => {
      const d = await post('/desks', { title: newTitle.trim() });
      adding = false;
      newTitle = '';
      await show(d);
    }, 'Desk made');
  const rename = () =>
    run(async () => {
      await patch(`/desks/${desk.id}`, { title: title.trim() });
      renaming = false;
      desk = await get(`/desks/${desk.id}`);
    }, 'Renamed');
  const setStatus = (status) =>
    run(async () => {
      await patch(`/desks/${desk.id}`, { status });
      desk = await get(`/desks/${desk.id}`);
    }, status === 'done' ? 'Marked done' : 'Open again');
  const remove = () =>
    run(async () => {
      await del(`/desks/${desk.id}`);
      look = false;
    }, 'Desk deleted');

  async function upload(files) {
    if (!files?.length || !desk) return;
    busy = true;
    error = '';
    try {
      for (const f of files) {
        if (f.size > 100e6) throw new Error(`${f.name} is too big (at most 100 MB)`);
        const r = await fetch(`/api/v1/desks/${desk.id}/files/${encodeURIComponent(f.name)}`, {
          method: 'POST',
          headers: { 'x-hydrai-request': '1' },
          body: f,
          credentials: 'same-origin',
        });
        if (!r.ok) {
          const b = await r.json().catch(() => null);
          throw new Error(b?.error ?? `Hydrai answered ${r.status}`);
        }
      }
      toast(files.length === 1 ? 'Added to the desk' : `${files.length} files added`);
      desk = await get(`/desks/${desk.id}`);
      await load();
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
      over = false;
    }
  }
</script>

<header class="pagehead">
  <h1>Desks</h1>
  <button class="btn primary" onclick={() => { adding = true; error = ''; }}><Icon name="plus" size={18} />New desk</button>
</header>
<p class="intro muted">
  Go on with your work in another app. Say <strong>“put this on my Hydrai desk”</strong> in one app and
  <strong>“continue my Hydrai desk”</strong> in the next. Pictures and videos from Gemini or Claude: drop them on the desk here.
</p>
{#if loadError}<p class="err">{loadError}</p>{/if}

{#if adding}
  <form class="card newdesk" onsubmit={(e) => { e.preventDefault(); create(); }}>
    <label class="field">
      <span>What is the work?</span>
      <input class="input" bind:value={newTitle} placeholder="Launch video" maxlength="80" />
    </label>
    {#if error && !look}<p class="err">{error}</p>{/if}
    <div class="actions">
      <button type="button" class="btn" onclick={() => (adding = false)}>Cancel</button>
      <button class="btn primary" disabled={busy || !newTitle.trim()}>Make desk</button>
    </div>
  </form>
{/if}

{#if all}
  {#if openDesks.length}
    <div class="list card">
      {#each openDesks as d (d.id)}
        <button class="row" onclick={() => show(d)}>
          <span class="dot ok"></span>
          <span class="grow">
            <span class="title wrap">{d.title}</span>
            <span class="sub">{d.last_by ? `${d.last_by}, ` : ''}{d.updated_at ? ago(d.updated_at) : 'new'}</span>
          </span>
          {#if d.files}<span class="pill">{d.files} {d.files === 1 ? 'file' : 'files'}</span>{/if}
          <Icon name="right" size={18} />
        </button>
      {/each}
    </div>
  {:else}
    <div class="card empty">
      <p>No open desks. In any connected app, say “put this on my Hydrai desk” and one appears here.</p>
      <p class="faint small">Apps and agents need “Can use desks” switched on: in <button class="link" onclick={() => go('/apps')}>Apps</button> or <button class="link" onclick={() => go('/keys')}>Keys</button>.</p>
    </div>
  {/if}

  {#if doneDesks.length}
    <h2 class="sect">Done</h2>
    <div class="list card">
      {#each doneDesks as d (d.id)}
        <button class="row" onclick={() => show(d)}>
          <span class="dot"></span>
          <span class="grow">
            <span class="title wrap">{d.title}</span>
            <span class="sub">{d.files_gone ? 'Files removed after 30 days' : 'Files kept 30 days after done'}</span>
          </span>
          <Icon name="right" size={18} />
        </button>
      {/each}
    </div>
  {/if}
  <p class="faint small">{mb(all.space.used)} of {gb(all.space.room)} used by desk files.</p>
{/if}

<Sheet bind:open={look} title={desk?.title ?? ''} wide>
  {#if desk}
    <div class="stack">
      {#if latest}
        <div class="now">
          <p><span class="lbl">Now</span>{latest.summary}</p>
          {#if latest.next}<p><span class="lbl">Next</span>{latest.next}</p>{/if}
          <p class="faint small">{latest.by}, {ago(latest.at)}</p>
        </div>
      {:else}
        <p class="muted">Nothing on this desk yet. Say “put this on my Hydrai desk «{desk.title}»” in an app, or drop a file below.</p>
      {/if}

      {#if !desk.files_gone}
        <label class="drop" class:over ondragover={(e) => { e.preventDefault(); over = true; }} ondragleave={() => (over = false)}
          ondrop={(e) => { e.preventDefault(); upload([...e.dataTransfer.files]); }}>
          <input type="file" multiple onchange={(e) => upload([...e.currentTarget.files])} disabled={busy} />
          <Icon name="plus" size={20} />
          <span>{busy ? 'Adding…' : 'Drop pictures or videos here, or tap to choose'}</span>
          <small class="faint">Up to 100 MB each</small>
        </label>
      {/if}

      {#if desk.file_list?.length}
        <div class="files">
          {#each desk.file_list as f (f.path)}
            <a class="file" href={f.path} target="_blank" rel="noopener">
              {#if isPic(f.name)}<img src={f.path} alt={f.name} loading="lazy" />
              {:else if isVideo(f.name)}<video src={f.path} muted preload="metadata"></video>
              {:else}<span class="ext">{f.name.split('.').pop()}</span>{/if}
              <span class="fname">{f.name}</span>
            </a>
          {/each}
        </div>
      {/if}

      {#if history.length > 1}
        <details>
          <summary>History ({history.length} steps)</summary>
          <ol class="hist">
            {#each history as e, i (i)}
              <li><span class="who">{e.by}</span> <span class="faint">{ago(e.at)}</span><br />{e.summary}</li>
            {/each}
          </ol>
        </details>
      {/if}

      {#if renaming}
        <form class="rename" onsubmit={(e) => { e.preventDefault(); rename(); }}>
          <input class="input" bind:value={title} maxlength="80" aria-label="New title" />
          <button class="btn primary" disabled={busy || !title.trim()}>Save</button>
        </form>
      {/if}
      {#if error}<p class="err">{error}</p>{/if}
      <div class="actions">
        {#if sure}
          <button class="btn danger" disabled={busy} onclick={remove}><Icon name="trash" size={16} />Yes, delete it and its files</button>
          <button class="btn" onclick={() => (sure = false)}>Keep it</button>
        {:else}
          <button class="btn danger" onclick={() => (sure = true)}><Icon name="trash" size={16} />Delete</button>
          <span class="spacer"></span>
          <button class="btn" onclick={() => { renaming = !renaming; title = desk.title; }}>Rename</button>
          {#if desk.status === 'open'}
            <button class="btn primary" disabled={busy} onclick={() => setStatus('done')}>Mark done</button>
          {:else}
            <button class="btn" disabled={busy} onclick={() => setStatus('open')}>Open again</button>
          {/if}
        {/if}
      </div>
    </div>
  {/if}
</Sheet>

<style>
  h2 {
    font: 650 17px var(--display);
    margin: 0;
  }
  .sect {
    margin: 26px 4px 10px;
  }
  .small {
    font-size: 13.5px;
    margin: 12px 4px;
  }
  .row .wrap {
    white-space: normal;
  }
  .newdesk {
    display: grid;
    gap: 12px;
    padding: 18px;
    margin-bottom: 18px;
  }
  .empty p {
    margin: 0;
  }
  .link {
    border: 0;
    background: none;
    padding: 0;
    font: inherit;
    color: var(--jade);
    text-decoration: underline;
  }
  .now {
    padding: 14px 16px;
    border-radius: var(--r-md);
    background: var(--surface);
    box-shadow: inset 3px 0 0 var(--jade);
  }
  .now p {
    margin: 0 0 8px;
    line-height: 1.5;
    overflow-wrap: anywhere;
    white-space: pre-line;
  }
  .now .small {
    margin: 0;
  }
  .lbl {
    display: inline-block;
    min-width: 48px;
    font-weight: 650;
    color: var(--muted);
  }
  .drop {
    display: grid;
    justify-items: center;
    gap: 4px;
    padding: 22px 14px;
    border: 1.5px dashed var(--line);
    border-radius: var(--r-md);
    text-align: center;
    cursor: pointer;
    color: var(--muted);
  }
  .drop.over,
  .drop:focus-within {
    border-color: var(--jade);
    color: var(--ink);
  }
  .drop input {
    position: absolute;
    width: 1px;
    height: 1px;
    opacity: 0;
  }
  .files {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(120px, 1fr));
    gap: 10px;
  }
  .file {
    display: grid;
    gap: 6px;
    color: inherit;
    text-decoration: none;
  }
  .file img,
  .file video,
  .ext {
    width: 100%;
    aspect-ratio: 1;
    object-fit: cover;
    border-radius: var(--r-md);
    background: var(--sunk);
  }
  .ext {
    display: grid;
    place-items: center;
    font: 600 14px var(--mono);
    text-transform: uppercase;
    color: var(--muted);
  }
  .fname {
    font-size: 12.5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  summary {
    cursor: pointer;
    font-weight: 600;
    padding: 6px 0;
  }
  .hist {
    margin: 6px 0 0;
    padding-left: 20px;
    display: grid;
    gap: 10px;
    line-height: 1.45;
    overflow-wrap: anywhere;
  }
  .who {
    font-weight: 600;
  }
  .rename {
    display: flex;
    gap: 10px;
  }
  .rename .input {
    flex: 1;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    align-items: center;
  }
  .spacer {
    flex: 1;
  }
</style>
