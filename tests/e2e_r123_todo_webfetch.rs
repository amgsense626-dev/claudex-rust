//! E2E r123 target 3a — `TodoWrite`'s `tool_result` shape on the real wire.
//!
//! Legacy's mapper is `mapToolResultToToolResultBlockParam`
//! (`src/tools/TodoWriteTool/TodoWriteTool.ts:104-117`): the block is
//! `{type:'tool_result', tool_use_id, content}` where `content` is the base
//! sentence, plus a `\n\nNOTE: …` sentence only when `verificationNudgeNeeded`.
//! The base sentence is a **string**, not a block array, and the block carries
//! no `is_error` key at all — the mapper never sets one, and legacy only adds
//! `is_error: true` on the failure path.
//!
//! So the three things this fixture pins, from the second request body:
//!
//! 1. `content` is the exact base sentence, byte for byte (em dash rules in this
//!    tree have silently drifted before, and the sentence is copied into the
//!    model's context so a reworded one is a behaviour change);
//! 2. `content` is a STRING — an array of one text block would be a different
//!    wire shape, and `src/providers.rs`'s error sanitiser rewrites arrays;
//! 3. no `is_error: true`, and `tool_use_id` pairs with the call.
//!
//! Why the binary and not `tools::todo`'s unit tests: those call
//! `TodoStore::update` directly, so a result that never reaches the wire (a
//! `ToolResult` whose `content` is reformatted by an adapter, or a tool that is
//! advertised but never dispatched) still passes them. Same reason as
//! `tests/pdf_wire_fixture.rs`'s header.
//!
//! The verification nudge is deliberately NOT asserted as absent-in-spec: the
//! port gates it on `verification_nudge_enabled`, which `TodoStore::default`
//! leaves false because legacy gates it on a build feature plus a GrowthBook
//! flag (`todo.rs:112-119`). Asserting the base sentence exactly is the right
//! assertion under both settings, since the nudge is a suffix.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// `RESULT_BASE` (`src/tools/TodoWriteTool/TodoWriteTool.ts:105`), restated
/// rather than imported: `Cargo.toml` declares no `[lib]`, so an integration
/// target cannot reach `tools::todo`. A drift in the port's copy must fail this.
const LEGACY_BASE: &str = "Todos have been modified successfully. Ensure that you continue to use the todo list to track your progress. Please proceed with the current tasks if applicable";

struct Reply {
    body: String,
}

