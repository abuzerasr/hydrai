<script>
  import { get, del } from './lib/api.js';
  import { session, nav, go, toasts } from './lib/state.svelte.js';
  import { data, refresh } from './lib/data.svelte.js';
  import Logo from './components/Logo.svelte';
  import Icon from './components/Icon.svelte';
  import Sheet from './components/Sheet.svelte';
  import Helper from './components/Helper.svelte';
  import Login from './pages/Login.svelte';
  import Home from './pages/Home.svelte';
  import Playground from './pages/Playground.svelte';
  import Providers from './pages/Providers.svelte';
  import Keys from './pages/Keys.svelte';
  import Routes from './pages/Routes.svelte';
  import Activity from './pages/Activity.svelte';
  import Blends from './pages/Blends.svelte';
  import Tools from './pages/Tools.svelte';
  import Agents from './pages/Agents.svelte';
  import Live from './pages/Live.svelte';
  import Channels from './pages/Channels.svelte';
  import Apps from './pages/Apps.svelte';
  import Projects from './pages/Projects.svelte';
  import Desks from './pages/Desks.svelte';
  import Money from './pages/Money.svelte';

  const pages = [
    { path: '/', label: 'Home', icon: 'home', page: Home },
    { path: '/playground', label: 'Playground', icon: 'play', page: Playground },
    { path: '/providers', label: 'Providers', icon: 'heads', page: Providers },
    { path: '/keys', label: 'Keys', icon: 'key', page: Keys },
    { path: '/money', label: 'Money & limits', icon: 'coin', page: Money },
    { path: '/routes', label: 'Backup orders', icon: 'route', page: Routes },
    { path: '/activity', label: 'Activity', icon: 'list', page: Activity },
    { path: '/blends', label: 'Blends', icon: 'blend', page: Blends, group: 'Team' },
    { path: '/tools', label: 'Tools', icon: 'tool', page: Tools, group: 'Team' },
    { path: '/agents', label: 'Agents', icon: 'agent', page: Agents, group: 'Team' },
    { path: '/apps', label: 'Apps', icon: 'plug', page: Apps, group: 'Team' },
    { path: '/projects', label: 'Projects', icon: 'code', page: Projects, group: 'Team' },
    { path: '/desks', label: 'Desks', icon: 'book', page: Desks, group: 'Team' },
    { path: '/live', label: 'Live', icon: 'live', page: Live, group: 'Team' },
    { path: '/channels', label: 'Channels', icon: 'chat', page: Channels, group: 'Team' },
  ];
  const phoneTabs = ['/', '/playground', '/providers', '/keys'];
  const current = $derived(pages.find((p) => p.path === nav.path) ?? pages[0]);
  let moreOpen = $state(false);

  (async () => {
    try {
      const s = await get('/session');
      session.signedIn = s.authenticated;
      session.version = s.version;
    } catch {
      session.signedIn = false;
    }
    session.checked = true;
  })();

  $effect(() => {
    if (session.signedIn) refresh();
  });

  $effect(() => {
    document.title = current.path === '/' ? 'Hydrai' : `${current.label} · Hydrai`;
  });

  function link(e, path) {
    if (e.metaKey || e.ctrlKey || e.shiftKey) return;
    e.preventDefault();
    moreOpen = false;
    go(path);
  }

  async function signOut() {
    await del('/session').catch(() => {});
    session.signedIn = false;
    moreOpen = false;
  }
</script>

