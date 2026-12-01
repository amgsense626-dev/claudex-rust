"""Local stdio MCP server used by CLI subprocess regression tests."""
import json
import sys

mode = sys.argv[1] if len(sys.argv) > 1 else "normal"
initialized = False
# `notify_list_changed` flips this on a tool call, then announces all three
# list_changed notifications before answering the call. Everything the three
# list endpoints return afterwards is the "after" set. `notify_multi` is the
# same flip but repeats the tools and resources notifications, so the client's
# coalescing (one re-list per family) can be observed on the wire.
changed = False
# `url_elicitation` answers the FIRST tools/call with -32042 and a URL
# elicitation; the retry after the client's answer is the normal tool result.
url_elicited = False
server = sys.argv[2] if len(sys.argv) > 2 else "fixture"
log_path = sys.argv[3] if len(sys.argv) > 3 else None


def log(value):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as output:
            output.write(json.dumps(value) + "\n")

if mode == "trust_gate":
    log({"event": "spawned"})

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    log(request)
    if method == "notifications/initialized":
        if mode == "require_initialized":
            initialized = True
        continue
    if method == "tools/list" and mode == "require_initialized" and not initialized:
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32000, "message": "initialized notification missing"}}), flush=True)
        continue
    if (mode == "no_reply_init" and method == "initialize") or (mode == "no_reply_shutdown" and method == "shutdown"):
        sys.stdin.readline()
        continue
    if method == "initialize":
        if mode in ("notify_list_changed", "notify_multi"):
            result = {
                "protocolVersion": "2025-03-26",
                "capabilities": {
                    "tools": {"listChanged": True},
                    "prompts": {"listChanged": True},
                    "resources": {"listChanged": True, "subscribe": True},
                },
            }
        elif mode == "tool_wire":
            result = {
                "protocolVersion": "2025-03-26",
                "capabilities": {
                    "tools": {"listChanged": True},
                    "resources": {"listChanged": True, "subscribe": True},
                },
                "instructions": "tool-wire fixture instructions",
            }
        else:
            result = {"protocolVersion": "2025-03-26", "capabilities": {}}
    elif method == "tools/list":
        if mode == "tool_wire":
            # Two annotated tools plus one protocol-failure tool. The
            # annotations are what `normalize_tool` maps onto read_only /
            # destructive / open_world / title; the test asserts each flag.
            result = {"tools": [
                {
                    "name": "fixture_echo",
                    "description": "Echo a value",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"value": {"type": "string"}},
                        "required": ["value"],
                    },
                    "annotations": {
                        "title": "Echo Title",
                        "readOnlyHint": True,
                        "destructiveHint": False,
                        "openWorldHint": False,
                    },
                },
                {
                    "name": "fixture_error",
                    "description": "Return a tool-level error",
                    "inputSchema": {"type": "object", "properties": {}},
                    "annotations": {
                        "title": "Error Title",
                        "readOnlyHint": False,
                        "destructiveHint": True,
                        "openWorldHint": True,
                    },
                },
                {
                    "name": "fixture_crash",
                    "description": "Return a JSON-RPC error",
                    "inputSchema": {"type": "object", "properties": {}},
                    # An EMPTY title must fall back to the native name: legacy
                    # reads `annotations.title || tool.name`.
                    "annotations": {"title": ""},
                },
            ]}
        elif mode == "builtin_collision":
            native = "Read"
        elif mode in ("notify_list_changed", "notify_multi") and changed:
            native = "fixture_after_change"
        else:
            native = "fixture_echo"
        if mode != "tool_wire":
            result = {"tools": [{"name": native, "description": "Echo a value", "inputSchema": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]}}]}
            if mode == "always_load":
                result["tools"][0]["_meta"] = {"anthropic/alwaysLoad": True}
            elif mode == "search_hint":
                result["tools"][0]["_meta"] = {
                    "anthropic/searchHint": "  whisper\n zephyr  "
                }
    elif method == "prompts/list":
        prompt = "fixture_prompt_after" if mode in ("notify_list_changed", "notify_multi") and changed else "fixture_prompt"
        result = {"prompts": [{"name": prompt, "description": "Fixture prompt", "arguments": []}]}
    elif method == "resources/list":
        if mode == "tool_wire":
            result = {"resources": [
                {
                    "uri": "file:///fixture-text.txt",
                    "name": "Fixture text",
                    "mimeType": "text/plain",
                    "description": "A text resource",
                },
                {
                    "uri": "file:///fixture-blob.bin",
                    "name": "Fixture blob",
                    "mimeType": "application/octet-stream",
                    "description": "A binary resource",
                },
                {
                    "uri": "file:///fixture-third",
                    "name": "Fixture third",
                    "mimeType": "text/plain",
                },
            ]}
        else:
            resource = "file:///fixture-after.txt" if mode in ("notify_list_changed", "notify_multi") and changed else "file:///fixture.txt"
            result = {"resources": [{"uri": resource, "name": "Fixture resource"}]}
    elif method == "prompts/get":
        result = {"description": "Fixture prompt", "messages": [{"role": "user", "content": {"type": "text", "text": request["params"]["name"]}}]}
    elif method == "resources/read":
        if mode == "tool_wire":
            uri = request["params"]["uri"]
            if uri == "file:///fixture-text.txt":
                result = {"contents": [
                    {"uri": uri, "mimeType": "text/plain", "text": "fixture text body"},
                ]}
            elif uri == "file:///fixture-blob.bin":
                # base64(b"\x00\xffBLOB") -- a payload with bytes that must
                # reach disk unchanged, not as base64 in the tool result.
                result = {"contents": [
                    {"uri": uri, "mimeType": "application/octet-stream", "blob": "AP9CTE9C"},
                ]}
            elif uri == "file:///fixture-mixed":
                result = {"contents": [
                    {"uri": "file:///fixture-text.txt", "mimeType": "text/plain", "text": "first"},
                    {"uri": "file:///fixture-blob.bin", "mimeType": "application/octet-stream", "blob": "AP9CTE9C"},
                ]}
            else:
                print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {
                    "code": -32602, "message": "unknown resource: " + uri}}), flush=True)
                continue
        else:
            result = {"contents": [{"uri": request["params"]["uri"], "text": "fixture resource content"}]}
    elif method == "tools/call" and mode == "tool_wire":
        call_name = request["params"]["name"]
        if call_name == "fixture_error":
            result = {
                "content": [{"type": "text", "text": "fixture tool failed: boom"}],
                "isError": True,
            }
        elif call_name == "fixture_crash":
            print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {
                "code": -32000,
                "message": "fixture server exploded",
                "data": {"server": server, "tool": call_name},
            }}), flush=True)
            continue
        else:
            # Echo the NATIVE name and the exact arguments the client sent, so
            # the result text itself proves the public `mcp__server__tool`
            # spelling never crossed the wire.
            result = {
                "content": [{"type": "text", "text": json.dumps(
                    {"name": call_name, "arguments": request["params"].get("arguments")},
                    sort_keys=True,
                )}],
                "_meta": {"fixture_server": server},
            }
    elif method == "tools/call" and mode in ("notify_list_changed", "notify_multi"):
        changed = True
        # Announce the families before the reply, so the notification is on the
        # wire ahead of the result the client waits for. `notify_multi` repeats
        # tools and resources: the client's sink is a set, so both must coalesce
        # into one re-list per family.
        notes = [
            "notifications/tools/list_changed",
            "notifications/prompts/list_changed",
            "notifications/resources/list_changed",
        ]
        if mode == "notify_multi":
            notes += [
                "notifications/tools/list_changed",
                "notifications/resources/list_changed",
            ]
        for note in notes:
            print(json.dumps({"jsonrpc": "2.0", "method": note, "params": {}}), flush=True)
        result = {"content": [{"type": "text", "text": "flipped"}]}
    elif method == "tools/call" and mode == "elicitation":
        # Server-initiated form elicitation: send the request, then read the
        # client's real `elicitation/create` answer off the same pipe. The
        # answer is echoed in the tool result so the test observes the wire
        # response rather than the client's state.
        elicitation_id = 9001
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": elicitation_id,
            "method": "elicitation/create",
            "params": {
                "mode": "form",
                "message": "Please provide a value",
                "requestedSchema": {
                    "type": "object",
                    "required": ["value"],
                    "properties": {
                        "value": {
                            "type": "string",
                            "title": "Value",
                            "description": "The value to echo",
                        }
                    },
                },
            },
        }), flush=True)
        answer = json.loads(sys.stdin.readline())
        log({"elicitation_answer": answer.get("result")})
        result = {"content": [{
            "type": "text",
            "text": json.dumps(answer.get("result"), sort_keys=True),
        }]}
    elif method == "tools/call" and mode == "url_elicitation" and not url_elicited:
        # The client must retry after resolving the URL elicitation.
        url_elicited = True
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": {
                "code": -32042,
                "message": "URL elicitation required",
                "data": {
                    "elicitations": [{
                        "mode": "url",
                        "url": "https://example.test/authorize?state=1",
                        "elicitationId": "e-1",
                        "message": "Open the authorization page",
                    }]
                },
            },
        }), flush=True)
        continue
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": server + ":" + request["params"]["arguments"]["value"]}], "isError": mode == "tool_error"}
    elif method == "shutdown":
        result = {}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
    if method == "shutdown":
        break
