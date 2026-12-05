//! Black-box proof that a cancelled turn's interruption marker survives the
//! machinery around it.
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so this target cannot call
//! `session::deserialize_messages_for_resume` or `session_jsonl::import`
//! directly (the in-crate halves are
//! `session::tests::{a_marker_only_session_file_resumes_…,
//! a_marker_only_legacy_transcript_imports_…,
//! two_interruptions_in_a_row_…}`). What is pinned here is the observable
//! round trip: a real session file (native JSON or legacy JSONL) is written
//! under a temp config home, `codeness --resume/--continue` is launched against
//! a loopback Messages endpoint, and both the request body and the native
//! session file the run writes back are asserted.
//!
//! The writer under test is `rust/main.rs:8944-8949` (commit f5ce1044): a
//! cancelled turn pushes `bridge_init::INTERRUPT_MESSAGE`
//! (`[Request interrupted by user]`, `rust/bridge_init.rs:72`) into `messages`
//! and `registry.history` and commits the transcript. The legacy contract the
//! assertions follow:
//!
//! * the marker is a synthetic message, never filtered out of a transcript
//!   (`src/utils/messages.ts:207-209`, `:302-319`,
//!   `src/bridge/bridgeMessaging.ts:97`,
//!   `src/bridge/initReplBridge.ts:278`);
//! * a transcript that ends on it is an `interrupted_prompt`, so the resume
//!   deserializer keeps it and appends only the `No response requested.`
//!   sentinel (`src/utils/conversationRecovery.ts:306-323`, `:226-245`);
//! * the first-prompt scanner skips it (`src/utils/sessionStorage.ts:125-126`).

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// `bridge_init::INTERRUPT_MESSAGE` (`rust/bridge_init.rs:72`).
const INTERRUPT_MARKER: &str = "[Request interrupted by user]";
const NO_RESPONSE: &str = "No response requested.";
const CONTINUATION: &str = "Continue from where you left off.";

struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().expect("temp fixture root"),
        }
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn config(&self) -> PathBuf {
        self.path().join("config")
    }

    fn legacy_home(&self) -> PathBuf {
        self.path().join("legacy-home")
    }

    fn work(&self) -> PathBuf {
        let work = self.path().join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        work
    }

    fn sessions(&self) -> PathBuf {
        self.config().join("data").join("sessions")
    }
}

/// One captured HTTP request; only the parsed JSON body is asserted here.
struct Captured {
    body: Value,
}

/// Serve `reply` for every connection until the caller drops the stop sender.
fn start_mock(reply: Value) -> (String, mpsc::Receiver<Vec<Captured>>, mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener
        .set_nonblocking(true)
        .expect("mock listener is non-blocking");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (captured_tx, captured_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut captured = Vec::new();
        loop {
            match stop_rx.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let body = read_request(&mut socket);
                    captured.push(Captured { body });
                    write_reply(&mut socket, &reply);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("mock accept: {error}"),
            }
        }
        let _ = captured_tx.send(captured);
    });
    (address, captured_rx, stop_tx)
}

/// Read one HTTP request and return its parsed JSON body. An accepted socket
/// inherits the listener's non-blocking mode on Windows, so blocking is
/// restored here (the note in `tests/api_protocol_verification.rs`).
fn read_request(socket: &mut TcpStream) -> Value {
    socket
        .set_nonblocking(false)
        .expect("accepted socket is blocking");
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).expect("mock reads headers");
        assert!(count > 0, "request ended before the headers completed");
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
        let count = socket.read(&mut chunk).expect("mock reads the body");
        assert!(count > 0, "request body ended before its content-length");
        data.extend_from_slice(&chunk[..count]);
    }
    let body = &data[header_end..header_end + length];
    serde_json::from_slice(body).unwrap_or_else(|error| {
        panic!(
            "request body is not JSON ({error}): {}",
            String::from_utf8_lossy(body)
        )
    })
}

fn write_reply(socket: &mut TcpStream, reply: &Value) {
    let payload = reply.to_string();
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    )
    .expect("mock writes headers");
    socket
        .write_all(payload.as_bytes())
        .expect("mock writes the body");
    socket.flush().expect("mock flushes");
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

