<script>
  import { data } from '../lib/data.svelte.js';
  import Sheet from '../components/Sheet.svelte';
  import ChannelForm from '../components/ChannelForm.svelte';
  import Icon from '../components/Icon.svelte';

  let open = $state(false);
  let editing = $state(null);
  const label = { telegram: 'Telegram', slack: 'Slack', discord: 'Discord', whatsapp: 'WhatsApp', webchat: 'Web chat', webhook: 'Your own app' };
</script>

<header class="pagehead">
  <h1>Channels</h1>
  <button class="btn primary" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />New channel</button>
</header>
<p class="intro muted">
  Let people talk to a model or an agent where they already are: Telegram, Slack, Discord, WhatsApp, a chat
  bubble on your website, or your own app.
</p>

{#if data.channel.length}
  <div class="list card">
    {#each data.channel as c (c.name)}
      <button class="row" onclick={() => { editing = c; open = true; }}>
        <span class="dot {c.enabled ? 'ok' : ''}"></span>
        <span class="grow">
          <span class="title">{c.name} <span class="pill">{label[c.spec.type] ?? c.spec.type}</span>{#if !c.enabled} <span class="pill">Off</span>{/if}</span>
          <span class="sub">Answered by {c.spec.helper ? 'the setup helper' : c.spec.agent ? `agent ${c.spec.agent}` : c.spec.model}{c.spec.memory === 0 ? ' · no memory' : ''}</span>
        </span>
        <Icon name="right" size={18} />
      </button>
    {/each}
  </div>
{:else}
  <div class="card empty">
    <p>No channels yet. A Telegram bot is the quickest start: make one with @BotFather and paste its token.</p>
    <button class="btn primary" onclick={() => { editing = null; open = true; }}><Icon name="plus" size={18} />New channel</button>
  </div>
{/if}

<Sheet bind:open title={editing ? editing.name : 'New channel'}>
  {#key editing}
    <ChannelForm channel={editing} taken={data.channel.map((c) => c.name)} onsaved={() => (open = false)} />
  {/key}
</Sheet>

<style>
  .title .pill {
    margin-left: 6px;
    vertical-align: 1px;
  }
</style>
