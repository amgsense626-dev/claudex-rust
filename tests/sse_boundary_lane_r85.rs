//! Lane protocol, round 85: the name-driven SSE rules at the wire boundary.
//!
//! Round 81 taught the decoder to keep `event:` names and proved the split on
//! empty bodies. Round 85 moves the whole rule INSIDE the rich parser
//! (`providers::RichStream::accept` now takes the whole `SseFrame`, closing the
//! transport-seam classification round 81 deliberately deferred) and adds the
//! two name-driven behaviours the SDK's iterator has and the round-81 split did
//! not model yet:
//!
//! | line | frame | SDK behaviour (`node_modules/@anthropic-ai/sdk/core/streaming.mjs`) |
//! |---|---|---|
//! | `:58-60` | `event: error` | `new APIError(undefined, safeJSON(sse.data) ?? sse.data, ...)` — throws on the NAME, without `JSON.parse`, so the body needs no error shape |
//! | `:55-57` | `event: ping` | `continue` — `sse.data` is never read, so a body that even LOOKS like an error is still a keep-alive |
//!
//! Both are wire-level here: each test serves real SSE bytes on a loopback
//! socket to the real `claudex` binary, so the decoder, the transport loop, the
//! seam and `RichStream` are all the shipped code (`rust/main.rs` calls
//! `stream_rich`). The same rules are pinned at the parser level by in-crate
//! tests in `rust/api.rs` and `rust/providers.rs`.
//!
//! ## Why the error-body test matters
//!
//! Before round 85 the parser only failed on a body that *looked* like an
//! error (`{"type":"error",...}` or an `error` key). Measured by reverting the
//! rule: an `event: error` frame carrying `{"detail":"gateway gave up"}` was
//! JSON-parsed, matched no event branch, and the rich turn died with
//! `unsupported Anthropic SSE event: ` — an EMPTY name, the provider's error
//! report discarded and misdiagnosed as a protocol mismatch (on the plain
//! `StreamState` reader the same frame was genuinely swallowed: the match
//! falls through with nothing emitted and no error). The rule restores the
//! SDK's answer — `safeJSON(sse.data) ?? sse.data` (`values.mjs:86-93`), the
//! raw body, parse or not.
//!
//! ## Isolation (hard rules 6 and 7)
//!
//! Same fixture discipline as `sse_lane_r81.rs` (whose harness this file
//! reproduces): every fixture lives under `<manifest>/target/lane-r85-sse/`,
//! removed on drop; the child's cwd is NOT the repo root, so
//! `is_git_repository` stays false; every base-URL env name is pinned to the
//! loopback port because unsetting one does NOT disable a provider
//! (`rust/config.rs` falls back to the real endpoint). No real endpoint is
//! contacted anywhere in this file.

use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

use serde_json::Value;

// ---------------------------------------------------------------------------
// Fixture directory
// ---------------------------------------------------------------------------

/// A per-test directory under `target/lane-r85-sse`, removed on drop.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(test: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lane-r85-sse");
        fs::create_dir_all(&base).expect("the fixture root under target/");
        let root = base.join(format!(
            "{test}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("a per-test fixture dir");
        Self { root }
    }

    /// Project dir plus the config/home dirs the child insists on existing.
    fn work(&self) -> PathBuf {
        for name in ["project", "config", "legacy", "home"] {
            fs::create_dir_all(self.root.join(name)).expect("fixture dir");
        }
        self.root.join("project")
    }

    fn config(&self) -> PathBuf {
        fs::create_dir_all(self.root.join("config")).expect("fixture dir");
        self.root.join("config")
    }

    fn home(&self) -> PathBuf {
        fs::create_dir_all(self.root.join("home")).expect("fixture dir");
        self.root.join("home")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Best effort: a leaked directory under target/ is harmless, a panicking
        // Drop is not.
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------
// Loopback SSE server
// ---------------------------------------------------------------------------

/// Serve exactly one SSE reply and hand back the raw request. The body is
/// written while the client is already reading it, matching the r81 harness.
fn mock(body: &'static [&'static str]) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds an ephemeral port");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let segments: Vec<String> = body.iter().map(|part| (*part).to_owned()).collect();
    let handle = thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("one connection");
        socket
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("a read timeout");
        let request = read_request(&mut socket);

        let total: usize = segments.iter().map(String::len).sum();
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
        );
        socket
            .write_all(headers.as_bytes())
            .expect("writes the headers");
        let joined = segments.concat();
        socket
            .write_all(joined.as_bytes())
            .expect("writes the whole body");
        socket.flush().ok();
        let _ = socket.shutdown(Shutdown::Both);
        request
    });
    (address, handle)
}

fn read_request(socket: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).expect("reads the request");
        assert!(count > 0, "request ended before its headers");
        data.extend_from_slice(&chunk[..count]);
        if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    while data.len() < header_end + length {
        let count = socket.read(&mut chunk).expect("reads the body");
        assert!(count > 0, "request body truncated");
        data.extend_from_slice(&chunk[..count]);
    }
    String::from_utf8_lossy(&data).to_string()
}

// ---------------------------------------------------------------------------
// Running the real binary
// ---------------------------------------------------------------------------

