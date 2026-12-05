//! Lane r81 / NOTEBOOK — `NotebookEdit` must not change a notebook's encoding.
//!
//! ## The bug this pins
//!
//! `rust/tools/notebook.rs` was encoding-ASYMMETRIC. It read through
//! `Workspace::read_utf8`, which (after the r80 lane) decodes UTF-16LE **and**
//! UTF-16BE as well as UTF-8, and it wrote with `fs::write(&path, &updated)`,
//! which is UTF-8 unconditionally. So a UTF-16 notebook decoded successfully and
//! would have been written back as UTF-8 — silently corrupting it.
//!
//! The only thing that stopped that corruption was an accident: `FF FE` decodes
//! to `U+FEFF`, `Json::parse` refuses a leading BOM, and the user got
//! `Notebook is not valid JSON.` with the file untouched. Remove the accident —
//! e.g. by stripping the BOM so parsing succeeds — and the file is destroyed.
//!
//! The fix makes the round trip correct instead of relying on the accident: the
//! encoding is detected, the JSON body is parsed without its BOM, and the
//! re-serialised document is re-encoded in the SAME encoding with the BOM put
//! back. Every test below therefore asserts on **bytes on disk**, not on the
//! message the model sees.
//!
//! ## Legacy oracle, re-read from this checkout
//!
//! `NotebookEditTool.call` reads through `readFileSyncWithMetadata`
//! (`NotebookEditTool.ts:324-325`), which returns the text AND the detected
//! encoding, and writes with
//! `writeTextContent(fullPath, updatedContent, encoding, lineEndings)`
//! (`:432`). `writeTextContent` re-encodes (`src/utils/file.ts:84-98`). Legacy is
//! symmetric for exactly the two encodings it detects; this port is symmetric for
//! three, because its reader also recognises `FE FF`.
//!
//! ## BOM
//!
//! Legacy's notebook path never meets a BOM at parse time twice over: its Read
//! strips a leading BOM (`readFileInRange.ts:138`) and its cached parser strips
//! one itself (`stripBOM`, `src/utils/jsonRead.ts:14-16`, called from
//! `src/utils/json.ts:33`). Measured under bun 1.4.0 with the real modules:
//!
//! ```text
//! [u16]  safeParseJSON (validateInput :252) -> parsed
//! [u16]  jsonParse     (call :333)       -> THROW "JSON Parse error: Unrecognized token '\u{FEFF}'"
//! [u8bom] edited bytes first 3: ef bb bf
//! ```
//!
//! So legacy strips the BOM for parsing and its writer keeps it on disk — which
//! is the same lossless pair implemented here. (Its notebook `call` path still
//! throws on a BOM'd notebook because it uses the un-stripped `jsonParse`, i.e.
//! legacy refuses those files rather than corrupting them. This port edits them,
//! and neither corrupts.)
//!
//! ## Isolation
//!
//! `tempfile::tempdir()` returns `Os { code: 5, PermissionDenied }` on this host
//! (measured by the r80 lanes and again here), so nothing in this file uses it.
//! Every fixture lives under `<manifest>/target/lane-r81-notebook/<test>` and is
//! removed when the [`Fixture`] guard drops — deliberately NOT under `%TEMP%` and
//! deliberately not a `tempfile` dir inside the checkout either.

use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const BOM: char = '\u{feff}';

/// A per-test directory under `target/lane-r81-notebook`, removed on drop.
///
/// `std::fs::create_dir_all` rather than `tempfile`: see the module docs. The
/// name is derived from the test name plus a process-wide counter so two tests
/// can never share a directory even when run in parallel.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(test: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lane-r81-notebook");
        fs::create_dir_all(&base).expect("the fixture root under target/");
        let root = base.join(format!(
            "{test}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("a per-test fixture dir");
        Self { root }
    }

    /// The project root the CLI runs in, plus the config/home dirs it insists on.
    fn work(&self) -> PathBuf {
        for name in ["project", "config", "legacy", "home"] {
            fs::create_dir_all(self.root.join(name)).expect("fixture dir");
        }
        self.root.join("project")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Best effort: a leaked fixture dir under target/ is harmless, a panicking
        // Drop is not.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A canonical `.ipynb` in the exact shape `Json::to_string_indent(1)` emits —
/// one-space indent, objects always expanded, LF endings, no trailing newline —
/// so a no-op edit can be asserted byte for byte. Re-derived from what the tool
/// actually writes, not hand-formatted: the first draft of this fixture had
/// `metadata` inline and the control test caught the difference, which is exactly
/// what a byte-identity control is for.
const CANONICAL: &str = r#"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "intro",
   "metadata": {},
   "source": "hello"
  },
  {
   "cell_type": "code",
   "id": "code-1",
   "metadata": {},
   "source": "print(1)",
   "execution_count": 3,
   "outputs": []
  }
 ],
 "metadata": {
  "language_info": {
   "name": "python"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}"#;

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent dir");
    }
    fs::write(path, bytes).expect("write fixture file");
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read fixture bytes")
}

