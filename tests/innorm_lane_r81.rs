//! # r81 / LANE-INNORM — the tool-input pre-pass at the provider funnel
//!
//! Legacy applies two input pre-passes to model-authored tool inputs before any
//! tool sees them, inside `normalizeToolInput` (`src/utils/api.ts:566`), which
//! `normalizeContentFromAPI`'s `tool_use` arm calls (`src/utils/messages.ts:2651`,
//! `:2704`):
//!
//! | arm | legacy | what it does |
//! |---|---|---|
//! | `Edit` | `api.ts:622-645` → `FileEditTool/utils.ts:581-657` | wraps the single-`old_string` schema into `edits[0]`, then strips trailing whitespace from `new_string` (except `.md`/`.mdx`) and, only when `old_string` is NOT found verbatim, de-sanitizes `<fnr>`-style tokens in both strings |
//! | `Write` | `api.ts:646-660` | strips trailing whitespace from `content`, except `.md`/`.mdx`; no file read |
//!
//! This port had neither (`grep -c 'normalize_file_edit' rust/` was 0 before this
//! lane), so `Write` wrote exactly what the model sent and an `Edit` whose
//! `new_string` carried trailing whitespace kept it.
//!
//! ## Why these tests drive the real binary
//!
//! `Cargo.toml` declares `[[bin]] codeness` and no `[lib]`, so an integration
//! test cannot call `providers::normalize_provider_tool_input` directly. The
//! stronger assertion is the one below anyway: the pre-pass sits at the funnel
//! where a provider `tool_use` becomes a `ToolCall`, and the decisive evidence
//! that it ran is **what the model's own `tool_use` block looks like on the next
//! request**. That block is rendered from `ToolCall.input` (the
//! `ContentBlock::ToolUse` encoder in `rust/providers.rs`), so [`tool_input`]
//! observes the post-funnel value directly — not a proxy for it. Every assertion
//! is therefore made against the transform's OUTPUT, with the bytes on disk as a
//! second, user-visible witness.
//!
//! Both funnel sites are covered: the non-streaming one (`push_call`, reached by
//! the default text output format) and the streamed one (`RichStream::finish`,
//! reached with `--output-format stream-json`). See
//! [`the_streamed_funnel_applies_the_same_pre_pass`].
//!
//! ## The inertness question, answered by a test
//!
//! `.loop/r80-lanes/WORKSPACE/REPORT.md` §7 inferred that the pre-pass is inert
//! for this port's schema, because `edits.length === 0` early-returns
//! (`FileEditTool/utils.ts:591`) and the shipped schema has no `edits`. That
//! inference is **wrong**: the `Edit` arm CONSTRUCTS the one-element array before
//! calling (`api.ts:629-635`), so `edits.length` is 1. Measured under bun 1.4.0,
//! handing the raw model input straight to `normalizeFileEditInput` throws
//! `TypeError: undefined is not an object (evaluating 'e.length')`. The pre-pass
//! is **live**; [`the_pre_pass_is_live_for_the_shipped_single_old_string_schema`]
//! is the test that says so, and it fails if the transform is removed.
//!
//! ## Deliberate divergence from legacy's literal implementation
//!
//! Legacy decides both `includes()` tests against `readFileSyncCached` content,
//! which is CRLF-normalised (`src/utils/fileRead.ts:94`). A needle carrying a raw
//! `\r\n` therefore never matches, so the de-sanitize branch is skipped and the
//! token survives — measured: `"line one\r\nresult: <fnr>"` comes back with
//! `<fnr>` intact while the identical LF needle is de-sanitized. This port
//! compares in the file's own normalised view (the edit path's view,
//! `FileEditTool.ts:214`) and normalises the needle the same way, so the token
//! still gets fixed. [`a_crlf_needle_is_still_desanitized_in_the_files_own_view`]
//! pins that divergence: it FAILS against a verbatim port.
//!
//! ## Fixture isolation
//!
//! `tempfile::tempdir()` is `PermissionDenied` outside this checkout on this host,
//! so every fixture lives under `target/lane-r81-innorm/` (never under `%TEMP%`,
//! which would break git-detection tests) and is removed when the guard drops.
//! No network, no real provider: a loopback HTTP server answers each request from
//! a scripted reply list.

