-- Subscriptions (Claude Code / Codex / Gemini CLI through the runner) are for
-- the owner only: a provider can be marked personal, and only keys marked as
-- the owner's own may use it.
alter table providers add column personal boolean not null default false;
alter table api_keys add column personal boolean not null default false;
