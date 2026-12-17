# Security

Hydrai holds provider keys and decides who may use them, so security reports come first.

## Reporting

Please **do not open a public issue** for a vulnerability. Use GitHub's
"Report a vulnerability" button (Security tab → Advisories) on this repository.
You will get an answer within 72 hours, and credit in the release notes if you wish.

## What Hydrai does by default

- Provider keys are encrypted at rest with AES-256-GCM (`HYDRAI_SECRET_KEY`).
- Caller keys are random (about 238 bits) and stored only as SHA-256 hashes; the full
  key is shown once, at creation.
- The admin API needs `HYDRAI_ADMIN_TOKEN`, compared in constant time.
- Provider secrets are scrubbed from upstream error messages before they reach a log
  or a caller. Prompts and answers are never logged.
- Postgres and Valkey run on an internal Docker network with no published ports.
- The runtime image is distroless, has no shell and runs as a non-root user.

## What you should know

- **Put TLS in front.** Hydrai speaks plain HTTP and, by default, answers only on the
  machine itself (`HYDRAI_PUBLISH_ADDR=127.0.0.1`). To reach it from elsewhere, use a
  private network address (Tailscale, LAN) or publish it through a reverse proxy with
  HTTPS (Caddy, Traefik, nginx), so keys never cross the internet in the clear.
- **Limits are soft.** Requests-per-minute is checked before a request starts and
  tokens-per-day is counted after it ends, so a burst of parallel requests can go a
  little over a daily limit. If Valkey is down, limits are not enforced (requests
  still work, and a warning is logged).
- **The admin token is root.** Whoever holds it can add a provider whose `base_url`
  points anywhere Hydrai can reach, including hosts on your internal network. Keep it
  out of apps; give apps `hyd_` keys instead.
- Hydrai does not follow HTTP redirects from providers, so a provider cannot bounce
  your key to another host.
- **The subscription runner runs real CLIs.** It starts Claude Code / Codex / Gemini
  with no tools of their own, in an empty folder, read-only for Codex, at most
  `HYDRAI_RUNNER_MAX` at once. Give it its own token and never publish its port.
  **Codex can still read files** in its read-only sandbox, including the runner's own
  sign-in files. Only let keys you trust use runner models (limit the others with
  "allowed models"), or leave Codex signed out.
- **The Docker helper sees the Docker socket**, which is as good as root on the
  machine. It is off unless you say yes in `./install.sh`, runs as its own container
  with no published port, answers only Hydrai (with its own token) and only does four
  things: list containers, put Hydrai on an agent's network, add or remove Hydrai in a
  nanobot's `config.json`, and restart a container you picked. It refuses Hydrai's own
  containers. Joining an agent's network also lets Hydrai reach the other containers
  on it. Turn it off with `HYDRAI_DOCKER=no` in `.env` and `docker compose up -d --remove-orphans`.
- **The setup helper only proposes.** "Ask Hydrai" can look at your setup and run tests
  by itself, but every change is a card that runs only when you tap **Do it** (a proposal
  id kept in memory for two hours; it runs once). Keys are typed into the card and go
  straight to Hydrai; things in the chat that look like keys are hidden before the model
  sees them. In Telegram the helper works only in private chats with the users you name,
  asks for a key as your next message and deletes that message at once. Changes it makes
  are in the audit log as `helper.do`.
- **Connected agents get every tool.** "Connect an agent" makes a key with all tools
  (`*`) and no subscription models. Limit it on the Keys page if that's too much.
- **Channels are public doors.** Every channel checks its platform's signature or
  secret (Telegram secret token, Slack signing secret, Discord ed25519, WhatsApp app
  secret, a Bearer token for the webhook channel) and has a per-channel rate limit;
  the web chat also checks the website's address and limits each visitor. Anyone who
  can reach a channel can use its model up to those limits; set `daily_tokens`.
- **Agents act with their tools.** An agent can call every tool you list for it, with
  whatever rights that MCP server has. Give agents the fewest tools that do the job.
- **Tools are opt-in per key.** A key sees no MCP tools and no agents until you give it
  some (`*` for all). Agents and channels then work with their own tool lists.
- **Web chat** is capped at 200k tokens a day unless you set `daily_tokens`. Its
  per-visitor limit trusts the browser's session id, so a determined script can still
  use the channel's whole minute budget.

## Supported versions

Until 1.0, only the latest release receives fixes.