use serde_json::{Value, json};
use std::{
    fs,
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

// ─── fixtures ───────────────────────────────────────────────────────────────

/// A per-test directory under `target/lane-r81-innorm`, inside the checkout.
fn fixture_dir() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lane-r81-innorm");
    fs::create_dir_all(&root).expect("the fixture root under target/");
    tempfile::Builder::new()
        .prefix("innorm-r81-")
        .tempdir_in(&root)
        .expect("a temp dir under target/lane-r81-innorm")
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).expect("parent dir");
    fs::write(path, bytes).expect("write fixture file");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read fixture file")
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

fn accept_once(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(30);
    let socket = loop {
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
    socket
}

fn read_request(socket: &mut TcpStream) -> Value {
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
    serde_json::from_slice(&bytes[end..end + length]).expect("request JSON")
}

fn reply(socket: &mut TcpStream, content_type: &str, body: &str) {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("write reply");
}

/// Serve `replies` in order, capturing every request body the CLI sends.
fn provider(replies: Vec<Value>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests: Vec<Value> = Vec::new();
        for body in replies {
            let mut socket = accept_once(&listener);
            requests.push(read_request(&mut socket));
            reply(&mut socket, "application/json", &body.to_string());
        }
        requests
    });
    (url, server)
}

/// As [`provider`], but serves pre-rendered SSE bodies instead of JSON replies.
fn sse_provider(replies: Vec<String>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests: Vec<Value> = Vec::new();
        for body in replies {
            let mut socket = accept_once(&listener);
            requests.push(read_request(&mut socket));
            reply(&mut socket, "text/event-stream", &body);
        }
        requests
    });
    (url, server)
}

/// One Anthropic SSE turn that asks for a single tool call.
fn sse_tool_turn(id: &str, name: &str, input: &Value) -> String {
    let arguments = input.to_string();
    let mut body = String::new();
    body.push_str(&format!(
        "event: message_start\ndata: {}\n\n",
        json!({"type":"message_start","message":{"id":"msg_r81","role":"assistant","content":[],"usage":{"input_tokens":5,"output_tokens":0}}})
    ));
    body.push_str(&format!(
        "event: content_block_start\ndata: {}\n\n",
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}})
    ));
    body.push_str(&format!(
        "event: content_block_delta\ndata: {}\n\n",
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":arguments}})
    ));
    body.push_str(
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    );
    body.push_str(&format!(
        "event: message_delta\ndata: {}\n\n",
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}})
    ));
    body.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
    body
}

/// One Anthropic SSE turn that ends the conversation with text.
fn sse_text_turn(text: &str) -> String {
    let mut body = String::new();
    body.push_str(&format!(
        "event: message_start\ndata: {}\n\n",
        json!({"type":"message_start","message":{"id":"msg_r81b","role":"assistant","content":[],"usage":{"input_tokens":5,"output_tokens":0}}})
    ));
    body.push_str(&format!(
        "event: content_block_start\ndata: {}\n\n",
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})
    ));
    body.push_str(&format!(
        "event: content_block_delta\ndata: {}\n\n",
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}})
    ));
    body.push_str(
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    );
    body.push_str(&format!(
        "event: message_delta\ndata: {}\n\n",
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}})
    ));
    body.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
    body
}

/// Run the real binary with an environment reduced to what the process needs.
fn cli(root: &Path, url: &str, prompt: &str, extra_args: &[&str]) -> Output {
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
        .env("CODENESS_API_KEY", "innorm-lane-r81-key")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .env("ENABLE_TOOL_SEARCH", "false")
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
            "Read,Edit,Write",
            "-p",
            "--max-turns",
            "20",
            "--no-session-persistence",
        ])
        .args(extra_args)
        .args(["--", prompt])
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

fn project(dir: &tempfile::TempDir) -> PathBuf {
    let root = dir.path().to_path_buf();
    for name in ["project", "config", "legacy", "home"] {
        fs::create_dir_all(root.join(name)).expect("fixture dir");
    }
    root.join("project")
}

