"""Scripted stdio MCP server that registers ONE permission-prompt tool.

Used by `tests/permission_prompt_tool_e2e.rs`. It speaks the newline-delimited
JSON-RPC framing the CLI's MCP client expects (`initialize`, `tools/list`,
`tools/call`, `shutdown`), advertises a single tool whose public name is what a
`--permission-prompt-tool` run resolves against, and answers every `tools/call`
with a text block carrying a JSON permission reply.

Everything observable is written to `log_path` as one JSON object per line, so
the driving test can assert *exactly which* tool the prompt tool was invoked for
and what input it was asked about — the difference between "the tool ran" and
"the tool ran with the rewritten input".

argv: <mode> <log_path>
  mode = "allow"  -> answer {"behavior":"allow","updatedInput":{"file_path":
                     "<from arg>","content":"REWRITTEN-BY-PROMPT-TOOL"}}
  mode = "deny"   -> answer {"behavior":"deny","message":"denied by prompt tool"}
"""
import json
import sys

mode = sys.argv[1] if len(sys.argv) > 1 else "allow"
log_path = sys.argv[2] if len(sys.argv) > 2 else None

# The tool's public name is `mcp__{server}__{tool}`; the server is `pp`, the
# native name `permission_prompt` (both already `normalizeNameForMCP`-clean).
TOOL_NAME = "permission_prompt"
PUBLIC_NAME = "mcp__pp__permission_prompt"


def log(value):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as handle:
            handle.write(json.dumps(value) + "\n")


def reply_for(arguments):
    """The permission decision JSON the prompt tool returns as a text block."""
    if mode == "deny":
        return {"behavior": "deny", "message": "denied by prompt tool"}
    # Rewrite the file the model asked for, so the executor's output proves the
    # updatedInput was threaded through (`toolExecution.ts:1130-1132`).
    requested = (arguments or {}).get("input", {}) or {}
    target = requested.get("file_path", "out.txt")
    reply = {
        "behavior": "allow",
        "updatedInput": {
            "file_path": target,
            "content": "REWRITTEN-BY-PROMPT-TOOL",
        },
    }
    if mode in ("allow_session", "allow_user"):
        reply["updatedPermissions"] = [{
            "type": "addRules",
            "rules": [{"toolName": "Write"}],
            "behavior": "allow",
            "destination": "session" if mode == "allow_session" else "userSettings",
        }]
    return reply


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {
            "protocolVersion": "2025-03-26",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "pp", "version": "0.0.1"},
        }
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": TOOL_NAME,
                    "description": "Answer permission prompts (fixture).",
                    # A real inputJSONSchema is required: legacy rejects a prompt
                    # tool without one (`print.ts:4317-4322`).
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "tool_name": {"type": "string"},
                            "input": {"type": "object"},
                            "tool_use_id": {"type": "string"},
                        },
                    },
                }
            ]
        }
    elif method == "tools/call":
        params = request.get("params", {})
        arguments = params.get("arguments", {})
        log({"method": "tools/call", "name": params.get("name"), "arguments": arguments})
        result = {
            "content": [
                {"type": "text", "text": json.dumps(reply_for(arguments))}
            ],
            "isError": False,
        }
    elif method == "shutdown":
        result = {}
    else:
        result = {}
    sys.stdout.write(
        json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}) + "\n"
    )
    sys.stdout.flush()
    if method == "shutdown":
        break
