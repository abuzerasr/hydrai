<script>
  import { get, put, post } from '../lib/api.js';
  import { num, compact, ago } from '../lib/format.js';
  import Sheet from '../components/Sheet.svelte';
  import Icon from '../components/Icon.svelte';
  import ModelName from '../components/ModelName.svelte';
  import { label } from '../lib/data.svelte.js';

  let money = $state(null);
  let lim = $state(null);
  let budgets = $state([]);
  let provs = $state([]);
  let settings = $state(null);
  let error = $state('');
  let checking = $state(false);
  let tab = $state('key');
  let days = $state(30);

  async function load() {
    try {
      [money, lim, budgets, provs, settings] = await Promise.all([
        get(`/money?days=${days}`),
        get('/limits'),
        get('/money/budgets'),
        get('/money/providers'),
        get('/money/settings'),
      ]);
      error = '';
    } catch (e) {
      error = e.message;
    }
  }
  load();

  async function checkNow() {
    checking = true;
    lim = await get('/limits?fresh=true').catch((e) => ((error = e.message), lim));
    checking = false;
  }

  const usd = (v) => (v >= 100 ? `$${Math.round(v)}` : v >= 1 ? `$${v.toFixed(2)}` : v > 0 ? `$${v.toFixed(3)}` : '$0');
  const PLAN = { claude: 'Claude', codex: 'ChatGPT · Codex', gemini: 'Gemini' };
  const BILL = { paid: 'Paid API', plan: 'Subscription', free: 'Free' };
  function resets(iso) {
    if (!iso) return '';
    const s = Math.max(0, (new Date(iso) - Date.now()) / 1000);
    if (s >= 86400) return `resets in ${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
    return `resets in ${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  }
  const level = (p) => (p >= 90 ? 'hot' : p >= 70 ? 'warm' : '');

  const plans = $derived(Object.entries(lim?.plans ?? {}));
  const chart = $derived.by(() => {
    if (!money) return [];
    const got = Object.fromEntries(money.by_day.map((d) => [d.day, d]));
    const out = [];
    for (let i = money.days - 1; i >= 0; i--) {
      const day = new Date(Date.now() - i * 86400000).toISOString().slice(0, 10);
      out.push(got[day] ?? { day, paid_usd: 0, plan_usd: 0, requests: 0 });
    }
    return out;
  });
  const chartMax = $derived(Math.max(0.01, ...chart.map((d) => d.paid_usd + d.plan_usd)));
  const rows = $derived(tab === 'key' ? money?.by_key : tab === 'provider' ? money?.by_provider : money?.by_model);
  const provByName = $derived(Object.fromEntries(provs.map((p) => [p.name, p])));

  // ── Provider billing ──
  async function setBilling(p, billing) {
    try {
      await put(`/providers/${p.id}/money`, { billing: billing || null, prices: p.prices ?? {} });
      await load();
    } catch (e) {
      error = e.message;
    }
  }

  // ── Prices ──
  let priceOpen = $state(false);
  let priceFor = $state(null);
  let priceRows = $state([]);
  function editPrices(provName, model) {
    const p = provByName[provName];
    if (!p) return;
    priceFor = p;
    const set = p.prices ?? {};
    const names = new Set([...Object.keys(set), ...(model ? [model] : [])]);
    priceRows = [...names].map((m) => ({ model: m, input: set[m]?.input ?? '', output: set[m]?.output ?? '', cached: set[m]?.cached ?? '' }));
    if (!priceRows.length) priceRows = [{ model: '*', input: '', output: '', cached: '' }];
    priceOpen = true;
  }
  async function savePrices() {
    const prices = {};
    for (const r of priceRows) {
      if (!r.model.trim() || r.input === '') continue;
      prices[r.model.trim()] = { input: +r.input, ...(r.output !== '' && { output: +r.output }), ...(r.cached !== '' && { cached: +r.cached }) };
    }
    try {
      await put(`/providers/${priceFor.id}/money`, { billing: priceFor.billing_set, prices });
      priceOpen = false;
      await load();
    } catch (e) {
      error = e.message;
    }
  }

  // ── Budgets ──
  let budOpen = $state(false);
  let budKey = $state(null);
  let budRows = $state([]);
  let budErr = $state('');
  const scopes = $derived([
    { v: 'all', t: 'Everything that costs' },
    { v: 'paid', t: 'Paid APIs only' },
    { v: 'plan', t: 'All subscriptions' },
    ...['claude', 'codex', 'gemini'].map((f) => ({ v: `plan:${f}`, t: `${PLAN[f]} subscription` })),
    ...provs.filter((p) => p.billing === 'paid').map((p) => ({ v: `provider:${p.name}`, t: p.name })),
  ]);
  function editBudgets(k) {
    budKey = k;
    budErr = '';
    budRows = k.budgets.map((b) => ({ scope: b.scope, period: b.period, usd: b.usd ?? '', pct: b.pct ?? '', on_limit: b.on_limit }));
    if (!budRows.length) addBudget();
    budOpen = true;
  }
  function addBudget() {
    budRows.push({ scope: 'plan:claude', period: 'day', usd: '', pct: '', on_limit: 'free' });
  }
  async function saveBudgets() {
    const list = budRows
      .filter((b) => b.usd !== '' || b.pct !== '')
      .map((b) => ({
        scope: b.scope,
        period: b.period,
        on_limit: b.on_limit,
        ...(b.usd !== '' && { usd: +b.usd }),
        ...(b.pct !== '' && b.scope.startsWith('plan:') && { pct: +b.pct }),
      }));
    try {
      await put(`/keys/${budKey.key_id}/budgets`, list);
      budOpen = false;
      await load();
    } catch (e) {
      budErr = e.message;
    }
  }
  function budgetText(b) {
    const lim = [b.usd != null && `${usd(b.usd)}`, b.pct != null && `${b.pct}% of the week`].filter(Boolean).join(' or ');
    const per = { day: 'a day', week: 'a week', month: 'a month' }[b.period];
    return `${scopes.find((s) => s.v === b.scope)?.t ?? b.scope}: ${lim} ${per}`;
  }

  // ── Alerts ──
  let tgToken = $state('');
  let tgChat = $state('');
  let note = $state('');
  async function saveSettings(body) {
    try {
      await put('/money/settings', body);
      settings = await get('/money/settings');
      note = 'Saved';
      setTimeout(() => (note = ''), 2000);
    } catch (e) {
      error = e.message;
    }
  }
  async function connectTg() {
    await saveSettings({ telegram: { bot_token: tgToken || null, chat_id: tgChat || null } });
    tgToken = '';
  }
  async function testTg() {
    try {
      await post('/money/alerts/test');
      note = 'Sent. Check Telegram.';
    } catch (e) {
      error = e.message;
    }
  }
  const freeChoices = $derived(provs.filter((p) => p.billing === 'free').flatMap((p) => p.models.map((m) => `${p.name}/${m}`)));
</script>

<header class="pagehead">
  <h1>Money & limits</h1>
  <button class="btn small" onclick={checkNow} disabled={checking}><Icon name="pulse" size={16} /> {checking ? 'Checking…' : 'Check now'}</button>
</header>
<p class="intro muted">What your subscriptions have left, what the APIs cost, and how much each app may use.</p>

{#if error}<p class="err">{error}</p>{/if}

<!-- Plans -->
<section class="plans">
  {#each plans as [name, p] (name)}
    <div class="card plan">
      <div class="planhead">
        <h2>{PLAN[name] ?? name}</h2>
        {#if p.plan}<span class="pill">{p.plan}</span>{/if}
      </div>
      {#if p.signed_in === false}
        <p class="muted">Not signed in. Sign in under Providers.</p>
      {:else if p.week_pct == null && p.five_hour_pct == null}
        <p class="muted">Couldn’t read the limits right now.</p>
      {:else}
        {#each [['Next 5 hours', p.five_hour_pct, p.five_hour_resets], ['This week', p.week_pct, p.week_resets]] as [label, pct, at] (label)}
          {#if pct != null}
            <div class="meter {level(pct)}">
              <div class="mtop"><span>{label}</span><b>{Math.round(pct)}%</b></div>
              <div class="track"><div class="fill" style="width:{Math.min(100, pct)}%"></div></div>
              <div class="faint small">{100 - Math.round(pct)}% left · {resets(at)}</div>
            </div>
          {/if}
        {/each}
        {#if p.limit_reached}<p class="err small">Limit reached</p>{/if}
      {/if}
      {#if money?.by_plan?.[name]}
        <p class="worth small muted">Worth <b>{usd(money.by_plan[name].plan_usd)}</b> at API prices in {money.days} days</p>
      {/if}
    </div>
  {/each}
  {#each lim?.balances ?? [] as b (b.provider)}
    <div class="card plan">
      <div class="planhead"><h2>{b.provider}</h2><span class="pill">{BILL[b.billing]}</span></div>
      {#if b.usd != null}
        <div class="big">{usd(b.usd)}</div>
        <div class="faint small">left{b.diem != null ? ` · ${num(b.diem)} DIEM` : ''}</div>
      {:else if b.chats_left != null || b.pictures_left != null}
        <div class="big">{b.chats_left ?? '—'}</div>
        <div class="faint small">chats left today{b.pictures_left != null ? ` · ${b.pictures_left} pictures` : ''}</div>
      {/if}
    </div>
  {/each}
  {#if lim && !plans.length && !(lim.balances ?? []).length}
    <div class="card plan"><p class="muted">No subscriptions or balances to show yet.</p></div>
  {/if}
</section>
{#if lim?.fetched_at}<p class="faint small stamp">Checked {ago(lim.fetched_at)}</p>{/if}

<!-- Spend -->
{#if money}
  <section class="card spend">
    <div class="totals">
      {#each [['Today', money.today], ['7 days', money.week], ['This month', money.month]] as [label, s] (label)}
        <div class="total">
          <span class="muted small">{label}</span>
          <span class="big">{usd(s.paid_usd)}</span>
          <span class="faint small">paid · {usd(s.plan_usd)} on subscriptions · {num(s.requests)} requests</span>
        </div>
      {/each}
    </div>
    <div class="chart" role="img" aria-label="Spend per day">
      {#each chart as d (d.day)}
        {@const all = d.paid_usd + d.plan_usd}
        <div class="col" title="{d.day}: {usd(d.paid_usd)} paid, {usd(d.plan_usd)} subscriptions, {num(d.requests)} requests">
          <div class="stack" style="height:{(all / chartMax) * 100}%">
            <div class="seg plan" style="flex:{d.plan_usd}"></div>
            <div class="seg paid" style="flex:{d.paid_usd}"></div>
          </div>
        </div>
      {/each}
    </div>
    <div class="legend small muted">
      <span><i class="sw sw-paid"></i>Paid API</span>
      <span><i class="sw sw-plan"></i>Subscriptions (what it would cost on the API)</span>
      <select bind:value={days} onchange={load} aria-label="Days shown">
        <option value={7}>7 days</option><option value={30}>30 days</option><option value={90}>90 days</option>
      </select>
    </div>
  </section>

  <nav class="tabs" aria-label="Break down by">
    {#each [['key', 'By app'], ['provider', 'By provider'], ['model', 'By model']] as [v, t] (v)}
      <button class:on={tab === v} onclick={() => (tab = v)}>{t}</button>
    {/each}
  </nav>
  <div class="card list">
    {#each rows ?? [] as r (tab + (r.name ?? '') + (r.provider ?? '') + (r.model ?? ''))}
      <div class="row">
        <span class="grow">
          <span class="title">{#if tab === 'model'}<ModelName spec="{r.provider}/{r.model}" />{:else}{tab === 'key' ? r.name : r.provider}{/if}</span>
          <span class="sub">
            {#if tab === 'model'}{r.provider} · {/if}
            {num(r.requests)} requests · {compact(r.input)} in{r.cached ? ` (${compact(r.cached)} cached)` : ''} · {compact(r.output)} out
          </span>
        </span>
        <span class="right">
          {#if tab === 'provider' && provByName[r.provider]}
            <select value={provByName[r.provider].billing_set ?? ''} onchange={(e) => setBilling(provByName[r.provider], e.currentTarget.value)} aria-label="How {r.provider} is paid for">
              <option value="">{BILL[provByName[r.provider].billing]} (auto)</option>
              <option value="paid">Paid API</option><option value="plan">Subscription</option><option value="free">Free</option>
            </select>
          {/if}
          {#if tab === 'model' && r.billing !== 'free' && !r.price}
            <button class="btn small" onclick={() => editPrices(r.provider, r.model)}>Set price</button>
          {:else}
            <span class="amount">
              {#if r.paid_usd}<b>{usd(r.paid_usd)}</b>{/if}
              {#if r.plan_usd}<span class="planamt">{usd(r.plan_usd)}</span>{/if}
              {#if !r.paid_usd && !r.plan_usd}<span class="faint">free</span>{/if}
            </span>
          {/if}
          {#if tab === 'provider' && provByName[r.provider]}
            <button class="iconbtn" title="Prices" aria-label="Prices for {r.provider}" onclick={() => editPrices(r.provider)}><Icon name="more" size={18} /></button>
          {/if}
        </span>
      </div>
    {:else}
      <div class="empty"><p class="muted">Nothing used in this period.</p></div>
    {/each}
  </div>
  {#if money.unpriced.length}
    <p class="faint small">No price known for {money.unpriced.join(', ')}: counted as $0 until you set one.</p>
  {/if}
{/if}

<!-- Budgets -->
<h2 class="section">Limits per app</h2>
<p class="muted small">Give a key a budget in dollars, or a share of a subscription’s week. At the limit Hydrai stops it, or switches it to a free model.</p>
<div class="card list">
  {#each budgets as k (k.key_id)}
    <div class="row">
      <span class="grow">
        <span class="title">{k.name}</span>
        {#if k.budgets.length}
          {#each k.budgets as b, i (i)}
            {@const f = Math.min(1, b.fraction)}
            <span class="bud {b.reached ? 'hot' : f >= 0.8 ? 'warm' : ''}">
              <span class="sub">{budgetText(b)} · {b.reached ? (b.on_limit === 'free' ? 'on the free model now' : 'stopped') : `${Math.round(f * 100)}% used`}</span>
              <span class="track thin"><span class="fill" style="width:{f * 100}%"></span></span>
            </span>
          {/each}
        {:else}
          <span class="sub">No limit</span>
        {/if}
      </span>
      <span class="right"><button class="btn small" onclick={() => editBudgets(k)}>{k.budgets.length ? 'Change' : 'Add limit'}</button></span>
    </div>
  {/each}
</div>

<!-- Alerts -->
<h2 class="section">Alerts</h2>
{#if settings}
  <div class="card pad alerts">
    <div class="field">
      <span class="label">Telegram</span>
      {#if settings.telegram.connected}
        <span class="okline"><Icon name="check" size={16} /> Connected</span>
        <div class="btnrow">
          <button class="btn small" onclick={testTg}>Send a test</button>
          <button class="btn small ghost" onclick={() => saveSettings({ telegram: { remove: true } })}>Disconnect</button>
        </div>
      {:else}
        <p class="muted small">Paste a bot token from @BotFather and your chat id (send /start to @userinfobot to see it).</p>
        <div class="btnrow">
          <input type="password" placeholder="Bot token" bind:value={tgToken} autocomplete="off" />
          <input placeholder="Chat id" bind:value={tgChat} inputmode="numeric" />
          <button class="btn small primary" onclick={connectTg} disabled={!tgToken || !tgChat}>Connect</button>
        </div>
      {/if}
    </div>
    <div class="field">
      <span class="label">Tell me when</span>
      <label class="inline">a subscription passes <input type="number" min="1" max="100" value={settings.alerts.plan_pct} onchange={(e) => saveSettings({ alerts: { plan_pct: +e.currentTarget.value } })} />%</label>
      <label class="inline">an API balance drops below $<input type="number" min="0" value={settings.alerts.balance_usd} onchange={(e) => saveSettings({ alerts: { balance_usd: +e.currentTarget.value } })} /></label>
      <label class="inline">an app uses <input type="number" min="1" max="100" value={settings.alerts.budget_pct} onchange={(e) => saveSettings({ alerts: { budget_pct: +e.currentTarget.value } })} />% of its limit</label>
      <label class="inline"><input type="checkbox" checked={settings.alerts.enabled} onchange={(e) => saveSettings({ alerts: { enabled: e.currentTarget.checked } })} /> Alerts on</label>
    </div>
    <div class="field">
      <span class="label">Free model for apps over their limit</span>
      <select value={settings.free_model ?? ''} onchange={(e) => saveSettings({ free_model: e.currentTarget.value })}>
        <option value="">Automatic{settings.free_model_now ? `: ${label(settings.free_model_now) ?? settings.free_model_now}` : ''}</option>
        {#each freeChoices as m (m)}<option value={m}>{label(m) ? `${label(m)} (${m})` : m}</option>{/each}
      </select>
    </div>
    {#if note}<p class="okline small">{note}</p>{/if}
    {#if settings.recent_alerts.length}
      <div class="field">
        <span class="label">Recent alerts</span>
        {#each settings.recent_alerts as a (a.ts + a.text)}<p class="small"><span class="faint">{ago(a.ts)}</span> {a.text}</p>{/each}
      </div>
    {/if}
  </div>
{/if}

<Sheet bind:open={budOpen} title="Limits for {budKey?.name ?? ''}">
  {#each budRows as b, i (i)}
    <div class="budrow card pad">
      <label class="label">For <select bind:value={b.scope}>{#each scopes as s (s.v)}<option value={s.v}>{s.t}</option>{/each}</select></label>
      <div class="btnrow">
        <label class="inline">$ <input type="number" min="0" step="0.5" placeholder="2" bind:value={b.usd} /></label>
        {#if b.scope.startsWith('plan:')}
          <label class="inline">or <input type="number" min="0" max="100" step="0.5" placeholder="2" bind:value={b.pct} />% of the plan’s week</label>
        {/if}
        <select bind:value={b.period} aria-label="Per"><option value="day">a day</option><option value="week">a week</option><option value="month">a month</option></select>
      </div>
      <div class="btnrow">
        <span class="small muted">At the limit</span>
        <select bind:value={b.on_limit}><option value="free">switch to the free model</option><option value="stop">stop</option></select>
        <button class="iconbtn" aria-label="Remove this limit" onclick={() => budRows.splice(i, 1)}><Icon name="trash" size={16} /></button>
      </div>
    </div>
  {/each}
  <button class="btn small" onclick={addBudget}><Icon name="plus" size={16} /> Another limit</button>
  {#if budErr}<p class="err">{budErr}</p>{/if}
  {#snippet footer()}
    <button class="btn primary block" onclick={saveBudgets}>Save limits</button>
  {/snippet}
</Sheet>

<Sheet bind:open={priceOpen} title="Prices for {priceFor?.name ?? ''}">
  <p class="muted small">Dollars per million tokens. Use * for every model of this provider.</p>
  {#each priceRows as r, i (i)}
    <div class="btnrow price">
      <input class="mono" placeholder="model" bind:value={r.model} />
      <input type="number" min="0" step="0.01" placeholder="in" bind:value={r.input} aria-label="Input" />
      <input type="number" min="0" step="0.01" placeholder="out" bind:value={r.output} aria-label="Output" />
      <input type="number" min="0" step="0.01" placeholder="cached" bind:value={r.cached} aria-label="Cached" />
      <button class="iconbtn" aria-label="Remove" onclick={() => priceRows.splice(i, 1)}><Icon name="trash" size={16} /></button>
    </div>
  {/each}
  <button class="btn small" onclick={() => priceRows.push({ model: '', input: '', output: '', cached: '' })}><Icon name="plus" size={16} /> Another model</button>
  {#snippet footer()}
    <button class="btn primary block" onclick={savePrices}>Save prices</button>
  {/snippet}
</Sheet>

<style>
  select,
  input:not([type='checkbox']) {
    font: inherit;
    font-size: 14px;
    min-height: 36px;
    padding: 6px 10px;
    border-radius: var(--r-sm);
    border: 1px solid var(--line);
    background: var(--sunk);
    color: var(--ink);
  }
  select:focus,
  input:focus {
    border-color: var(--jade);
    outline: none;
  }
  .stack:not([style*='height:0%']) {
    min-height: 2px;
  }
  .stack[style*='height:0%'] {
    background: none;
  }
  .alerts select {
    max-width: 420px;
  }
  .plans {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
    gap: 14px;
  }
  .plan {
    padding: 18px 20px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .planhead {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .planhead h2 {
    font: 600 17px var(--display);
    margin: 0;
  }
  .meter .mtop {
    display: flex;
    justify-content: space-between;
    font-size: 13.5px;
    margin-bottom: 6px;
  }
  .meter b {
    font: 600 22px var(--display);
    font-variant-numeric: tabular-nums;
  }
  .track {
    display: block;
    height: 10px;
    border-radius: 99px;
    background: var(--sunk);
    overflow: hidden;
    margin-bottom: 5px;
  }
  .track.thin {
    height: 5px;
    margin: 4px 0 2px;
    max-width: 320px;
  }
  .fill {
    display: block;
    height: 100%;
    border-radius: inherit;
    background: var(--jade);
    transition: width 0.4s ease;
  }
  .warm .fill {
    background: var(--amber);
  }
  .hot .fill {
    background: var(--ember);
  }
  .hot b {
    color: var(--ember);
  }
  .worth {
    margin: 0;
    border-top: 1px solid var(--line);
    padding-top: 10px;
  }
  .big {
    font: 600 30px/1.1 var(--display);
    font-variant-numeric: tabular-nums;
  }
  .stamp {
    margin: 8px 2px 22px;
  }
  .spend {
    padding: 20px;
  }
  .totals {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 18px;
  }
  .total {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .chart {
    display: flex;
    align-items: flex-end;
    gap: 3px;
    height: 120px;
    margin: 22px 0 10px;
    border-bottom: 1px solid var(--line);
  }
  .col {
    flex: 1 1 0;
    min-width: 0;
    height: 100%;
    display: flex;
    align-items: flex-end;
  }
  .col:hover {
    background: var(--sunk);
    border-radius: 4px 4px 0 0;
  }
  .stack {
    width: 100%;
    min-height: 2px;
    display: flex;
    flex-direction: column;
    border-radius: 4px 4px 0 0;
    overflow: hidden;
    background: var(--sunk);
  }
  .seg.paid,
  .sw-paid {
    background: var(--ember);
  }
  .seg.plan,
  .sw-plan {
    background: var(--jade);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 16px;
  }
  .legend select {
    margin-left: auto;
  }
  .sw {
    display: inline-block;
    width: 10px;
    height: 10px;
    border-radius: 3px;
    margin-right: 6px;
    vertical-align: -1px;
  }
  .tabs {
    display: flex;
    gap: 22px;
    margin: 26px 2px 10px;
    border-bottom: 1px solid var(--line);
  }
  .tabs button {
    background: none;
    border: 0;
    padding: 8px 0;
    font: inherit;
    color: var(--muted);
    cursor: pointer;
    border-bottom: 2px solid transparent;
    margin-bottom: -1px;
  }
  .tabs button.on {
    color: var(--ink);
    font-weight: 600;
    border-color: var(--jade);
  }
  .right {
    display: flex;
    align-items: center;
    gap: 10px;
    flex: none;
  }
  .amount {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    font-variant-numeric: tabular-nums;
    min-width: 64px;
  }
  .planamt {
    color: var(--jade);
    font-size: 13px;
  }
  .section {
    font: 600 19px var(--display);
    margin: 34px 2px 4px;
  }
  .section + p {
    margin: 0 2px 12px;
  }
  .bud {
    display: block;
  }
  .pad {
    padding: 18px 20px;
  }
  .alerts {
    display: flex;
    flex-direction: column;
    gap: 18px;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .label {
    font-weight: 600;
    font-size: 14px;
  }
  .inline {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 14px;
  }
  .inline input[type='number'] {
    width: 72px;
  }
  .btnrow {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .okline {
    color: var(--jade);
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .budrow {
    display: flex;
    flex-direction: column;
    gap: 10px;
    margin-bottom: 12px;
    box-shadow: none;
    border: 1px solid var(--line);
  }
  .budrow .label {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .price input {
    width: 70px;
  }
  .price input.mono {
    flex: 1;
    min-width: 120px;
  }
  .small {
    font-size: 13px;
  }
  .empty {
    padding: 18px;
  }
  @media (max-width: 560px) {
    .chart {
      gap: 1px;
    }
  }
</style>