/// The `tool_use` block with `id`, as the CLI sent it BACK to the provider.
///
/// This block is rendered from `ToolCall.input`, i.e. from the value the funnel
/// produced, so it is the funnel's output observed directly rather than inferred
/// from a side effect.
fn tool_input<'a>(requests: &'a [Value], id: &str) -> &'a Value {
    for body in requests {
        for message in body["messages"].as_array().into_iter().flatten() {
            for block in message["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_use" && block["id"] == id {
                    return &block["input"];
                }
            }
        }
    }
    panic!(
        "the CLI never replayed tool_use {id}; captured requests: {}",
        requests.len()
    )
}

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

fn result_text(requests: &[Value], id: &str) -> String {
    result(requests, id)["content"]
        .as_str()
        .unwrap_or_else(|| panic!("tool result {id} is not text"))
        .to_owned()
}

fn is_error(requests: &[Value], id: &str) -> bool {
    result(requests, id)["is_error"].as_bool().unwrap_or(false)
}

// ─── 1. liveness: the pre-pass DOES apply to the shipped schema ─────────────

/// DISCRIMINATES. The r80 report inferred this pre-pass is inert for the shipped
/// single-`old_string` schema; it is not. `api.ts:629-635` builds the
/// one-element `edits` array itself, so `normalizeFileEditInput`'s
/// `edits.length === 0` early return (`FileEditTool/utils.ts:591`) never fires.
///
/// Two independent witnesses that the transform ran on this port's schema:
/// the replayed `tool_use` input (the funnel's output) and the file on disk.
#[test]
fn the_pre_pass_is_live_for_the_shipped_single_old_string_schema() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("live.rs"), b"fn main() {}\n");

    let (url, server) = provider(vec![
        calls(vec![tool_use(
            "r-live",
            "Read",
            json!({"file_path":"live.rs"}),
        )]),
        calls(vec![tool_use(
            "e-live",
            "Edit",
            json!({
                "file_path":"live.rs",
                "old_string":"fn main() {}",
                "new_string":"fn main() {   \n    let x = 1;  \n}"
            }),
        )]),
        done(),
    ]);
    let output = cli(&work, &url, "edit the rust file", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-live"),
        "{}",
        result_text(&requests, "e-live")
    );
    // The funnel's output, as replayed to the provider: trailing spaces gone,
    // interior indentation untouched.
    let replayed = tool_input(&requests, "e-live");
    assert_eq!(
        replayed["new_string"], "fn main() {\n    let x = 1;\n}",
        "the pre-pass did not strip new_string — it is INERT for the shipped schema: {replayed}"
    );
    // No key was added or dropped: the transform edits values in place.
    assert_eq!(
        replayed.as_object().unwrap().keys().count(),
        3,
        "unexpected keys in replayed input: {replayed}"
    );
    assert_eq!(
        read(&work.join("live.rs")),
        "fn main() {\n    let x = 1;\n}\n"
    );
}

// ─── 2. the markdown exception ──────────────────────────────────────────────

