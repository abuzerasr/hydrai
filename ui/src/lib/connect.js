// What each kind of app needs to connect to Hydrai, and where it goes.

export const LABELS = {
  nanobot: 'nanobot', hermes: 'Hermes', openclaw: 'OpenClaw', 'claude-desktop': 'Claude Desktop',
  'claude-code': 'Claude Code', cursor: 'Cursor', other: 'Another app',
};

// The exact settings each kind of app wants, and where they go.
export function settings(r) {
  const auth = `Bearer ${r.key}`;
  const j = (v) => JSON.stringify(v, null, 2);
  switch (r.kind) {
    case 'nanobot':
      return { where: 'In its config.json (usually ~/.nanobot/config.json), add this inside "tools", next to anything already there. Then restart it.',
        text: j({ mcpServers: { hydrai: { type: 'streamableHttp', url: r.mcp_url, headers: { Authorization: auth }, tool_timeout: 300 } } }) };
    case 'hermes':
      return { where: 'In Hermes’ config.yaml (usually ~/.hermes/config.yaml), add this. Then restart Hermes.',
        text: `mcp_servers:\n  hydrai:\n    url: "${r.mcp_url}"\n    headers:\n      Authorization: "${auth}"\n    timeout: 300` };
    case 'openclaw':
      return { where: 'In openclaw.json (usually ~/.openclaw/openclaw.json), add this. Then restart OpenClaw.',
        text: j({ mcp: { servers: { hydrai: { url: r.mcp_url, headers: { Authorization: auth } } } } }) };
    case 'claude-desktop':
      return { where: 'In Claude Desktop: Settings → Developer → Edit Config. Add this to the file (merge it if "mcpServers" is already there), save, and restart Claude Desktop. It needs Node.js installed.',
        text: j({ mcpServers: { hydrai: { command: 'npx', args: ['-y', 'mcp-remote', r.mcp_url, '--header', 'Authorization:${AUTH}'], env: { AUTH: auth } } } }) };
    case 'claude-code':
      return { where: 'Run this once in a terminal on the computer where you use Claude Code.',
        text: `claude mcp add --transport http hydrai ${r.mcp_url} --header "Authorization: ${auth}"` };
    case 'cursor':
      return { where: 'In Cursor: Settings → MCP → Add new MCP server. Paste this into mcp.json and save.',
        text: j({ mcpServers: { hydrai: { url: r.mcp_url, headers: { Authorization: auth } } } }) };
    default:
      return { where: 'In the app’s MCP settings, add a server with this address and header.',
        text: `Address:  ${r.mcp_url}\nHeader:   Authorization: ${auth}` };
  }
}