-- Work desks: one place for a piece of work that moves between apps (resources of kind 'desk').
alter table resources drop constraint if exists resources_kind_check;
alter table resources add constraint resources_kind_check check (kind in ('blend', 'mcp', 'agent', 'channel', 'link', 'wake', 'project', 'change', 'desk'));