/// UTF-16LE with the `FF FE` marker legacy detects (`fileRead.ts:33-35`).
fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    bytes
}

fn hex(bytes: &[u8], count: usize) -> String {
    bytes
        .iter()
        .take(count)
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Decode UTF-16LE bytes the way `Workspace::read_utf8` does — the WHOLE buffer,
/// marker included, so the result starts with `U+FEFF` exactly as the tool's own
/// decoded text does. Asserting the marker separately keeps the "still UTF-16LE"
/// claim visible in the failure message instead of hiding it in a decode error.
fn decode_utf16le(bytes: &[u8]) -> String {
    assert_eq!(
        &bytes[..2],
        &[0xff, 0xfe],
        "the file must still be UTF-16LE (first bytes were {})",
        hex(bytes, 4)
    );
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let text = String::from_utf16(&units).expect("valid UTF-16LE");
    assert!(
        text.starts_with(BOM),
        "`FF FE` must decode to a leading U+FEFF, got {:?}",
        text.chars().take(2).collect::<String>()
    );
    text
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type":"tool_use", "id":id, "name":name, "input":input})
}

fn calls(blocks: Vec<Value>) -> Value {
    json!({"content": blocks, "stop_reason": "tool_use"})
}

fn done() -> Value {
    json!({"content":[{"type":"text", "text":"done"}], "stop_reason":"end_turn"})
}

/// Serve `replies` in order over loopback, capturing each request body.
fn provider(replies: Vec<Value>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests: Vec<Value> = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "fixture provider timed out");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept failed: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 8192];
            let end = loop {
                let count = socket.read(&mut buffer).expect("read the request");
                assert!(count > 0, "request ended before headers were complete");
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap_or("0")
                .trim()
                .parse()
                .unwrap_or(0);
            while bytes.len() < end + length {
                let count = socket.read(&mut buffer).expect("read the request body");
                assert!(count > 0, "request body truncated");
                bytes.extend_from_slice(&buffer[..count]);
            }
            requests.push(serde_json::from_slice(&bytes[end..end + length]).expect("request JSON"));
            let body = reply.to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write reply");
        }
        requests
    });
    (url, server)
}

/// Run the real binary with the environment reduced to what it needs; inherited
/// `HOME`/`CLAUDE_CONFIG_DIR` would leak the operator's settings into a fixture
/// that asserts on tool behaviour.
fn cli(root: &Path, url: &str, prompt: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in [
        "PATH",
        "PATHEXT",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "COMSPEC",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CODENESS_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("CODENESS_API_KEY", "notebook-lane-r81-fixture-key")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "false")
        .env("API_TIMEOUT_MS", "5000")
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            "claude-sonnet-4-6",
            "--system-prompt",
            "Fixture system",
            "--allowed-tools",
            "Read,NotebookEdit",
            "-p",
            "--max-turns",
            "20",
            "--no-session-persistence",
            "--",
            prompt,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.output().expect("the codeness binary runs")
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The `tool_result` block for `id`, scanning every captured request: a result
/// reaches the provider on the request AFTER the one that asked for it.
fn result<'a>(requests: &'a [Value], id: &str) -> &'a Value {
    for body in requests {
        for message in body["messages"].as_array().into_iter().flatten() {
            for block in message["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_result" && block["tool_use_id"] == id {
                    return block;
                }
            }
        }
    }
    panic!(
        "no tool_result for {id}; captured requests: {}",
        requests.len()
    )
}

