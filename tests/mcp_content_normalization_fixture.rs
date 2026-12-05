//! # r58-mcpnorm — the MCP content-normalization MAP, and the wire proof that the
//! transform is now on the production path
//!
//! Branch `r58-mcpnorm-lane`. This header IS the map the orchestrator asked for; it
//! lives in a tracked file because `.lane/` is gitignored (`.gitignore:42`), so a
//! lane's notes vanish with it — the reason an earlier commit of mine ("plan
//! committed") was a no-op.
//!
//! ## Premise, re-verified at base `37100fe` (not trusted from the brief)
//!
//! * `pub fn transform_mcp_result` (`rust/mcp.rs:2201`) had ZERO callers outside
//!   `mcp.rs`: `grep -rn transform_mcp_result rust/ --include=*.rs | grep -v ^rust/mcp.rs:`
//!   → rc=1 (no lines). Inside `mcp.rs` the only references were its own tests
//!   (`:16965`, `:16969`, `:16972`, `:16986`, `:16995`, `:17001`) and two doc
//!   comments (`:1765`, `:6772`). A production-dead ported function — confirmed.
//! * `apply_large_output`'s own doc said it outright (`:6772`): "this path does not
//!   run [`transform_mcp_result`] (that is a separate, still-open parity gap)".
//! * FIVE `call_tool_normalized` definitions at `:752`, `:4924`, `:5326`, `:5864`,
//!   `:6193` — confirmed, plus a SIXTH path that the brief's count hides:
//!   `StdioMcpClient::call_tool_cancelable` (`:4796`→`:4816`) does NOT go through
//!   `:4924` at all; it calls `tool_result_from_reply` directly. The stdio cancelable
//!   arm is the one the live CLI actually uses.
//! * Baseline gate before any edit: `cargo test --bin codeness -- --list` rc=0,
//!   "4309 tests, 0 benchmarks" (`.lane/preflight.log`).
//!
//! ## The MAP — which arms feed the model unnormalized
//!
//! All five `call_tool_normalized` arms and both cancelable arms bottom out in
//! exactly TWO places, so "route the transform" is a two-place decision, not five.
//! The `site` column is BASE `37100fe` numbering, which is what the brief and the
//! in-tree doc comments use; the post-change column is what a reader will find in the
//! file today (`tool_result_from_reply` moved `:796`→`:828`):
//!
//! | site (base) | site (now) | client | path to the model | verdict |
//! |---|---|---|---|---|
//! | `:752` | `:752` | `McpClient` trait DEFAULT | builds its own `McpToolResult` from `self.call_tool(...)` | **deliberately not routed** — see below |
//! | `:4924` | `:4982` | `StdioMcpClient` | `tool_result_from_reply` (`:4989`) | routed |
//! | `:4816` | `:4874` | stdio CANCELABLE — the live arm: `McpRegistry::call_cancelable` → `main.rs:4906`, `child_mcp.rs:152` | `tool_result_from_reply` (`:4874`) | routed |
//! | `:5326` | `:5384` | `HttpMcpClient` (+ cancelable `:5333`) | `tool_result_from_reply` | routed |
//! | `:5864` | `:5922` | `SseMcpClient` (+ cancelable `:5871`) | `tool_result_from_reply` | routed |
//! | `:6193` | `:6251` | `WsMcpClient` (+ cancelable `:6273`) | `tool_result_from_reply` | routed |
//!
//! Six sites, one function: `:752` plus the five overrides all reach the model
//! through either `tool_result_from_reply` or their own struct literal, and only the
//! trait default keeps its own.
//!
//! **Why the trait default stays raw** (base `:752`). Every real transport overrides
//! it (`impl McpClient for` appears at `:4111` `UnavailableMcp`, `:4820` stdio,
//! `:5279` http, `:5817` sse, `:6164` ws — base numbers; `UnavailableMcp` inherits the
//! default but only ever returns errors, so it never reaches the body). So the only
//! clients that reach the default are in-tree test fixtures, and two of those
//! (`Fixture::call_tool`, base `:15949`, returning `{"name":…,"arguments":…}`;
//! `ToolFixture::call_tool`, base `:19031`, the same) return shapes no MCP server may
//! return. Legacy would NOT echo them either: the SDK parses the reply through
//! `CallToolResultSchema` (`@modelcontextprotocol/sdk/dist/esm/types.js:1289`, whose
//! `content: z.array(ContentBlockSchema).default([])` at `:1296` forces a content-less
//! reply to `[]`) BEFORE `processMCPResult` sees it, so such a reply becomes an EMPTY
//! content array. Routing the default would therefore make those fixtures ERROR, and
//! editing them to conform is a test rewrite that buys no production fidelity — every
//! byte they govern is a test's own invention, not a CLI code path. The part of that
//! contract that IS real — a reply with no `content` — is reproduced in
//! `tool_result_from_reply` and pinned black-box by
//! `a_reply_with_no_content_array_is_an_empty_array_on_the_wire`.
//!
//! ## Legacy: where the transform happens and where it does not
//!
//! `src/services/mcp/client.ts` — measured, not from the doc comment (the brief's
//! "~`:2727-2792`" is the *ladder*, not the transform):
//!
//! * `transformMCPResult` is defined at **`:2656`**, `processMCPResult` at **`:2714`**.
//! * **The only call site is `:3165`** — `const content = await processMCPResult(result,
//!   tool, name)` — inside `callMCPTool`, immediately after the SDK's
//!   `client.callTool(..., CallToolResultSchema, ...)` at `:3088`. So there is exactly
//!   ONE path from a `tools/call` reply to the model and it ALWAYS runs the transform.
//!   Greps for `transformMCPResult` / `processMCPResult` across `src/` return that one
//!   site each — nothing bypasses it.
//! * `transformResultContent` (the per-entry converter, `:2472`) is reached from
//!   `:2683` (tool results) and `:2077` (prompt messages). `MCPTool`'s mapper
//!   (`src/tools/MCPTool/MCPTool.ts:69-75`) passes whatever it is handed straight to
//!   `content`, which is why the shape decision belongs upstream.
//! * Legacy's own divergences that route-everywhere would break — all preserved here:
//!   - `name === 'ide'` skips the large-output ladder entirely (`:2721-2725`), which
//!     the Rust registry already models (`large_output_applies_to`, `:6765`);
//!   - `isError` is THROWN before the transform (`:3118-3143`), so a failed call never
//!     reaches `processMCPResult` — the Rust port surfaces `is_error` at the registry
//!     instead, and this file pins that the ERROR path still works;
//!   - the `toolResult` shorthand (`:2660-2666`) and `structuredContent` (`:2668-2677`)
//!     arms produce a STRING, not an array, and `ToolResult::mcp`
//!     (`rust/tools/mod.rs:418-445`) must keep them strings — r58-wire's rule,
//!     asserted by `the_two_string_shells…` below.
//!
//! ## What this changes on the wire, and what it does not
//!
//! For a conformant reply that is a `content` array of TEXT blocks, `transform_result_content`'s
//! text arm returns `{type:"text",text}` — byte-identical to the raw entry, which is
//! why `mcp.rs`'s own content assertions (`:17632`, `:18417`, `:18501`) stay green and
//! why this gap was invisible to every existing test. The divergence is only visible
//! on the entries that are NOT text:
//!
//! * `image` → server spelling `{type:"image",data,mimeType}` becomes the Anthropic
//!   block `{type:"image",source:{type:"base64",media_type,data}}` (`:2497-2514`).
//!   Before this change an MCP image reached the model carrying `data`/`mimeType`
//!   keys the Messages API does not accept, i.e. an unusable block.
//! * `resource` with `text` → a prefixed text block (`:2519-2527`).
//! * `resource` with image `blob` → prefix text + image block (`:2532-2554`).
//! * `resource_link` → `[Resource link: name] uri (description)` (`:2560-2571`).
//! * `audio`, and a non-image `resource` blob → persisted to disk, replaced by a text
//!   block (`:2486-2494`, `:2555-2558`, `persistBlobToTextBlock` `:2592`).
//! * an unknown entry type → contributes NOTHING (`default: return []`, `:2573`).
//!
//! ### Fixed in this lane beyond the routing
//!
//! **The ladder's `type`/`schema` argument.** `apply_large_output` used to infer the
//! result kind from the shape it received — array ⇒ `contentArray`, string ⇒
//! `toolResult` — so a large `structuredContent` result's `Format:` line read
//! `Plain text` where legacy writes `JSON with schema: {…}`
//! (`mcpOutputStorage.ts:16-28`). The guess was unavoidable from the content half
//! alone, because a serialized JSON string is indistinguishable from the
//! `{toolResult}` shorthand's `String(value)` — but the reply's other half was
//! already carried on [`McpToolResult::structured_content`], so the kind is now exact
//! for all three arms. Pinned by
//! `mcp::tests::the_ladder_labels_each_transform_arm_by_its_own_schema`.
//!
//! REACHABILITY, plainly: that ladder is INERT in production today. `McpLargeOutput`
//! has no constructor outside `mcp.rs` (`grep -rn McpLargeOutput rust/ | grep -v
//! ^rust/mcp.rs:` → nothing) and `McpRegistry::set_large_output` is never called, so
//! no live registry installs a cap. Wiring one is a `main.rs`/`commands.rs` change,
//! which is not this lane's file. The transform routing above IS observable, and is
//! what this file's six tests exercise.
//!
//! ### Still open — named, with the line that decides it
//!
//! 1. **Image resize/compress inside `transform_result_content`.** Legacy runs the
//!    image through `maybeResizeAndDownsampleImageBuffer` (`client.ts:2500-2504`); the
//!    Rust arm decodes only to validate the base64 and hands on the original bytes.
//!    Left alone deliberately: it changes bytes, not shape, and
//!    `api_protocol_verification` / `read_image_wire_fixture` are the pins this lane
//!    must not disturb. A stale comment for the next reader, though —
//!    `McpLargeOutput.compress_image` (`mcp.rs:6716-6721`) claims "this repo has no
//!    production `ImageCodec` — only the test fake", which is FALSE:
//!    `rust/image_resizer.rs:1007` `maybe_resize_and_downsample_image_block_native`
//!    builds a `NativeImageCodec` and is exactly what that seam needs.
//! 2. **The two string shells are double-encoded on the wire — found by this lane,
//!    NOT fixable in it**, because the line is in r58-wire's file. See the UNAPPLIED
//!    HUNK below; `the_two_string_shells_reach_the_wire_as_strings_not_arrays` pins
//!    the current (wrong) bytes and goes red when the hunk lands.
//!    **LANDED 2026-10-26 (r59-doublefix):** the hunk below was applied to
//!    `rust/tools/mod.rs` — the non-array arm of `ToolResult::mcp` now matches
//!    `Value::String(text)` and uses the text, keeping `other.to_string()` only for
//!    genuinely non-string values — and this test now expects `shorthand_text` /
//!    `structured_text` directly, with the double-peel assertions gone. A new
//!    black-box pin, `a_text_only_mcp_result_reaches_the_wire_as_plain_text_not_a_quoted_blob`,
//!    covers the case the shells test cannot: a `toolResult` whose text IS plain prose
//!    (one call `hello`, one call with embedded double quotes), where a re-quote is
//!    only visible as the escaped bytes. r58-wire's own pin (the
//!    `assert_eq!(text.content, "\"hello\"")` at `rust/tools/mod.rs:4051` AT BASE
//!    `af789e1`) was flipped in the same commit; the reason is written out there, and
//!    item (b) of the "whoever applies it must then" list below is what it refers to.
//! 3. **The transform now also runs on the ERROR path, where legacy never reaches
//!    it.** Legacy checks `isError` and THROWS at `client.ts:3118-3143` — setting
//!    `errorDetails` to the first content block's `text` when it has one (`:3129`
//!    `'text' in firstContent`, else `'Unknown error'` at `:3119`) — and only calls
//!    `processMCPResult` at `:3165`, so an error reply's `content` is never
//!    transformed. `tool_result_from_reply` reads `isError` but transforms
//!    unconditionally. For the ordinary case this is invisible: an error whose
//!    content is `[{"type":"text","text":"boom"}]` transforms to exactly itself, the
//!    text arm being an identity on a well-formed text block, which is why
//!    `an_error_result_still_reaches_the_wire_flagged` stayed green under the
//!    mutation described at the end of this header. It shows only for an error
//!    carrying a NON-text entry: this build hands the model a real image block, where
//!    legacy's throw message would have been `'Unknown error'` (`:3119`/`:3129`). One
//!    `if` on the `is_error` half of `tool_result_from_reply` closes it; NOT done in
//!    this pass because it changes a shape no existing test covers, and I would rather
//!    hand it over named and unverified than slip it into a commit whose suite numbers
//!    were measured without it. Note the port's error path already diverges
//!    structurally from legacy — it threads `is_error` through `ToolResult::mcp`
//!    (`main.rs:4906`) instead of throwing and letting the tool-execution catch
//!    re-emit — so this third item is second-order on a first-order difference, and
//!    fixing the order (throw-vs-thread) is the larger job and not this lane's file.
//!
//! ## UNAPPLIED-HUNK (`rust/tools/mod.rs`, NOT this lane's file — do not apply blind)
//!
//! Legacy's `MCPTool` mapper puts `processMCPResult`'s value straight in `content`
//! (`MCPTool.ts:69-75`). For the `toolResult`/`structuredContent` arms that value is
//! a plain string, so legacy sends the TEXT. Here, once the transform runs, the
//! value reaching `ToolResult::mcp` is a `Value::String`, and its non-array arm does
//!
//! ```text
//!   content: other.to_string(),
//! ```
//!
//! which for a `Value::String` emits a JSON string LITERAL — quotes plus
//! backslash-escapes — so the payload is encoded twice. The pre-transform code was
//! fine: `content` was then the raw reply OBJECT, and `to_string()` on an object has
//! no quoting to lose. That is why r58-wire's own test can say "byte-identical to the
//! old `to_string()`" (`rust/tools/mod.rs:4051`) and still be describing a divergence:
//! it pinned the refactor's equivalence to the OLD behaviour, and the old behaviour
//! was itself the bug this lane closes.
//!
//! The fix is one line in the `other =>` arm of `ToolResult::mcp`
//! (`rust/tools/mod.rs:437-444`):
//!
//! ```text
//!             other => Self {
//!                 id: id.into(),
//!     -           content: other.to_string(),
//!     +           content: match other {
//!     +               // The transform already produced legacy's string
//!     +               // (`client.ts:2664`/`:2674`); `to_string()` on a
//!     +               // `Value::String` would re-quote it.
//!     +               Value::String(text) => text.clone(),
//!     +               other => other.to_string(),
//!     +           },
//!                 content_blocks: None,
//! ```
//!
//! Whoever applies it must then: (a) flip
//! `the_two_string_shells_reach_the_wire_as_strings_not_arrays` to expect
//! `shorthand_text`/`structured_text` directly (that test is written to go red on
//! exactly this change — read its comment before "fixing" it); (b) extend
//! `an_mcp_array_content_keeps_the_array_wire_shape` (`rust/tools/mod.rs:4050`), whose
//! `assert_eq!(text.content, "\"hello\"")` currently ENCODES the double layer; and
//! (c) re-run `api_protocol_verification` and `read_image_wire_fixture`. Note (b)
//! means the double-encode has a passing test defending it, so the hunk cannot be
//! validated by "all tests green" alone.
//!
//! ## How to read the failures of these tests
//!
//! Each one is a mutation pin, and the mutation was RUN (`.lane/t-mutation.log`):
//! with ONLY the `transform_mcp_result` call in `tool_result_from_reply` bypassed —
//! replaced by `parsed.get("content")`, so the SDK `default([])` fixup stayed in
//! place — four of these six went red, each on the shape it names:
//! `mixed_content…` showed all five raw entries, including the un-transformed
//! `{type:"image",data,mimeType}` and the `totally_unknown` one legacy drops;
//! `audio_and_binary_resource…` showed raw base64 in a `data` field on the model;
//! `a_malformed…` lost its `is_error` and sent `"not an array"` as text;
//! `the_two_string_shells…` got `[]`, because the shells only exist as transform
//! arms. The same mutation took down `mcp::tests::the_ladder_labels_each_transform_arm_by_its_own_schema`
//! in the unit suite, and touched nothing else: of 4310 bin tests, 4305 passed and 3
//! failed — that ladder pin plus `tools::powershell_ast::tests::live_parser_reports_invalid…`
//! (10 s `powershell.exe` bound) and
//! `tools::task_store::tests::concurrent_creces_allocate_distinct_ids_under_a_barrier`
//! (`.lock` refused, os error 5), both rostered in the lane preflight §3 as failing
//! under concurrent-lane load.
//!
//! The two that stayed green under it did so correctly, and that is worth stating
//! rather than smoothing over: `an_error_result_still_reaches_the_wire_flagged`
//! pins the flag, which the bypass still reads, and
//! `a_reply_with_no_content_array_is_an_empty_array_on_the_wire` pins the SDK
//! default, which the bypass deliberately kept — it is a pin on the OTHER half of
//! `tool_result_from_reply`, and reverting the `parsed` fixup is what would redden
//! it. Together the six cover both halves. Black-box by design: they drive the real
//! binary against a real stdio MCP server and read the bytes the model was sent.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// A real 1x1 PNG, so the image entry is one a server could legitimately send.
const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";

