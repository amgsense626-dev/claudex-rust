//! Black-box proof for the r140 conversation-recovery lane and the r141
//! restore-state lane.
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so an integration target
//! cannot call `session::deserialize_messages_for_resume`,
//! `session::restored_session_state` or `session_jsonl::import` directly. The
//! real seams from here are argv, a temp session store on disk, and the bytes
//! the binary sends to a Messages endpoint. Every test below therefore:
//!
//! 1. builds a real Rust-native session file under a temp config root (the
//!    exact `data/sessions/<id>.json` shape `SessionStore` reads) or a real
//!    legacy `~/.doge/projects/<key>/<uuid>.jsonl` transcript,
//! 2. launches `CARGO_BIN_EXE_codeness` with `--resume`/`--continue`,
//! 3. captures the actual request body from a loopback mock and asserts the
//!    restored conversation — or, for the r141 load-time transforms, reads the
//!    native session file the resumed run writes back.
//!
//! The expected shapes come from `src/utils/conversationRecovery.ts:164-252`
//! (filters, interruption classification, continuation, sentinel), `:77-184`
//! (attachment migration, invalid `permissionMode`), `:382-403` (skill state),
//! `src/utils/sessionStorage.ts:3915-3970` (latest non-sidechain message) and
//! `src/utils/sessionRestore.ts` (agent context, attribution snapshots, todos).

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

/// One captured HTTP request. Only the parsed JSON body is needed here; the
/// protocol headers are covered by `tests/api_protocol_verification.rs`.
struct Captured {
    body: Value,
}

/// Serve `reply` for every connection until the caller drops the stop sender,
/// capturing each request body. The returned receiver yields the capture when
/// the server thread exits.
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

/// Read one HTTP request and return its parsed JSON body.
///
/// On Windows an accepted socket inherits the listener's non-blocking mode, so
/// this is where blocking is restored (the same note as
/// `tests/api_protocol_verification.rs:read_request`).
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
        "id": "msg_restore_fixture",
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
        .env("CODENESS_API_KEY", "restore-fixture-key")
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        // Streaming is the default for the Anthropic wire; this fixture serves
        // one JSON reply, which is the non-streaming shape.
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

