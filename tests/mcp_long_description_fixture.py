"""Stdio MCP server whose single tool carries an oversized description.

Used by the `startup_servers_advertise_truncated_tool_descriptions` test in
`rust/mcp.rs`: an MCP server may legally advertise a `description` far larger
than the cap the model-facing tool list applies, which is exactly the shape
legacy caps at `MAX_MCP_DESCRIPTION_LENGTH = 2048` in `MCPTool.prompt()`
(`src/services/mcp/client.ts:214-218`, `:1784-1789`).

The description is longer than the cap and starts with a recognisable prefix so
the test can tell a truncated value from a raw one. The tool also declares
`_meta["anthropic/searchHint"]` with padded whitespace, so the same startup
conversion is pinned to carry the legacy `searchHint`.
"""
import json
import sys

tool_name = sys.argv[1] if len(sys.argv) > 1 else "fixture_echo"
description = ("OpenAPI endpoint docs. " * 250).strip()

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    # Notifications (no `id`) are never answered. `notifications/initialized`
    # arrives right after `initialize` and must not produce a frame.
    if "id" not in request:
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-03-26", "capabilities": {}}
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": tool_name,
                    "description": description,
                    "inputSchema": {"type": "object", "properties": {}},
                    "_meta": {"anthropic/searchHint": "  openapi\n endpoint  docs "},
                }
            ]
        }
    elif method == "shutdown":
        result = {}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
    if method == "shutdown":
        break