fn content(requests: &[Value], id: &str) -> String {
    result(requests, id)["content"]
        .as_str()
        .unwrap_or_else(|| panic!("tool result {id} is not text: {}", result(requests, id)))
        .to_owned()
}

fn is_error(requests: &[Value], id: &str) -> bool {
    result(requests, id)["is_error"].as_bool().unwrap_or(false)
}

/// `Read` then `NotebookEdit` one cell, and return the captured requests.
///
/// Every case in this file needs the same three turns because `NotebookEdit`
/// requires a prior `Read` snapshot; keeping the shape in one place means a test
/// only states the fixture and the edit it cares about.
fn read_then_edit(work: &Path, relative: &str, cell_id: &str, new_source: &str) -> Vec<Value> {
    let (url, server) = provider(vec![
        calls(vec![tool_use(
            "r-book",
            "Read",
            json!({"file_path": relative}),
        )]),
        calls(vec![tool_use(
            "e-book",
            "NotebookEdit",
            json!({
                "notebook_path": work.join(relative).to_string_lossy(),
                "cell_id": cell_id,
                "new_source": new_source,
            }),
        )]),
        done(),
    ]);
    let output = cli(work, &url, "read the notebook then edit a cell");
    success(&output);
    let requests = server.join().expect("provider thread");
    // A refused Read would make the edit fail for the wrong reason, so surface it
    // here rather than letting the assertion below mis-describe it.
    assert!(
        !is_error(&requests, "r-book"),
        "the Read turn must succeed first: {}",
        content(&requests, "r-book")
    );
    requests
}

// ─── (1) an ordinary UTF-8 notebook round-trips ─────────────────────────────

/// The baseline the fix must not disturb: a plain UTF-8 notebook is edited and
/// stays UTF-8, with the edit on disk and the model's own success sentence.
#[test]
fn a_utf8_notebook_round_trips_as_utf8() {
    let fixture = Fixture::new("utf8-roundtrip");
    let work = fixture.work();
    write(&work.join("plain.ipynb"), CANONICAL.as_bytes());

    let requests = read_then_edit(&work, "plain.ipynb", "code-1", "print(2)");

    assert!(
        !is_error(&requests, "e-book"),
        "a UTF-8 notebook must be editable: {}",
        content(&requests, "e-book")
    );
    assert_eq!(
        content(&requests, "e-book"),
        "Updated cell code-1 with print(2)"
    );

    let bytes = read(&work.join("plain.ipynb"));
    assert_eq!(
        bytes.first(),
        Some(&b'{'),
        "a UTF-8 notebook must not gain a BOM: {}",
        hex(&bytes, 4)
    );
    let text = String::from_utf8(bytes).expect("still valid UTF-8");
    assert!(text.contains("\"source\": \"print(2)\""), "{text}");
    assert!(
        !text.contains("\"source\": \"print(1)\""),
        "the edit did not reach the file: {text}"
    );
    // Re-serialised, not spliced: object key order survives
    // (`JSON.stringify(notebook, null, 1)`).
    assert!(
        text.find("\"cell_type\"").unwrap() < text.find("\"id\"").unwrap(),
        "{text}"
    );
}

// ─── (2) a UTF-16LE notebook survives the edit as UTF-16LE ──────────────────

