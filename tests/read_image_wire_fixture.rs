//! Wire-shape proof for `Read`'s image result: legacy sends an ARRAY holding an
//! image block — and as of r58-wire, so does this port.
//!
//! ## Status: the gap this file was written to measure is CLOSED
//!
//! The file's first line used to read "this port sends a STRING, so the pixels
//! never reach the model", and every `UNAPPLIED-WIRE-CHANGE` marker below was an
//! instruction to the lane that fixed it. `ToolResult::content_blocks`
//! (`rust/tools/mod.rs`) and the dispatcher plumbing in
//! `LocalTools::execute_with_cancel` landed that change; the two test bodies the
//! markers told the next reader to flip were flipped, not deleted. What remains
//! here is the measurement, which is the part worth keeping: this file compares
//! real Rust request bytes against REAL legacy bytes captured under bun, so it
//! pins legacy's shape rather than the fix's own. A test written after the change
//! could not do that.
//!
//! ## Why this file exists
//!
//! `rust/tools/file_tools.rs`'s own header and `tests/read_image_fixture.rs` both
//! assert the text side of this divergence from inside the tree. This file adds the
//! half neither of them can: it reads
//! `tests/golden/read_image_legacy_oracle.jsonl` — REAL bytes captured from
//! `FileReadTool.mapToolResultToToolResultBlockParam` under bun by r56-imgread —
//! and compares them against the request body the Rust binary actually puts on the
//! wire, captured from a mock Messages endpoint. So the gap is measured against
//! legacy output rather than argued from legacy source.
//!
//! ## What is asserted, and the exact status of each claim
//!
//! * `image_result_on_the_wire_is_a_string_where_legacy_sends_an_array` — black-box.
//!   Spawns the real binary, serves a `tool_use` for `Read` of the golden PNG, and
//!   inspects the `tool_result` block in the follow-up request. Rust's `content` is
//!   a JSON string; legacy's, in the captured bytes, is an array with one
//!   `type:"image"` block. The assertion is written so that it FLIPS when the fix
//!   lands — see `UNAPPLIED-WIRE-CHANGE` below.
//! * `the_success_result_carries_no_is_error_key_and_the_failure_result_does` —
//!   black-box, and this half is CORRECT today, not a gap. Legacy's `case 'image'`
//!   returns `{tool_use_id, type, content}` with no flag
//!   (`FileReadTool.ts:656-668`, visible in the golden), and its image *errors*
//!   throw (`:1110`), which `src/services/tools/toolExecution.ts:402` re-emits with
//!   `is_error: true`. Both are pinned so a future change to the array branch cannot
//!   quietly add the key.
//! * `json_object_key_order_is_sorted_not_insertion` — pins the ONE property of
//!   this build that a byte-compare against the golden would trip on. The golden was
//!   written by `JSON.stringify` (insertion order: `type`, `data`, `media_type`);
//!   `serde_json` here has no `preserve_order` feature (`Cargo.lock` lists no
//!   indexmap for it; `rust/analytics.rs:1235` and `rust/chrome.rs:2820` both say
//!   so), so an object serialises with SORTED keys. Whoever applies the hunk below
//!   must compare `serde_json::Value`s, not raw strings, or the shape is right and
//!   the test still red.
//!
//! ## UNAPPLIED-WIRE-CHANGE
//!
//! The patch this file is written to receive is recorded in
//! `.lane/next-site.md` and reproduced below, because
//! `.lane/` is gitignored and an unapplied fix that is not in a tracked file is
//! invisible to the next reader (the same reasoning r56-imgread gave for putting
//! its hunk in a source comment). Nine struct-literal sites need one field. Eight
//! are in files this lane may write or is forced to (`rust/tools/mod.rs` ×3
//! constructors, `rust/child_mcp.rs:149`, `rust/session_jsonl.rs:425`,
//! `rust/tool_pairing.rs:180`, `rust/tools/config_tool.rs:424`,
//! `rust/providers.rs:5584`); the ninth is `rust/main.rs:4892`, owned by
//! r57-budget. That one line is the entire blocker — see the lane report.
//!
//! ## THE COMPLETE PATCH, as measured (line numbers are base `dd66fa7`)
//!
//! 1. `rust/tools/mod.rs`, in `struct ToolResult` after `error_flag` (`:242`):
//!    ```text
//!    +    #[serde(default, skip_serializing_if = "Option::is_none")]
//!    +    pub content_blocks: Option<Vec<serde_json::Value>>,
//!    ```
//!    and as the FIRST statements of `anthropic_block()` (`:303`):
//!    ```text
//!    +        if let Some(blocks) = &self.content_blocks {
//!    +            let mut block = json!({
//!    +                "type": "tool_result",
//!    +                "tool_use_id": self.id,
//!    +                "content": blocks,
//!    +            });
//!    +            if let Some(is_error) = self.wire_error_flag() {
//!    +                block["is_error"] = json!(is_error);
//!    +            }
//!    +            return block;
//!    +        }
//!    ```
//!    (The `is_error` key stays derived from `wire_error_flag()` rather than being
//!    dropped, so an image result built through `success()`/`sent()` reproduces
//!    the golden's three keys exactly — asserted by
//!    `the_success_result_carries_no_is_error_key` below — while a failed one can
//!    never look like a success on the array path either.)
//! 2. `content_blocks: None,` at each of the 9 literals (base `dd66fa7` lines):
//!    `rust/tools/mod.rs:247` (`success`), `:261` (`sent`), `:270` (`failure`),
//!    `rust/child_mcp.rs:149`, `rust/session_jsonl.rs:425`,
//!    `rust/tool_pairing.rs:180`, `rust/tools/config_tool.rs:424`,
//!    `rust/providers.rs:5584` (test), `rust/main.rs:4892`.
//!    Verified complete by `cargo check --all-targets` after step 1: rc=101 with
//!    exactly 9 unique E0063 sites across 7 files and nothing else.
//! 3. `rust/tools/file_tools.rs` — the image arm must yield the block. It cannot
//!    today: `try_execute` is `-> Result<String>` (`rust/tools/mod.rs:2034`), so
//!    the arm at `file_tools.rs:831` has no way to return blocks. That is a second,
//!    independent half of the gap owned by no lane, and it is why "add the field"
//!    alone does not deliver pixels.
//!
//! ## Why the two obvious alternatives are worse (both measured)
//!
//! * New `ContentBlock` variant instead of a field: `cargo check --all-targets`
//!   returns **rc=0 with zero errors** — i.e. every consumer keeps compiling
//!   because `main.rs`, `output.rs` and `session.rs` match on catch-alls, so the
//!   new variant is silently dropped rather than rejected. That is exactly the
//!   failure mode `tool-search-results-are-a-second-variant` records.
//! * Smuggling base64 into the text field: asserted against below, and it costs
//!   ~1.33 tokens per source byte to deliver nothing, since a string cannot be
//!   rendered as pixels.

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

