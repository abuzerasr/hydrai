-- Agents connected from the dashboard ("Connect an agent") are stored as resources of kind 'link'.
alter table resources drop constraint if exists resources_kind_check;
alter table resources add constraint resources_kind_check check (kind in ('blend', 'mcp', 'agent', 'channel', 'link'));
