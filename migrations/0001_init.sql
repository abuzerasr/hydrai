-- Hydrai v0.1 schema

create table providers (
    id          uuid primary key,
    name        text not null unique,
    kind        text not null check (kind in ('openai', 'anthropic')),
    base_url    text not null,
    secret      bytea,                       -- AES-256-GCM: nonce || ciphertext
    models      text[] not null default '{}',
    enabled     boolean not null default true,
    created_at  timestamptz not null default now()
);

create table api_keys (
    id                 uuid primary key,
    name               text not null,
    key_hash           text not null unique,  -- sha256 hex of the full key
    prefix             text not null,         -- first characters, for display only
    enabled            boolean not null default true,
    rpm_limit          bigint,
    daily_token_limit  bigint,
    allowed_models     text[] not null default '{}',
    expires_at         timestamptz,
    created_at         timestamptz not null default now()
);

create table routes (
    name        text primary key,
    targets     text[] not null,
    created_at  timestamptz not null default now()
);

create table requests (
    id             bigserial primary key,
    ts             timestamptz not null default now(),
    key_id         uuid,
    outlet         text not null,
    model          text not null,
    provider       text,
    upstream_model text,
    status         int not null,
    latency_ms     bigint not null,
    input_tokens   bigint not null default 0,
    output_tokens  bigint not null default 0,
    attempts       int not null default 1,
    error          text
);
create index requests_ts_idx on requests (ts);
create index requests_key_ts_idx on requests (key_id, ts);

create table audit_log (
    id      bigserial primary key,
    ts      timestamptz not null default now(),
    action  text not null,
    detail  jsonb not null default '{}'
);