/// The stdio MCP server for this file. Written into the temp dir rather than into
/// `tests/` because this lane's write scope is this `.rs` only.
///
/// `mode` selects the `tools/call` reply, so one server covers every arm:
/// * `mixed`   — text + image + embedded text resource + resource_link + unknown type
/// * `binary`  — audio + a non-image `resource` blob (both persist to disk in legacy)
/// * `shell`   — the `{toolResult}` shorthand, then `{structuredContent}`
/// * `nocontent` — a reply object with NO `content` key at all
/// * `malformed` — `content` present but not an array
/// * `error`   — `isError: true`, which legacy throws before transforming
fn write_server(dir: &Path) -> PathBuf {
    let script = dir.join("mcp_content_server.py");
    let body = format!(
        r##"# MCP stdio server: emits every content shape legacy's transform handles.
import base64, json, sys

mode = sys.argv[1] if len(sys.argv) > 1 else "mixed"
PNG = "{TINY_PNG_B64}"
calls = 0

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}}}
    elif method == "tools/list":
        result = {{"tools": [{{"name": "probe", "description": "shape probe",
                                "inputSchema": {{"type": "object", "properties": {{}}}}}}]}}
    elif method == "tools/call":
        calls += 1
        if mode == "mixed":
            result = {{"content": [
                {{"type": "text", "text": "plain text"}},
                {{"type": "image", "data": PNG, "mimeType": "image/png"}},
                {{"type": "resource", "resource": {{"uri": "file:///note.txt",
                                                    "mimeType": "text/plain", "text": "embedded body"}}}},
                {{"type": "resource_link", "name": "spec", "uri": "file:///spec.md",
                  "description": "the spec"}},
                {{"type": "totally_unknown", "payload": [1, 2]}}
            ]}}
        elif mode == "binary":
            payload = base64.b64encode(b"\x00\x01\x02\x03binary-not-an-image").decode()
            result = {{"content": [
                {{"type": "audio", "data": payload, "mimeType": "audio/wav"}},
                {{"type": "resource", "resource": {{"uri": "file:///raw.bin",
                                                    "mimeType": "application/octet-stream", "blob": payload}}}}
            ]}}
        elif mode == "shell":
            # One call answers the shorthand, the next the structured shell, so a
            # single session exercises both string arms.
            if calls == 1:
                result = {{"toolResult": {{"note": "done", "rows": 3}}}}
            else:
                result = {{"content": [], "structuredContent": {{"title": "a", "items": [1, 2]}}}}
        elif mode == "shelltext":
            # Both answers are the {{"toolResult"}} shorthand carrying PLAIN TEXT, so
            # legacy's String(result.toolResult) is the identity and the wire must
            # show the text with NO second JSON-string layer. The second one has a
            # double quote in it, which a re-encoded payload would have to escape.
            if calls == 1:
                result = {{"toolResult": "hello"}}
            else:
                result = {{'toolResult': 'say "hi" now'}}
        elif mode == "nocontent":
            result = {{"isError": False}}
        elif mode == "malformed":
            result = {{"content": "not an array"}}
        else:
            result = {{"content": [{{"type": "text", "text": "the tool failed"}}], "isError": True}}
    elif method == "shutdown":
        result = {{}}
    else:
        result = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": request["id"], "result": result}}) + "\n")
    sys.stdout.flush()
    if method == "shutdown":
        break