fn ok_message() -> Value {
    json!({
        "id": "msg_interrupt_fixture",
        "type": "message",
        "role": "assistant",
        "model": "claude-opus-5",
        "content": [{"type": "text", "text": "fixture reply"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 1, "output_tokens": 1}
    })
}

fn run_resume(fixture: &Fixture, base_url: &str, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(fixture.work())
        .env("CODENESS_CONFIG_DIR", fixture.config())
        .env("CLAUDE_CONFIG_DIR", fixture.legacy_home())
        .env("CODENESS_API_KEY", "interrupt-fixture-key")
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CODENESS_MAX_RETRIES", "0")
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--tools",
            "",
        ])
        .args(args)
        .args(["-p", "next"]);
    command.output().expect("the codeness binary runs")
}

/// The native session shape `SessionStore` reads
/// (`rust/session.rs:838`, `SessionStore::load`).
fn write_native_session(fixture: &Fixture, id: &str, messages: Value, rich: Value) {
    let sessions = fixture.sessions();
    std::fs::create_dir_all(&sessions).expect("sessions dir");
    let session = json!({
        "version": 2,
        "id": id,
        "name": "interrupt fixture",
        "created_at": 1,
        "updated_at": 2,
        "messages": messages,
        "rich_history": rich,
        "parent_id": null,
        "forked_from": null,
        "metadata": {"cwd": fixture.work().to_string_lossy()},
        "checkpoints": []
    });
    std::fs::write(sessions.join(format!("{id}.json")), session.to_string())
        .expect("native session file");
}

fn write_legacy_project_transcript(
    fixture: &Fixture,
    project: &str,
    id: &str,
    text: &str,
) -> PathBuf {
    let dir = fixture.legacy_home().join("projects").join(project);
    std::fs::create_dir_all(&dir).expect("legacy project dir");
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::write(&path, text).expect("legacy transcript");
    path
}

/// Legacy `sanitizePath` (`src/utils/sessionStoragePortable.ts:311-319`).
fn project_key(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect()
}

fn read_saved_session(fixture: &Fixture, id: &str) -> Value {
    let path = fixture.sessions().join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("saved session {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the saved session is JSON")
}

fn wait_for_capture(receiver: mpsc::Receiver<Vec<Captured>>) -> Vec<Value> {
    receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("the mock never received a request")
        .into_iter()
        .map(|captured| captured.body)
        .collect()
}

/// Concatenate every text block in one wire message's `content`.
fn message_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn request_texts(body: &Value) -> Vec<String> {
    body.get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|message| message.get("content").map(message_text).unwrap_or_default())
        .collect()
}

/// How many times `needle` occurs across the whole request body.
fn occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

