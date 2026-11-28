// Live restored ToolSearch implementation; no external API or real MCP server.
// bun tests/tool_search_oracle.ts
import { ToolSearchTool } from '../src/tools/ToolSearchTool/ToolSearchTool.js'
const tools = [
  { name: 'Read', isMcp: false, prompt: async () => 'Read files' },
  { name: 'mcp__one__fixture_echo', isMcp: true, prompt: async () => 'Echo a value' },
  { name: 'mcp__two__fixture_echo', isMcp: true, alwaysLoad: true, prompt: async () => 'Echo another value' },
]
const context = { options: { tools }, getAppState: () => ({ mcp: { clients: [] } }) }
for (const query of ['select:mcp__one__fixture_echo', 'select:Read,missing', 'select:missing', 'echo']) {
  const result = await ToolSearchTool.call({ query, max_results: 5 }, context as never)
  console.log(JSON.stringify({ query, data: result.data, wire: ToolSearchTool.mapToolResultToToolResultBlockParam(result.data, 's1') }))
}
