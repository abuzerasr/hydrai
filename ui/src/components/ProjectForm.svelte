<script>
  import { toast } from '../lib/state.svelte.js';
  import { put, del } from '../lib/api.js';
  import Chips from './Chips.svelte';
  import Toggle from './Toggle.svelte';
  import SecretField from './SecretField.svelte';
  import FormActions from './FormActions.svelte';

  let { project = null, taken = [], box = true, onsaved } = $props();
  const editing = !!project;
  const s = project?.spec ?? {};

  // Starting points; everything stays editable.
  const KITS = {
    node: { label: 'Node.js', image: 'node:24', prepare: 'npm ci', test: 'npm test' },
    python: { label: 'Python', image: 'python:3.14', prepare: 'pip install -r requirements.txt pytest', test: 'python -m pytest' },
    rust: { label: 'Rust', image: 'rust:1', prepare: 'cargo fetch && cargo build --tests', test: 'cargo test --offline' },
    go: { label: 'Go', image: 'golang:1', prepare: 'go mod download', test: 'go test ./...' },
    none: { label: 'No tests', image: '', prepare: '', test: '' },
  };
  const kitOf = () => {
    if (!s.test) return editing ? 'none' : 'node';
    return Object.keys(KITS).find((k) => KITS[k].image === s.image && KITS[k].test === s.test) ?? 'own';
  };

  let name = $state(project?.name ?? '');
  let named = $state(editing);
  let url = $state(s.url ?? '');
  let branch = $state(s.branch ?? 'main');
  let token = $state('');
  let user = $state(s.user ?? '');
  let kit = $state(kitOf());
  let image = $state(s.image ?? KITS.node.image);
  let prepare = $state(s.prepare ?? (editing ? '' : KITS.node.prepare));
  let test = $state(s.test ?? (editing ? '' : KITS.node.test));
  let memory = $state(s.memory_gb ?? 2);
  let minutes = $state(s.minutes ?? 20);
  let health = $state(s.health ?? '');
  let careful = $state(s.careful ?? '');
  let enabled = $state(project?.enabled ?? true);
  let saving = $state(false);
  let error = $state('');

  const options = [...Object.entries(KITS).map(([value, k]) => ({ value, label: k.label })), { value: 'own', label: 'Other' }];
  let last = kit;
  $effect(() => {
    if (kit === last) return;
    last = kit;
    if (KITS[kit]) ({ image, prepare, test } = KITS[kit]);
  });
  // A name from the address, until they type their own.
  $effect(() => {
    if (named) return;
    const end = url.trim().replace(/\/+$/, '').replace(/\.git$/, '').split('/').pop() ?? '';
    name = /^https?:\/\/[^/]+\/.+/.test(url.trim()) ? end.toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^[-_]+/, '').slice(0, 40) : '';
  });

  const nameOk = $derived(/^[a-z0-9][a-z0-9_-]{0,39}$/.test(name) && (editing || !taken.includes(name)));
  const urlOk = $derived(/^https?:\/\/[^\s@]+\/\S+$/.test(url.trim()));
  const testOk = $derived(kit === 'none' || (image.trim() && test.trim()));

  async function save() {
    saving = true;
    error = '';
    const spec = {
      url: url.trim(), branch: branch.trim() || 'main', user: user.trim(),
      image: image.trim(), prepare: prepare.trim(), test: test.trim(),
      memory_gb: Number(memory) || 2, minutes: Number(minutes) || 20,
      health: health.trim(), careful: careful.trim(),
    };
    try {
      const r = await put(`/resources/project/${name}`, { spec, secrets: token ? { token } : {}, enabled });
      if (r.setup) {
        error = `Saved, but Hydrai ${r.setup}.`;
        onsaved?.(false);
        return;
      }
      toast(`Saved ${name}`);
      onsaved?.(true);
    } catch (e) {
      error = e.message;
    } finally {
      saving = false;
    }
  }
  async function remove() {
    try {
      await del(`/resources/project/${project.name}`);
      toast(`Removed ${project.name}`);
      onsaved?.(true);
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="stack">
  {#if editing}
    <div class="onoff">
      <div><strong>Open for agents</strong><p class="muted small">Off: nothing is tested or put live.</p></div>
      <Toggle checked={enabled} label="Open for agents" onchange={(v) => (enabled = v)} />
    </div>
  {/if}
  <label class="field">
    <span>Git address</span>
    <input class="input mono" bind:value={url} placeholder="https://github.com/you/app" autocomplete="off" spellcheck="false" />
  </label>
  {#if !editing}
    <label class="field">
      <span>Name</span>
      <input class="input mono" bind:value={name} oninput={() => (named = true)} placeholder="app" autocomplete="off" spellcheck="false" />
      <small>What you and your agents call it.</small>
      {#if name && !nameOk}<small class="err">{taken.includes(name) ? 'That name is taken.' : 'Use small letters, digits, “-” or “_”.'}</small>{/if}
    </label>
  {/if}
  <SecretField label="Access token" saved={project?.secrets_set?.includes('token')} bind:value={token} placeholder="github_pat_…"
    hint="Needed to put changes live, and to read a private project. On GitHub: a fine-grained token for only this repository, with Contents set to read and write. Agents never see it." />

  <div class="field">
    <span>Tests</span>
    <Chips label="Tests" bind:value={kit} {options} />
    {#if kit === 'none'}
      <small>You will be asked to approve changes that nobody tested.</small>
    {:else if !box}
      <small class="err">The test box needs the Docker helper, which is off in this install. Changes will be marked “not tested”.</small>
    {:else}
      <small>Tests run in a throwaway container without internet and without your keys.</small>
    {/if}
  </div>
  {#if kit !== 'none'}
    <label class="field">
      <span>Docker image</span>
      <input class="input mono" bind:value={image} placeholder="node:24" autocomplete="off" spellcheck="false" />
    </label>
    <label class="field">
      <span>Prepare</span>
      <input class="input mono" bind:value={prepare} placeholder="npm ci" autocomplete="off" spellcheck="false" />
      <small>Downloads what the project needs. Runs with internet, on your own code, only when those needs change.</small>
    </label>
    <label class="field">
      <span>Test command</span>
      <input class="input mono" bind:value={test} placeholder="npm test" autocomplete="off" spellcheck="false" />
    </label>
  {/if}

  <label class="field">
    <span>Health address</span>
    <input class="input mono" bind:value={health} placeholder="https://app.example.com/" autocomplete="off" spellcheck="false" />
    <small>Optional, and worth it: Hydrai looks at it for ten minutes after a change and takes the change back if the project stops answering.</small>
  </label>

  <details>
    <summary>More settings</summary>
    <div class="stack more">
      <label class="field">
        <span>Branch</span>
        <input class="input mono" bind:value={branch} placeholder="main" autocomplete="off" spellcheck="false" />
      </label>
      <label class="field">
        <span>Git user name</span>
        <input class="input mono" bind:value={user} placeholder="x-access-token" autocomplete="off" spellcheck="false" />
        <small>Leave empty for GitHub and GitLab.</small>
      </label>
      {#if kit !== 'none'}
        <div class="two">
          <label class="field"><span>Memory for tests (GB)</span><input class="input" type="number" min="1" max="64" bind:value={memory} /></label>
          <label class="field"><span>Longest test (minutes)</span><input class="input" type="number" min="1" max="120" bind:value={minutes} /></label>
        </div>
      {/if}
      <label class="field">
        <span>Important files</span>
        <textarea class="input mono" rows="3" bind:value={careful} placeholder={'billing/\nsettings.py'} spellcheck="false"></textarea>
        <small>One part of a path per line. These can’t be approved from Telegram, only here. Sign-in, secrets, deployment, dependencies and tests are already included.</small>
      </label>
    </div>
  </details>
  <FormActions {editing} {saving} {error} valid={nameOk && urlOk && testOk} createLabel="Add project" onsave={save} onremove={remove} />
</div>

<style>
  .onoff {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 16px;
    background: var(--surface);
    border-radius: var(--r-md);
  }
  .small {
    font-size: 13px;
  }
  summary {
    cursor: pointer;
    font-weight: 600;
    padding: 6px 0;
  }
  .more {
    padding-top: 10px;
  }
  .two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 12px;
  }
  textarea.input {
    resize: vertical;
    line-height: 1.5;
  }
</style>
