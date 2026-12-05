//! # r99 lane R99MCPWIRE — the computer-use MCP server, on the wire
//!
//! Round 98 landed `computer_use::setup` (the 24 `mcp__computer-use__*` tool
//! definitions) and made it reachable, but nothing proved those definitions
//! reach an MCP **wire** with legacy's bytes. This file drives the real binary
//! (`codeness --computer-use-mcp`, the entry `src/entrypoints/cli.tsx:86` →
//! `runComputerUseMcpServer`) over a pipe and byte-compares its `initialize`,
//! `tools/list` and `tools/call` frames against a capture of the real legacy
//! server.
//!
//! ## The legacy oracle (run, not read)
//!
//! `.tmp-vim-probe/cu-mcp-wire-probe.ts` starts the actual
//! `createComputerUseMcpServerForCli()` (`src/utils/computerUse/mcpServer.ts:60`)
//! over a linked in-process transport pair — the exact object the CLI connects
//! at `src/services/mcp/client.ts:921-938` — and dumps every frame. Its server
//! frames are what `LEGACY_*` below hold. Nothing touched a desktop: the
//! `tools/list` path never invokes the executor, and the `tools/call` handler on
//! this path is the package's not-wired stub (`mcpServer.ts:294-310`).
//!
//! The stub assertions below pin the **subprocess** (`--computer-use-mcp`)
//! surface, which has no session context and must keep answering the stub. The
//! CLI's in-process client is a different binding: `ComputerUseInProcessClient`
//! now runs the real dispatcher through `wrapper::bind_session_context` +
//! `dispatch_tool_call` (covered by `computer_use::dispatch`'s unit tests); it
//! is never reached by this fixture, which drives the binary over a pipe.
//!
//! The captured `initialize` result was:
//! `{"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{},"logging":{}},"serverInfo":{"name":"computer-use","version":"0.1.3"}},"jsonrpc":"2.0","id":0}`
//! and the `tools/call` result:
//! `{"result":{"content":[{"type":"text","text":"This computer-use server instance is not wired to a session. Per-session app permissions are not available on this code path."}],"isError":true},"jsonrpc":"2.0","id":7}`
//!
//! ## Why the binary, not `#[path]`
//!
//! `rust/mcp.rs` carries 136 `crate::` paths across 12 sibling modules and there
//! is no `[lib]` target, so an integration test cannot mount it
//! (`tests/mcp_large_output_fixture.rs:5-8` records the same fact). The CU
//! server path is therefore reached the only way a test can: the compiled
//! binary over a pipe.
//!
//! ## Fixture policy
//!
//! No real server, no network, no window manager. The child is this CLI's own
//! binary in CU-server mode, fed request lines on stdin and read back on stdout.

use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

/// The 24 tool names, in legacy declaration order (`tools.ts:159-570`).
const TOOL_NAMES: [&str; 24] = [
    "request_access",
    "screenshot",
    "zoom",
    "left_click",
    "double_click",
    "triple_click",
    "right_click",
    "middle_click",
    "type",
    "key",
    "scroll",
    "left_click_drag",
    "mouse_move",
    "open_application",
    "switch_display",
    "list_granted_applications",
    "read_clipboard",
    "write_clipboard",
    "wait",
    "cursor_position",
    "hold_key",
    "left_mouse_down",
    "left_mouse_up",
    "computer_batch",
];

/// `initialize` result serverInfo.version — the SDK `Server` constructor literal
/// (`mcpServer.ts:263`), NOT the `MACRO.VERSION` (`0.1.0-legacy`) that the
/// generic `mcp serve` server reports. A regression that wires CU through
/// `serve_initialize_reply` would advertise the wrong version here.
const LEGACY_CU_SERVER_VERSION: &str = "0.1.3";

/// The not-wired stub sentence (`mcpServer.ts:304`), verbatim.
const LEGACY_CU_STUB_TEXT: &str = "This computer-use server instance is not wired to a session. Per-session app permissions are not available on this code path.";

