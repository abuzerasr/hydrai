-- Which agents a key may ask ('*' = every agent, empty = none). Keys that
-- exist already keep asking every agent.
alter table api_keys add column allowed_agents text[] not null default '{*}';
