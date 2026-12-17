-- Providers that failed before the one that answered (or before giving up),
-- with why, so a dead head shows up even when fallback saved the request.
alter table requests add column tried text[] not null default '{}';
alter table requests add column tried_errors text[] not null default '{}';