/// Legacy's canonical (`serde_json`-sorted, compact) serialization of each tool
/// as it appears in the `tools/list` payload. `name` → exact JSON text. Produced
/// by `python -c` over `.tmp-vim-probe/cu-wire-out.json` (key-sorted, compact,
/// non-ASCII kept raw — the same canonical form Rust's `serde_json` reduces to
/// once the frame is parsed, since the build has no `preserve_order`).
const LEGACY_TOOLS: [(&str, &str); 24] = [
    (
        "request_access",
        r#"{"description":"Request user permission to control a set of applications for this session. Must be called before any other tool in this server. The user sees a single dialog listing all requested apps and either allows the whole set or denies it. Call this again mid-session to add more apps; previously granted apps remain granted. Returns the granted apps, denied apps, and screenshot filtering capability.","inputSchema":{"properties":{"apps":{"description":"Application display names (e.g. \"Slack\", \"Calendar\") or bundle identifiers (e.g. \"com.tinyspeck.slackmacgap\"). Display names are resolved case-insensitively against installed apps.","items":{"type":"string"},"type":"array"},"clipboardRead":{"description":"Also request permission to read the user's clipboard (separate checkbox in the dialog).","type":"boolean"},"clipboardWrite":{"description":"Also request permission to write the user's clipboard. When granted, multi-line `type` calls use the clipboard fast path.","type":"boolean"},"reason":{"description":"One-sentence explanation shown to the user in the approval dialog. Explain the task, not the mechanism.","type":"string"},"systemKeyCombos":{"description":"Also request permission to send system-level key combos (quit app, switch app, lock screen). Without this, those specific combos are blocked.","type":"boolean"}},"required":["apps","reason"],"type":"object"},"name":"request_access"}"#,
    ),
    (
        "screenshot",
        r#"{"description":"Take a screenshot of the primary display. On this platform, screenshots are NOT filtered — all open windows are visible. Input actions targeting apps not in the session allowlist are rejected. Returns an error if the allowlist is empty. The returned image is what subsequent click coordinates are relative to.","inputSchema":{"properties":{"save_to_disk":{"description":"Save the image to disk so it can be attached to a message for the user. Returns the saved path in the tool result. Only set this when you intend to share the image — screenshots you're just looking at don't need saving.","type":"boolean"}},"required":[],"type":"object"},"name":"screenshot"}"#,
    ),
    (
        "zoom",
        r#"{"description":"Take a higher-resolution screenshot of a specific region of the last full-screen screenshot. Use this liberally to inspect small text, button labels, or fine UI details that are hard to read in the downsampled full-screen image. IMPORTANT: Coordinates in subsequent click calls always refer to the full-screen screenshot, never the zoomed image. This tool is read-only for inspecting detail.","inputSchema":{"properties":{"region":{"description":"(x0, y0, x1, y1): Rectangle to zoom into, in the coordinate space of the most recent full-screen screenshot. x0,y0 = top-left, x1,y1 = bottom-right.","items":{"type":"integer"},"maxItems":4,"minItems":4,"type":"array"},"save_to_disk":{"description":"Save the image to disk so it can be attached to a message for the user. Returns the saved path in the tool result. Only set this when you intend to share the image.","type":"boolean"}},"required":["region"],"type":"object"},"name":"zoom"}"#,
    ),
    (
        "left_click",
        r#"{"description":"Left-click at the given coordinates. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y): Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"text":{"description":"Modifier keys to hold during the click (e.g. \"shift\", \"ctrl+shift\"). Supports the same syntax as the key tool.","type":"string"}},"required":["coordinate"],"type":"object"},"name":"left_click"}"#,
    ),
    (
        "double_click",
        r#"{"description":"Double-click at the given coordinates. Selects a word in most text editors. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y): Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"text":{"description":"Modifier keys to hold during the click (e.g. \"shift\", \"ctrl+shift\"). Supports the same syntax as the key tool.","type":"string"}},"required":["coordinate"],"type":"object"},"name":"double_click"}"#,
    ),
    (
        "triple_click",
        r#"{"description":"Triple-click at the given coordinates. Selects a line in most text editors. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y): Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"text":{"description":"Modifier keys to hold during the click (e.g. \"shift\", \"ctrl+shift\"). Supports the same syntax as the key tool.","type":"string"}},"required":["coordinate"],"type":"object"},"name":"triple_click"}"#,
    ),
    (
        "right_click",
        r#"{"description":"Right-click at the given coordinates. Opens a context menu in most applications. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y): Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"text":{"description":"Modifier keys to hold during the click (e.g. \"shift\", \"ctrl+shift\"). Supports the same syntax as the key tool.","type":"string"}},"required":["coordinate"],"type":"object"},"name":"right_click"}"#,
    ),
    (
        "middle_click",
        r#"{"description":"Middle-click (scroll-wheel click) at the given coordinates. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y): Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"text":{"description":"Modifier keys to hold during the click (e.g. \"shift\", \"ctrl+shift\"). Supports the same syntax as the key tool.","type":"string"}},"required":["coordinate"],"type":"object"},"name":"middle_click"}"#,
    ),
    (
        "type",
        r#"{"description":"Type text into whatever currently has keyboard focus. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing. Newlines are supported. For keyboard shortcuts use `key` instead.","inputSchema":{"properties":{"text":{"description":"Text to type.","type":"string"}},"required":["text"],"type":"object"},"name":"type"}"#,
    ),
    (
        "key",
        r#"{"description":"Press a key or key combination (e.g. \"return\", \"escape\", \"cmd+a\", \"ctrl+shift+tab\"). The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing. System-level combos (quit app, switch app, lock screen) require the `systemKeyCombos` grant — without it they return an error. All other combos work.","inputSchema":{"properties":{"repeat":{"description":"Number of times to repeat the key press. Default is 1.","maximum":100,"minimum":1,"type":"integer"},"text":{"description":"Modifiers joined with \"+\", e.g. \"cmd+shift+a\".","type":"string"}},"required":["text"],"type":"object"},"name":"key"}"#,
    ),
    (
        "scroll",
        r#"{"description":"Scroll at the given coordinates. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y): Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"scroll_amount":{"description":"Number of scroll ticks.","maximum":100,"minimum":0,"type":"integer"},"scroll_direction":{"description":"Direction to scroll.","enum":["up","down","left","right"],"type":"string"}},"required":["coordinate","scroll_direction","scroll_amount"],"type":"object"},"name":"scroll"}"#,
    ),
    (
        "left_click_drag",
        r#"{"description":"Press, move to target, and release. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y) end point: Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"start_coordinate":{"description":"(x, y) start point. If omitted, drags from the current cursor position. Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"}},"required":["coordinate"],"type":"object"},"name":"left_click_drag"}"#,
    ),
    (
        "mouse_move",
        r#"{"description":"Move the mouse cursor without clicking. Useful for triggering hover states. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing.","inputSchema":{"properties":{"coordinate":{"description":"(x, y): Horizontal pixel position read directly from the most recent screenshot image, measured from the left edge. The server handles all scaling.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"}},"required":["coordinate"],"type":"object"},"name":"mouse_move"}"#,
    ),
    (
        "open_application",
        r#"{"description":"Bring an application to the front, launching it if necessary. The target application must already be in the session allowlist — call request_access first.","inputSchema":{"properties":{"app":{"description":"Display name (e.g. \"Slack\") or bundle identifier (e.g. \"com.tinyspeck.slackmacgap\").","type":"string"}},"required":["app"],"type":"object"},"name":"open_application"}"#,
    ),
    (
        "switch_display",
        r#"{"description":"Switch which monitor subsequent screenshots capture. Use this when the application you need is on a different monitor than the one shown. The screenshot tool tells you which monitor it captured and lists other attached monitors by name — pass one of those names here. After switching, call screenshot to see the new monitor. Pass \"auto\" to return to automatic monitor selection.","inputSchema":{"properties":{"display":{"description":"Monitor name from the screenshot note (e.g. \"Built-in Retina Display\", \"LG UltraFine\"), or \"auto\" to re-enable automatic selection.","type":"string"}},"required":["display"],"type":"object"},"name":"switch_display"}"#,
    ),
    (
        "list_granted_applications",
        r#"{"description":"List the applications currently in the session allowlist, plus the active grant flags and coordinate mode. No side effects.","inputSchema":{"properties":{},"required":[],"type":"object"},"name":"list_granted_applications"}"#,
    ),
    (
        "read_clipboard",
        r#"{"description":"Read the current clipboard contents as text. Requires the `clipboardRead` grant.","inputSchema":{"properties":{},"required":[],"type":"object"},"name":"read_clipboard"}"#,
    ),
    (
        "write_clipboard",
        r#"{"description":"Write text to the clipboard. Requires the `clipboardWrite` grant.","inputSchema":{"properties":{"text":{"type":"string"}},"required":["text"],"type":"object"},"name":"write_clipboard"}"#,
    ),
    (
        "wait",
        r#"{"description":"Wait for a specified duration.","inputSchema":{"properties":{"duration":{"description":"Duration in seconds (0–100).","type":"number"}},"required":["duration"],"type":"object"},"name":"wait"}"#,
    ),
    (
        "cursor_position",
        r#"{"description":"Get the current mouse cursor position. Returns image-pixel coordinates relative to the most recent screenshot, or logical points if no screenshot has been taken.","inputSchema":{"properties":{},"required":[],"type":"object"},"name":"cursor_position"}"#,
    ),
    (
        "hold_key",
        r#"{"description":"Press and hold a key or key combination for the specified duration, then release. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing. System-level combos require the `systemKeyCombos` grant.","inputSchema":{"properties":{"duration":{"description":"Duration in seconds (0–100).","type":"number"},"text":{"description":"Key or chord to hold, e.g. \"space\", \"shift+down\".","type":"string"}},"required":["text","duration"],"type":"object"},"name":"hold_key"}"#,
    ),
    (
        "left_mouse_down",
        r#"{"description":"Press the left mouse button at the current cursor position and leave it held. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing. Use mouse_move first to position the cursor. Call left_mouse_up to release. Errors if the button is already held.","inputSchema":{"properties":{},"required":[],"type":"object"},"name":"left_mouse_down"}"#,
    ),
    (
        "left_mouse_up",
        r#"{"description":"Release the left mouse button at the current cursor position. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing. Pairs with left_mouse_down. Safe to call even if the button is not currently held.","inputSchema":{"properties":{},"required":[],"type":"object"},"name":"left_mouse_up"}"#,
    ),
    (
        "computer_batch",
        r#"{"description":"Execute a sequence of actions in ONE tool call. Each individual tool call requires a model→API round trip (seconds); batching a predictable sequence eliminates all but one. Use this whenever you can predict the outcome of several actions ahead — e.g. click a field, type into it, press Return. Actions execute sequentially and stop on the first error. The frontmost application must be in the session allowlist at the time of this call, or this tool returns an error and does nothing. The frontmost check runs before EACH action inside the batch — if an action opens a non-allowed app, the next action's gate fires and the batch stops there. Mid-batch screenshot actions are allowed for inspection but coordinates in subsequent clicks always refer to the PRE-BATCH full-screen screenshot.","inputSchema":{"properties":{"actions":{"description":"List of actions. Example: [{\"action\":\"left_click\",\"coordinate\":[100,200]},{\"action\":\"type\",\"text\":\"hello\"},{\"action\":\"key\",\"text\":\"Return\"}]","items":{"properties":{"action":{"description":"The action to perform.","enum":["key","type","mouse_move","left_click","left_click_drag","right_click","middle_click","double_click","triple_click","scroll","hold_key","screenshot","cursor_position","left_mouse_down","left_mouse_up","wait"],"type":"string"},"coordinate":{"description":"(x, y) for click/mouse_move/scroll/left_click_drag end point.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"duration":{"description":"Seconds (0–100). For hold_key/wait.","type":"number"},"repeat":{"description":"For key: repeat count.","maximum":100,"minimum":1,"type":"integer"},"scroll_amount":{"maximum":100,"minimum":0,"type":"integer"},"scroll_direction":{"enum":["up","down","left","right"],"type":"string"},"start_coordinate":{"description":"(x, y) drag start — left_click_drag only. Omit to drag from current cursor.","items":{"type":"number"},"maxItems":2,"minItems":2,"type":"array"},"text":{"description":"For type: the text. For key/hold_key: the chord string. For click/scroll: modifier keys to hold.","type":"string"}},"required":["action"],"type":"object"},"minItems":1,"type":"array"}},"required":["actions"],"type":"object"},"name":"computer_batch"}"#,
    ),
];

