<script>
  import { toast } from '../lib/state.svelte.js';
  import { saveResource, removeResource, validName } from '../lib/resources.js';
  import Toggle from './Toggle.svelte';
  import SecretField from './SecretField.svelte';
  import FormActions from './FormActions.svelte';

  let { server = null, taken = [], onsaved } = $props();
  const editing = !!server;
  let name = $state(server?.name ?? '');
  let url = $state(server?.spec?.url ?? '');
  let token = $state('');
  let enabled = $state(server?.enabled ?? true);
  let saving = $state(false);
  let error = $state('');

  const nameOk = $derived(validName(name) && !name.includes('__') && (editing || !taken.includes(name)));
  const urlOk = $derived(/^https?:\/\/\S+$/.test(url.trim()));

  async function save() {
    saving = true;
    error = '';
    try {
      await saveResource('mcp', name, { url: url.trim() }, { token }, enabled);
      toast(`Saved ${name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    } finally {
      saving = false;
    }
  }
  async function remove() {
    try {
      await removeResource('mcp', server.name);
      toast(`Removed ${server.name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="stack">
  {#if editing}
    <div class="onoff">
      <div><strong>Tools available</strong><p class="muted small">Off: its tools disappear from every app and agent.</p></div>
      <Toggle checked={enabled} label="Tools available" onchange={(v) => (enabled = v)} />
    </div>
  {:else}
    <label class="field">
      <span>Name</span>
      <input class="input mono" bind:value={name} placeholder="github" autocomplete="off" spellcheck="false" />
      <small>Its tools are called <code>{name || 'name'}__tool</code>.</small>
      {#if name && !nameOk}<small class="err">{taken.includes(name) ? 'That name is taken.' : 'Use letters, digits, “.”, “-” or a single “_”.'}</small>{/if}
    </label>
  {/if}
  <label class="field">
    <span>Address</span>
    <input class="input mono" bind:value={url} placeholder="https://mcp.example.com/mcp" autocomplete="off" spellcheck="false" />
    <small>A Streamable HTTP MCP server. For a server that only runs on a computer (stdio), put a small bridge such as supergateway in front of it.</small>
  </label>
  <SecretField label="Access token" saved={server?.secrets_set?.includes('token')} bind:value={token}
    placeholder="Optional" hint="Sent as a Bearer token. Leave empty if the server needs none." />
  <FormActions {editing} {saving} {error} valid={nameOk && urlOk} createLabel="Add server" onsave={save} onremove={remove} />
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
</style>