fn mock(replies: Vec<Reply>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut socket = loop {
                match listener.accept() {
                    Ok((connection, _)) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            let body = read_request(&mut socket);
            captured.push(
                serde_json::from_str(&body)
                    .unwrap_or_else(|error| panic!("body is not JSON ({error}): {body:.300}")),
            );
            write_reply(&mut socket, &reply.body);
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

fn read_request(socket: &mut std::net::TcpStream) -> String {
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
    let head = String::from_utf8_lossy(&data[..header_end]).to_string();
    let length: usize = head
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    while data.len() < header_end + length {
        let count = socket.read(&mut chunk).expect("mock reads the body");
        assert!(count > 0, "request body truncated mid-read");
        data.extend_from_slice(&chunk[..count]);
    }
    String::from_utf8_lossy(&data[header_end..header_end + length]).to_string()
}

fn write_reply(socket: &mut std::net::TcpStream, body: &str) {
    write!(
        socket,
        "HTTP/1.1 200 Mocked\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    socket.flush().unwrap();
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

fn take(receiver: mpsc::Receiver<Vec<Value>>) -> Vec<Value> {
    receiver
        .recv_timeout(Duration::from_secs(120))
        .expect("the mock never received a request from the CLI")
}

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("e2e-r123")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

fn cli(work: &Path, config: &Path, base_url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(work)
        .env("CODENESS_CONFIG_DIR", config)
        .env("CODENESS_API_KEY", "r123-e2e-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        // Todo v1 is the non-interactive default (`tools/mod.rs:1746`), but an
        // inherited `CLAUDE_CODE_ENABLE_TASKS` would swap TodoWrite for the Task
        // quartet and this fixture would be asserting about a tool that is not
        // advertised. Remove it rather than set it, so the default is measured.
        .env_remove("CLAUDE_CODE_ENABLE_TASKS")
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
        ])
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

fn assistant(content: Value, stop_reason: &str) -> String {
    json!({
        "id": "msg_r123_todo", "type": "message", "role": "assistant", "model": "r123-model",
        "content": content,
        "stop_reason": stop_reason,
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
    .to_string()
}

#[test]
fn todowrite_result_on_the_wire_is_legacys_exact_string() {
    let work = scratch("todowrite/work");
    let config = scratch("todowrite/config");
    let (url, rx, handle) = mock(vec![
        Reply {
            body: assistant(
                json!([{
                    "type": "tool_use",
                    "id": "toolu_r123_todo_1",
                    "name": "TodoWrite",
                    "input": {"todos": [
                        {"content": "write the fixture", "status": "in_progress", "activeForm": "writing the fixture"},
                        {"content": "run it", "status": "pending", "activeForm": "running it"}
                    ]}
                }]),
                "tool_use",
            ),
        },
        Reply {
            body: assistant(
                json!([{"type": "text", "text": "todos stored"}]),
                "end_turn",
            ),
        },
    ]);

    let output = cli(
        &work,
        &config,
        &url,
        &[
            "-p",
            "track this",
            "--tools",
            "TodoWrite",
            "--allowed-tools",
            "TodoWrite",
        ],
    );
    let requests = take(rx);
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "the todo round trip failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    // The tool really was advertised: a run where `--tools TodoWrite` silently
    // dropped the definition would still produce two requests if the mock's
    // tool_use were executed blind, so pin the advertisement itself.
    let advertised = requests[0]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools array: {}", requests[0]["tools"]));
    assert!(
        advertised.iter().any(|tool| tool["name"] == "TodoWrite"),
        "TodoWrite must be advertised for this session, got {:?}",
        advertised
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect::<Vec<_>>()
    );

    let second = &requests[1];
    let result = second["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("second body has no messages: {second}"))
        .iter()
        .flat_map(|message| {
            message["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |block| {
                    (
                        message["role"].as_str().unwrap_or_default().to_owned(),
                        block,
                    )
                })
        })
        .find(|(_, block)| block["type"] == "tool_result")
        .unwrap_or_else(|| panic!("no tool_result reached the wire: {second}"));

    assert_eq!(result.0, "user", "a tool_result travels in a user message");
    assert_eq!(result.1["tool_use_id"], "toolu_r123_todo_1");
    assert_eq!(
        result.1["content"].as_str(),
        Some(LEGACY_BASE),
        "the tool_result content must be legacy's base sentence as ONE string, got {}",
        result.1["content"]
    );
    assert_ne!(
        result.1["is_error"],
        json!(true),
        "a successful TodoWrite is not an error result: {}",
        result.1
    );

    // The loop ended on the model's text, so the result was accepted, not retried.
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let envelope: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {stdout:.300}")
    });
    assert_eq!(envelope["result"], "todos stored");
    assert_eq!(envelope["is_error"], false);
}

/// The same sentence, reconstructed from the port's own module source, must
/// match the legacy constant this fixture pins. A `#[lib]`-less crate gives no
/// way to import `RESULT_BASE`, so this reads the file instead — it is the only
/// mechanical link between the assertion above and the source it targets.
#[test]
fn the_pinned_sentence_still_matches_the_port_source() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tools/todo.rs");
    let source = std::fs::read_to_string(&path).expect("read rust/tools/todo.rs");
    let line = source
        .lines()
        .find(|line| line.contains("const RESULT_BASE: &str = "))
        .unwrap_or_else(|| panic!("RESULT_BASE is gone from {}", path.display()));
    let quoted = line
        .split_once("= \"")
        .and_then(|(_, rest)| rest.strip_suffix("\";"))
        .unwrap_or_else(|| panic!("RESULT_BASE is not a plain string literal: {line}"));
    assert_eq!(
        quoted, LEGACY_BASE,
        "rust/tools/todo.rs's RESULT_BASE and the legacy constant this fixture pins have diverged"
    );
}