/// Drive `codeness --computer-use-mcp` with `lines` on stdin; return the parsed
/// stdout frames. Stdin is closed after the lines so the server's read loop ends
/// and the child exits.
fn drive(lines: &[&str]) -> Vec<Value> {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .arg("--computer-use-mcp")
        // Keep the child away from the developer's real config homes, and clear
        // the two vars the fleet's parent shell exports that distort other
        // suites (the CU path reads neither, but isolation is free).
        .env("CODENESS_CONFIG_DIR", dir.path().join("cfg"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("cfg"))
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("CLAUDE_CODE_DISABLE_LEGACY_MODEL_REMAP")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cu mcp server starts");
    {
        let mut stdin = child.stdin.take().expect("child stdin");
        for line in lines {
            writeln!(stdin, "{line}").expect("write request line");
        }
        // stdin drops here → EOF → the server's loop ends.
    }
    let output = child.wait_with_output().expect("cu mcp server output");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("each reply line is JSON"))
        .collect()
}

fn init_line() -> String {
    "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"fixture\",\"version\":\"1\"}}}".to_owned()
}

/// Canonicalize a parsed tool value the way `LEGACY_TOOLS` was produced.
fn canonical(value: &Value) -> String {
    // The goldens were produced with python `sort_keys=True,
    // separators=(',',':')`. `serde_json/preserve_order` is now enabled, so
    // sorting explicitly keeps that contract instead of relying on a
    // BTreeMap-backed serializer.
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for key in keys {
                    out.insert(key.clone(), sorted(&map[key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sorted(value)).expect("a Value serializes")
}

/// --- initialize -----------------------------------------------------------

/// DISCRIMINATES: the whole initialize result must match legacy's bytes —
/// protocolVersion echoed, `capabilities` exactly `{tools,logging}`, and
/// `serverInfo.version` = `0.1.3` (the CU server literal). The generic serve
/// server reports a different version and `{tools}`-only capabilities, so this
/// fails if the CU path is wired to it.
#[test]
fn initialize_matches_legacy() {
    let replies = drive(&[&init_line()]);
    assert_eq!(replies.len(), 1, "one reply to one request");
    let result = &replies[0]["result"];
    assert_eq!(result["protocolVersion"], "2025-11-25");
    assert_eq!(
        result["capabilities"],
        serde_json::json!({"tools": {}, "logging": {}})
    );
    assert_eq!(result["serverInfo"]["name"], "computer-use");
    assert_eq!(result["serverInfo"]["version"], LEGACY_CU_SERVER_VERSION);
    // The envelope, exactly as legacy wrote it (canonicalised).
    let expected = canonical(&serde_json::json!({
        "id": 1,
        "jsonrpc": "2.0",
        "result": {
            "capabilities": { "logging": {}, "tools": {} },
            "protocolVersion": "2025-11-25",
            "serverInfo": { "name": "computer-use", "version": "0.1.3" },
        },
    }));
    assert_eq!(canonical(&replies[0]), expected);
}

/// CONTROL: initialize with an unsupported protocolVersion is answered with the
/// newest known one, matching both the SDK (`_oninitialize`) and the generic
/// serve path — pinned so a change to the shared constant is visible here too.
#[test]
fn initialize_negotiates_unknown_version_to_latest() {
    let line = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"9999-99-99\",\"capabilities\":{},\"clientInfo\":{\"name\":\"f\",\"version\":\"1\"}}}";
    let replies = drive(&[line]);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-11-25");
}

/// --- tools/list -----------------------------------------------------------

/// DISCRIMINATES: every one of the 24 advertised tools must equal legacy's
/// canonical bytes. This is the re-verification of the round-98 port (it was
/// compared as a whole-array hash; this names the tool), and it goes red if a
/// description, a schema, or a required list drifts.
#[test]
fn tools_list_tools_match_legacy_byte_for_byte() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}",
    ]);
    let tools = replies[1]["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 24, "24 tools with teach mode off");

    // Order is part of the wire: legacy emits declaration order (`tools.ts`).
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, TOOL_NAMES.to_vec());

    for (name, golden) in LEGACY_TOOLS {
        let tool = tools.iter().find(|t| t["name"] == name).expect(name);
        assert_eq!(canonical(tool), golden, "tool {name} diverged");
    }
}