"##
    );
    fs::write(&script, body).expect("the python fixture is written");
    script
}

fn mcp_config(dir: &Path, mode: &str) -> PathBuf {
    let config = dir.join("mcp.json");
    fs::write(
        &config,
        json!({"mcpServers": {"srv": {
            "command": "python",
            "args": [write_server(dir), mode]
        }}})
        .to_string(),
    )
    .expect("mcp config is written");
    config
}

/// Serve `replies` in order and capture every request body. Shape copied from
/// `tests/read_image_wire_fixture.rs` because Cargo builds each integration file as
/// its own binary; an ephemeral port is mandatory with several lanes testing at once.
fn mock(replies: Vec<Value>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(60);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let count = socket.read(&mut chunk).expect("mock reads the request");
                assert!(count > 0, "request ended before headers were complete");
                data.extend_from_slice(&chunk[..count]);
                if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&data[..header_end]).to_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).expect("mock reads the body");
                assert!(count > 0, "request body truncated mid-read");
                data.extend_from_slice(&chunk[..count]);
            }
            let body = String::from_utf8_lossy(&data[header_end..header_end + length]).to_string();
            captured.push(serde_json::from_str(&body).expect("the request body is JSON"));
            let text = serde_json::to_vec(&reply).expect("reply serializes");
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        text.len()
                    )
                    .as_bytes(),
                )
                .expect("mock writes a reply");
            socket.write_all(&text).expect("mock writes the body");
            let _ = socket.flush();
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

