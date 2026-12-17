#!/usr/bin/env sh
# Run cargo inside the official Rust image, so the host needs only Docker.
# Caps: 4 GB RAM, 2 CPUs, 2 parallel compile jobs. Caches live in Docker volumes.
#   scripts/cargo.sh test
#   scripts/cargo.sh clippy --all-targets -- -D warnings
set -e
cd "$(dirname "$0")/.."
docker run --rm \
  --memory 4g --cpus 2 \
  -e CARGO_BUILD_JOBS=2 -e CARGO_TERM_COLOR=never \
  -v "$PWD":/src -w /src \
  -v hydrai-cargo-registry:/usr/local/cargo/registry \
  -v hydrai-target:/src/target \
  ${CARGO_DOCKER_ARGS:-} \
  rust:1-slim-bookworm sh -c "rustup component add clippy rustfmt >/dev/null 2>&1 || true; cargo $*; status=\$?; chown $(id -u):$(id -g) Cargo.lock 2>/dev/null; exit \$status"