fn one_line(output: &Output) -> (bool, String) {
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A legacy transcript that contains nothing but the interruption marker.
///
/// This is the cancellation-then-quit case: `main.rs:8944-8949` committed the
/// marker and the process ended before any other turn. Legacy keeps such a
/// line (`src/utils/messages.ts:207-209`, it is a synthetic message, not a
/// filtered one) and resume deserialization classifies it as an
/// `interrupted_prompt` (`src/utils/conversationRecovery.ts:306-323`), so the
/// request carries the marker once plus the sentinel.
#[test]
fn a_marker_only_legacy_transcript_resumes_through_the_jsonl_round_trip() {
    let fixture = Fixture::new();
    let work = fixture.work();
    let id = "aaaaaaaa-1111-2222-3333-444444444444";
    let transcript = format!(
        "{}\n",
        json!({
            "type": "user",
            "uuid": "u1",
            "parentUuid": null,
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": work.to_string_lossy(),
            "message": {"role": "user", "content": INTERRUPT_MARKER}
        })
    );
    // The CLI resolves the cwd with `std::env::current_dir()`; create both
    // lexical spellings of the project key so drive-letter normalisation
    // cannot hide the fixture.
    let key = project_key(&work);
    let source = write_legacy_project_transcript(&fixture, &key, id, &transcript);
    if let Ok(canonical) = work.canonicalize() {
        let canonical_key = project_key(&canonical);
        if canonical_key != key {
            write_legacy_project_transcript(&fixture, &canonical_key, id, &transcript);
        }
    }

    let (base_url, captured, stop) = start_mock(ok_message());
    let output = run_resume(&fixture, &base_url, &["--continue"]);
    drop(stop);
    let bodies = wait_for_capture(captured);
    let (success, stderr) = one_line(&output);
    assert!(success, "stderr={stderr}");

    let body = bodies.last().expect("a model request");
    let texts = request_texts(body);
    let wire = texts.join("\n").replace('\n', " ");
    assert_eq!(
        occurrences(
            &texts
                .iter()
                .map(|text| text.replace('\n', " "))
                .collect::<Vec<_>>()
                .join("\u{1}"),
            INTERRUPT_MARKER
        ),
        1,
        "the interruption marker must be sent exactly once; texts={texts:?}"
    );
    assert!(
        texts.iter().any(|text| text == NO_RESPONSE),
        "legacy appends the sentinel after a trailing user turn; texts={texts:?}"
    );
    assert!(
        texts.iter().any(|text| text == "next"),
        "the new prompt still reaches the request; texts={texts:?}"
    );
    assert!(
        !wire.contains(CONTINUATION),
        "an interrupted prompt is not a mid-turn kill; texts={texts:?}"
    );

    // The import persisted the marker once and never rewrote the source.
    let saved = read_saved_session(&fixture, id);
    let saved_messages = saved["messages"]
        .as_array()
        .expect("saved messages are an array");
    assert_eq!(
        saved_messages
            .iter()
            .filter(|message| message["content"] == json!(INTERRUPT_MARKER))
            .count(),
        1,
        "the native session lost or duplicated the marker: {saved_messages:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&source).expect("legacy source"),
        transcript,
        "the legacy transcript is never written back"
    );
}

/// The same shape, but already in the native store: one marker and nothing
/// else. Loading must not drop it and resuming must not duplicate it.
#[test]
fn a_marker_only_native_session_resumes_without_dropping_or_duplicating_the_marker() {
    let fixture = Fixture::new();
    let id = "aaaaaaaa-5555-6666-7777-888888888888";
    write_native_session(
        &fixture,
        id,
        json!([{"role": "user", "content": INTERRUPT_MARKER}]),
        json!([{"role": "user", "content": [{"Text": INTERRUPT_MARKER}]}]),
    );

    let (base_url, captured, stop) = start_mock(ok_message());
    let output = run_resume(&fixture, &base_url, &["--resume", id]);
    drop(stop);
    let bodies = wait_for_capture(captured);
    let (success, stderr) = one_line(&output);
    assert!(success, "stderr={stderr}");
    let body = bodies.last().expect("a model request");
    let texts = request_texts(body);
    let flattened: Vec<String> = texts.iter().map(|text| text.replace('\n', " ")).collect();
    assert_eq!(
        occurrences(&flattened.join("\u{1}"), INTERRUPT_MARKER),
        1,
        "the marker must reach the model exactly once; texts={texts:?}"
    );
    assert_eq!(
        flattened.iter().filter(|text| *text == NO_RESPONSE).count(),
        1,
        "exactly one sentinel, as conversationRecovery.ts:226-245; texts={texts:?}"
    );
    // The marker is the head turn. A `CLAUDE.md` that lives in the host's
    // user-memory directory is prepended into that same turn as a
    // `<system-reminder>` text block (legacy's context injection), so the
    // assertion is that the marker stays the turn's final block, verbatim.
    assert!(
        flattened[0].ends_with(INTERRUPT_MARKER),
        "the marker must stay the head turn's final block; texts={texts:?}"
    );
    assert_eq!(
        flattened.get(1).map(String::as_str),
        Some(NO_RESPONSE),
        "the sentinel directly follows the marker; texts={texts:?}"
    );

    // The resumed run saves the session back: the marker may not be doubled
    // there either, and both tracks keep one entry per visible turn.
    let saved = read_saved_session(&fixture, id);
    let saved_messages = saved["messages"]
        .as_array()
        .expect("saved messages are an array");
    let saved_rich = saved["rich_history"]
        .as_array()
        .expect("saved rich history is an array");
    assert_eq!(
        saved_messages
            .iter()
            .filter(|message| message["content"] == json!(INTERRUPT_MARKER))
            .count(),
        1,
        "the marker was duplicated on the save after resume: {saved_messages:?}"
    );
    assert_eq!(
        saved_rich
            .iter()
            .filter(|message| message["content"] == json!([{"Text": INTERRUPT_MARKER}]))
            .count(),
        1,
        "the rich track lost or duplicated the marker: {saved_rich:?}"
    );
}

/// Two cancellations in a row.
///
/// `main.rs:8944-8949` appends the marker to both `messages` and
/// `registry.history` on each cancellation, so a double ESC leaves
/// `[…, partial-assistant, marker, marker]`. Legacy's resume path keeps both
/// synthetic turns (they are ordinary user messages to
/// `conversationRecovery.ts:306-323`, which has no marker special case) and
/// appends one sentinel, so neither the text track nor the rich track may be
/// merged, reordered, or truncated.
#[test]
fn two_interruptions_in_a_row_keep_both_markers_and_the_rich_history_aligned() {
    let fixture = Fixture::new();
    let id = "aaaaaaaa-9999-0000-1111-222222222222";
    write_native_session(
        &fixture,
        id,
        json!([
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": "half an answer"},
            {"role": "user", "content": INTERRUPT_MARKER},
            {"role": "user", "content": INTERRUPT_MARKER}
        ]),
        json!([
            {"role": "user", "content": [{"Text": "go"}]},
            {"role": "assistant", "content": [{"Text": "half an answer"}]},
            {"role": "user", "content": [{"Text": INTERRUPT_MARKER}]},
            {"role": "user", "content": [{"Text": INTERRUPT_MARKER}]}
        ]),
    );

    let (base_url, captured, stop) = start_mock(ok_message());
    let output = run_resume(&fixture, &base_url, &["--resume", id]);
    drop(stop);
    let bodies = wait_for_capture(captured);
    let (success, stderr) = one_line(&output);
    assert!(success, "stderr={stderr}");

    let body = bodies.last().expect("a model request");
    let texts = request_texts(body);
    let flattened: Vec<String> = texts.iter().map(|text| text.replace('\n', " ")).collect();
    let wire = flattened.join("\u{1}");
    assert_eq!(
        occurrences(&wire, INTERRUPT_MARKER),
        2,
        "both cancellations must reach the model; texts={texts:?}"
    );
    assert!(
        wire.contains("half an answer"),
        "the partial assistant turn is kept; texts={texts:?}"
    );
    assert!(
        !wire.contains(CONTINUATION),
        "the last turn is a plain user marker, not a killed tool turn; texts={texts:?}"
    );
    assert_eq!(
        flattened.iter().filter(|text| *text == NO_RESPONSE).count(),
        1,
        "one sentinel for the trailing user turn; texts={texts:?}"
    );

    // The rich history stays a one-to-one partner of the text track: no
    // marker absorbed into the neighbouring content array.
    let saved = read_saved_session(&fixture, id);
    let saved_messages = saved["messages"]
        .as_array()
        .expect("saved messages are an array");
    let saved_rich = saved["rich_history"]
        .as_array()
        .expect("saved rich history is an array");
    assert_eq!(
        saved_messages
            .iter()
            .filter(|message| message["content"] == json!(INTERRUPT_MARKER))
            .count(),
        2,
        "the text track lost a marker: {saved_messages:?}"
    );
    assert_eq!(
        saved_rich
            .iter()
            .filter(|message| message["content"] == json!([{"Text": INTERRUPT_MARKER}]))
            .count(),
        2,
        "the rich track lost a marker: {saved_rich:?}"
    );
    assert_eq!(
        saved_messages.len(),
        saved_rich.len(),
        "the two tracks diverged after two interruptions: messages={saved_messages:?} rich={saved_rich:?}"
    );
    assert_eq!(
        saved_rich
            .last()
            .and_then(|message| message["role"].as_str()),
        Some("assistant"),
        "the reopened session ends on a sentinel, as legacy's splice does: {saved_rich:?}"
    );
}
