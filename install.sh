#!/usr/bin/env sh
# Hydrai installer: checks Docker, writes .env with fresh secrets, picks a free
# port, starts the stack, and prints the address and admin token. Safe to
# re-run: an existing .env is kept (only new settings are added to it).
#
#   git clone https://github.com/abuzerasr/hydrai && cd hydrai && ./install.sh
#   curl -fsSL https://raw.githubusercontent.com/abuzerasr/hydrai/main/install.sh | sh
#
# Remove it (containers and data):  ./install.sh --remove
# Without questions:  HYDRAI_SUBSCRIPTIONS=yes|no  HYDRAI_DOCKER=yes|no
#                     HYDRAI_PORT=7733  HYDRAI_DIR=/opt/hydrai
# Reachable from other devices too:  HYDRAI_PUBLISH_ADDR=0.0.0.0 (or one address,
# e.g. your Tailscale IP). The default is this machine only (127.0.0.1).
set -eu

REPO_RAW="https://raw.githubusercontent.com/abuzerasr/hydrai/main"
PORT="${HYDRAI_PORT:-7733}"

say() { printf '\033[1m%s\033[0m\n' "$*"; }
fail() { printf 'hydrai install: %s\n' "$*" >&2; exit 1; }

command -v docker >/dev/null 2>&1 || fail "Docker is required: https://docs.docker.com/engine/install/"
docker compose version >/dev/null 2>&1 || fail "Docker Compose v2 is required (docker compose ...)"

port_busy() {
  if command -v ss >/dev/null 2>&1; then ss -ltn 2>/dev/null | grep -q ":$1 "
  elif command -v lsof >/dev/null 2>&1; then lsof -nP -iTCP:"$1" -sTCP:LISTEN 2>/dev/null | grep -q ":$1 "
  else return 1; fi
}
rand_b64() { head -c "$1" /dev/urandom | base64 | tr -d '\n'; }
rand_hex() { head -c "$1" /dev/urandom | od -An -tx1 | tr -d ' \n'; }

# Run from a git clone: build here. Piped from curl: download into ~/hydrai.
HERE=$(cd "$(dirname "$0")" 2>/dev/null && pwd || pwd)
if [ -f "$HERE/Dockerfile" ] && [ -f "$HERE/compose.yaml" ] && [ -d "$HERE/src" ]; then
  SOURCE=1
  DIR="${HYDRAI_DIR:-$HERE}"
  [ "$DIR" = "$HERE" ] || fail "from a clone, run it without HYDRAI_DIR (it installs where the clone is)"
else
  SOURCE=0
  DIR="${HYDRAI_DIR:-$HOME/hydrai}"
fi
mkdir -p "$DIR"
cd "$DIR"

# Docker Compose names things after the folder; its data lives in volumes
# that outlive the folder itself.
PROJECT=$(basename "$DIR" | tr 'A-Z' 'a-z' | tr -cd 'a-z0-9_-')
leftover_data() {
  docker volume ls -q --filter "label=com.docker.compose.project=$PROJECT" 2>/dev/null | grep -q .
}
# Stop and remove everything of this install by its labels: works even
# without the .env that compose.yaml needs.
wipe() {
  docker ps -aq --filter "label=com.docker.compose.project=$PROJECT" | xargs -r docker rm -f >/dev/null
  docker volume ls -q --filter "label=com.docker.compose.project=$PROJECT" | xargs -r docker volume rm >/dev/null
  docker network ls -q --filter "label=com.docker.compose.project=$PROJECT" | xargs -r docker network rm >/dev/null 2>&1 || true
}
confirm() {
  a=n
  if { printf '%s [y/N] ' "$1" >/dev/tty; } 2>/dev/null; then
    { read -r a </dev/tty; } 2>/dev/null || a=n
  fi
  case "$a" in n|N|no|NO|No) return 1 ;; *) return 0 ;; esac
}

if [ "${1:-}" = "--remove" ]; then
  say "This deletes Hydrai here: its containers and ALL its data (providers, keys, logs, sign-ins)."
  [ "${HYDRAI_YES:-}" = yes ] || confirm "Delete everything?" || fail "nothing deleted"
  wipe
  rm -f .env
  say "Removed. The code folder is still here; delete it yourself if you like."
  exit 0
fi