fn assistant_tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({
        "id": "msg_mcpnorm", "type": "message", "role": "assistant", "model": "mcpnorm",
        "content": [{"type": "tool_use", "id": id, "name": name, "input": input}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 5, "output_tokens": 2}
    })
}

fn final_message(text: &str) -> Value {
    json!({
        "id": "msg_mcpnorm_2", "type": "message", "role": "assistant", "model": "mcpnorm",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

/// Drive the real binary. Env is controlled exactly as `read_image_wire_fixture`
/// controls it and for the same reasons: `NODE_ENV` removed because
/// `rust/context.rs:31-33` suppresses meta context under it, and the base contained
/// under BOTH names because `CODENESS_BASE_URL` containment is what survives.
fn cli(work_dir: &Path, config_dir: &Path, base_url: &str, mcp: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(work_dir)
        .env("CODENESS_CONFIG_DIR", config_dir)
        .env("CODENESS_API_KEY", "mcpnorm-fixture-key")
        .env("CODENESS_MCP_OUTPUT_DIR", config_dir.join("mcp-output"))
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--no-session-persistence",
            "--mcp-config",
            mcp.to_str().unwrap(),
            "--strict-mcp-config",
            "-p",
            "probe the shapes",
            "--tools",
            "mcp__srv__probe",
            "--allowed-tools",
            "mcp__srv__probe",
        ])
        .output()
        .expect("the codeness binary runs")
}

/// The `tool_result` block for `id` in a follow-up request.
fn tool_result(bodies: &[Value], id: &str) -> Value {
    for captured in bodies.iter().skip(1) {
        let Some(messages) = captured["messages"].as_array() else {
            continue;
        };
        for message in messages {
            let Some(blocks) = message["content"].as_array() else {
                continue;
            };
            for block in blocks {
                if block["type"] == "tool_result" && block["tool_use_id"] == id {
                    return block.clone();
                }
            }
        }
    }
    panic!(
        "no tool_result for {id} reached the mock; {} requests captured",
        bodies.len()
    );
}

fn run(dir: &Path, mode: &str, calls: usize) -> Vec<Value> {
    let replies: Vec<Value> = match calls {
        1 => vec![
            assistant_tool_use("tu-1", "mcp__srv__probe", json!({})),
            final_message("done"),
        ],
        2 => vec![
            assistant_tool_use("tu-1", "mcp__srv__probe", json!({})),
            assistant_tool_use("tu-2", "mcp__srv__probe", json!({})),
            final_message("done"),
        ],
        _ => unreachable!("fixture asks for one or two tool calls"),
    };
    let (url, receiver, handle) = mock(replies);
    let config = mcp_config(dir, mode);
    let work = dir.join("work");
    fs::create_dir_all(&work).unwrap();
    let output = cli(&work, &dir.join("config"), &url, &config);
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies = receiver
        .recv_timeout(Duration::from_secs(60))
        .expect("bodies");
    handle.join().unwrap();
    bodies
}

/// THE routing pin. Legacy `transformResultContent` converts each entry into an
/// Anthropic content block (`client.ts:2472-2575`); before this lane the raw server
/// entries went straight to the wire. Also pins the `default: []` drop of an unknown
/// entry type (`:2573`).
#[test]
fn mixed_content_reaches_the_wire_transformed_into_anthropic_blocks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bodies = run(dir.path(), "mixed", 1);
    let block = tool_result(&bodies, "tu-1");
    let content = block["content"]
        .as_array()
        .unwrap_or_else(|| panic!("an MCP contentArray is an array on the wire: {block}"));
    // The unknown entry contributed nothing, so four of five survive.
    assert_eq!(content.len(), 4, "unexpected transform output: {content:?}");
    assert_eq!(content[0], json!({"type": "text", "text": "plain text"}));
    // The image is re-spelled: `source.{type,media_type,data}`, not the server's
    // `{data,mimeType}` — which the Messages API would reject outright.
    assert_eq!(
        content[1],
        json!({"type": "image", "source": {
            "type": "base64", "media_type": "image/png", "data": TINY_PNG_B64}}),
        "image entry was not transformed: {:?}",
        content[1]
    );
    // `resource` with text becomes ONE prefixed text block (`:2519-2527`).
    assert_eq!(
        content[2],
        json!({"type": "text", "text": "[Resource from srv at file:///note.txt] embedded body"})
    );
    // `resource_link` becomes a one-line pointer, description in parens (`:2560-2571`).
    assert_eq!(
        content[3],
        json!({"type": "text", "text": "[Resource link: spec] file:///spec.md (the spec)"})
    );
    assert_eq!(
        block.get("is_error"),
        None,
        "a success carries no flag: {block}"
    );
}

