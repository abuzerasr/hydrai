-- Money & limits: cached tokens, provider billing + prices, key budgets, settings.
alter table requests add column if not exists cached_tokens bigint not null default 0;
alter table providers add column if not exists billing text check (billing in ('paid', 'plan', 'free'));
alter table providers add column if not exists prices jsonb not null default '{}';
alter table api_keys add column if not exists budgets jsonb not null default '[]';
create table if not exists settings (
    key        text primary key,
    value      jsonb not null,
    updated_at timestamptz not null default now()
);
create index if not exists requests_provider_ts_idx on requests (provider, ts);