if [ "$SOURCE" = 0 ] && [ ! -f compose.yaml ]; then
  say "Downloading compose.yaml"
  curl -fsSL "$REPO_RAW/compose.yaml" -o compose.yaml
fi

# First question: subscriptions (Claude Code / Codex / Gemini CLI) as models too?
ask_subscriptions() {
  if [ -n "${HYDRAI_SUBSCRIPTIONS:-}" ]; then a="$HYDRAI_SUBSCRIPTIONS"
  else
    a=y
    if { printf 'Use your Claude / ChatGPT / Gemini subscriptions as models too? [Y/n] ' >/dev/tty; } 2>/dev/null; then
      { read -r a </dev/tty; } 2>/dev/null || a=y
    fi
  fi
  case "$a" in n|N|no|NO|No) return 1 ;; *) return 0 ;; esac
}

# And: may Hydrai connect agents that run in Docker here? (default yes)
ask_docker() {
  if [ -n "${HYDRAI_DOCKER:-}" ]; then a="$HYDRAI_DOCKER"
  else
    a=y
    if { printf 'Let Hydrai find and connect AI agents running in Docker on this machine? [Y/n] ' >/dev/tty; } 2>/dev/null; then
      { read -r a </dev/tty; } 2>/dev/null || a=y
    fi
  fi
  case "$a" in n|N|no|NO|No) return 1 ;; *) return 0 ;; esac
}
# And: the Projects page? (default no)
ask_code() {
  if [ -n "${HYDRAI_CODE:-}" ]; then a="$HYDRAI_CODE"
  else
    a=n
    if { printf 'Let your agents prepare changes to your code projects, for you to approve? [y/N] ' >/dev/tty; } 2>/dev/null; then
      { read -r a </dev/tty; } 2>/dev/null || a=n
    fi
  fi
  case "$a" in y|Y|yes|YES|Yes) return 0 ;; *) return 1 ;; esac
}
# Add one compose profile to COMPOSE_PROFILES in .env.
add_profile() {
  cur=$(sed -n 's/^COMPOSE_PROFILES=//p' .env)
  case ",$cur," in *",$1,"*) return ;; esac
  sed -i.bak '/^COMPOSE_PROFILES=/d' .env; rm -f .env.bak
  echo "COMPOSE_PROFILES=${cur:+$cur,}$1" >> .env
}
add_secret() {
  grep -q "^$1=." .env || { sed -i.bak "/^$1=/d" .env; rm -f .env.bak; echo "$1=$(rand_hex 32)" >> .env; }
}

umask 077
if [ ! -f .env ] && leftover_data; then
  say "Found data from an earlier Hydrai install here, but not its .env (its passwords were in it)."
  echo "Without that .env the old data can't be opened. Start fresh, deleting the old data?"
  if [ "${HYDRAI_FRESH:-}" = yes ] || confirm "Delete the old data and start fresh?"; then
    wipe
    say "Old data deleted"
  else
    fail "kept the old data. Put its .env back in $DIR, or run: HYDRAI_FRESH=yes ./install.sh"
  fi
fi
if [ -f .env ]; then
  say "Keeping existing .env"
  PORT=$(sed -n 's/^HYDRAI_PORT=//p' .env); PORT=${PORT:-7733}
else
  # Look a little further only: some lsof (BusyBox) ignore their options.
  tries=0
  while port_busy "$PORT" && [ $tries -lt 50 ]; do PORT=$((PORT + 1)); tries=$((tries + 1)); done
  cat > .env <<EOF
HYDRAI_SECRET_KEY=$(rand_b64 32)
HYDRAI_ADMIN_TOKEN=$(rand_hex 32)
POSTGRES_PASSWORD=$(rand_hex 24)
HYDRAI_PORT=$PORT
HYDRAI_PUBLISH_ADDR=${HYDRAI_PUBLISH_ADDR:-127.0.0.1}
EOF
  say "Wrote $DIR/.env (only you can read it) with fresh secrets"
fi
# Installs from before this setting existed were reachable on every address:
# keep that, rather than lock someone out of their own dashboard.
grep -q '^HYDRAI_PUBLISH_ADDR=' .env || echo "HYDRAI_PUBLISH_ADDR=${HYDRAI_PUBLISH_ADDR:-0.0.0.0}" >> .env
PUBLISH=$(sed -n 's/^HYDRAI_PUBLISH_ADDR=//p' .env)
grep -q '^HYDRAI_DIR=' .env || echo "HYDRAI_DIR=$DIR" >> .env
ADMIN_TOKEN=$(sed -n 's/^HYDRAI_ADMIN_TOKEN=//p' .env)

