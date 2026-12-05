//! E2E r123 target 4 — a stale-read refusal reaches the model as
//! `is_error: true` with legacy's exact sentence, on the real wire.
//!
//! Legacy's guard is the second half of `FileEditTool.validateInput`
//! (`src/tools/FileEditTool/FileEditTool.ts:286-311`): the recorded
//! `readFileState` timestamp says the file changed, the whole-read content
//! fallback (`fileContent === readTimestamp.content`) does not match either, so
//! the call is refused with
//!
//! ```text
//! File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.
//! ```
//!
//! and `errorCode: 7`. A refusal is a **tool error**, so the loop reports it back
//! to the model as `{type:'tool_result', tool_use_id, content, is_error:true}`
//! rather than aborting the run.
//!
//! Why the binary and not `tools::workspace::verify_unchanged`'s unit tests:
//! those prove the comparison, not the delivery. A port that computed the right
//! refusal and then dropped it (or sent it with `is_error` absent, which makes
//! the model read a refusal as success) passes them and fails a user.
//!
//! The file is changed by the MOCK, between its reply to request 1 and its reply
//! to request 2, i.e. while the binary is mid-turn. That is the only way to
//! produce a genuine stale read without racing the child process on a timer: the
//! read happens after `Read` runs and before `Edit` runs, and the mock owns that
//! interval.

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

/// `FileEditTool.ts:306`, restated (no `[lib]`, so `file_tools::EDIT_STALE` is
/// unreachable from an integration target). Drift must fail this fixture.
const LEGACY_STALE: &str =
    "File has been unexpectedly modified. Read it again before attempting to write it.";

struct Reply {
    body: String,
}

fn mock(
    replies: Vec<Reply>,
    after_each: Vec<Box<dyn Fn() + Send>>,
) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for (index, reply) in replies.into_iter().enumerate() {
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
            // Runs AFTER the reply is on the socket, so the side effect lands
            // while the CLI processes that reply.
            if let Some(effect) = after_each.get(index) {
                effect();
            }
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
        "id": "msg_r123_stale", "type": "message", "role": "assistant", "model": "r123-model",
        "content": content,
        "stop_reason": stop_reason,
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
    .to_string()
}

/// The `tool_result` block for `tool_use_id` in request `index`, with the role of
/// the message that carried it.
fn result_for(requests: &[Value], index: usize, tool_use_id: &str) -> (String, Value) {
    requests[index]["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("request {index} has no messages: {}", requests[index]))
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
        .find(|(_, block)| block["type"] == "tool_result" && block["tool_use_id"] == tool_use_id)
        .unwrap_or_else(|| panic!("no tool_result for {tool_use_id} in request {index}"))
}

#[test]
fn a_stale_edit_is_reported_to_the_model_as_an_error_result() {
    let work = scratch("stale-edit/work");
    let config = scratch("stale-edit/config");
    let target = work.join("note.txt");
    std::fs::write(&target, "alpha-before-read\n").unwrap();

    // Changed AFTER the reply to request 1, i.e. after `Read` ran and before
    // `Edit` runs, which is the window legacy's timestamp records.
    let changed = target.clone();
    let rewrite = Box::new(move || {
        std::fs::write(&changed, "beta-changed-behind-the-read\n").unwrap();
    });

    let (url, rx, handle) = mock(
        vec![
            Reply {
                body: assistant(
                    json!([{
                        "type": "tool_use",
                        "id": "toolu_r123_read_1",
                        "name": "Read",
                        "input": {"file_path": "note.txt"}
                    }]),
                    "tool_use",
                ),
            },
            Reply {
                body: assistant(
                    json!([{
                        "type": "tool_use",
                        "id": "toolu_r123_edit_1",
                        "name": "Edit",
                        "input": {
                            "file_path": "note.txt",
                            "old_string": "alpha-before-read",
                            "new_string": "gamma-after-edit"
                        }
                    }]),
                    "tool_use",
                ),
            },
            Reply {
                body: assistant(
                    json!([{"type": "text", "text": "the edit was refused"}]),
                    "end_turn",
                ),
            },
        ],
        vec![Box::new(|| {}), rewrite, Box::new(|| {})],
    );

    let output = cli(
        &work,
        &config,
        &url,
        &[
            "-p",
            "read then edit",
            "--tools",
            "Read,Edit",
            "--allowed-tools",
            "Read,Edit",
        ],
    );
    let requests = take(rx);
    handle.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "a refused edit must not fail the run: stdout={stdout:.800} stderr={stderr:.800}"
    );
    assert_eq!(
        requests.len(),
        3,
        "Read, Edit, then the closing turn: every request must have been made"
    );

    // The read did happen first, so the refusal is about staleness and not about
    // a missing snapshot (which is a different sentence, `NOT_READ_YET`).
    let (read_role, read) = result_for(&requests, 1, "toolu_r123_read_1");
    assert_eq!(read_role, "user");
    let read_text = read["content"]
        .as_str()
        .unwrap_or_else(|| panic!("read result is text: {read}"));
    assert!(
        read_text.contains("alpha-before-read"),
        "the Read must have captured the pre-change bytes, got {read_text:?}"
    );
    assert_ne!(
        read["is_error"],
        json!(true),
        "a successful Read is not an error: {read}"
    );

    // The refusal itself.
    let (edit_role, edit) = result_for(&requests, 2, "toolu_r123_edit_1");
    assert_eq!(edit_role, "user", "a tool_result travels in a user message");
    assert_eq!(
        edit["is_error"],
        json!(true),
        "a refusal MUST be flagged as an error or the model reads it as success: {edit}"
    );
    assert_eq!(
        edit["content"].as_str(),
        Some(LEGACY_STALE),
        "the refusal text must be legacy's `FILE_UNEXPECTEDLY_MODIFIED_ERROR`, got {}",
        edit["content"]
    );

    // A refusal leaves the file exactly as the interfering writer left it.
    assert_eq!(
        std::fs::read_to_string(&target).ok().as_deref(),
        Some("beta-changed-behind-the-read\n"),
        "the refused Edit must not have written a byte"
    );

    // And the loop carried on to the model's closing text.
    let envelope: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {stdout:.300}")
    });
    assert_eq!(envelope["result"], "the edit was refused");
    assert_eq!(
        envelope["is_error"], false,
        "a handled tool error is not a failed run"
    );
}