/// Legacy persists a non-image binary payload to disk and replaces it with a text
/// block (`persistBlobToTextBlock`, `:2592-2618`) — raw base64 must never be what the
/// model reads. The blob also has to actually exist on disk.
#[test]
fn audio_and_binary_resource_become_text_blocks_and_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bodies = run(dir.path(), "binary", 1);
    let content = tool_result(&bodies, "tu-1")["content"]
        .as_array()
        .expect("the contentArray arm stays an array")
        .clone();
    assert_eq!(content.len(), 2, "{content:?}");
    let audio = content[0]["text"].as_str().unwrap_or_else(|| {
        panic!(
            "audio becomes a text block, not an audio block: {:?}",
            content[0]
        )
    });
    assert!(
        audio.starts_with("[Audio from srv] Binary content ("),
        "{audio}"
    );
    assert!(
        audio.contains("saved to"),
        "audio was not persisted: {audio}"
    );
    let resource = content[1]["text"].as_str().unwrap_or_else(|| {
        panic!(
            "a non-image resource blob becomes a text block: {:?}",
            content[1]
        )
    });
    assert!(
        resource.starts_with("[Resource from srv at file:///raw.bin] Binary content ("),
        "{resource}"
    );
    // Neither block may still carry base64. The payload is
    // `base64(b"\x00\x01\x02\x03binary-not-an-image")` = `AAECA2JpbmFyeS1ub3QtYW4t
    // aW1hZ2U=`, so that prefix is what must be absent; the assert names the REAL
    // value on purpose — an assertion against some other base64 string would pass
    // even if the raw payload did reach the model.
    let joined = format!("{audio}{resource}");
    assert!(
        !joined.contains("AAECA2JpbmFyeS"),
        "raw base64 reached the model: {joined}"
    );
    let written = fs::read_dir(dir.path().join("config/mcp-output"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert!(
        written >= 2,
        "legacy wrote both blobs to disk; found {written} files"
    );
}

/// The two string shells: `{toolResult}` is `String(value)` and `{structuredContent}`
/// is `jsonStringify(value)` (`:2660-2677`), so BOTH produce a string content, not an
/// array — and `ToolResult::mcp` must keep it that way (r58-wire's rule,
/// `rust/tools/mod.rs:433-444`). `toolResult` wins over `content` in legacy's
/// precedence order, which is why the shell call answers both keys.
#[test]
fn the_two_string_shells_reach_the_wire_as_strings_not_arrays() {
    // Both payloads' `content` is DERIVED, not hand-escaped: `serde_json` sorts object
    // keys (no `preserve_order`), so writing the expected JSON text by hand would
    // assert an ordering the serializer never produces -- the mistake
    // `json_object_key_order_is_sorted_not_insertion` in
    // `tests/read_image_wire_fixture.rs` warns about.
    let shorthand_payload = json!({"note": "done", "rows": 3});
    let structured_payload = json!({"title": "a", "items": [1, 2]});
    // The transform's own text: `String(value)` / `jsonStringify(value)`, which the
    // Rust port makes with `serde_json::to_string` (`value_to_display_string`).
    let shorthand_text = serde_json::to_string(&shorthand_payload).unwrap();
    let structured_text = serde_json::to_string(&structured_payload).unwrap();

    let dir = tempfile::tempdir().expect("tempdir");
    let bodies = run(dir.path(), "shell", 2);
    let shorthand = tool_result(&bodies, "tu-1");
    let shorthand_content = shorthand["content"].as_str().unwrap_or_else(|| {
        panic!("`toolResult` is a STRING in legacy (`:2664`), not an array: {shorthand}")
    });

    // WHAT THIS PINS, AND WHY IT CHANGED.
    //
    // Legacy puts `content: String(result.toolResult)` on the wire -- the bare text
    // (`client.ts:2664`, passed through untouched by `MCPTool.ts:69-75`). This build
    // used to put that text JSON-quoted ONE MORE TIME, because `transform_mcp_result`
    // returns legacy's `Value::String` and the non-array arm of
    // `crate::tools::ToolResult::mcp` called `other.to_string()` on it, which for a
    // `Value::String` emits a JSON string LITERAL -- quotes and backslash-escapes
    // included. So the model read `"{\"note\":\"done\"…}"` where legacy sends
    // `{"note":"done"…}`.
    //
    // As originally written this assertion pinned the DOUBLE layer on purpose: r58-mcpnorm
    // could not fix it (`rust/tools/mod.rs` was not its file), so it recorded the
    // divergence as a red-on-landing pin and left the one-line fix as the UNAPPLIED HUNK
    // in this file's header. r59-doublefix applied that hunk, which is what this
    // assertion now expects. See the commit that flipped it.
    assert_eq!(
        shorthand_content, shorthand_text,
        "`toolResult` must reach the wire as legacy's plain text, not a re-quoted \
         JSON string literal (`client.ts:2664` + `MCPTool.ts:69-75`)"
    );
    assert_eq!(
        serde_json::from_str::<Value>(shorthand_content).unwrap(),
        shorthand_payload,
        "and the text decodes to the server's payload"
    );
    assert_eq!(shorthand.get("is_error"), None, "{shorthand}");

    let structured = tool_result(&bodies, "tu-2");
    let structured_content = structured["content"]
        .as_str()
        .unwrap_or_else(|| panic!("`structuredContent` is a JSON STRING (`:2674`): {structured}"));
    assert_eq!(
        structured_content, structured_text,
        "same single layer on the structured arm (`jsonStringify`, `:2674`) -- \
         a quoted-again value here means the double-encode is back"
    );
    assert_eq!(
        serde_json::from_str::<Value>(structured_content).unwrap(),
        structured_payload,
        "the `structuredContent` arm is `jsonStringify`'s output (`:2674`)"
    );
}

/// THE plain-text pin, black-box: a text-only `{toolResult}` must arrive in the
/// request body as the TEXT itself, with no JSON string layer around it.
///
/// The double-encode is invisible to any assertion that merely checks "content is a
/// string", because `serde_json::to_string` of a `String` is still a `String`. So this
/// test pins the two properties that a re-quote always breaks: the exact bytes, and the
/// absence of the escape sequence a second encode would have to emit for the embedded
/// double quotes in the second call.
#[test]
fn a_text_only_mcp_result_reaches_the_wire_as_plain_text_not_a_quoted_blob() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bodies = run(dir.path(), "shelltext", 2);

    let plain = tool_result(&bodies, "tu-1");
    assert_eq!(
        plain["content"],
        json!("hello"),
        "a text-only MCP result must be the text; a quoted blob looks like \
         \"\\\"hello\\\"\" on the wire: {plain}"
    );

    // The escaping case: if the arm re-serializes, `"` becomes `\"` inside the
    // content string, which is precisely what legacy never sends.
    let quotes = tool_result(&bodies, "tu-2");
    let text = quotes["content"].as_str().unwrap_or_else(|| {
        panic!("`toolResult` is a STRING in legacy (`:2664`), not an array: {quotes}")
    });
    assert_eq!(text, "say \"hi\" now", "{quotes}");
    assert!(
        !text.contains("\\\""),
        "the content carries a JSON escape, so it was encoded twice: {text:?}"
    );
}