/// DISCRIMINATES: the CU tools carry the MCP triple ONLY. The generic serve
/// server leaks `searchHint`/`aliases`/`maxResultSizeChars`/`shouldDefer`/
/// `strict` (`serve_advertise_tool`), so a CU path wired through it would grow
/// those keys — this fails on that regression.
#[test]
fn tools_list_tools_carry_only_the_mcp_triple() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}",
    ]);
    for tool in replies[1]["result"]["tools"].as_array().unwrap() {
        let keys: Vec<&str> = tool
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            vec!["description", "inputSchema", "name"],
            "tool {}",
            tool["name"]
        );
    }
}

/// Re-verify three round-98 tool definitions against legacy by NAME, beyond the
/// whole-array hash: `request_access` (the widest schema — five properties and a
/// two-key `required`), `left_click_drag` (both coordinate params reuse the
/// shared tuple description, end-point vs start-point), and `computer_batch`
/// (the nested `BATCH_ACTION_ITEM_SCHEMA` with its 16-value enum).
#[test]
fn three_tool_definitions_reverified_against_legacy() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}",
    ]);
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    for name in ["request_access", "left_click_drag", "computer_batch"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let golden = LEGACY_TOOLS.iter().find(|(n, _)| *n == name).unwrap().1;
        assert_eq!(canonical(tool), golden, "{name} diverged from legacy");
    }
    // Spot values a whole-array hash would not narrate:
    let ra = tools
        .iter()
        .find(|t| t["name"] == "request_access")
        .unwrap();
    assert_eq!(
        ra["inputSchema"]["required"],
        serde_json::json!(["apps", "reason"])
    );
    let lcd = tools
        .iter()
        .find(|t| t["name"] == "left_click_drag")
        .unwrap();
    assert_eq!(
        lcd["inputSchema"]["required"],
        serde_json::json!(["coordinate"])
    );
    let cb = tools
        .iter()
        .find(|t| t["name"] == "computer_batch")
        .unwrap();
    assert_eq!(
        cb["inputSchema"]["properties"]["actions"]["items"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .len(),
        16
    );
}