fn run_streaming(fixture: &Fixture, base_url: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(fixture.work())
        .env("CLAUDEX_CONFIG_DIR", fixture.config())
        .env("CLAUDE_CONFIG_DIR", fixture.root.join("legacy"))
        .env("HOME", fixture.home())
        .env("USERPROFILE", fixture.home())
        .env("LOCALAPPDATA", fixture.home())
        .env("APPDATA", fixture.home())
        .env("CLAUDEX_API_KEY", "lane-sse-r85-fixture-key")
        .env("ANTHROPIC_API_KEY", "lane-sse-r85-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        // Containment: every base-URL name any provider reads is pinned to the
        // loopback fixture. Unsetting one would NOT disable a provider.
        .env("CLAUDEX_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .env("OPENAI_BASE_URL", base_url)
        .env("GEMINI_BASE_URL", base_url)
        // One attempt, so a retry cannot blur which attempt produced the result.
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "-p",
            "ping",
        ])
        .output()
        .expect("the claudex binary runs")
}

/// The assistant text the run reported, reassembled from the `stream-json`
/// transcript. An empty string means no text block was emitted.
fn assistant_text(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::Deserializer::from_str(&stdout)
        .into_iter::<Value>()
        .filter_map(Result::ok)
        .filter(|value| value["type"] == "assistant")
        .filter_map(|value| {
            value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|block| block["text"].as_str())
                        .collect::<String>()
                })
        })
        .collect()
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const MSG_START: &str = r#"{"type":"message_start","message":{"id":"msg_r85","role":"assistant","content":[],"usage":{"input_tokens":7,"output_tokens":0}}}"#;
const BLOCK_START: &str =
    r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#;
const DELTA_PONG: &str =
    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"pong"}}"#;
const BLOCK_STOP: &str = r#"{"type":"content_block_stop","index":0}"#;
const MSG_DELTA_END: &str =
    r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#;
const MSG_STOP: &str = r#"{"type":"message_stop"}"#;

/// Assert the run produced the answer — the positive half of the keep-alive
/// cases, and the proof that a ping body was never mistaken for an error.
fn assert_completed_with_pong(output: &Output) {
    let text = combined(output);
    assert!(output.status.success(), "the turn failed: {text:.1200}");
    assert_eq!(
        assistant_text(output),
        "pong",
        "the answer was lost: {text:.1200}"
    );
    assert!(
        !text.contains("provider SSE error"),
        "the ping body was read despite `streaming.mjs:55-57`: {text:.1200}"
    );
}

// ---------------------------------------------------------------------------
// 1. `event: error` fails the turn on its NAME, whatever the body carries
// ---------------------------------------------------------------------------

/// The SDK's error branch throws on `sse.event === 'error'` without ever
/// calling `JSON.parse` (`streaming.mjs:58-60`), so the body needs no error
/// shape. The body below is valid JSON that a body-shape check would NOT
/// recognise as an error — the whole reason the name must travel with the
/// frame into the parser. End to end: the turn fails and the provider's own
/// words reach the output.
#[test]
fn a_named_error_frame_with_an_innocuous_body_fails_the_turn() {
    static BODY: &[&str] = &[
        "event: message_start\ndata: ",
        MSG_START,
        "\n\n",
        "event: content_block_start\ndata: ",
        BLOCK_START,
        "\n\n",
        "event: content_block_delta\ndata: ",
        DELTA_PONG,
        "\n\n",
        // The error frame: a NAME that throws, a body that looks harmless.
        "event: error\ndata: {\"detail\":\"gateway gave up\"}\n\n",
    ];
    let fixture = Fixture::new("a_named_error_frame_with_an_innocuous_body_fails_the_turn");
    let (url, server) = mock(BODY);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    let text = combined(&output);
    assert!(
        !output.status.success(),
        "an `event: error` frame did not fail the turn: {text:.1200}"
    );
    assert!(
        text.contains("provider SSE error") && text.contains("gateway gave up"),
        "the error body was not surfaced: {text:.1200}"
    );
    assert!(
        !text.contains("\"subtype\":\"success\""),
        "the run claimed success despite an `event: error` frame: {text:.1200}"
    );
}

// ---------------------------------------------------------------------------
// 2. A `ping` whose body LOOKS like an error is still a keep-alive
// ---------------------------------------------------------------------------

/// `streaming.mjs:55-57` continues on the name without reading `sse.data`, so
/// a ping body that even carries an error shape must be ignored. This is the
/// counterpart the error rule must not overreach into.
#[test]
fn a_ping_whose_body_looks_like_an_error_is_still_a_keepalive() {
    static BODY: &[&str] = &[
        "event: message_start\ndata: ",
        MSG_START,
        "\n\n",
        "event: ping\ndata: {\"type\":\"error\",\"error\":{\"message\":\"not real\"}}\n\n",
        "event: content_block_start\ndata: ",
        BLOCK_START,
        "\n\n",
        "event: content_block_delta\ndata: ",
        DELTA_PONG,
        "\n\n",
        "event: content_block_stop\ndata: ",
        BLOCK_STOP,
        "\n\n",
        "event: message_delta\ndata: ",
        MSG_DELTA_END,
        "\n\n",
        "event: message_stop\ndata: ",
        MSG_STOP,
        "\n\n",
    ];
    let fixture = Fixture::new("a_ping_whose_body_looks_like_an_error_is_still_a_keepalive");
    let (url, server) = mock(BODY);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    assert_completed_with_pong(&output);
}