/// DISCRIMINATES. `stripTrailingWhitespace` is skipped for `.md`/`.mdx`
/// (`FileEditTool/utils.ts:595-597`, `api.ts:650-651`) because two trailing
/// spaces are a markdown hard line break; every other extension IS stripped.
/// The regex is case-insensitive, so `.MDX` is exempt too.
#[test]
fn trailing_spaces_are_stripped_for_rust_but_exempt_for_markdown() {
    let dir = fixture_dir();
    let work = project(&dir);
    for name in ["code.rs", "notes.md", "page.mdx", "shout.MDX"] {
        write(&work.join(name), b"alpha\n");
    }

    let trimmed_input = "line one  \nline two  ";
    let (url, server) = provider(vec![
        calls(vec![
            tool_use("r-rs", "Read", json!({"file_path":"code.rs"})),
            tool_use("r-md", "Read", json!({"file_path":"notes.md"})),
            tool_use("r-mdx", "Read", json!({"file_path":"page.mdx"})),
            tool_use("r-mdxu", "Read", json!({"file_path":"shout.MDX"})),
        ]),
        calls(vec![
            tool_use(
                "e-rs",
                "Edit",
                json!({"file_path":"code.rs","old_string":"alpha","new_string":trimmed_input}),
            ),
            tool_use(
                "e-md",
                "Edit",
                json!({"file_path":"notes.md","old_string":"alpha","new_string":trimmed_input}),
            ),
            tool_use(
                "e-mdx",
                "Edit",
                json!({"file_path":"page.mdx","old_string":"alpha","new_string":trimmed_input}),
            ),
            tool_use(
                "e-mdxu",
                "Edit",
                json!({"file_path":"shout.MDX","old_string":"alpha","new_string":trimmed_input}),
            ),
        ]),
        done(),
    ]);
    let output = cli(&work, &url, "edit four files", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    for id in ["e-rs", "e-md", "e-mdx", "e-mdxu"] {
        assert!(
            !is_error(&requests, id),
            "{id}: {}",
            result_text(&requests, id)
        );
    }
    // `.rs` loses the trailing runs…
    assert_eq!(
        tool_input(&requests, "e-rs")["new_string"],
        "line one\nline two"
    );
    assert_eq!(read(&work.join("code.rs")), "line one\nline two\n");
    // …while all three markdown spellings keep them. `.MDX` is the case a
    // case-sensitive `ends_with(".mdx")` would get wrong.
    for id in ["e-md", "e-mdx", "e-mdxu"] {
        assert_eq!(
            tool_input(&requests, id)["new_string"],
            trimmed_input,
            "{id} must keep its trailing spaces — markdown uses them as a hard line break"
        );
    }
    assert_eq!(read(&work.join("notes.md")), "line one  \nline two  \n");
    assert_eq!(read(&work.join("page.mdx")), "line one  \nline two  \n");
    assert_eq!(read(&work.join("shout.MDX")), "line one  \nline two  \n");
}

// ─── 3. de-sanitization ─────────────────────────────────────────────────────

/// DISCRIMINATES. The model cannot see `<function_results>` (the API sanitizes
/// it), so it emits the `<fnr>` token; `DESANITIZATIONS`
/// (`FileEditTool/utils.ts:531-550`) maps it back, and the SAME replacements are
/// replayed on `new_string` (`:629-632`).
///
/// Without the pre-pass the edit fails with `String to replace not found in
/// file.` because the literal `<fnr>` is not in the file.
#[test]
fn fnr_tokens_are_desanitized_so_the_edit_can_apply_at_all() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(
        &work.join("probe.txt"),
        b"result: <function_results>\ntail: plain\n",
    );

    let (url, server) = provider(vec![
        calls(vec![tool_use(
            "r-fnr",
            "Read",
            json!({"file_path":"probe.txt"}),
        )]),
        calls(vec![tool_use(
            "e-fnr",
            "Edit",
            json!({
                "file_path":"probe.txt",
                // Neither string matches the file verbatim; both contain the
                // sanitized token the model was forced to use.
                "old_string":"result: <fnr>",
                "new_string":"result: <fnr> replaced"
            }),
        )]),
        done(),
    ]);
    let output = cli(&work, &url, "fix the token", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-fnr"),
        "the edit must apply once <fnr> is de-sanitized: {}",
        result_text(&requests, "e-fnr")
    );
    let replayed = tool_input(&requests, "e-fnr");
    assert_eq!(replayed["old_string"], "result: <function_results>");
    assert_eq!(
        replayed["new_string"], "result: <function_results> replaced",
        "the replacements applied to old_string must be replayed on new_string"
    );
    assert_eq!(
        read(&work.join("probe.txt")),
        "result: <function_results> replaced\ntail: plain\n"
    );
}

// ─── 4. Write's own pre-pass ────────────────────────────────────────────────

