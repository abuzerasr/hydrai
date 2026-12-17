-- Projects agents may work on, and the changes they prepared for the owner to approve.
alter table resources drop constraint if exists resources_kind_check;
alter table resources add constraint resources_kind_check check (kind in ('blend', 'mcp', 'agent', 'channel', 'link', 'wake', 'project', 'change'));