SUBS=0
if grep -q '^COMPOSE_PROFILES=.*subscriptions' .env; then SUBS=1
elif ask_subscriptions; then
  SUBS=1
  add_secret HYDRAI_RUNNER_TOKEN
  add_profile subscriptions
fi
# Asked once: the answer is kept in .env (HYDRAI_DOCKER=yes|no).
if ! grep -q '^HYDRAI_DOCKER=' .env; then
  if ask_docker; then echo "HYDRAI_DOCKER=yes" >> .env; else echo "HYDRAI_DOCKER=no" >> .env; fi
fi
if grep -q '^HYDRAI_DOCKER=yes' .env; then
  add_secret HYDRAI_HELPER_TOKEN
  add_profile docker
fi
if ! grep -q '^HYDRAI_CODE=' .env; then
  if ask_code; then echo "HYDRAI_CODE=yes" >> .env; else echo "HYDRAI_CODE=no" >> .env; fi
fi
if grep -q '^HYDRAI_CODE=yes' .env; then
  # Changes are tested in a container that the docker helper makes.
  add_secret HYDRAI_HELPER_TOKEN
  add_secret HYDRAI_PROJECTS_TOKEN
  add_profile docker
  add_profile projects
fi

if [ "$SOURCE" = 1 ]; then
  say "Building Hydrai (the first time takes a few minutes)"
  docker compose build
else
  say "Downloading Hydrai"
  docker compose pull -q || fail "no ready-made image could be downloaded. Install from source instead:
  git clone https://github.com/abuzerasr/hydrai && cd hydrai && ./install.sh"
fi
say "Starting Hydrai"
docker compose up -d

# Wait until it answers, so the address below works right away.
i=0
case "$PUBLISH" in 0.0.0.0|127.0.0.1|"") CHECK=127.0.0.1 ;; *) CHECK=$PUBLISH ;; esac
until curl -fsS -o /dev/null "http://$CHECK:$PORT/healthz" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -gt 60 ]; then
    WHY=$(docker compose logs --tail 20 hydrai 2>/dev/null | grep -iE "error|caused by" | tail -n 2 | sed 's/^[^|]*| *//')
    fail "Hydrai didn't start. ${WHY:+It says: $WHY. }Full log: docker compose logs hydrai"
  fi
  sleep 2
done

printf '\n'
say "Hydrai is running"
case "$PUBLISH" in
  127.0.0.1|"")
    OPEN="http://localhost:$PORT"
    NOTE="  It only answers on this machine. To open it from another device:
    ssh -L $PORT:localhost:$PORT you@this-server   (then open $OPEN there)
  or set HYDRAI_PUBLISH_ADDR in .env (your Tailscale IP, or 0.0.0.0 behind HTTPS)
  and run ./install.sh again." ;;
  0.0.0.0)
    ADDR=""
    command -v tailscale >/dev/null 2>&1 && ADDR=$(tailscale ip -4 2>/dev/null | head -n1 || true)
    [ -n "$ADDR" ] || ADDR=$(hostname -I 2>/dev/null | awk '{print $1}')
    OPEN="http://${ADDR:-localhost}:$PORT   (on this machine: http://localhost:$PORT)"
    NOTE="  It answers on every address of this machine. On a public server put HTTPS
  in front, or set HYDRAI_PUBLISH_ADDR in .env to limit it." ;;
  *)
    OPEN="http://$PUBLISH:$PORT"
    NOTE="" ;;
esac
cat <<EOF

  Open:         $OPEN
  Admin token:  $ADMIN_TOKEN
                (also in $DIR/.env; keep it secret)

  Paste the token on the sign-in page. Hydrai shows the next steps there.
EOF
[ -n "$NOTE" ] && printf '%s\n' "$NOTE"
if [ "$SUBS" = 1 ]; then
  cat <<EOF
  Subscriptions are on: Hydrai lists Claude, Codex and Gemini under
  "Found on this server", with the one command each needs to sign in.
EOF
fi
printf '\n'