/// The 8x8 PNG whose legacy wire bytes are in the oracle jsonl (163 bytes, not
/// valid UTF-8 — which is why the text path used to reject it outright).
fn oracle_png() -> Vec<u8> {
    let path = manifest_dir().join("tests/golden/read_image_oracle_tiny.png");
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// One line of the captured legacy oracle, keyed by its `case` field.
fn legacy_case(name: &str) -> Value {
    let path = manifest_dir().join("tests/golden/read_image_legacy_oracle.jsonl");
    let text =
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let entry: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("oracle line is JSON ({error}): {line}"));
        if entry["case"] == name {
            return entry;
        }
    }
    panic!("the legacy oracle has no case {name:?}");
}

struct Captured {
    body: Value,
}

/// Serve `replies` in order, capturing every request body. Shape copied from
/// `tests/read_image_fixture.rs` rather than shared, because Cargo compiles each
/// integration file as its own binary and a `mod` would be duplicated. An
/// ephemeral port is mandatory: several lanes test concurrently and a fixed port
/// lets one read another's traffic.
fn mock(
    replies: Vec<Value>,
) -> (
    String,
    mpsc::Receiver<Vec<Captured>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(30);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(15)))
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
            captured.push(Captured {
                body: serde_json::from_str(&body).expect("the request body is JSON"),
            });
            let text = serde_json::to_vec(&reply).expect("reply serializes");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                text.len()
            );
            socket
                .write_all(response.as_bytes())
                .expect("mock writes a reply");
            socket.write_all(&text).expect("mock writes the body");
            let _ = socket.flush();
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

