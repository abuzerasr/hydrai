# syntax=docker/dockerfile:1
# The dashboard: plain static files, built once and embedded in the binary.
FROM node:24-alpine AS ui
WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund
COPY ui ./
RUN npm run build

FROM rust:1-slim-bookworm AS build
WORKDIR /src
ENV CARGO_BUILD_JOBS=2
COPY Cargo.toml Cargo.lock ./
COPY migrations migrations
COPY src src
COPY --from=ui /ui/dist ui/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && cp target/release/hydrai /hydrai && mkdir /files

# Optional: the subscription runner (Claude Code, Codex, Gemini CLI). Needs
# Node.js, so it is its own image:  docker build --target runner .
FROM node:24-slim AS runner
RUN --mount=type=cache,target=/root/.npm \
    npm install -g --no-audit --no-fund @anthropic-ai/claude-code @openai/codex @google/gemini-cli \
    && apt-get update && apt-get install -y --no-install-recommends ca-certificates git \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /hydrai /usr/local/bin/hydrai
# Made here so that a new volume belongs to the non-root user.
RUN install -d -o node -g node /drafts /projects
USER node
WORKDIR /home/node
ENV HYDRAI_RUNNER_PORT=7734
EXPOSE 7734
ENTRYPOINT ["hydrai"]
CMD ["runner"]

# Small, shell-less runtime image; runs as a non-root user. Last, so it is the default.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /hydrai /usr/local/bin/hydrai
# Files between agents, for a day. Made here so that a new volume belongs to the non-root user.
COPY --from=build --chown=65532:65532 /files /files
ENV HYDRAI_FILES_DIR=/files
EXPOSE 7733
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["hydrai", "healthcheck"]
ENTRYPOINT ["hydrai"]
