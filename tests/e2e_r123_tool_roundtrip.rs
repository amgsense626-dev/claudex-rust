//! E2E r123 target 1 — `Bash` tool round trip on the real Messages wire.
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so the only honest seams
//! from an integration target are argv, stdin, stdout, exit status and the
//! request body (see the header of `tests/api_protocol_verification.rs`). This
//! file spawns the real `codeness` binary against a loopback Messages endpoint
//! that answers with a `tool_use` block for `Bash`, and asserts on the SECOND
//! request body — the one the model reads.
//!
//! What is pinned:
//!
//! * the tool actually ran (its real stdout is in the result), not that a stub
//!   said so;
//! * `tool_result.tool_use_id` equals the assistant's `tool_use.id`, which is
//!   the permanent-400 failure mode if it drifts (`src/services/api/claude.ts`
//!   pairs strictly by id);
//! * the assistant `tool_use` block is replayed unchanged into request 2;
//! * role pairing: `messages` is strictly user/assistant alternating, the
//!   `tool_result` arrives in a **user** message, and the system prompt stays
//!   in the top-level `system` parameter (one entry, never a `system` role
//!   inside `messages[]` — `src/services/api/claude.ts` sends it as a
//!   parameter, `buildSystemPromptBlocks`).
//!
//! Loopback only, fake credentials only, no network egress: both
//! `CODENESS_BASE_URL` and `ANTHROPIC_BASE_URL` point at the mock, because
//! `applyPersistedCustomApiEndpointEnv` (`src/utils/managedEnv.ts:204-214`)
//! deletes the latter out of the process env before provider resolution.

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

// ---------------------------------------------------------------------------
// Loopback Messages endpoint
// ---------------------------------------------------------------------------

/// One served reply: HTTP status, content type, body.
struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn json(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: body.into(),
        }
    }
}

