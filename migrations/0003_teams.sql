-- Blends, MCP servers, agents and channels share one shape: a name, a JSON
-- spec, encrypted secrets and an on/off switch.
create table resources (
    kind        text not null check (kind in ('blend', 'mcp', 'agent', 'channel')),
    name        text not null,
    spec        jsonb not null default '{}',
    secret      bytea,                        -- AES-256-GCM of a JSON object of secrets
    enabled     boolean not null default true,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now(),
    primary key (kind, name)
);

-- Which MCP tools a key may call (empty = all).
alter table api_keys add column allowed_tools text[] not null default '{}';

-- Who made a request when it wasn't a key: "Playground", "channel:support", ...
alter table requests add column source text;

-- Short memory for channel chats.
create table conversations (
    id       bigserial primary key,
    channel  text not null,
    chat     text not null,
    ts       timestamptz not null default now(),
    role     text not null,
    content  text not null
);
create index conversations_chat_idx on conversations (channel, chat, id);