fn write_native_session(fixture: &Fixture, id: &str, messages: Value, rich: Value) {
    let sessions = fixture.sessions();
    std::fs::create_dir_all(&sessions).expect("sessions dir");
    let session = json!({
        "version": 2,
        "id": id,
        "name": "restore fixture",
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

/// Legacy `sanitizePath` (`src/utils/sessionStoragePortable.ts:311-319`):
/// every non-alphanumeric character becomes `-`.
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
            .join(""),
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

fn request_blocks(body: &Value) -> Vec<&Value> {
    body.get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|message| {
            message
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .collect()
}

fn request_has_tool_use(body: &Value, id: &str) -> bool {
    request_blocks(body).iter().any(|block| {
        block.get("type").and_then(Value::as_str) == Some("tool_use")
            && block.get("id").and_then(Value::as_str) == Some(id)
    })
}

fn ui_texts(texts: &[String]) -> String {
    texts.join("\n")
}

#[test]
fn an_interrupted_tool_turn_resumes_with_the_legacy_continuation_and_sentinel() {
    let fixture = Fixture::new();
    let id = "11111111-1111-1111-1111-111111111111";
    write_native_session(
        &fixture,
        id,
        json!([{"role": "user", "content": "go"}]),
        json!([
            {"role": "user", "content": [{"Text": "go"}]},
            {"role": "assistant", "content": [
                {"ToolUse": {"id": "toolu_done", "name": "Read", "input": {}}}
            ]},
            {"role": "user", "content": [
                {"ToolResult": {"id": "toolu_done", "content": "file", "is_error": false}}
            ]}
        ]),
    );
    let (base_url, captured, stop) = start_mock(ok_message());

    let output = run_resume(&fixture, &base_url, &["--resume", id]);
    drop(stop);
    let bodies = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = bodies.last().expect("a model request");
    let texts = request_texts(body);
    let joined = ui_texts(&texts);
    assert!(
        texts.iter().any(|text| text == CONTINUATION),
        "the interrupted turn must get legacy's synthetic continuation; {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text == NO_RESPONSE),
        "a conversation ending on a user turn must get the assistant sentinel; {texts:?}"
    );
    assert!(
        joined.find(CONTINUATION) < joined.find(NO_RESPONSE),
        "the continuation precedes the sentinel; {texts:?}"
    );
    // The resolved tool pair survives the resume.
    assert!(request_has_tool_use(body, "toolu_done"), "{body}");
}

#[test]
fn an_unresolved_tool_use_is_not_replayed_on_resume() {
    let fixture = Fixture::new();
    let id = "22222222-2222-2222-2222-222222222222";
    write_native_session(
        &fixture,
        id,
        json!([{"role": "user", "content": "go"}]),
        json!([
            {"role": "user", "content": [{"Text": "go"}]},
            {"role": "assistant", "content": [
                {"ToolUse": {"id": "toolu_orphan", "name": "Read", "input": {}}}
            ]}
        ]),
    );
    let (base_url, captured, stop) = start_mock(ok_message());

    let output = run_resume(&fixture, &base_url, &["--resume", id]);
    drop(stop);
    let bodies = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = bodies.last().expect("a model request");
    assert!(
        !request_has_tool_use(body, "toolu_orphan"),
        "an unanswered tool_use is an API error on the next request; {body}"
    );
    let texts = request_texts(body);
    assert!(
        texts.iter().any(|text| text == NO_RESPONSE),
        "the surviving user turn needs the sentinel; {texts:?}"
    );
}

#[test]
fn a_whitespace_only_assistant_turn_is_dropped_and_the_user_prompts_merge() {
    let fixture = Fixture::new();
    let id = "33333333-3333-3333-3333-333333333333";
    write_native_session(
        &fixture,
        id,
        json!([
            {"role": "user", "content": "first"},
            {"role": "assistant", "content": "  \n"},
            {"role": "user", "content": "second"}
        ]),
        json!([
            {"role": "user", "content": [{"Text": "first"}]},
            {"role": "assistant", "content": [{"Text": "  \n"}]},
            {"role": "user", "content": [{"Text": "second"}]}
        ]),
    );
    let (base_url, captured, stop) = start_mock(ok_message());

    let output = run_resume(&fixture, &base_url, &["--resume", id]);
    drop(stop);
    let bodies = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = bodies.last().expect("a model request");
    let texts = request_texts(body);
    assert!(
        texts.iter().any(|text| text.contains("first\nsecond")),
        "adjacent user prompts merge at the seam like mergeUserMessages; {texts:?}"
    );
    assert!(
        !texts.iter().any(|text| text.trim().is_empty()),
        "a whitespace-only assistant turn must not reach the API; {texts:?}"
    );
}

#[test]
fn a_completed_turn_resumes_without_synthetic_messages() {
    let fixture = Fixture::new();
    let id = "44444444-4444-4444-4444-444444444444";
    write_native_session(
        &fixture,
        id,
        json!([
            {"role": "user", "content": "question"},
            {"role": "assistant", "content": "answer"}
        ]),
        json!([
            {"role": "user", "content": [{"Text": "question"}]},
            {"role": "assistant", "content": [{"Text": "answer"}]}
        ]),
    );
    let (base_url, captured, stop) = start_mock(ok_message());

    let output = run_resume(&fixture, &base_url, &["--resume", id]);
    drop(stop);
    let bodies = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let texts = request_texts(bodies.last().expect("a model request"));
    assert!(!texts.iter().any(|text| text == NO_RESPONSE), "{texts:?}");
    assert!(!texts.iter().any(|text| text == CONTINUATION), "{texts:?}");
}

#[test]
fn a_truncated_multibyte_tail_still_resumes() {
    let fixture = Fixture::new();
    let id = "55555555-5555-5555-5555-555555555555";
    let mut bytes = Vec::new();
    bytes.extend_from_slice(
        format!(
            "{}\n{}\n",
            json!({
                "type": "user",
                "uuid": "u1",
                "parentUuid": null,
                "sessionId": id,
                "timestamp": "2026-01-01T00:00:00.000Z",
                "cwd": fixture.work().to_string_lossy(),
                "message": {"role": "user", "content": "legacy hello"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a1",
                "parentUuid": "u1",
                "sessionId": id,
                "timestamp": "2026-01-01T00:00:01.000Z",
                "cwd": fixture.work().to_string_lossy(),
                "message": {"role": "assistant", "content": [{"type": "text", "text": "legacy answer"}]}
            })
        )
        .as_bytes(),
    );
    // A crash-truncated append: the line starts as valid JSON but the write
    // stopped inside the UTF-8 encoding of "中".
    bytes.extend_from_slice(
        b"{\"type\":\"user\",\"uuid\":\"u2\",\"parentUuid\":\"a1\",\"sessionId\":\"55555555-5555-5555-5555-555555555555\",\"message\":{\"content\":\"\xe4\xb8",
    );
    let path = fixture.path().join("torn.jsonl");
    std::fs::write(&path, &bytes).expect("torn transcript");

    let (base_url, captured, stop) = start_mock(ok_message());
    let path_arg = path.to_string_lossy().into_owned();
    let output = run_resume(&fixture, &base_url, &["--resume", path_arg.as_str()]);
    drop(stop);
    let bodies = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "a truncated tail must not make the transcript unreadable; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let texts = request_texts(bodies.last().expect("a model request"));
    let joined = ui_texts(&texts);
    assert!(joined.contains("legacy hello"), "{texts:?}");
    assert!(joined.contains("legacy answer"), "{texts:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("quarantined"),
        "the torn line is skipped and disclosed; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn continue_uses_the_local_project_and_the_main_chain_not_a_sidechain() {
    let fixture = Fixture::new();
    let work = fixture.work();
    let id = "66666666-6666-6666-6666-666666666666";
    let transcript = format!(
        "{}\n{}\n{}\n",
        json!({
            "type": "user",
            "uuid": "u1",
            "parentUuid": null,
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": work.to_string_lossy(),
            "message": {"role": "user", "content": "local question"}
        }),
        json!({
            "type": "assistant",
            "uuid": "a1",
            "parentUuid": "u1",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "cwd": work.to_string_lossy(),
            "message": {"role": "assistant", "content": [{"type": "text", "text": "local answer"}]}
        }),
        // A subagent turn appended to the same transcript, newer than the main
        // conversation. Legacy `getLastSessionLog` never resumes into it.
        json!({
            "type": "assistant",
            "uuid": "side1",
            "parentUuid": "a1",
            "sessionId": id,
            "isSidechain": true,
            "timestamp": "2026-01-01T00:00:02.000Z",
            "cwd": work.to_string_lossy(),
            "message": {"role": "assistant", "content": [{"type": "text", "text": "sidechain answer"}]}
        })
    );
    // The CLI resolves the cwd with `std::env::current_dir()`; the test's
    // `tempfile` path should match, but create both lexical spellings of the
    // project key so drive-letter normalisation cannot hide the fixture.
    let key = project_key(&work);
    write_legacy_project_transcript(&fixture, &key, id, &transcript);
    if let Ok(canonical) = work.canonicalize() {
        let canonical_key = project_key(&canonical);
        if canonical_key != key {
            write_legacy_project_transcript(&fixture, &canonical_key, id, &transcript);
        }
    }
    // A newer transcript in a different project must not be picked.
    let other_id = "77777777-7777-7777-7777-777777777777";
    let other = format!(
        "{}\n",
        json!({
            "type": "user",
            "uuid": "u1",
            "parentUuid": null,
            "sessionId": other_id,
            "timestamp": "2026-02-01T00:00:00.000Z",
            "cwd": "C:/somewhere/else",
            "message": {"role": "user", "content": "other project prompt"}
        })
    );
    write_legacy_project_transcript(&fixture, "C--somewhere-else", other_id, &other);

    let (base_url, captured, stop) = start_mock(ok_message());
    let output = run_resume(&fixture, &base_url, &["--continue"]);
    drop(stop);
    let bodies = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let texts = request_texts(bodies.last().expect("a model request"));
    let joined = ui_texts(&texts);
    assert!(joined.contains("local question"), "{texts:?}");
    assert!(joined.contains("local answer"), "{texts:?}");
    assert!(
        !joined.contains("sidechain answer"),
        "the newest entry is a subagent turn and must not become the resume tip; {texts:?}"
    );
    assert!(
        !joined.contains("other project prompt"),
        "cwd/project-key filtering must not import a sibling project; {texts:?}"
    );
    assert!(
        fixture.sessions().join(format!("{id}.json")).is_file(),
        "the imported native session must be persisted under the temp config"
    );
}

fn read_saved_session(fixture: &Fixture, id: &str) -> Value {
    let path = fixture.sessions().join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("saved session {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the saved session is JSON")
}

/// A legacy transcript whose attachment entries and user messages need the
/// load-time transforms from `conversationRecovery.ts:77-184`.
///
/// The native file the resumed run writes back is the evidence: `import` stores
/// the chain as [`session_jsonl`] entries, `Session::prepare_for_resume`
/// normalizes them in memory, and the post-turn save persists the normalized
/// transcript. The legacy source file is asserted byte-identical afterwards.
#[test]
fn a_resumed_legacy_transcript_persists_migrated_attachments_and_valid_permission_modes() {
    let fixture = Fixture::new();
    let work = fixture.work();
    let id = "88888888-8888-8888-8888-888888888888";
    let file = work.join("notes.txt");
    let directory = work.join("docs");
    let transcript = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
        json!({
            "type": "user",
            "uuid": "u1",
            "parentUuid": null,
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": work.to_string_lossy(),
            "message": {"role": "user", "content": "archive the notes"}
        }),
        json!({
            "type": "attachment",
            "uuid": "att1",
            "parentUuid": "u1",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "attachment": {"type": "new_file", "filename": file.to_string_lossy()}
        }),
        json!({
            "type": "user",
            "uuid": "u2",
            "parentUuid": "att1",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:02.000Z",
            "permissionMode": "from-another-build",
            "message": {"role": "user", "content": "keep it"}
        }),
        json!({
            "type": "attachment",
            "uuid": "att2",
            "parentUuid": "u2",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:03.000Z",
            "attachment": {"type": "new_directory", "path": directory.to_string_lossy()}
        }),
        json!({
            "type": "user",
            "uuid": "u3",
            "parentUuid": "att2",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:04.000Z",
            "permissionMode": "plan",
            "message": {"role": "user", "content": "plan it"}
        }),
        json!({
            "type": "attachment",
            "uuid": "att3",
            "parentUuid": "u3",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:05.000Z",
            "attachment": {"type": "file", "filename": file.to_string_lossy()}
        }),
        json!({
            "type": "assistant",
            "uuid": "a1",
            "parentUuid": "att3",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:06.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "archived"}]}
        }),
    );
    let path = fixture.path().join("legacy-attachments.jsonl");
    std::fs::write(&path, &transcript).expect("legacy transcript");
    let before = std::fs::read(&path).expect("read source");

    let (base_url, captured, stop) = start_mock(ok_message());
    let path_arg = path.to_string_lossy().into_owned();
    let output = run_resume(&fixture, &base_url, &["--resume", path_arg.as_str()]);
    drop(stop);
    let bodies = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        ui_texts(&request_texts(bodies.last().expect("a model request")))
            .contains("archive the notes"),
        "the imported conversation is replayed"
    );

    let saved = read_saved_session(&fixture, id);
    let entries = saved["transcript"]
        .as_array()
        .expect("the native session persists the transcript");
    let attachment = |uuid: &str| {
        entries
            .iter()
            .find(|entry| entry["uuid"].as_str() == Some(uuid))
            .unwrap_or_else(|| panic!("attachment {uuid} is missing: {saved}"))
    };
    let first = attachment("att1");
    assert_eq!(first["raw"]["attachment"]["type"], "file");
    assert_eq!(first["raw"]["attachment"]["displayPath"], "notes.txt");
    let second = attachment("att2");
    assert_eq!(second["raw"]["attachment"]["type"], "directory");
    assert_eq!(second["raw"]["attachment"]["displayPath"], "docs");
    assert_eq!(
        attachment("att3")["raw"]["attachment"]["displayPath"],
        "notes.txt",
        "an already-current attachment from an old session gets displayPath backfilled"
    );

    let user = |uuid: &str| {
        entries
            .iter()
            .find(|entry| entry["uuid"].as_str() == Some(uuid))
            .unwrap_or_else(|| panic!("user entry {uuid} is missing"))
    };
    assert!(
        user("u2")["raw"].get("permissionMode").is_none(),
        "an unknown mode from another build must not survive the load"
    );
    assert_eq!(
        user("u3")["raw"]["permissionMode"],
        "plan",
        "a valid mode is kept for the rewind path"
    );
    assert_eq!(
        std::fs::read(&path).expect("source still readable"),
        before,
        "the legacy source is never rewritten"
    );
}

/// `loadConversationForResume`'s agent-context fields plus the snapshot reader
/// (`conversationRecovery.ts:468-478`, `sessionStorage.ts:2321-2329`), and the
/// `invoked_skills` / `skill_listing` entries `restoreSkillStateFromMessages`
/// consumes (`conversationRecovery.ts:382-403`).
///
/// The saved native session is the loaded state: metadata carries the restored
/// agent context and attribution snapshot list, and the transcript still holds
/// the skill attachments the restore reads.
#[test]
fn a_resumed_legacy_transcript_restores_agent_context_attribution_and_skill_entries() {
    let fixture = Fixture::new();
    let work = fixture.work();
    let id = "99999999-9999-9999-9999-999999999999";
    let transcript = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
        json!({"type": "agent-name", "sessionId": id, "agentName": "researcher"}),
        json!({"type": "agent-color", "sessionId": id, "agentColor": "blue"}),
        json!({"type": "agent-setting", "sessionId": id, "agentSetting": "researcher"}),
        json!({"type": "mode", "sessionId": id, "mode": "normal"}),
        json!({
            "type": "attribution-snapshot",
            "messageId": "snap-1",
            "surface": "cli",
            "fileStates": {"src/lib.rs": {"contentHash": "abc", "claudeContribution": 12, "mtime": 1700000000000i64}},
            "promptCount": 4,
            "promptCountAtLastCommit": 2,
            "permissionPromptCount": 0,
            "permissionPromptCountAtLastCommit": 0,
            "escapeCount": 1,
            "escapeCountAtLastCommit": 0
        }),
        json!({
            "type": "user",
            "uuid": "u1",
            "parentUuid": null,
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": work.to_string_lossy(),
            "message": {"role": "user", "content": "research this"}
        }),
        json!({
            "type": "attachment",
            "uuid": "att1",
            "parentUuid": "u1",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "attachment": {"type": "invoked_skills", "skills": [
                {"name": "research", "path": "skills/research/SKILL.md", "content": "# research"}
            ]}
        }),
        json!({
            "type": "attachment",
            "uuid": "att2",
            "parentUuid": "att1",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:02.000Z",
            "attachment": {"type": "skill_listing", "content": "- research", "skillCount": 1, "isInitial": true}
        }),
        json!({
            "type": "assistant",
            "uuid": "a1",
            "parentUuid": "att2",
            "sessionId": id,
            "timestamp": "2026-01-01T00:00:03.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}]}
        }),
    );
    let path = fixture.path().join("legacy-context.jsonl");
    std::fs::write(&path, &transcript).expect("legacy transcript");

    let (base_url, captured, stop) = start_mock(ok_message());
    let path_arg = path.to_string_lossy().into_owned();
    let output = run_resume(&fixture, &base_url, &["--resume", path_arg.as_str()]);
    drop(stop);
    let _ = wait_for_capture(captured);

    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let saved = read_saved_session(&fixture, id);
    let metadata = &saved["metadata"];
    assert_eq!(metadata["agent_name"], "researcher");
    assert_eq!(metadata["agent_color"], "blue");
    assert_eq!(metadata["agent_setting"], "researcher");
    assert_eq!(metadata["mode"], "normal");
    let snapshots = metadata["attribution_snapshots"]
        .as_array()
        .expect("the attribution snapshot list is restored");
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0]["messageId"], "snap-1");
    assert_eq!(snapshots[0]["promptCount"], 4);
    assert_eq!(
        snapshots[0]["fileStates"]["src/lib.rs"]["claudeContribution"],
        12
    );

    let entries = saved["transcript"].as_array().expect("transcript");
    let skills = entries
        .iter()
        .find(|entry| entry["uuid"].as_str() == Some("att1"))
        .expect("invoked_skills survives as a transcript entry");
    assert_eq!(skills["raw"]["attachment"]["type"], "invoked_skills");
    assert_eq!(skills["raw"]["attachment"]["skills"][0]["name"], "research");
    let listing = entries
        .iter()
        .find(|entry| entry["uuid"].as_str() == Some("att2"))
        .expect("skill_listing survives as a transcript entry");
    assert_eq!(listing["raw"]["attachment"]["type"], "skill_listing");
}