/// A captured request: request line, lower-cased headers, parsed body.
#[derive(Debug, Clone)]
struct Captured {
    request_line: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Serve `replies` in order on an ephemeral loopback port, capturing every
/// request. Ephemeral bind is mandatory: a fixed port would let one fixture read
/// another's request.
fn mock(
    replies: Vec<Reply>,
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
            let (head, body_text) = read_request(&mut socket);
            let mut headers = Vec::new();
            for line in head.lines().skip(1) {
                if let Some((name, value)) = line.split_once(':') {
                    headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                }
            }
            let body = serde_json::from_str(&body_text).unwrap_or_else(|error| {
                panic!("the CLI sent a body that is not JSON ({error}): {body_text:.300}")
            });
            captured.push(Captured {
                request_line: head.lines().next().unwrap_or_default().to_owned(),
                headers,
                body,
            });
            write_reply(&mut socket, &reply);
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

/// Read one HTTP request; returns the raw header block and the body text.
///
/// The blocking flip belongs here: on Windows an accepted socket inherits the
/// listener's non-blocking mode, so a `read` straight after `accept` returns
/// os error 10035 instead of blocking.
fn read_request(socket: &mut std::net::TcpStream) -> (String, String) {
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
    (
        head,
        String::from_utf8_lossy(&data[header_end..header_end + length]).to_string(),
    )
}

fn write_reply(socket: &mut std::net::TcpStream, reply: &Reply) {
    let payload = reply.body.as_bytes();
    write!(
        socket,
        "HTTP/1.1 {} Mocked\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.status,
        reply.content_type,
        payload.len()
    )
    .unwrap();
    socket.write_all(payload).unwrap();
    socket.flush().unwrap();
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

fn take(receiver: mpsc::Receiver<Vec<Captured>>) -> Vec<Captured> {
    receiver
        .recv_timeout(Duration::from_secs(120))
        .expect("the mock never received a request from the CLI")
}

/// A scratch directory under `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("e2e-r123")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// Run the real binary against `base_url`.
fn cli(work: &Path, config: &Path, base_url: &str, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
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
        .args(args);
    command.output().expect("the codeness binary runs")
}

fn assistant(content: Value, stop_reason: &str) -> Value {
    json!({
        "id": "msg_r123", "type": "message", "role": "assistant", "model": "r123-model",
        "content": content,
        "stop_reason": stop_reason,
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

/// Every `role` in `messages`, in order.
fn roles(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("messages must be an array: {body}"))
        .iter()
        .map(|message| message["role"].as_str().unwrap_or_default().to_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

#[test]
fn bash_tool_use_runs_and_the_real_stdout_round_trips_into_request_two() {
    let work = scratch("tool-roundtrip/work");
    let config = scratch("tool-roundtrip/config");
    // The marker is unique to this file so a copy/paste from another fixture
    // cannot accidentally satisfy the assertion.
    let marker = "r123-bash-roundtrip-ok";
    let (url, rx, handle) = mock(vec![
        Reply::json(
            assistant(
                json!([{
                    "type": "tool_use",
                    "id": "toolu_r123_bash_1",
                    "name": "Bash",
                    "input": {"command": format!("echo {marker}"), "description": "r123 echo"}
                }]),
                "tool_use",
            )
            .to_string(),
        ),
        Reply::json(
            assistant(
                json!([{"type": "text", "text": "the command ran"}]),
                "end_turn",
            )
            .to_string(),
        ),
    ]);

    let output = cli(
        &work,
        &config,
        &url,
        &[
            "-p",
            "run the echo",
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ],
    );
    let requests = take(rx);
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "the tool loop did not complete: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");
    assert!(
        requests[1].request_line.starts_with("POST /v1/messages"),
        "unexpected request line {:?}",
        requests[1].request_line
    );
    assert_eq!(
        requests[1].header("x-api-key"),
        Some("r123-e2e-fixture-key"),
        "both requests carry the configured key"
    );

    let second = &requests[1].body;
    let messages = second["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("second body has no messages array: {second}"));

    // --- role pairing -------------------------------------------------------
    let observed = roles(second);
    assert!(
        observed.contains(&"user".to_owned()) && observed.contains(&"assistant".to_owned()),
        "messages must carry both roles: {observed:?}"
    );
    assert_eq!(
        observed,
        vec!["user", "assistant", "user"],
        "the transcript this run produces: `normalizeMessagesForAPI` merged the \
         injected context turn into the human prompt, then the tool loop appends \
         the assistant `tool_use` and the user-side `tool_result`"
    );
    assert_ne!(
        observed.last().map(String::as_str),
        Some("assistant"),
        "the newly appended turn must be the user-side tool_result: {observed:?}"
    );

    // --- the system prompt is a parameter, not a message --------------------
    assert!(
        !observed.iter().any(|role| role == "system"),
        "the system prompt must never appear as a message role: {observed:?}"
    );
    let system = &second["system"];
    assert!(
        system.is_array(),
        "`system` must be the block array `buildSystemPromptBlocks` sends: {system}"
    );
    assert_eq!(
        system.as_array().map(Vec::len),
        Some(2),
        "legacy sends the attribution header as block 0 and the joined system \
         prompt as block 1 (`claude.ts:1364-1371`): {system}"
    );
    assert!(
        system[0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("x-anthropic-billing-header")),
        "block 0 is the attribution header: {system}"
    );

    // --- the tool_use is replayed unchanged --------------------------------
    let replay = messages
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
        .find(|(_, block)| block["type"] == "tool_use")
        .unwrap_or_else(|| panic!("the assistant tool_use was never replayed: {second}"));
    assert_eq!(
        replay.0, "assistant",
        "a tool_use block belongs to the assistant"
    );
    assert_eq!(replay.1["id"], "toolu_r123_bash_1");
    assert_eq!(replay.1["name"], "Bash");
    assert_eq!(replay.1["input"]["command"], format!("echo {marker}"));

    // --- the result pairs by id and carries the REAL stdout ----------------
    let (result_role, result) = messages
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
        .unwrap_or_else(|| panic!("no tool_result block was sent back: {second}"));
    assert_eq!(
        result_role, "user",
        "a tool_result is delivered in a user message: {result}"
    );
    assert_eq!(result["tool_use_id"], "toolu_r123_bash_1");
    let content = result["content"]
        .as_str()
        .unwrap_or_else(|| panic!("a Bash result is text: {result}"));
    assert!(
        content.contains(marker),
        "the tool_result must carry the command's real stdout ({marker}), got {content:?}"
    );
    assert_ne!(
        result["is_error"],
        json!(true),
        "a successful command must not be reported as an error: {result}"
    );

    // --- and the loop ends on the model's final text ----------------------
    let printed = String::from_utf8_lossy(&output.stdout).to_string();
    let envelope: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {printed:.300}")
    });
    assert_eq!(envelope["result"], "the command ran");
    assert_eq!(envelope["is_error"], false);
}

/// DEFECT r123-e2e-1 — consecutive `user` messages are merged like
/// `normalizeMessagesForAPI`.
///
/// Legacy merges adjacent user turns unconditionally in
/// `normalizeMessagesForAPI` (`src/utils/messages.ts:2187-2195`, "If the last
/// message is also a user message, merge them"), and `mergeUserMessages`
/// (`:2411-2449`) concatenates the two content arrays through
/// `joinTextAtSeam`/`hoistToolResults`.
///
/// That merge is what makes `prependUserContext`'s injected `<system-reminder>`
/// turn (`src/query.ts:660` → `src/utils/api.ts:449-474`) share ONE `messages[]`
/// entry with the human prompt. Measured against the real TypeScript function,
/// not inferred: `oracle_merge.tmp.ts` drove `normalizeMessagesForAPI([metaTurn,
/// promptTurn])` under bun 1.4.0 and printed
/// `[{role:"user", blocks:[{text:"<system-reminder>…</system-reminder>\n\n"},
/// {text:"run the echo"}]}]` — one message, two text blocks, the seam carrying
/// an extra `\n`.
///
/// The sibling test above used to pin the unmerged port shape
/// (`["user","user","assistant","user"]`); with the fix it pins legacy's
/// `["user","assistant","user"]`. This test pins the one-message body itself.
#[test]
fn defect_r123_e2e_1_adjacent_user_turns_are_merged_like_normalize_messages_for_api() {
    let work = scratch("defect-merge/work");
    let config = scratch("defect-merge/config");
    let (url, rx, handle) = mock(vec![Reply::json(
        assistant(json!([{"type": "text", "text": "pong"}]), "end_turn").to_string(),
    )]);
    let output = cli(
        &work,
        &config,
        &url,
        &["-p", "ping", "--tools", "", "--allowed-tools", ""],
    );
    let requests = take(rx);
    handle.join().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let first = &requests[0].body;
    let observed = roles(first);
    assert_eq!(
        observed,
        vec!["user"],
        "legacy's single user turn (context blocks + prompt blocks), got {observed:?}"
    );
    let blocks = first["messages"][0]["content"]
        .as_array()
        .unwrap_or_else(|| panic!("the merged turn is a block array: {}", first["messages"][0]));
    assert_eq!(blocks.len(), 2, "context text + prompt text: {blocks:?}");
    assert!(
        blocks[0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("<system-reminder>")),
        "the injected context turn comes first: {blocks:?}"
    );
    // The oracle's meta block ends `</system-reminder>\n\n`: the context turn
    // already ends in one `\n` and `joinTextAtSeam` adds the second, because its
    // seam block is text and the prompt's first block is text too.
    assert!(
        blocks[0]["text"]
            .as_str()
            .is_some_and(|text| text.ends_with("</system-reminder>\n\n")),
        "the text/text seam carries legacy's extra newline: {blocks:?}"
    );
    assert_eq!(blocks[1]["text"], "ping", "the prompt is the second block");
}