/// --- tools/call -----------------------------------------------------------

/// DISCRIMINATES: the CLI **subprocess** path's `tools/call` handler is the
/// not-wired stub (`mcpServer.ts:294-310`), reached for ANY name. The result is
/// the stub text with `isError: true`, wrapped in the SDK's `{content:[…]}`
/// envelope. This is deliberately NOT the in-process client: `client.ts:927`
/// records that the package's CallTool handler is a stub, while the real
/// dispatch lives on the host wrapper — now `dispatch_tool_call`, exercised by
/// its own unit tests.
#[test]
fn tools_call_returns_the_not_wired_stub() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"list_granted_applications\",\"arguments\":{}}}",
    ]);
    let result = &replies[1]["result"];
    assert_eq!(result["content"][0]["type"], "text");
    assert_eq!(result["content"][0]["text"], LEGACY_CU_STUB_TEXT);
    assert_eq!(result["isError"], true);
    // The whole frame, canonicalised (keys sorted: content, isError; the text
    // block sorts to text,type).
    let expected = canonical(&serde_json::json!({
        "content": [{ "type": "text", "text": LEGACY_CU_STUB_TEXT }],
        "isError": true,
    }));
    assert_eq!(canonical(result), expected);
}

/// The stub is reached for ANY tool name, including one not in the pool — the
/// stub handler ignores `params.name`, unlike `serve_call_tool` which answers a
/// missing tool with a `-32603` RPC error. This pins that difference.
#[test]
fn tools_call_stub_ignores_the_tool_name() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"does_not_exist\",\"arguments\":{}}}",
    ]);
    assert_eq!(replies[1]["result"]["isError"], true);
    assert_eq!(
        replies[1]["result"]["content"][0]["text"],
        LEGACY_CU_STUB_TEXT
    );
}

