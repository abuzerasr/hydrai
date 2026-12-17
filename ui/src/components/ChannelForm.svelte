<script>
  import { toast } from '../lib/state.svelte.js';
  import { data } from '../lib/data.svelte.js';
  import { saveResource, removeResource, validName } from '../lib/resources.js';
  import Chips from './Chips.svelte';
  import Toggle from './Toggle.svelte';
  import ModelPick from './ModelPick.svelte';
  import SecretField from './SecretField.svelte';
  import FormActions from './FormActions.svelte';
  import ChannelSetup from './ChannelSetup.svelte';

  let { channel = null, taken = [], onsaved } = $props();
  let current = $state(channel);
  const editing = $derived(!!current);
  const s = channel?.spec ?? {};
  const has = (k) => current?.secrets_set?.includes(k);

  let name = $state(channel?.name ?? '');
  let enabled = $state(channel?.enabled ?? true);
  let type = $state(s.type ?? 'telegram');
  let answers = $state(s.helper ? 'helper' : s.agent ? 'agent' : 'model');
  let model = $state(s.model ?? '');
  let agent = $state(s.agent ?? data.agent[0]?.name ?? '');
  let instructions = $state(s.instructions ?? '');
  let memory = $state([0, 10, 20, 50].includes(s.memory ?? 20) ? String(s.memory ?? 20) : 'custom');
  let memoryCustom = $state(s.memory ?? 30);
  let users = $state((s.allowed_users ?? []).join(', '));
  let mine = $state(s.mine === true);
  const hasSubs = $derived(data.providers.some((p) => p.personal));
  const chatApp = $derived(['telegram', 'slack', 'discord', 'whatsapp'].includes(type));
  let mode = $state(s.mode ?? 'polling');
  let publicUrl = $state(s.public_url ?? '');
  let appId = $state(s.application_id ?? '');
  let publicKey = $state(s.public_key ?? '');
  let phoneId = $state(s.phone_number_id ?? '');
  let title = $state(s.title ?? '');
  let greeting = $state(s.greeting ?? '');
  let origins = $state((s.allowed_origins ?? []).join('\n'));
  let secrets = $state({ bot_token: '', signing_secret: '', access_token: '', app_secret: '' });
  let saving = $state(false);
  let error = $state('');
  let note = $state('');

  const types = [
    { value: 'telegram', label: 'Telegram' },
    { value: 'slack', label: 'Slack' },
    { value: 'discord', label: 'Discord' },
    { value: 'whatsapp', label: 'WhatsApp' },
    { value: 'webchat', label: 'Web chat' },
    { value: 'webhook', label: 'Your own app' },
  ];
  const about = {
    telegram: 'A Telegram bot. Make one with @BotFather and paste its token.',
    slack: 'A Slack app that answers when mentioned and in direct messages.',
    discord: 'A Discord bot with an /ask command.',
    whatsapp: 'A WhatsApp Business number, through Meta’s Cloud API.',
    webchat: 'A chat bubble for any website, plus a page you can link to.',
    webhook: 'Your app posts a message and gets the reply back. Good for n8n, Zapier or your own code.',
  };

  const nameOk = $derived(validName(name) && (editing || !taken.includes(name)));
  const valid = $derived(
    nameOk &&
      (answers === 'model' ? !!model.trim() : answers === 'helper' ? type === 'telegram' && userList().length > 0 : !!agent) &&
      (type !== 'discord' || (appId.trim() && /^[0-9a-fA-F]{64}$/.test(publicKey.trim()))) &&
      (type !== 'whatsapp' || phoneId.trim()) &&
      (!mine || (chatApp && userList().length > 0)) &&
      (memory !== 'custom' || (memoryCustom >= 0 && memoryCustom <= 200))
  );

  function userList() {
    return users.split(/[,\s]+/).map((u) => u.trim()).filter(Boolean);
  }

  function spec() {
    const out = { type, memory: memory === 'custom' ? Number(memoryCustom) : Number(memory) };
    if (answers === 'model') {
      out.model = model.trim();
      if (instructions.trim()) out.instructions = instructions.trim();
    } else if (answers === 'helper') out.helper = true;
    else out.agent = agent;
    const list = userList();
    if (list.length) out.allowed_users = list;
    if (mine && chatApp && answers !== 'helper') out.mine = true;
    if (publicUrl.trim()) out.public_url = publicUrl.trim();
    if (type === 'telegram') out.mode = mode;
    if (type === 'discord') Object.assign(out, { application_id: appId.trim(), public_key: publicKey.trim() });
    if (type === 'whatsapp') out.phone_number_id = phoneId.trim();
    if (type === 'webchat') {
      if (title.trim()) out.title = title.trim();
      if (greeting.trim()) out.greeting = greeting.trim();
      out.allowed_origins = origins.split(/\s+/).map((o) => o.trim().replace(/\/$/, '')).filter(Boolean);
    }
    if (greeting.trim() && type !== 'webchat') out.greeting = greeting.trim();
    return out;
  }

  async function save() {
    saving = true;
    error = '';
    note = '';
    try {
      const r = await saveResource('channel', name, spec(), secrets, enabled);
      current = r;
      secrets = { bot_token: '', signing_secret: '', access_token: '', app_secret: '' };
      note = r.setup ?? '';
      toast(`Saved ${name}`);
    } catch (e) {
      error = e.message;
    } finally {
      saving = false;
    }
  }
  async function remove() {
    try {
      await removeResource('channel', current.name);
      toast(`Removed ${current.name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="stack">
  {#if editing}
    {#key current}
      <ChannelSetup name={current.name} />
    {/key}
    {#if note}<p class="problem">{note}</p>{/if}
    <div class="onoff">
      <div><strong>Channel is on</strong><p class="muted small">Off: messages get no answer.</p></div>
      <Toggle checked={enabled} label="Channel is on" onchange={(v) => (enabled = v)} />
    </div>
  {:else}
    <div class="field">
      <span>Where people talk</span>
      <Chips label="Where" bind:value={type} options={types} />
      <small>{about[type]}</small>
    </div>
    <label class="field">
      <span>Name</span>
      <input class="input mono" bind:value={name} placeholder="support" autocomplete="off" spellcheck="false" />
      <small>Part of its address: <code>/hooks/{name || 'name'}</code></small>
      {#if name && !nameOk}<small class="err">{taken.includes(name) ? 'That name is taken.' : 'Use letters, digits, “.”, “-” or “_”.'}</small>{/if}
    </label>
  {/if}

  <div class="field">
    <span>Who answers</span>
    <Chips label="Who answers" bind:value={answers} options={[
      { value: 'model', label: 'A model' }, { value: 'agent', label: 'An agent' },
      ...(type === 'telegram' ? [{ value: 'helper', label: 'The setup helper' }] : []),
    ]} />
    {#if answers === 'helper'}
      <small>Set up Hydrai by chatting with your bot, with “Do it” buttons. It can change settings, so only the people
        you name below can use it.</small>
      {#if !userList().length}<small class="err">Name yourself in “Who may use it” below (your @username).</small>{/if}
    {:else if answers === 'model'}
      <ModelPick bind:value={model} label="Model" />
    {:else if data.agent.length}
      <Chips label="Agent" bind:value={agent} options={data.agent.map((a) => ({ value: a.name, label: a.name }))} />
    {:else}
      <small>Make an agent on the Agents page first.</small>
    {/if}
  </div>

  {#if answers === 'model'}
    <label class="field">
      <span>Instructions</span>
      <textarea class="input" rows="3" bind:value={instructions} placeholder="Who it is, how it talks, what it should not do."></textarea>
    </label>
  {/if}

  {#if type === 'telegram'}
    <SecretField label="Bot token" saved={has('bot_token')} bind:value={secrets.bot_token} placeholder="123456:ABC…" hint="From @BotFather. Use a bot no other program reads." />
    <div class="field">
      <span>How Hydrai gets messages</span>
      <Chips label="Mode" bind:value={mode} options={[{ value: 'polling', label: 'Hydrai asks Telegram' }, { value: 'webhook', label: 'Telegram calls Hydrai' }]} />
      <small>{mode === 'polling' ? 'Works anywhere, even without a public address.' : 'Needs Hydrai’s public https address below.'}</small>
    </div>
  {:else if type === 'slack'}
    <SecretField label="Bot token" saved={has('bot_token')} bind:value={secrets.bot_token} placeholder="xoxb-…" hint="OAuth & Permissions → Bot User OAuth Token." />
    <SecretField label="Signing secret" saved={has('signing_secret')} bind:value={secrets.signing_secret} hint="Basic Information → App Credentials." />
  {:else if type === 'discord'}
    <label class="field"><span>Application ID</span><input class="input mono" bind:value={appId} placeholder="1234567890" /></label>
    <label class="field"><span>Public key</span><input class="input mono" bind:value={publicKey} placeholder="64 hex characters" spellcheck="false" />
      <small>General Information in the Discord developer portal.</small></label>
    <SecretField label="Bot token" saved={has('bot_token')} bind:value={secrets.bot_token} hint="Bot → Token. Used to register /ask." />
  {:else if type === 'whatsapp'}
    <label class="field"><span>Phone number ID</span><input class="input mono" bind:value={phoneId} placeholder="1234567890" />
      <small>WhatsApp → API Setup in Meta’s developer portal.</small></label>
    <SecretField label="Access token" saved={has('access_token')} bind:value={secrets.access_token} hint="A permanent system-user token is best." />
    <SecretField label="App secret" saved={has('app_secret')} bind:value={secrets.app_secret} hint="App settings → Basic. Hydrai checks every message with it." />
  {:else if type === 'webchat'}
    <label class="field"><span>Title</span><input class="input" bind:value={title} placeholder="Ask us anything" /></label>
    <label class="field">
      <span>Websites that may show it</span>
      <textarea class="input mono" rows="2" bind:value={origins} placeholder="https://www.example.com"></textarea>
      <small>One address per line. Its own page always works.</small>
    </label>
  {/if}

  {#if type !== 'webhook'}
    <label class="field">
      <span>First message</span>
      <input class="input" bind:value={greeting} placeholder="Hi! How can I help?" />
    </label>
  {/if}

  <div class="field">
    <span>Remembers</span>
    <Chips label="Remembers" bind:value={memory} options={[
      { value: '0', label: 'Nothing' }, { value: '10', label: '10 messages' }, { value: '20', label: '20' }, { value: '50', label: '50' }, { value: 'custom', label: 'Custom' }]} />
    {#if memory === 'custom'}<input class="input" type="number" min="0" max="200" bind:value={memoryCustom} />{/if}
    <small>Per chat. People can send /reset to start over.</small>
  </div>

  {#if ['telegram', 'slack', 'discord', 'whatsapp'].includes(type)}
    <label class="field">
      <span>Only these people</span>
      <input class="input mono" bind:value={users} placeholder="Empty: everyone. Or @name, user id, phone number" />
    </label>
    {#if answers !== 'helper' && (hasSubs || mine)}
      <div class="onoff">
        <div>
          <strong>Just for me</strong>
          <p class="muted small">
            Lets it use your subscriptions (ChatGPT, Claude, Gemini). Put your own name above: subscriptions are
            only for you, never for other people.
          </p>
          {#if mine && userList().length === 0}<p class="small err">Add your own user name or id above.</p>{/if}
        </div>
        <Toggle checked={mine} label="Just for me" onchange={(v) => (mine = v)} />
      </div>
    {/if}
  {/if}

  {#if type !== 'webchat' && type !== 'webhook' || publicUrl}
    <label class="field">
      <span>Hydrai’s public address</span>
      <input class="input mono" bind:value={publicUrl} placeholder="https://hydrai.example.com" />
      <small>Only if HYDRAI_PUBLIC_URL isn’t set. Platforms send messages here.</small>
    </label>
  {/if}

  <FormActions {editing} {saving} {valid} {error} createLabel="Create channel" onsave={save} onremove={remove} />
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
  .problem {
    margin: 0;
    padding: 10px 12px;
    border-radius: var(--r-sm);
    background: var(--amber-soft);
    font-size: 14px;
  }
  textarea.input {
    resize: vertical;
    font: inherit;
    line-height: 1.45;
  }
  textarea.mono {
    font-family: var(--mono);
    font-size: 13.5px;
  }
</style>
