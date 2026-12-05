//! Lane SSE, round 81: the SSE decoder must keep the `event:` NAME, so an
//! empty-data frame can be told apart by what the Anthropic SDK does with it.
//!
//! ## The gap this closes
//!
//! `SseDecoder` (`rust/api.rs`) used to keep only `data:` lines and discard
//! `event:`. That made two very different byte sequences indistinguishable:
//!
//! ```text
//! event: ping                     <- keep-alive, no body  (SDK: `continue`)
//!                                 <- blank line ends the frame
//!
//! event: message_start            <- a NAMED event, truncated
//! data:                           <- empty body            (SDK: JSON.parse('') throws)
//! ```
//!
//! Because only `data` survived, `StreamState::accept` had to treat both as the
//! same thing. Round 80 chose "reject every empty frame on Anthropic", which
//! kept the truncation error reachable but also failed harmless keep-alives.
//! The decoder now yields `SseFrame { event, data }` and the decision is made on
//! the name.
//!
//! ## The oracle (re-read, not inferred)
//!
//! `node_modules/@anthropic-ai/sdk/core/streaming.mjs`, `fromSSEResponse`'s
//! iterator:
//!
//! | line | frame | SDK behaviour |
//! |---|---|---|
//! | `:30-38` | `event: completion` | `JSON.parse(sse.data)`; a parse failure is logged and **rethrown** |
//! | `:40-54` | `message_start`, `message_delta`, `message_stop`, `content_block_start`, `content_block_delta`, `content_block_stop` | `JSON.parse(sse.data)`; parse failure **rethrown** |
//! | `:55-57` | `event: ping` | `continue` — `sse.data` is never read, so an empty body is fine |
//! | `:58-60` | `event: error` | `new APIError(undefined, safeJSON(sse.data) ?? sse.data, ...)` — throws |
//! | (no branch) | `sse.event === null` (unnamed) or any other name | ignored; data never read |
//!
//! `SSEDecoder.decode` (`:241-274`) is what makes `sse.event === null` for a
//! bare `data:`, and it resets `this.event` after every dispatched frame (`:254`),
//! so a name cannot leak into the next event.
//!
//! So the exact split is: **empty body + a name in the parse set = error;
//! empty body + `ping` / no name = ignored.** The compat readers differ because
//! legacy implements them differently (`openaiCompat.ts:345-351` collects only
//! `data:` lines, trims, and skips empties with `if (!data || ...) continue`
//! before any name matters) — that is why empty frames stay lenient on
//! Chat/Responses/Gemini.
//!
//! ## Why these tests spawn the binary
//!
//! `Cargo.toml` declares `[[bin]]` and no `[lib]`, so a `tests/` target cannot
//! name `SseDecoder` or `StreamState`. The honest end-to-end seam is the real
//! `codeness` binary against a loopback fixture: these tests therefore exercise
//! the real decoder, the real transport loop and the real `RichStream` consumer
//! — which is also the shipped path (`rust/main.rs` calls `stream_rich`). The
//! in-crate tests for the same rules live beside the decoder in `rust/api.rs`.
//!
//! ## Isolation (hard rules 6 and 7)
//!
//! `tempfile::tempdir()` is `PermissionDenied` on this host outside the
//! checkout, so every fixture lives under `<manifest>/target/lane-r81-sse/`
//! and is removed on drop. Nothing uses `%TEMP%`, and the fixture root is NOT
//! the repo root, so `is_git_repository` stays false for the child's cwd.
//!
//! Every fixture binds an ephemeral loopback port and every child gets
//! `CODENESS_BASE_URL`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL` and
//! `GEMINI_BASE_URL` pinned to it. Both names matter: legacy config deletes
//! `ANTHROPIC_BASE_URL` while `CODENESS_BASE_URL` survives. No real endpoint is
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

/// A per-test directory under `target/lane-r81-sse`, removed on drop.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(test: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lane-r81-sse");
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
// Loopback SSE fixture
// ---------------------------------------------------------------------------