/// A malformed `tools/call` (missing `name`) is a `-32603` from the SDK's
/// wrapped handler, not a tool result.
#[test]
fn tools_call_without_name_is_invalid_params() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"arguments\":{}}}",
    ]);
    assert_eq!(replies[1]["error"]["code"], -32603);
}

/// --- the capability gate --------------------------------------------------

/// DISCRIMINATES: `capabilities` advertises `tools` and `logging`, so
/// `logging/setLevel` answers `{}` while `resources/list` and `prompts/list`
/// are `-32601 Method not found` (the SDK rejects a method whose capability is
/// absent). A server advertising `resources`/`prompts` would answer instead.
#[test]
fn capability_gate_matches_legacy() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"logging/setLevel\",\"params\":{\"level\":\"debug\"}}",
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"resources/list\"}",
        "{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"prompts/list\"}",
        "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"totally/unknown\"}",
    ]);
    assert_eq!(
        replies[1]["result"],
        serde_json::json!({}),
        "logging/setLevel → {{}}"
    );
    for reply in &replies[2..] {
        assert_eq!(reply["error"]["code"], -32601, "{reply}");
        assert_eq!(reply["error"]["message"], "Method not found");
    }
}

/// `ping` is answered by the protocol layer with `{}` on every Server.
#[test]
fn ping_is_answered() {
    let replies = drive(&[
        &init_line(),
        "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"ping\"}",
    ]);
    assert_eq!(replies[1]["result"], serde_json::json!({}));
}