/// DISCRIMINATES. `FileWriteTool`'s arm (`api.ts:646-660`) applies the SAME
/// markdown exemption to `content`, with no file read — so unlike `Edit` it does
/// strip a file that does not exist yet.
#[test]
fn a_write_content_gets_its_own_pre_pass_with_the_same_markdown_exemption() {
    let dir = fixture_dir();
    let work = project(&dir);

    let payload = "fn main() {  \n    let x = 1;  \n}";
    let (url, server) = provider(vec![
        calls(vec![
            tool_use(
                "w-rs",
                "Write",
                json!({"file_path":"fresh.rs","content":payload}),
            ),
            tool_use(
                "w-md",
                "Write",
                json!({"file_path":"fresh.md","content":payload}),
            ),
        ]),
        done(),
    ]);
    let output = cli(&work, &url, "write two files", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    for id in ["w-rs", "w-md"] {
        assert!(
            !is_error(&requests, id),
            "{id}: {}",
            result_text(&requests, id)
        );
    }
    assert_eq!(
        tool_input(&requests, "w-rs")["content"],
        "fn main() {\n    let x = 1;\n}"
    );
    assert_eq!(
        tool_input(&requests, "w-md")["content"],
        payload,
        "markdown content keeps its trailing spaces"
    );
    assert_eq!(
        read(&work.join("fresh.rs")),
        "fn main() {\n    let x = 1;\n}"
    );
    assert_eq!(read(&work.join("fresh.md")), payload);
}

// ─── 5. control: nothing happens to a clean input ───────────────────────────

/// CONTROL (passes with or without the pre-pass). A `new_string` with no
/// trailing whitespace and no sanitized token must reach the tool
/// **byte-identical** — the transform must not reformat, re-key, or normalise
/// line endings it has no business touching. This is the guard against a port
/// that "improves" all inputs.
#[test]
fn a_plain_input_is_passed_through_byte_identically() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("plain.rs"), b"let a = 1;\r\nlet b = 2;\r\n");

    let sent = json!({
        "file_path":"plain.rs",
        "old_string":"let b = 2;",
        // Interior CRLF and tab indentation, no trailing run: the pre-pass has
        // no reason to touch any of it.
        "new_string":"\tlet b = 20;\r\n\tlet c = 3;"
    });
    let (url, server) = provider(vec![
        calls(vec![tool_use(
            "r-plain",
            "Read",
            json!({"file_path":"plain.rs"}),
        )]),
        calls(vec![tool_use("e-plain", "Edit", sent.clone())]),
        done(),
    ]);
    let output = cli(&work, &url, "plain edit", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-plain"),
        "{}",
        result_text(&requests, "e-plain")
    );
    assert_eq!(
        tool_input(&requests, "e-plain"),
        &sent,
        "an input needing no normalisation must reach the tool byte-identical"
    );
}

// ─── 6. the deliberate divergence from legacy's CRLF bug ────────────────────

/// DISCRIMINATES AGAINST A VERBATIM PORT — and therefore documents the
/// divergence. Legacy tests `fileContent.includes(old_string)` against a
/// CRLF-normalised read (`src/utils/fileRead.ts:94`), so this needle (which
/// carries raw `\r\n`) fails the test, the de-sanitize branch is skipped, and
/// `<fnr>` survives — measured under bun 1.4.0, the identical LF needle IS
/// de-sanitized while this one comes back untouched.
///
/// This port normalises the needle into the file's view before the test, so the
/// edit applies. The assertion is on the OUTCOME legacy gets wrong: the edit
/// succeeds and the file keeps CRLF.
#[test]
fn a_crlf_needle_is_still_desanitized_in_the_files_own_view() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(
        &work.join("crlf.txt"),
        b"line one\r\nresult: <function_results>\r\nend\r\n",
    );

    let (url, server) = provider(vec![
        calls(vec![tool_use(
            "r-crlf",
            "Read",
            json!({"file_path":"crlf.txt"}),
        )]),
        calls(vec![tool_use(
            "e-crlf",
            "Edit",
            json!({
                "file_path":"crlf.txt",
                // Raw CRLF throughout, plus the sanitized token: legacy's
                // `includes()` cannot match this at all.
                "old_string":"line one\r\nresult: <fnr>",
                "new_string":"LINE ONE\r\nresult: <fnr> fixed"
            }),
        )]),
        done(),
    ]);
    let output = cli(&work, &url, "edit the crlf file", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-crlf"),
        "a CRLF needle holding <fnr> must be matched in the file's own view: {}",
        result_text(&requests, "e-crlf")
    );
    let replayed = tool_input(&requests, "e-crlf");
    assert_eq!(
        replayed["old_string"], "line one\nresult: <function_results>",
        "the needle is matched in the normalised view the edit path works in"
    );
    assert_eq!(
        replayed["new_string"],
        "LINE ONE\r\nresult: <function_results> fixed"
    );
    // The file's own endings are restored on write (`src/utils/file.ts:91-95`).
    assert_eq!(
        fs::read(work.join("crlf.txt")).expect("read bytes"),
        b"LINE ONE\r\nresult: <function_results> fixed\r\nend\r\n"
    );
}