{#if !session.checked}
  <div class="boot"><Logo size={40} /></div>
{:else if !session.signedIn}
  <Login />
{:else}
  <div class="shell">
    <nav class="rail" aria-label="Main">
      <a class="brand" href="/" onclick={(e) => link(e, '/')}><Logo size={30} /><span>Hydrai</span></a>
      {#each pages as p, i (p.path)}
        {#if p.group && p.group !== pages[i - 1]?.group}<span class="group">{p.group}</span>{/if}
        <a href={p.path} class:on={current.path === p.path} aria-current={current.path === p.path ? 'page' : undefined}
          onclick={(e) => link(e, p.path)}><Icon name={p.icon} />{p.label}</a>
      {/each}
      <div class="railfoot">
        <a href="https://github.com/abuzerasr/hydrai#readme" target="_blank" rel="noreferrer"><Icon name="book" />Docs</a>
        <button onclick={signOut}><Icon name="out" />Sign out</button>
        <span class="ver faint">v{session.version}</span>
      </div>
    </nav>

    <div class="phonebar">
      <a class="brand" href="/" onclick={(e) => link(e, '/')}><Logo size={28} /></a>
      <strong>Hydrai</strong>
    </div>

    <main>
      {#if data.error}<p class="err banner">{data.error}</p>{/if}
      {#key current.path}
        <current.page />
      {/key}
    </main>

    <nav class="tabbar" aria-label="Main">
      {#each pages.filter((p) => phoneTabs.includes(p.path)) as p (p.path)}
        <a href={p.path} class:on={current.path === p.path} onclick={(e) => link(e, p.path)}>
          <Icon name={p.icon} size={22} /><span>{p.label}</span>
        </a>
      {/each}
      <button class:on={!phoneTabs.includes(current.path)} onclick={() => (moreOpen = true)}>
        <Icon name="more" size={22} /><span>More</span>
      </button>
    </nav>
  </div>

  <Helper />

  <Sheet bind:open={moreOpen} title="More">
    <div class="list card">
      {#each pages.filter((p) => !phoneTabs.includes(p.path)) as p (p.path)}
        <a class="row" href={p.path} onclick={(e) => link(e, p.path)}><Icon name={p.icon} /><span class="grow title">{p.label}</span><Icon name="right" size={16} /></a>
      {/each}
      <a class="row" href="https://github.com/abuzerasr/hydrai#readme" target="_blank" rel="noreferrer"><Icon name="book" /><span class="grow title">Docs</span><Icon name="right" size={16} /></a>
      <button class="row" onclick={signOut}><Icon name="out" /><span class="grow title">Sign out</span></button>
    </div>
    <p class="faint ver2">Hydrai v{session.version}</p>
  </Sheet>
{/if}

<div class="toasts" aria-live="polite">
  {#each toasts as t (t.id)}
    <div class="toast {t.kind}">{t.text}</div>
  {/each}
</div>

<style>
  .boot {
    min-height: 100dvh;
    display: grid;
    place-items: center;
    opacity: 0.6;
  }
  .shell {
    min-height: 100dvh;
  }
  .rail {
    position: fixed;
    inset: 0 auto 0 0;
    width: 232px;
    padding: 22px 14px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    text-decoration: none;
    font: 700 21px var(--display);
    letter-spacing: -0.02em;
    padding: 0 10px 22px;
  }
  .rail > a:not(.brand),
  .railfoot a,
  .railfoot button {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 12px;
    border-radius: 12px;
    text-decoration: none;
    color: var(--muted);
    font-weight: 550;
    border: 0;
    background: none;
    text-align: left;
  }
  .rail > a:not(.brand):hover,
  .railfoot a:hover,
  .railfoot button:hover {
    color: var(--ink);
    background: var(--sunk);
  }
  .rail > a.on {
    color: var(--ink);
    background: var(--surface);
    box-shadow: var(--shadow);
  }
  .rail > a.on :global(svg) {
    color: var(--jade);
  }
  .group {
    font-size: 12.5px;
    font-weight: 650;
    color: var(--faint);
    padding: 18px 12px 6px;
  }
  .railfoot {
    margin-top: auto;
    display: grid;
    gap: 2px;
  }
  .ver {
    font-size: 12px;
    padding: 8px 12px 0;
  }
  main {
    margin-left: 232px;
    padding: 30px 36px 60px;
    max-width: 1160px;
  }
  .banner {
    margin-bottom: 12px;
  }
  .phonebar,
  .tabbar {
    display: none;
  }
  .toasts {
    position: fixed;
    left: 50%;
    bottom: 24px;
    transform: translateX(-50%);
    display: grid;
    gap: 8px;
    z-index: 60;
    pointer-events: none;
  }
  .toast {
    padding: 10px 18px;
    border-radius: 999px;
    background: var(--ink);
    color: var(--bg);
    font-size: 14px;
    font-weight: 550;
    box-shadow: var(--shadow);
    animation: pop 0.2s ease-out;
  }
  .toast.bad {
    background: var(--ember);
    color: #fff;
  }
  @keyframes pop {
    from {
      transform: translateY(8px);
      opacity: 0;
    }
  }
  .ver2 {
    font-size: 12.5px;
    text-align: center;
    margin-top: 14px;
  }
  a.row {
    text-decoration: none;
  }

  @media (max-width: 860px) {
    .rail {
      display: none;
    }
    main {
      margin: 0;
      padding: 8px 16px calc(96px + env(safe-area-inset-bottom));
    }
    .phonebar {
      display: flex;
      align-items: center;
      gap: 12px;
      padding: calc(10px + env(safe-area-inset-top)) 16px 6px;
      position: sticky;
      top: 0;
      z-index: 20;
      background: color-mix(in srgb, var(--bg) 88%, transparent);
      backdrop-filter: blur(12px);
    }
    .phonebar strong {
      font: 650 17px var(--display);
    }
    .phonebar .brand {
      padding: 0;
    }
    .tabbar {
      display: flex;
      position: fixed;
      inset: auto 0 0 0;
      z-index: 30;
      padding: 6px 6px calc(6px + env(safe-area-inset-bottom));
      background: color-mix(in srgb, var(--surface) 92%, transparent);
      backdrop-filter: blur(14px);
      border-top: 1px solid var(--line);
    }
    .tabbar a,
    .tabbar button {
      flex: 1;
      display: grid;
      justify-items: center;
      gap: 2px;
      padding: 6px 0;
      font-size: 11.5px;
      font-weight: 600;
      color: var(--faint);
      text-decoration: none;
      border: 0;
      background: none;
    }
    .tabbar .on {
      color: var(--jade);
    }
    .toasts {
      bottom: calc(84px + env(safe-area-inset-bottom));
    }
    :global(.pagehead h1) {
      font-size: 24px;
    }
  }
</style>