/// The headline case. Before the fix this file decoded (so it was no longer
/// unreadable) and the write was `fs::write`, i.e. UTF-8 — the notebook would
/// have been silently rewritten in a different encoding once the accidental
/// `serde_json` BOM rejection stopped covering for it.
///
/// Legacy writes it back in the encoding it detected:
/// `writeTextContent(fullPath, updatedContent, encoding, lineEndings)`
/// (`NotebookEditTool.ts:432`), `writeTextContent` re-encodes (`file.ts:84-98`).
#[test]
fn a_utf16le_notebook_with_a_bom_is_still_utf16le_after_an_edit() {
    let fixture = Fixture::new("utf16le-roundtrip");
    let work = fixture.work();
    let target = work.join("wide.ipynb");
    // `utf16le` already emits `FF FE`, which decodes to the leading `U+FEFF`; no
    // extra `BOM` here or the fixture would carry two markers.
    write(&target, &utf16le(CANONICAL));

    let requests = read_then_edit(&work, "wide.ipynb", "code-1", "print(2)");

    assert!(
        !is_error(&requests, "e-book"),
        "a UTF-16LE notebook must be editable: {}",
        content(&requests, "e-book")
    );
    assert_eq!(
        content(&requests, "e-book"),
        "Updated cell code-1 with print(2)"
    );

    let bytes = read(&target);
    assert_eq!(
        &bytes[..2],
        &[0xff, 0xfe],
        "the file must still be UTF-16LE, not rewritten as UTF-8 (first bytes: {})",
        hex(&bytes, 4)
    );
    // A UTF-8 rewrite would show up as ASCII here: `{` then `\n`, no NUL bytes.
    assert_eq!(
        bytes.len() % 2,
        0,
        "a UTF-16LE document has an even byte count, got {}",
        bytes.len()
    );
    let text = decode_utf16le(&bytes);
    assert!(text.starts_with(BOM), "the BOM must be preserved: {text:?}");
    assert!(text.contains("\"source\": \"print(2)\""), "{text}");
    assert!(
        !text.contains("\"source\": \"print(1)\""),
        "the edit did not reach the file: {text}"
    );
    // The stale U+FEFF-free body must parse: the corruption check that matters is
    // that the document is still a notebook, not merely non-empty.
    let parsed: Value = serde_json::from_str(text.trim_start_matches(BOM))
        .expect("the written UTF-16LE notebook is still valid JSON");
    assert_eq!(parsed["cells"][1]["source"], "print(2)");
}

// ─── (3) a surrogate pair survives ─────────────────────────────────────────

/// `String::from_utf16` turns a surrogate PAIR into one `char` and refuses a
/// lone surrogate, so a non-BMP code point is the case where a decoder that
/// counts UTF-16 units and a decoder that counts scalars disagree. The emoji is
/// in a cell the edit does not touch, so a byte-level mangling anywhere in the
/// document would show up as a changed neighbour.
#[test]
fn a_utf16le_notebook_keeps_a_non_bmp_character_across_the_edit() {
    let fixture = Fixture::new("utf16le-surrogate");
    let work = fixture.work();
    let target = work.join("emoji.ipynb");
    let notebook = CANONICAL.replace("hello", "hello 😀 🎉");
    write(&target, &utf16le(&notebook));

    let requests = read_then_edit(&work, "emoji.ipynb", "code-1", "print(2)");

    assert!(
        !is_error(&requests, "e-book"),
        "{}",
        content(&requests, "e-book")
    );
    let bytes = read(&target);
    let text = decode_utf16le(&bytes);
    assert!(
        text.contains("hello 😀 🎉"),
        "the non-BMP characters must survive intact: {text:?}"
    );
    // One scalar value each, not two surrogate halves and not replacement chars.
    assert_eq!(
        text.matches('😀').count(),
        1,
        "the emoji must be one scalar value: {text:?}"
    );
    assert!(
        !text.contains('\u{fffd}'),
        "no replacement characters: {text:?}"
    );
    assert!(text.contains("\"source\": \"print(2)\""), "{text}");
    let parsed: Value = serde_json::from_str(text.trim_start_matches(BOM))
        .expect("the written notebook is still valid JSON");
    assert_eq!(parsed["cells"][0]["source"], "hello 😀 🎉");
    assert_eq!(parsed["cells"][1]["source"], "print(2)");
}

// ─── (4) a BOM must not be a JSON error ────────────────────────────────────

