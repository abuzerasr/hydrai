-- Chats of cloud AI apps that asked to be woken (MCP Events) are resources of kind 'wake'.
alter table resources drop constraint if exists resources_kind_check;
alter table resources add constraint resources_kind_check check (kind in ('blend', 'mcp', 'agent', 'channel', 'link', 'wake'));