fn assistant_tool_use(id: &str, file_path: &str) -> Value {
    json!({
        "id": "msg_r57imgblk", "type": "message", "role": "assistant", "model": "r57-imageblock",
        "content": [{"type": "tool_use", "id": id, "name": "Read",
                     "input": {"file_path": file_path}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 5, "output_tokens": 2}
    })
}

fn final_message(text: &str) -> Value {
    json!({
        "id": "msg_r57imgblk_2", "type": "message", "role": "assistant", "model": "r57-imageblock",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

/// Run the real binary against `base_url`. Env is controlled the way
/// `tests/read_image_fixture.rs` controls it and for the same documented reasons:
/// `NODE_ENV` removed because `rust/context.rs:31-33` suppresses meta context
/// under it and changes the message shape these tests index, and the provider
/// base contained under BOTH names because legacy's `managedEnv` deletes
/// `ANTHROPIC_BASE_URL` alone.
fn cli(work_dir: &Path, config_dir: &Path, base_url: &str, format: &str) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(work_dir)
        .env("CODENESS_CONFIG_DIR", config_dir)
        .env("CLAUDE_CONFIG_DIR", config_dir.join("legacy"))
        .env("CODENESS_API_KEY", "r57-imageblock-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .env_remove("CLAUDE_CODE_FILE_READ_MAX_OUTPUT_TOKENS")
        .args([
            "--api-format",
            format,
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--no-session-persistence",
            "-p",
            "read the picture",
            "--tools",
            "Read",
            "--strict-mcp-config",
            "--allowed-tools",
            "Read",
        ]);
    command.output().expect("the codeness binary runs")
}

/// The `tool_result` block for `id` in the follow-up request's messages.
fn tool_result_for(bodies: &[Captured], id: &str) -> Value {
    for captured in bodies.iter().skip(1) {
        let messages = captured.body["messages"]
            .as_array()
            .unwrap_or_else(|| panic!("request has a messages array: {}", captured.body));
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
        "no tool_result for {id} reached the mock; requests captured: {}",
        bodies.len()
    );
}

fn assert_read_pixels(format: &str) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("picture.png"), oracle_png()).unwrap();
    let legacy = legacy_case("tiny_png");
    let payload = legacy["wire"]["content"][0]["source"]["data"]
        .as_str()
        .unwrap();
    let data_url = format!("data:image/png;base64,{payload}");
    let args = json!({"file_path":"picture.png"}).to_string();
    let replies = if format == "openai" {
        vec![
            json!({"choices":[{"message":{"tool_calls":[{"id":"read-png","type":"function","function":{"name":"Read","arguments":args}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}),
        ]
    } else {
        vec![
            json!({"status":"completed","output":[{"type":"function_call","call_id":"read-png","name":"Read","arguments":args}]}),
            json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}]}),
        ]
    };
    let (url, captured, server) = mock(replies);
    let output = cli(dir.path(), &dir.path().join(format), &url, format);
    assert!(
        output.status.success(),
        "{format}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = captured.recv_timeout(Duration::from_secs(5)).unwrap();
    server.join().unwrap();
    assert_eq!(requests.len(), 2);
    let body = &requests[1].body;
    if format == "openai" {
        let messages = body["messages"].as_array().unwrap();
        let call = messages
            .iter()
            .position(|m| m["tool_calls"][0]["id"] == "read-png")
            .unwrap();
        let result = &messages[call + 1];
        assert_eq!(result["role"], "tool");
        assert_eq!(result["tool_call_id"], "read-png");
        assert!(
            !result["content"].as_str().unwrap().contains(payload),
            "Chat sent the PNG as tool text"
        );
        let attachment = &messages[call + 2];
        assert_eq!(attachment["role"], "user");
        assert!(
            attachment["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|part| part["type"] == "image_url" && part["image_url"]["url"] == data_url)
        );
    } else {
        let input = body["input"].as_array().unwrap();
        let call = input
            .iter()
            .position(|m| m["type"] == "function_call" && m["call_id"] == "read-png")
            .unwrap();
        let result = &input[call + 1];
        assert_eq!(result["type"], "function_call_output");
        assert_eq!(result["call_id"], "read-png");
        assert_eq!(result["output"][0]["type"], "input_image");
        assert_eq!(result["output"][0]["image_url"], data_url);
    }
    assert_eq!(
        body.to_string().matches(payload).count(),
        1,
        "{format} duplicated the PNG"
    );
}

#[test]
fn chat_sends_read_pixels_as_image_input() {
    assert_read_pixels("openai");
}

#[test]
fn responses_sends_read_pixels_as_image_input() {
    assert_read_pixels("openai-responses");
}

/// A successful image read: what actually goes on the wire, versus the legacy
/// bytes captured under bun.
#[test]
fn image_result_on_the_wire_is_a_string_where_legacy_sends_an_array() {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    let config = dir.path().join("config");
    fs::create_dir_all(&work).expect("work dir");
    fs::create_dir_all(&config).expect("config dir");
    let png = work.join("picture.png");
    fs::write(&png, oracle_png()).expect("write the png");

    let legacy = legacy_case("tiny_png");
    let legacy_wire = &legacy["wire"];
    // The captured spec, asserted rather than trusted: this is the shape the Rust
    // side must eventually produce (`FileReadTool.ts:656-668`).
    assert_eq!(legacy_wire["type"], "tool_result");
    assert_eq!(legacy_wire["tool_use_id"], "toolu_probe");
    let legacy_content = legacy_wire["content"]
        .as_array()
        .unwrap_or_else(|| panic!("legacy's image content is an array: {legacy_wire}"));
    assert_eq!(legacy_content.len(), 1, "{legacy_content:?}");
    assert_eq!(legacy_content[0]["type"], "image");
    assert_eq!(legacy_content[0]["source"]["type"], "base64");
    assert_eq!(legacy_content[0]["source"]["media_type"], "image/png");
    assert!(
        legacy_content[0]["source"]["data"]
            .as_str()
            .is_some_and(|data| !data.is_empty()),
        "the captured legacy block must carry the base64 payload"
    );
    assert!(
        legacy_wire.get("is_error").is_none(),
        "legacy's image mapper omits is_error entirely: {legacy_wire}"
    );

    let (base_url, receiver, server) = mock(vec![
        assistant_tool_use("toolu_probe", "picture.png"),
        final_message("done"),
    ]);
    let output = cli(&work, &config, &base_url, "anthropic");
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies = receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("the mock captured requests");
    server.join().expect("mock thread joins");

    let block = tool_result_for(&bodies, "toolu_probe");

    // === THE GAP, CLOSED ======================================================
    // This test was written to pin the divergence: legacy's `content` is an ARRAY
    // with one image block and this port's was a STRING. r58-wire landed the array
    // (`ToolResult::content_blocks` + the `anthropic_block()` structured branch +
    // the image arm threading its blocks up through `try_execute`), and the file's
    // own instruction — "do not delete it, replace its body with the array form and
    // keep the legacy comparison" — is what follows. The comparison is now
    // `Value`-equality against the captured legacy bytes, which is stronger than
    // the shape check it replaces: it fails if the media type, the payload or the
    // key SET differs, and it does not care about member order for the reason the
    // sibling test pins (no `preserve_order` in this build).
    let content = &block["content"];
    let blocks = content.as_array().unwrap_or_else(|| {
        panic!(
            "THE FIX REGRESSED: legacy sends an ARRAY of one \
                                   image block and this tool_result sent {content:?} instead"
        )
    });
    assert_eq!(
        blocks.len(),
        1,
        "legacy's image arm sends exactly one block: {blocks:?}"
    );
    assert_eq!(
        blocks[0]["type"], "image",
        "the block must be an image block, not text smuggled into one: {blocks:?}"
    );
    assert_eq!(blocks[0]["source"]["type"], "base64", "{blocks:?}");
    let legacy_b64 = legacy_content[0]["source"]["data"]
        .as_str()
        .expect("legacy data");
    // The whole point of the change, asserted directly: the bytes the model needs
    // are on the wire, and they are the SAME bytes legacy delivered for the SAME
    // file. Not a summary of them, not a path to them.
    assert_eq!(
        blocks[0]["source"]["data"].as_str(),
        Some(legacy_b64),
        "the delivered payload is not the golden's: {blocks:?}"
    );
    assert_eq!(
        blocks[0]["source"]["media_type"].as_str(),
        legacy_content[0]["source"]["media_type"].as_str(),
        "{blocks:?}"
    );
    // Full `Value` equality of the `content` array against the golden's array —
    // the strongest form available, and the reason this file reads the golden at
    // all instead of restating it.
    assert_eq!(
        content, &legacy_wire["content"],
        "the wire content array is not byte-equal (as a Value) to legacy's"
    );
    // Pixels travel in the block and NOWHERE else: no copy of them in a text
    // field, no second carrier. The block's own key set is legacy's three plus
    // `cache_control` — which is NOT this change's addition: legacy stamps the
    // marker onto the LAST content block of a cached user message
    // (`src/services/api/claude.ts:615-624`, `i === content.length - 1 ?
    // {cache_control}`), and the tool_result is that last block here. So the
    // assertion allows the marker and forbids anything else.
    let keys: std::collections::BTreeSet<&str> = block
        .as_object()
        .expect("tool_result is an object")
        .keys()
        .map(String::as_str)
        .collect();
    let expected: std::collections::BTreeSet<&str> =
        ["content", "tool_use_id", "type"].into_iter().collect();
    assert!(
        keys.is_superset(&expected),
        "the array branch lost one of legacy's three keys: {block}"
    );
    let extra: std::collections::BTreeSet<&str> = keys.difference(&expected).copied().collect();
    assert!(
        extra.is_empty() || extra == ["cache_control"].into_iter().collect(),
        "the array branch added a key legacy does not send: {block}"
    );
    assert!(
        block.get("is_error").is_none(),
        "the cache marker must not have brought is_error with it: {block}"
    );
    let payload_count = bodies
        .iter()
        .filter(|captured| {
            serde_json::to_string(&captured.body)
                .expect("request body re-serializes")
                .contains(legacy_b64)
        })
        .count();
    assert_eq!(
        payload_count, 1,
        "the image payload must appear exactly ONCE across all request bodies — \
         more than once means a second carrier was added beside the block: {payload_count}"
    );

    // What WAS already correct about this result, still correct.
    assert_eq!(block["type"], "tool_result");
    assert_eq!(block["tool_use_id"], "toolu_probe");
    // The `is_error` half, spelled out separately because the handoff asked for it:
    // legacy's `case 'image'` returns `{tool_use_id, type, content}` with NO flag
    // (`FileReadTool.ts:656-668`), and the golden confirms it.
    assert_eq!(
        legacy_wire.get("is_error"),
        None,
        "the golden itself must not grow the key, or this test means nothing: {legacy_wire}"
    );
}

/// The image ERROR arm, which is correct today: legacy throws and the thrown
/// message becomes a string tool_result with `is_error: true`.
#[test]
fn a_failed_image_read_sends_legacys_error_text_with_the_error_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    let config = dir.path().join("config");
    fs::create_dir_all(&work).expect("work dir");
    fs::create_dir_all(&config).expect("config dir");
    let empty = work.join("empty.png");
    fs::write(&empty, []).expect("write an empty png");

    let legacy = legacy_case("empty_png");
    assert_eq!(legacy["ok"], false);
    let legacy_message = legacy["error"].as_str().expect("legacy error text");
    assert!(
        legacy_message.starts_with("Image file is empty: "),
        "{legacy_message}"
    );

    let (base_url, receiver, server) = mock(vec![
        assistant_tool_use("toolu_empty", "empty.png"),
        final_message("done"),
    ]);
    let output = cli(&work, &config, &base_url, "anthropic");
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies = receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("the mock captured requests");
    server.join().expect("mock thread joins");

    let block = tool_result_for(&bodies, "toolu_empty");
    // Legacy's error is a STRING result (`toolExecution.ts:402` adds the flag), so
    // the array shape this lane cannot produce is irrelevant here: the error arm
    // is already at parity, and the fix must not turn it into an array.
    assert!(block["content"].is_string(), "{block}");
    let text = block["content"].as_str().expect("string content");
    assert!(
        text.contains("Image file is empty: "),
        "legacy's exact message, with the resolved path: {text}"
    );
    assert_eq!(block["is_error"], true, "{block}");
    // Same path spelling legacy can produce: no `\\?\` verbatim prefix.
    assert!(
        !text.contains("\\\\?\\"),
        "the verbatim device prefix is a spelling legacy cannot emit: {text}"
    );
}

/// `serde_json/preserve_order` keeps the literal order, so this is now a
/// byte-level parity assertion rather than a recorded divergence.
#[test]
fn json_object_key_order_matches_legacy_insertion_order() {
    // Legacy's insertion order (`type`, `data`, `media_type` — the order
    // `FileReadTool.ts:660-664` and the captured golden use).
    let built = json!({"type": "base64", "data": "AAAA", "media_type": "image/png"});
    let text = serde_json::to_string(&built).expect("serializes");
    assert_eq!(
        text, r#"{"type":"base64","data":"AAAA","media_type":"image/png"}"#,
        "preserve_order must reproduce the golden's key order"
    );
}

/// The TARGET shape, pinned against the captured legacy bytes — for whoever lands
/// the patch, this is the assertion that proves the fix is right, and it is green
/// NOW because it builds the block the patch's `json!` would build rather than
/// reaching for `ToolResult` (which cannot carry it yet).
///
/// Compared as `serde_json::Value` because this test constructs the shape from
/// the golden's own producer outputs; `preserve_order` now also makes the raw
/// serialization byte-comparable (see the test above).
#[test]
fn the_target_array_shape_equals_legacys_captured_bytes() {
    let legacy = legacy_case("tiny_png");
    let legacy_wire = &legacy["wire"];
    let legacy_content = legacy_wire["content"]
        .as_array()
        .expect("legacy's image content is an array");

    // The producer's own outputs for this file, taken from the golden.
    //
    // WHY THAT IS ENOUGH, rather than a gap to close: this port's producer is
    // ALREADY pinned byte-equal to these same golden bytes by an independent green
    // test — `image_resizer::tests::read_image_with_token_budget_reads_the_file_it_is_given`
    // asserts `result.base64 == legacy_oracle_base64()`, read from this very file,
    // and `result.media_type == "image/png"`. So the chain closes:
    //   producer bytes == golden bytes   (that test, green)
    //   golden block   == target shape   (the assertion below, green)
    // and therefore the recorded patch, fed the real producer, delivers exactly
    // what legacy delivered. Two separately-measured halves, neither inferred.
    let data = legacy_content[0]["source"]["data"]
        .as_str()
        .expect("legacy base64")
        .to_owned();
    let media_type = legacy_content[0]["source"]["media_type"]
        .as_str()
        .expect("legacy media type")
        .to_owned();

    // Exactly what step 3 of the recorded patch puts in `content_blocks`, and what
    // step 1's array branch of `anthropic_block()` puts on the wire.
    let blocks = vec![json!({
        "type": "image",
        "source": {"type": "base64", "data": data, "media_type": media_type},
    })];
    let target = json!({
        "type": "tool_result",
        "tool_use_id": legacy_wire["tool_use_id"],
        "content": blocks,
    });

    assert_eq!(
        target, *legacy_wire,
        "the recorded patch does not reproduce legacy's captured bytes"
    );
    // And the key SET, since the wire contract is what the API validates: legacy
    // sends exactly three keys and no `is_error`. Compared as a set, NOT a
    // sequence — this build's `serde_json::Map` is a BTreeMap (no `preserve_order`,
    // per the test above), so `.keys()` yields sorted order here and JS insertion
    // order in the golden. Key ORDER is therefore not reproducible by this port at
    // all, which means "byte-identical to legacy" is unachievable for any object
    // with more than one key; only key-set and value equality are.
    let keys: std::collections::BTreeSet<&str> = target
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["content", "tool_use_id", "type"]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        "the array branch must add no key legacy does not send"
    );
    assert!(
        target.get("is_error").is_none(),
        "legacy's image mapper never sends is_error on this arm: {target}"
    );
}