/// The BOM fix, stated as its own case. `Json::parse` rejects a leading
/// `U+FEFF`, so before the fix every BOM'd notebook — UTF-8 `EF BB BF` as well as
/// UTF-16 — died on `Notebook is not valid JSON.` even though the bytes are
/// perfectly good JSON with a marker in front.
///
/// Legacy strips the marker before parsing (`stripBOM` in
/// `src/utils/jsonRead.ts:14-16`, used by `src/utils/json.ts:33`) and keeps it on
/// disk, which is what is asserted here: parse OK, marker still there.
#[test]
fn a_utf8_notebook_with_a_bom_parses_and_keeps_its_marker() {
    let fixture = Fixture::new("utf8-bom");
    let work = fixture.work();
    let target = work.join("bom.ipynb");
    write(&target, format!("{BOM}{CANONICAL}").as_bytes());
    assert_eq!(
        hex(&read(&target), 3),
        "ef bb bf",
        "fixture precondition: a UTF-8 BOM on disk"
    );

    let requests = read_then_edit(&work, "bom.ipynb", "code-1", "print(2)");

    let message = content(&requests, "e-book");
    assert!(
        !is_error(&requests, "e-book"),
        "a BOM'd notebook must parse, not report a JSON error: {message}"
    );
    assert!(
        !message.contains("Notebook is not valid JSON."),
        "the pre-fix refusal leaked into the result: {message}"
    );
    assert_eq!(message, "Updated cell code-1 with print(2)");

    let bytes = read(&target);
    assert_eq!(
        hex(&bytes, 3),
        "ef bb bf",
        "the UTF-8 BOM must be preserved on write (got {})",
        hex(&bytes, 4)
    );
    let text = String::from_utf8(bytes).expect("valid UTF-8");
    assert_eq!(text.matches(BOM).count(), 1, "exactly one BOM: {text:?}");
    assert!(text.contains("\"source\": \"print(2)\""), "{text}");
    let parsed: Value = serde_json::from_str(text.trim_start_matches(BOM))
        .expect("the written notebook is still valid JSON");
    assert_eq!(parsed["cells"][1]["source"], "print(2)");
}

/// The same for UTF-16LE, where the BOM is also the encoding marker: stripping it
/// would change what the file IS, not just how it parses.
#[test]
fn a_utf16le_notebook_with_a_bom_parses_instead_of_reporting_invalid_json() {
    let fixture = Fixture::new("utf16le-bom-parse");
    let work = fixture.work();
    let target = work.join("wide-bom.ipynb");
    write(&target, &utf16le(CANONICAL));

    let requests = read_then_edit(&work, "wide-bom.ipynb", "intro", "world");
    let message = content(&requests, "e-book");
    assert!(
        !is_error(&requests, "e-book"),
        "a BOM'd UTF-16LE notebook must parse: {message}"
    );
    assert!(
        !message.contains("Notebook is not valid JSON."),
        "the pre-fix refusal leaked into the result: {message}"
    );
    let text = decode_utf16le(&read(&target));
    assert_eq!(text.matches(BOM).count(), 1, "exactly one BOM: {text:?}");
    assert!(text.contains("\"source\": \"world\""), "{text}");
}

// ─── (5) control: a no-op edit is byte-identical ───────────────────────────

/// The control the fix has to pass to be credible: editing a cell to the value it
/// already has must leave an ordinary UTF-8 notebook byte-for-byte unchanged.
///
/// This is what proves the encoding/BOM machinery added nothing to the common
/// case — no BOM invented, no line endings rewritten, no trailing byte added. The
/// fixture is exactly `Json::to_string_indent(1)`'s output, which is also the
/// shape legacy writes (`JSON.stringify(notebook, null, 1)`).
///
/// The no-op targets the MARKDOWN cell on purpose. `EditMode::Replace` on a code
/// cell deliberately resets `execution_count` and clears `outputs`
/// (`NotebookEditTool.ts:420-424`), so a code-cell no-op is not byte-identical by
/// design and would test the wrong thing.
#[test]
fn a_no_op_edit_leaves_a_utf8_notebook_byte_identical() {
    let fixture = Fixture::new("utf8-noop");
    let work = fixture.work();
    let target = work.join("same.ipynb");
    write(&target, CANONICAL.as_bytes());
    let before = read(&target);

    let requests = read_then_edit(&work, "same.ipynb", "intro", "hello");

    assert!(
        !is_error(&requests, "e-book"),
        "a no-op edit is still a successful edit: {}",
        content(&requests, "e-book")
    );
    let after = read(&target);
    assert_eq!(
        after,
        before,
        "a no-op edit changed the bytes: before {} / after {}",
        hex(&before, 16),
        hex(&after, 16)
    );
    assert_eq!(
        String::from_utf8(after).unwrap(),
        CANONICAL,
        "and changed nothing about the text either"
    );
}