// ─── 7. JavaScript's `\s` set, not Rust's ──────────────────────────────────

/// DISCRIMINATES. `stripTrailingWhitespace` uses `/\s+$/`
/// (`FileEditTool/utils.ts:55`), so the set that matters is ECMAScript
/// `WhiteSpace ∪ LineTerminator`. Measured under bun 1.4.0: `\t`, NBSP, the
/// `U+2000..=U+200A` run, `U+2028`/`U+2029`, `U+3000` and the BOM are stripped
/// while NEL (`U+0085`), ZWSP (`U+200B`) and `U+180E` are NOT. Rust's
/// `char::is_whitespace` differs in exactly those two places (it HAS NEL and
/// lacks the BOM), so a naive `trim_end()` would be wrong in both directions.
#[test]
fn the_whitespace_class_is_javascripts_not_rusts() {
    let dir = fixture_dir();
    let work = project(&dir);

    // Stripped: tab, NBSP, BOM, ideographic space. Kept: NEL, ZWSP.
    let payload = "A\t\nB\u{00a0}\nC\u{feff}\nD\u{3000}\nE\u{0085}\nF\u{200b}\nG";
    let expected = "A\nB\nC\nD\nE\u{0085}\nF\u{200b}\nG";
    let (url, server) = provider(vec![
        calls(vec![tool_use(
            "w-class",
            "Write",
            json!({"file_path":"class.txt","content":payload}),
        )]),
        done(),
    ]);
    let output = cli(&work, &url, "write the class probe", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "w-class"),
        "{}",
        result_text(&requests, "w-class")
    );
    assert_eq!(
        tool_input(&requests, "w-class")["content"],
        expected,
        "the strip must follow ECMAScript \\s: tab/NBSP/BOM/U+3000 go, NEL/ZWSP stay"
    );
    assert_eq!(read(&work.join("class.txt")), expected);
}

// ─── 8. the read failure is a whole-input passthrough ──────────────────────

/// DISCRIMINATES. In legacy, the read, the strip and both match tests sit in ONE
/// `try` whose `catch` returns the entire original input
/// (`FileEditTool/utils.ts:599-656`). So an `Edit` whose file does not exist gets
/// **no** strip — not merely no de-sanitization — while `Write`'s arm has no read
/// and does strip the very same new path. The asymmetry is legacy's, and a port
/// that hoisted the strip out of the read-dependent branch would lose it.
#[test]
fn an_edit_that_cannot_read_its_file_gets_no_pre_pass_but_a_write_does() {
    let dir = fixture_dir();
    let work = project(&dir);

    let (url, server) = provider(vec![
        calls(vec![
            // `old_string: ""` on a missing file is legacy's creation form, so
            // this is allowed to succeed — it is the pre-pass that differs.
            tool_use(
                "e-new",
                "Edit",
                json!({"file_path":"created-by-edit.rs","old_string":"","new_string":"top  \nend"}),
            ),
            tool_use(
                "w-new",
                "Write",
                json!({"file_path":"created-by-write.rs","content":"top  \nend"}),
            ),
        ]),
        done(),
    ]);
    let output = cli(&work, &url, "create two files", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    for id in ["e-new", "w-new"] {
        assert!(
            !is_error(&requests, id),
            "{id}: {}",
            result_text(&requests, id)
        );
    }
    assert_eq!(
        tool_input(&requests, "e-new")["new_string"],
        "top  \nend",
        "the Edit arm reads the file first; an unreadable path means the whole input is returned untouched"
    );
    assert_eq!(read(&work.join("created-by-edit.rs")), "top  \nend");
    assert_eq!(
        tool_input(&requests, "w-new")["content"],
        "top\nend",
        "the Write arm never reads, so it strips a brand-new file"
    );
    assert_eq!(read(&work.join("created-by-write.rs")), "top\nend");
}

// ─── 9. the streamed funnel site ───────────────────────────────────────────

/// DISCRIMINATES. `push_call` is only the non-streaming funnel; the SSE path
/// assembles `ToolCall`s in `RichStream::finish` instead, so a port wired at one
/// site only would pass every test above and still leave
/// `--output-format stream-json` unnormalised. This drives the real streaming
/// path and asserts the same transform.
#[test]
fn the_streamed_funnel_applies_the_same_pre_pass() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(&work.join("streamed.rs"), b"let a = 1;\n");

    let (url, server) = sse_provider(vec![
        sse_tool_turn("r-stream", "Read", &json!({"file_path":"streamed.rs"})),
        sse_tool_turn(
            "e-stream",
            "Edit",
            &json!({
                "file_path":"streamed.rs",
                "old_string":"let a = 1;",
                "new_string":"let a = 10;   \nlet b = 2;  "
            }),
        ),
        sse_text_turn("done"),
    ]);
    let output = cli(
        &work,
        &url,
        "edit over sse",
        &["--output-format", "stream-json", "--verbose"],
    );
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        requests[0].to_string().contains("\"stream\":true"),
        "the run was not a streaming request, so the SSE funnel was not under test: {}",
        requests[0]
    );
    assert!(
        !is_error(&requests, "e-stream"),
        "{}",
        result_text(&requests, "e-stream")
    );
    assert_eq!(
        tool_input(&requests, "e-stream")["new_string"],
        "let a = 10;\nlet b = 2;",
        "the streamed assembler must run the same pre-pass as push_call"
    );
    assert_eq!(read(&work.join("streamed.rs")), "let a = 10;\nlet b = 2;\n");
}