/// How the body reaches the client.
enum Delivery {
    /// One `write_all` for the whole body.
    Whole,
    /// One `write_all` per segment, with a pause between them, so a frame is
    /// split across the client's chunk boundaries rather than merely across
    /// `push` calls in a unit test.
    Segmented,
}

/// Serve exactly one SSE reply and hand back the raw request so a test can prove
/// the streaming path was taken. The body is written while the client is already
/// reading it, which is what makes a segmented delivery a genuine mid-frame
/// network split rather than a single buffer the client slices itself.
fn mock(body: &'static [&'static str], delivery: Delivery) -> (String, thread::JoinHandle<String>) {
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
        match delivery {
            Delivery::Whole => {
                let joined = segments.concat();
                socket
                    .write_all(joined.as_bytes())
                    .expect("writes the whole body");
            }
            Delivery::Segmented => {
                for part in &segments {
                    // A child that fails fast (which is exactly what the
                    // truncation cases expect) drops the connection while later
                    // segments are still queued. That is a legitimate outcome,
                    // not a fixture bug: stop writing and let the caller assert
                    // on the child's output. Only a failure on the FIRST segment
                    // would mean the fixture never delivered anything.
                    if socket.write_all(part.as_bytes()).is_err() {
                        break;
                    }
                    socket.flush().ok();
                    // Long enough that the client's socket read returns before
                    // the next segment is queued, so the decoder really sees the
                    // frame in pieces rather than coalesced.
                    thread::sleep(Duration::from_millis(60));
                }
            }
        }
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
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(fixture.work())
        .env("CODENESS_CONFIG_DIR", fixture.config())
        .env("CLAUDE_CONFIG_DIR", fixture.root.join("legacy"))
        .env("HOME", fixture.home())
        .env("USERPROFILE", fixture.home())
        .env("LOCALAPPDATA", fixture.home())
        .env("APPDATA", fixture.home())
        .env("CODENESS_API_KEY", "lane-sse-r81-fixture-key")
        .env("ANTHROPIC_API_KEY", "lane-sse-r81-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        // Containment: every base-URL name any provider reads is pinned to the
        // loopback fixture. Unsetting one would NOT disable a provider.
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .env("OPENAI_BASE_URL", base_url)
        .env("GEMINI_BASE_URL", base_url)
        // One attempt, so a retry cannot blur which attempt produced the result.
        .env("CODENESS_MAX_RETRIES", "0")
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
        .expect("the codeness binary runs")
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

/// A complete Anthropic turn with the given `data:` payloads and an optional
/// `event:` name per frame. The bodies are real Messages events, so success
/// means the whole path (decoder, `RichStream`, turn building) worked.
const MSG_START: &str = r#"{"type":"message_start","message":{"id":"msg_r81","role":"assistant","content":[],"usage":{"input_tokens":7,"output_tokens":0}}}"#;
const BLOCK_START: &str =
    r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#;
const DELTA_PONG: &str =
    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"pong"}}"#;
const BLOCK_STOP: &str = r#"{"type":"content_block_stop","index":0}"#;
const MSG_DELTA_END: &str =
    r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#;
const MSG_STOP: &str = r#"{"type":"message_stop"}"#;

/// Assert the run produced the answer, which is the positive half of every case.
fn assert_completed_with_pong(output: &Output) {
    let text = combined(output);
    assert!(output.status.success(), "the turn failed: {text:.1200}");
    assert_eq!(
        assistant_text(output),
        "pong",
        "the answer was lost: {text:.1200}"
    );
    assert!(
        !text.contains("truncated provider SSE event"),
        "a harmless keep-alive was reported as a truncation: {text:.1200}"
    );
    assert!(
        !text.contains("invalid provider SSE JSON"),
        "an empty body reached serde_json: {text:.1200}"
    );
}

// ---------------------------------------------------------------------------
// 1. A named keep-alive is skipped
// ---------------------------------------------------------------------------