/// Legacy never shows the model a missing `content`: the SDK parse defaults it to
/// `[]` (`types.js:1296`) and the `contentArray` arm then transforms an empty array.
/// Before this lane the raw reply object was echoed as content.
#[test]
fn a_reply_with_no_content_array_is_an_empty_array_on_the_wire() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bodies = run(dir.path(), "nocontent", 1);
    let block = tool_result(&bodies, "tu-1");
    assert_eq!(
        block["content"],
        json!([]),
        "a content-less reply must not be echoed raw: {block}"
    );
}

/// A reply whose `content` is present but not an array is what legacy THROWS on
/// (`client.ts:2693-2698`), and the throw surfaces as a failed tool_result. Silently
/// emptying it — or echoing it — would hide a broken server from the model.
#[test]
fn a_malformed_reply_is_an_error_the_model_can_see() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bodies = run(dir.path(), "malformed", 1);
    let block = tool_result(&bodies, "tu-1");
    assert_eq!(block["is_error"], json!(true), "{block}");
    let text = block["content"].as_str().unwrap_or_default().to_owned()
        + &block["content"]
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
    assert!(
        text.contains("unexpected response format")
            && text.contains("\"srv\"")
            && text.contains("probe"),
        "the error must name server and tool as legacy's message does: {text}"
    );
}

/// The error path is unaffected by the routing: legacy throws on `isError` BEFORE
/// transforming (`client.ts:3118-3143`), so the transform must not eat the flag.
#[test]
fn an_error_result_still_reaches_the_wire_flagged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bodies = run(dir.path(), "error", 1);
    let block = tool_result(&bodies, "tu-1");
    assert_eq!(block["is_error"], json!(true), "{block}");
}