// ─── 10. the other arms of DESANITIZATIONS, in order ───────────────────────

/// DISCRIMINATES. `DESANITIZATIONS` is an ordered object and the replacements
/// are applied sequentially (`utils.ts:564-571`), so `</n>` must be tried after
/// `<n>` — swapping the order turns `</n>` into `</name>` via the `<n>` rule and
/// then leaves a mangled form.
///
/// The asymmetric `A:`/`Human:` halves are the interesting part, and they are
/// MEASURED, not assumed: only the replacements that actually fired on
/// `old_string` are replayed on `new_string` (`:629-632`). `old_string` here
/// contains `\n\nH:`, so that rule fires and `new_string`'s `\n\nA:` is left
/// alone. Legacy under bun 1.4.0 returns exactly
/// `"<name>z</name>\n\nA: <output>w</output>"`, so a port that re-ran the whole
/// table over `new_string` would diverge here.
#[test]
fn desanitization_applies_every_token_in_the_table_order() {
    let dir = fixture_dir();
    let work = project(&dir);
    write(
        &work.join("tokens.txt"),
        b"<name>x</name>\n\nHuman: <output>y</output>\n",
    );

    let (url, server) = provider(vec![
        calls(vec![tool_use(
            "r-tok",
            "Read",
            json!({"file_path":"tokens.txt"}),
        )]),
        calls(vec![tool_use(
            "e-tok",
            "Edit",
            json!({
                "file_path":"tokens.txt",
                // `</n>` and `<n>` both present; the closing form must resolve to
                // `</name>`, not to a mangled form.
                "old_string":"<n>x</n>\n\nH: <o>y</o>",
                "new_string":"<n>z</n>\n\nA: <o>w</o>"
            }),
        )]),
        done(),
    ]);
    let output = cli(&work, &url, "fix the tokens", &[]);
    success(&output);
    let requests = server.join().expect("provider thread");

    assert!(
        !is_error(&requests, "e-tok"),
        "{}",
        result_text(&requests, "e-tok")
    );
    let replayed = tool_input(&requests, "e-tok");
    assert_eq!(
        replayed["old_string"],
        "<name>x</name>\n\nHuman: <output>y</output>"
    );
    assert_eq!(
        replayed["new_string"], "<name>z</name>\n\nA: <output>w</output>",
        "only the rules that fired on old_string are replayed on new_string"
    );
    assert_eq!(
        read(&work.join("tokens.txt")),
        "<name>z</name>\n\nA: <output>w</output>\n"
    );
}