/// `event: ping` with NO data line is the keep-alive shape. The SDK
/// `continue`s on the name without ever reading `sse.data`
/// (`streaming.mjs:55-57`), so it must neither fail the turn nor disturb the
/// events around it.
///
/// Before the name travelled with the data this frame was an empty body and hit
/// the Anthropic arm's blanket rejection.
#[test]
fn a_named_ping_keepalive_is_skipped() {
    static BODY: &[&str] = &[
        "event: message_start\ndata: ",
        MSG_START,
        "\n\n",
        // The keep-alive: a name the SDK never parses, and no body at all.
        "event: ping\n\n",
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
    let fixture = Fixture::new("a_named_ping_keepalive_is_skipped");
    let (url, server) = mock(BODY, Delivery::Whole);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    assert_completed_with_pong(&output);
}

// ---------------------------------------------------------------------------
// 2. A truncated NAMED event is an error, not a silent skip
// ---------------------------------------------------------------------------

/// `event: message_start` with an empty body is a truncated event. The SDK
/// reaches `JSON.parse('')` in the `:40-54` branch and rethrows, so this turn
/// must fail — and the failure must name the event, so an operator can tell it
/// from a protocol mismatch.
///
/// This is the case the keep-alive skip must NOT swallow.
#[test]
fn a_truncated_named_message_start_is_an_error() {
    static BODY: &[&str] = &[
        "event: message_start\ndata:\n\n",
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
    let fixture = Fixture::new("a_truncated_named_message_start_is_an_error");
    let (url, server) = mock(BODY, Delivery::Whole);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    let text = combined(&output);
    assert!(
        !output.status.success(),
        "a truncated `message_start` was not an error: {text:.1200}"
    );
    assert!(
        text.contains("truncated provider SSE event") && text.contains("message_start"),
        "the truncation was not reported, or the event name was lost: {text:.1200}"
    );
    assert!(
        !text.contains("\"subtype\":\"success\""),
        "the run claimed success despite a truncated named event: {text:.1200}"
    );
}

// ---------------------------------------------------------------------------
// 3. An UNNAMED data frame still parses
// ---------------------------------------------------------------------------

/// A bare `data: {...}` frame leaves `sse.event === null`. No SDK branch matches
/// it, so an empty one is ignored — but a *non-empty* one is the ordinary shape
/// for the compat wires and for tests that omit `event:`. It must still reach
/// the JSON parser, which is what keeps the unnamed path honest.
#[test]
fn an_unnamed_data_frame_still_parses() {
    static BODY: &[&str] = &[
        "data: ",
        MSG_START,
        "\n\n",
        "data: ",
        BLOCK_START,
        "\n\n",
        "data: ",
        DELTA_PONG,
        "\n\n",
        "data: ",
        BLOCK_STOP,
        "\n\n",
        "data: ",
        MSG_DELTA_END,
        "\n\n",
        "data: ",
        MSG_STOP,
        "\n\n",
    ];
    let fixture = Fixture::new("an_unnamed_data_frame_still_parses");
    let (url, server) = mock(BODY, Delivery::Whole);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    assert_completed_with_pong(&output);
}

// ---------------------------------------------------------------------------
// 4. A named `message_delta` with valid data parses
// ---------------------------------------------------------------------------

/// The counterpart to case 2: the same name, but with a real body, must parse
/// and feed the stop reason through. If the decoder preserved the name but then
/// dropped named frames, this would fail while case 2 still passed.
#[test]
fn a_named_message_delta_with_data_parses() {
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
    let fixture = Fixture::new("a_named_message_delta_with_data_parses");
    let (url, server) = mock(BODY, Delivery::Whole);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    assert_completed_with_pong(&output);
}

// ---------------------------------------------------------------------------
// 5. `data:\n\n` with no event name behaves exactly as the SDK does
// ---------------------------------------------------------------------------

/// A completely empty `data:` frame with no `event:` line makes
/// `SSEDecoder.decode` build `{event: null, data: ''}`, and the SDK's iterator
/// matches no branch for it, so it is **ignored**. Not skipped-with-an-error,
/// not treated as completion — ignored.
///
/// This is the divergence round 80 documented and left open: that lane rejected
/// it on Anthropic because the name was unavailable. Now it is available, and
/// the SDK's answer is the one implemented.
#[test]
fn an_empty_unnamed_data_frame_is_ignored_like_the_sdk() {
    static BODY: &[&str] = &[
        // The exact bytes from the gap report, before anything else arrives.
        "data:\n\n",
        "event: message_start\ndata: ",
        MSG_START,
        "\n\n",
        // Mid-stream too, and in its whitespace-only spelling.
        "data:   \n\n",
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
    let fixture = Fixture::new("an_empty_unnamed_data_frame_is_ignored_like_the_sdk");
    let (url, server) = mock(BODY, Delivery::Whole);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    assert_completed_with_pong(&output);
}

/// The negative control for case 5: an empty unnamed frame must not *complete*
/// a stream. A run made only of those frames still has no answer.
#[test]
fn empty_unnamed_frames_alone_never_complete_a_stream() {
    static BODY: &[&str] = &["data:\n\n", "data:   \n\n", "event: ping\n\n", "data:\n\n"];
    let fixture = Fixture::new("empty_unnamed_frames_alone_never_complete_a_stream");
    let (url, server) = mock(BODY, Delivery::Whole);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    let text = combined(&output);
    assert!(
        !text.contains("\"subtype\":\"success\""),
        "a keep-alive-only stream was reported as an answer: {text:.1200}"
    );
}

// ---------------------------------------------------------------------------
// 6. Named events split across chunk boundaries
// ---------------------------------------------------------------------------

/// The decoder must buffer the `event:` line across `push` calls exactly like
/// the `data:` line, or a name arriving in two chunks would be lost and a
/// truncated named event would start looking like a keep-alive again.
///
/// The body is delivered in segments with a pause between each write, so the
/// splits land mid-token: `eve` / `nt: message_start`, and `data: {"type":"mess`
/// / `age_delta"...`.
#[test]
fn a_named_event_split_across_chunks_keeps_its_name() {
    static BODY: &[&str] = &[
        // The name itself is split mid-token.
        "eve",
        "nt: message_start\n",
        "data: ",
        MSG_START,
        "\n",
        "\n",
        "event: content_block_start\ndata: ",
        BLOCK_START,
        "\n\n",
        "event: content_block_delta\ndata: ",
        DELTA_PONG,
        "\n\n",
        "event: content_block_stop\ndata: ",
        BLOCK_STOP,
        "\n\n",
        // A second name split, this time just before its colon.
        "event",
        ": mess",
        "age_delta\n",
        "data: ",
        MSG_DELTA_END,
        "\n\n",
        "event: message_stop\ndata: ",
        MSG_STOP,
        "\n\n",
    ];
    let fixture = Fixture::new("a_named_event_split_across_chunks_keeps_its_name");
    let (url, server) = mock(BODY, Delivery::Segmented);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    assert_completed_with_pong(&output);
}

/// The discriminating half of the split case: the same mid-token split, but the
/// named event's body is empty. Only a decoder that reassembled the name can
/// still call this a truncation. If the name were dropped at the chunk
/// boundary, this frame would look like an unnamed empty keep-alive and be
/// silently accepted.
#[test]
fn a_truncated_named_event_split_across_chunks_is_still_an_error() {
    static BODY: &[&str] = &[
        "eve",
        "nt: message_",
        "start\n",
        "data:",
        "\n\n",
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
    let fixture = Fixture::new("a_truncated_named_event_split_across_chunks_is_still_an_error");
    let (url, server) = mock(BODY, Delivery::Segmented);
    let output = run_streaming(&fixture, &url);
    let _ = server.join().unwrap();
    let text = combined(&output);
    assert!(
        !output.status.success(),
        "a chunk-split truncated `message_start` was not an error: {text:.1200}"
    );
    assert!(
        text.contains("truncated provider SSE event") && text.contains("message_start"),
        "the split name was lost, so the truncation went unreported: {text:.1200}"
    );
}
