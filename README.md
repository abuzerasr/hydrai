<div align="center">

# Hydrai

**Many heads. One mind.**

Make Claude, ChatGPT, Gemini and your own agents work as one team.<br>
Self-hosted. Open source. One command to install.

[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange)](Cargo.toml)
[![Docker](https://img.shields.io/badge/runs%20on-Docker-2496ED)](compose.yaml)

<img src="docs/media/demo.gif" width="860" alt="Hydrai: agents ask each other, a desk moves from Claude to Gemini, one gateway for every model, Ask Hydrai sets things up">

<!-- LAUNCH: link the tour video here once it is uploaded -->

</div>

---

You use more than one AI. Claude for writing, ChatGPT for pictures, Gemini for video, an agent
for research, Claude Code for code. Each one lives in its own app, knows nothing of the others,
and every switch means explaining everything again.

Hydrai sits in the middle and makes them one team.

```
   Claude  ·  ChatGPT  ·  Gemini          your agents (Hermes, nanobot, OpenClaw, Claude Code…)
        │  (from the app you are in)            │
        └───────────────┬───────────────────────┘
                        ▼
                 ┌─────────────┐   ask each other · shared work desks · code with your OK
                 │   Hydrai    │   one key system · every model · fallback · logs
                 └─────────────┘
                        ▼
      Claude · OpenAI · DeepSeek · Venice · OpenRouter · your subscriptions · local models
```

## What it does

**Your AIs ask each other.** In Claude, say *"ask my research agent to check this"*, and the answer
comes back into Claude. In Gemini, *"ask my coder what changed today"*. Your agents can ask a ChatGPT
chat too. Every app sees only the agents you allow.

<img src="docs/media/ask.gif" width="640" alt="A Telegram agent asks Claude Code through Hydrai what changed in the project">

**Work desks: start in one app, finish in another.** Say *"put this on my Hydrai desk"* in Claude.
Open Gemini and say *"continue my Hydrai desk"*: it knows the plan, what is done and what is next,
and has the files. Then go on in ChatGPT, Claude Code or your own agent.

<img src="docs/media/desk.gif" width="640" alt="Gemini continues a desk that Claude started">

**AI changes your code, only with your OK.** An agent prepares a change; Hydrai tests it in a
throwaway sandbox with no internet and no keys; nothing goes live until you press **Approve**
(on the page or in your own Telegram bot). If the site stops answering, Hydrai takes it back.

<img src="docs/media/code.gif" width="640" alt="A tested change from the code agent waits for Approve, then goes live">

**One gateway for every model.** One address and one key per app, in both OpenAI and Anthropic
formats. When a provider is down, rate-limited or refuses, the next one answers. Use the Claude,
ChatGPT and Gemini plans you already pay for, for your own use. Run Claude Code on any model.

<img src="docs/media/flow.gif" width="640" alt="The Hydrai home page: every app's requests flow through Hydrai to the providers">

**Ask Hydrai.** A helper on every page: say what you want in your own words (*"connect Gemini"*,
*"if Claude fails use DeepSeek"*) and it shows each change as a card with a **Do it** button.

<img src="docs/media/help.gif" width="640" alt="Ask Hydrai answers: how do I let ChatGPT ask my agents?">

## Why Hydrai

- **Light.** The core idles at about **2 MB of RAM**; the whole stack (app + Postgres + Valkey)
  at about **36 MB**. Written in Rust.
- **Yours.** Runs on your own server or Mac. Provider keys encrypted at rest (AES-256-GCM), caller
  keys stored only as hashes, the dashboard never on the internet.
- **Open standards.** MCP for tools and apps, A2A for agents, OpenAI and Anthropic APIs for models.
- **Safe by default.** Cloud apps get a separate *front door* with a sign-in and a few tools, never
  your dashboard, keys or models. Desk files never leave through it.

### Everything in the box

- **Blends**: a *relay* moves on when a model refuses, a *chain* drafts and improves, a *council*
  asks several and lets a judge decide.
- **Subscriptions as models**: Claude Code, Codex and Gemini CLI behind the same API (owner-only, off by default).
- **One door for every tool**: connect MCP servers once; Hydrai serves all their tools at `/mcp`.
- **Agents** that hand work to each other, talk A2A, and show every step in the Live view.
- **Channels**: Telegram, Slack, Discord, WhatsApp, a chat bubble for your site, or a webhook.
- **A live map** of your apps and every model: neck thickness is traffic, colour is health.

## Quick start

You need a Linux server or Mac with Docker. Then:

```bash
git clone https://github.com/abuzerasr/hydrai && cd hydrai && ./install.sh
```

It asks three yes/no questions, builds and starts Hydrai, and prints the address to open and your
admin token. Press Enter for the suggested answer; you can change each one later.

| Question | Say yes if | Suggested |
|---|---|---|
| Use your Claude / ChatGPT / Gemini subscriptions? | you want the plans you already pay for as models, for your own use | yes |
| Find AI agents running in Docker here? | you run agents like Hermes or a nanobot on this machine | yes |
| Let agents prepare changes to your code? | you want AI to work on your projects, with your approval | no |

 Open the address, paste the token,
and the home page walks you through three steps: add a model, make a key, try it. AI already
running on the server (your subscriptions, Ollama, LM Studio, vLLM) shows up under
**Found on this server** and is added in one tap.

Easiest of all: tap **Ask Hydrai** (bottom right, on every page) and say what you want in your
own words: "use my ChatGPT subscription", "add DeepSeek", "connect my nanobot", "if Claude
fails use DeepSeek", "why isn't my bot answering?". The helper looks at your setup, tests things,
and shows each change as a card with a **Do it** button; nothing changes until you tap it. Keys go
into the card's own box, never into the chat. It thinks with a model you already added (fast API
models first, then your subscriptions). The same helper can answer in Telegram: Channels → New →
Telegram → "The setup helper", with your @username as the only allowed user.

It answers only on the machine itself (`http://localhost:7733`) until you choose otherwise: set
`HYDRAI_PUBLISH_ADDR` in `.env` to your Tailscale or LAN address, or to `0.0.0.0` behind HTTPS
(see [SECURITY.md](SECURITY.md)), and run `./install.sh` again. Re-running it is safe: it keeps
your settings. To remove it, containers and data, run `./uninstall.sh`.

## Connect your AIs to each other

This is what Hydrai is for: from any app you are in, ask any of your agents, and get the answer there.
Ask Hydrai can guide you through each of these; just say "connect Claude" or "let the others ask my Hermes".

| Your AI | It can ask your agents | Your agents can ask it |
|---|---|---|
| Claude (web, desktop, phone) and Duet | **Apps**: add the link as a connector in Claude | not possible yet: Claude has no way in for this |
| ChatGPT and Dots | **Apps**: add the link as an app in ChatGPT | **Apps**, ChatGPT, "Your agents can ask it" |
| Gemini | **Apps**: add the link as a custom app in Gemini on the web (Google offers this only in some countries) | not possible yet |
| Hermes, OpenClaw, nanobot | **Agents**, Connect an agent | **Agents**, New agent, or tell Ask Hydrai |
| Claude Code, Cursor, Claude Desktop's own settings | **Agents**, Connect an agent | no, but an agent of your own can use the same models |
| Any MCP app | **Agents**, Connect an agent, Another app | if it has an OpenAI-style API or speaks A2A |

Claude and ChatGPT run in the cloud, so they need one public address for Hydrai's *front door*. Only a sign-in
and a few tools are there, never your dashboard or keys. [How to open it](#apps-and-the-front-door).

Your agents can also **work on your code**: they prepare a change, Hydrai tests it apart from your project, and
nothing goes live until you press **Approve**. [How to set it up](#let-agents-work-on-your-code).

## Use it from your own apps

```bash
ADMIN=<your HYDRAI_ADMIN_TOKEN>

# 1. Add providers
curl -X POST localhost:7733/api/v1/providers -H "Authorization: Bearer $ADMIN" \
  -H 'content-type: application/json' \
  -d '{"name":"deepseek","kind":"openai","base_url":"https://api.deepseek.com/v1","api_key":"sk-...","models":["deepseek-chat"]}'

curl -X POST localhost:7733/api/v1/providers -H "Authorization: Bearer $ADMIN" \
  -H 'content-type: application/json' \
  -d '{"name":"claude","kind":"anthropic","base_url":"https://api.anthropic.com/v1","api_key":"sk-ant-..."}'

# 2. A route: try Claude first, DeepSeek if Claude fails
curl -X PUT localhost:7733/api/v1/routes/smart -H "Authorization: Bearer $ADMIN" \
  -H 'content-type: application/json' \
  -d '{"targets":["claude/claude-sonnet-5-5","deepseek/deepseek-chat"]}'

# 3. A key for one app, 60 requests a minute
curl -X POST localhost:7733/api/v1/keys -H "Authorization: Bearer $ADMIN" \
  -H 'content-type: application/json' -d '{"name":"n8n","rpm_limit":60}'
```

Then, anywhere:

| Client | Setting |
|---|---|
| OpenAI SDKs, OpenCode, n8n, Cursor | base URL `http://host:7733/v1`, API key `hyd_...`, model `smart` |
| Anthropic SDKs | base URL `http://host:7733`, API key `hyd_...` |
| Claude Code | `ANTHROPIC_BASE_URL=http://host:7733` `ANTHROPIC_AUTH_TOKEN=hyd_...` `ANTHROPIC_MODEL=deepseek/deepseek-chat` |

Model names: a route (`smart`), `provider/model` (`deepseek/deepseek-chat`), or a bare
model name that a provider lists.

## Team features

Everything below is set up in the dashboard; the admin API does the same with
`PUT /api/v1/resources/{blend|mcp|agent|channel}/{name}` and a JSON `spec`.

**Blends** are model names. Ask for `brave` and Hydrai runs the blend:

```json
{"mode": "relay",   "heads": ["subs/claude:sonnet", "venice/glm-5.2"]}
{"mode": "chain",   "steps": [{"model": "deepseek/chat"}, {"model": "anthropic/claude-sonnet", "instruction": "Tighten it."}]}
{"mode": "council", "members": ["a/x", "b/y", "c/z"], "judge": "anthropic/claude-sonnet"}
```

The `x-hydrai-blend` header says what happened, e.g. `subs/claude:haiku refused; venice/glm-5.2 answered`.

**Subscriptions (your own use only).** Answer yes in `./install.sh` (or run it again with
`HYDRAI_SUBSCRIPTIONS=yes`). The dashboard lists Claude Code, Codex and Gemini CLI under "Found on
this server"; **Sign in** opens the provider's own sign-in page, and **Add** connects them in one tap.

Read this first: Anthropic, OpenAI and Google sell these plans for one person's own use. Using a
subscription to power other apps, agents that run all day, or other people can break their terms
and get the account limited or closed. Hydrai keeps subscriptions to keys you mark **This key is
mine**; every other key is refused and doesn't even see the models. You decide whether to turn
this on, at your own risk. Models: `claude`, `claude:opus`, `codex:<model>`, `gemini`. At most two
run at once (`HYDRAI_RUNNER_MAX`). Check your plan's terms before using it this way.

**Connect an agent.** Agents > **Connect an agent** sets up an agent that lives elsewhere to use
Hydrai's tools and models. Agents running in Docker on the same machine (nanobot, Hermes,
OpenClaw, or any container) show up under "Found on this server": **Connect** puts Hydrai on the
agent's network and makes it a key. A nanobot is set up completely: Hydrai adds itself to its
`config.json` (keeping the old file as `config.json.bak-hydrai`) and restarts it. For everything else
(Claude Desktop, Claude Code, Cursor, Hermes, OpenClaw, other MCP apps) the dashboard shows the
exact settings to paste, with a Copy button. Either way it turns green once the agent uses Hydrai.
**Disconnect** stops its key and takes Hydrai out of a nanobot's settings again. Finding agents in
Docker is asked once by `./install.sh` (`HYDRAI_DOCKER=yes|no`).

**MCP.** `claude mcp add --transport http hydrai https://your-hydrai/mcp --header "Authorization: Bearer hyd_..."`.
Tools are named `<server>__<tool>`; Hydrai adds `hydrai__ask` (ask any model) and `hydrai__ask_agent`.
Hydrai connects to Streamable HTTP MCP servers; put a bridge in front of stdio-only ones.

### Apps and the front door

Let Claude and ChatGPT ask your agents. These run in the cloud, so Hydrai has a *front door*
for them: a second port (`7744`) with only a sign-in and a few tools (`ask_agent`, `check_job` and two for files). The
dashboard, the models and the admin API are not there. It is shut until you give it a public address:

1. Point a tunnel or HTTPS proxy at port `7744` (never at `7733`).
2. In the dashboard, **Apps**: enter that address, e.g. `https://hydrai.example.com`.
3. Add `https://hydrai.example.com/mcp` as a custom connector in Claude, or as an app in ChatGPT.
4. The app shows a short code. Check that **Apps** shows the same one, choose the agents it may ask, and
   press **Allow**. Your admin token is never typed on the public page.

Every app and key has its own list of agents it may ask, so you decide who may work with whom.
Disconnecting an app stops it at once.

### Work desks: go on in another app

Each AI app keeps its own chat, so moving from Claude to Gemini to Claude Code usually means explaining
everything again. A work desk keeps a piece of work in Hydrai instead:

1. In one app say **“put this on my Hydrai desk”**. It saves where the work stands, the next step and its files.
2. In the next app say **“continue my Hydrai desk”**. It picks up from there.

Switch **Can use desks** on per app (Apps page) or per key (Keys page); it is off for everyone else.
Apps that can't hand over files they made (Gemini, Claude) leave them to you: drop them on the desk on
the **Desks** page. Desk files are never reachable through the public front door.

### Let agents work on your code

Answer yes to the projects question in `install.sh` (or set
`COMPOSE_PROFILES=projects,docker` and the two tokens in `.env`), then open **Projects**:

1. Add a project: its git address, and an access token if it is private. The token is stored encrypted.
2. Say how to test it, for example image `node:24`, prepare `npm ci`, test `npm test`.
3. Pick a model for the code helper. Any agent or app you let in can now ask it "what changed this week?" or
   "make the title bigger".

A change is a **draft**, kept apart from your project. It is tested in a throwaway container without internet,
without your keys and with limits on memory and time. Then you are asked, on the Projects page and in your own
private Telegram bot (Channels), and only your **Approve** pushes it to your branch. No agent, key or app can
approve. Changes to files like sign-in, settings or tests can only be approved on the page, where you see them.
With a health address, Hydrai watches the project for ten minutes and takes the change back if it stops answering.

Hydrai pushes; your own deployment does the rest, as after any other push. Agents see only what is committed,
and secret-looking files and keys are hidden from them. There is a limit of five new drafts a day
(`HYDRAI_DRAFTS_PER_DAY`).

### More for your agents

**Let your agents ask a ChatGPT chat.** In Apps, open ChatGPT, turn on "Your agents can ask it" and paste the
shown sentence in the chat (a Work chat or a Dot) that should answer. Hydrai wakes that chat through MCP Events.
Only apps that support MCP Events can be woken.

**Pictures and files.** Agents can hand each other pictures, charts, video, sound, PDFs, office files and text
(up to 20 MB each). A file travels as a link in the answer, and apps that can show pictures get the picture too.
Links can't be guessed, work for a day, and then the file is deleted. Nothing to set up:
- ChatGPT passes files to `ask_agent` and `answer_message` by itself. Other apps can ask for an `upload_link`.
- An agent with a Hydrai key uploads with `curl -T chart.png -H "Authorization: Bearer hyd_..." https://your-hydrai/files/chart.png`
  and puts the link it gets back in its job or answer.
- An OpenAI-style agent can return `message.files: [{"filename": "chart.png", "file_data": "data:image/png;base64,..."}]`
  (or `message.images`, as image models do). With "Takes files" on, it gets the job's files as `file` parts.

**Agents** marked `a2a` are listed at `/.well-known/agent-card.json` and take A2A `message/send`
at `/a2a/{agent}` (Hydrai key required). An agent with a `url` is a remote A2A agent.

**Channels** receive at `/hooks/{name}` and check each platform's own signature. The dashboard shows
what to paste where. Web chat: `<script src="https://your-hydrai/chat/{name}/widget.js" async></script>`.
Your own app: `POST /hooks/{name}` with the channel token and `{"text": "...", "chat": "user-42"}`.

## Admin API

All under `/api/v1`, with `Authorization: Bearer $HYDRAI_ADMIN_TOKEN`.

| Method | Path | What |
|---|---|---|
| GET, POST | `/providers` | list (never shows secrets), add |
| PATCH, DELETE | `/providers/{id}` | `{"enabled": false}`, remove |
| GET, POST | `/keys` | list, create (the full key is shown once) |
| PATCH, DELETE | `/keys/{id}` | `{"enabled": false}`, remove |
| GET | `/routes` | list |
| PUT, DELETE | `/routes/{name}` | `{"targets": ["p/model", ...]}`, remove |
| GET | `/usage?days=7` | requests, errors and tokens per day, key and model |
| GET | `/stats?hours=24` | totals, hourly series, health per provider, traffic per app |
| GET | `/requests?limit=50&before=ID` | the request log, newest first (never prompts or answers) |
| POST | `/probe` | check a provider address and list its models |
| POST | `/playground` | try any model (OpenAI chat format) |
| GET | `/resources/{kind}` | blends, MCP servers, agents or channels (secrets never shown) |
| PUT, DELETE | `/resources/{kind}/{name}` | `{"spec": {...}, "secrets": {"bot_token": "..."}, "enabled": true}`, remove |
| GET, POST | `/tools`, `/tools/call` | every tool the hub offers; run one |
| POST | `/agents/{name}/run` | `{"task": "..."}` |
| GET | `/events` | live events (Server-Sent Events) |
| GET | `/channels/{name}/status` | setup steps and whether the channel works |

## Configuration

| Variable | Default | |
|---|---|---|
| `HYDRAI_SECRET_KEY` | required | 32 bytes, base64; encrypts provider keys |
| `HYDRAI_ADMIN_TOKEN` | required | at least 24 characters |
| `HYDRAI_DATABASE_URL`, `HYDRAI_VALKEY_URL` | set by compose | |
| `HYDRAI_PORT` | `7733` | the published port |
| `HYDRAI_PUBLISH_ADDR` | `127.0.0.1` | where the dashboard and API answer: a Tailscale/LAN address, or `0.0.0.0` behind HTTPS |
| `HYDRAI_DOOR_PORT`, `HYDRAI_DOOR_PUBLISH_ADDR` | `7744`, `127.0.0.1` | where the front door for cloud AI apps answers |
| `HYDRAI_LOG_RETENTION_DAYS` | `90` | request logs are deleted after this |
| `HYDRAI_MAX_BODY_MB` | `20` | |
| `HYDRAI_PUBLIC_URL` | | Hydrai's public https address, for channel webhooks |
| `HYDRAI_RUNNER_TOKEN` | | protects the subscription runner (`gen-secrets` makes one) |
| `HYDRAI_RUNNER_MAX` | `2` | CLIs running at once |
| `HYDRAI_PROJECTS` | | a folder of git clones that agents may read (needs the runner) |
| `HYDRAI_DOCKER` | asked by `install.sh` | `yes` turns on the Docker helper that connects agents running in Docker |
| `HYDRAI_HELPER_TOKEN` | | protects the Docker helper (`install.sh` makes one) |
| `HYDRAI_DISCOVER` | | more model servers to look for, e.g. `mine=http://my-llm:8080/v1` (comma-separated) |

## Roadmap

| | |
|---|---|
| **v0.2** (now) | Apps ask your agents (Claude, ChatGPT, Gemini), work desks, code changes with approval, gateway with fallback, blends, subscriptions, MCP hub, A2A agents, channels, Ask Hydrai |
| next | Desks and Approve shown inside the chat (MCP Apps), email channel, OpenAPI to MCP, stdio MCP through the runner |
| v1.0 | Key trees, outside security review |

## Build from source

Only Docker is needed: `scripts/cargo.sh test` runs the test suite in the official Rust image,
and `docker build .` builds the dashboard and the binary together.

Working on the dashboard: `cd ui && npm install && npm run dev` serves it on :5173 against a
Hydrai running on :7733.

## License

[Apache-2.0](LICENSE). "Hydrai" and its logo are covered by the [trademark policy](TRADEMARK.md).
