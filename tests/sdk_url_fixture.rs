//! Black-box `--sdk-url` fixture: a loopback WebSocket host stands in for the
//! SDK client, so the assertions are made on the REAL transport bytes the
//! binary writes, not on an internal writer double.
//!
//! The provider is the same loopback HTTP shape `tests/cli_fixture.rs` uses.
//! `--sdk-url` implies `--print`, `--input-format stream-json`,
//! `--output-format stream-json` and `--verbose` (`src/main.tsx:1242-1257`), so
//! every assertion below runs without those flags on the command line.
//!
//! What is pinned:
//!
//! 1. the first socket frame is `system/init`, then the assistant message, then
//!    the terminal `result` — the legacy SDK stream order, and proof the
//!    verbose auto-enable happened (the writer suppresses per-message frames
//!    for print-mode stream-json without verbose);
//! 2. local stdout stays empty (legacy's non-bridge `RemoteIO` writes nothing
//!    to the process stdout);
//! 3. the forced `'stdio'` permission strategy sends a real `can_use_tool`
//!    control request over the socket: an SDK `allow` lets the would-ask Write
//!    execute, an SDK `deny` keeps it off disk and the host's message reaches
//!    the provider as the tool result;
//! 4. an explicitly conflicting format pair still gets legacy's
//!    `src/main.tsx:1836-1842` sentence;
//! 5. `--help` does not list the flag (legacy's `.hideHelp()`).

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Provider fixture (same shape as tests/cli_fixture.rs)
// ---------------------------------------------------------------------------

fn provider(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(120);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("provider accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request ended before headers");
                data.extend_from_slice(&chunk[..count]);
                if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request body truncated");
                data.extend_from_slice(&chunk[..count]);
            }
            requests.push(serde_json::from_slice(&data[header_end..header_end + length]).unwrap());
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            socket.flush().unwrap();
        }
        sender.send(requests).unwrap();
    });
    (address, receiver, handle)
}

fn answer(text: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":text},"finish_reason":null}]}),
        json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
    )
}

fn write_call(path: &str, content: &str) -> String {
    let arguments = json!({"file_path": path, "content": content}).to_string();
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "write-1",
                        "type": "function",
                        "function": {
                            "name": "Write",
                            "arguments": arguments
                        }
                    }]
                },
                "finish_reason": null
            }]
        }),
        json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})
    )
}

// ---------------------------------------------------------------------------
// Loopback SDK WebSocket host
// ---------------------------------------------------------------------------

/// How the loopback SDK host answers a `can_use_tool` control request.
#[derive(Clone, Copy)]
enum PermissionReply {
    Allow,
    Deny(&'static str),
}

/// What the loopback SDK host saw.
struct SdkHostResult {
    /// Every JSON frame the client wrote, until `result`.
    frames: Vec<Value>,
    /// `request_id` of every `can_use_tool` request this host answered. A
    /// non-empty list proves a control request AND its response crossed the
    /// real socket.
    answered: Vec<String>,
}

/// Accept one WebSocket client, send it `prompt`, answer every `can_use_tool`
/// request with `reply`, and collect every JSON frame it writes until a
/// `result` frame arrives or the deadline passes.
///
/// `parked_control` names a `control_request` the host sends *before* the
/// permission answer, so it arrives while the client is still waiting and the
/// round-trip has to park it.
fn sdk_socket_server(
    prompt: &str,
    reply: Option<PermissionReply>,
    parked_control: Option<&'static str>,
    send_initialize: bool,
) -> (String, thread::JoinHandle<SdkHostResult>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("ws://{}/session", listener.local_addr().unwrap());
    let prompt = prompt.to_owned();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(120);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("the SDK client never connected: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut socket = tungstenite::accept(stream).expect("WebSocket handshake");
        if send_initialize {
            // The SDK client's first control request, sent BEFORE the prompt so
            // it is handled at the top of `run_sdk_remote`'s loop rather than
            // racing a turn in flight. `run_sdk_remote` must answer it from the
            // startup facts, not StructuredIo's `{}` fallback
            // (`print.ts:4336-4520`).
            socket
                .send(tungstenite::Message::Text(
                    format!(
                        "{}\n",
                        json!({
                            "type": "control_request",
                            "request_id": "init-1",
                            "request": {"subtype": "initialize"},
                        })
                    )
                    .into(),
                ))
                .expect("send the initialize request");
        }
        socket
            .send(tungstenite::Message::Text(
                format!(
                    "{}\n",
                    json!({
                        "type": "user",
                        "message": { "role": "user", "content": prompt },
                        "parent_tool_use_id": Value::Null,
                        "session_id": "fixture-session"
                    })
                )
                .into(),
            ))
            .expect("send the user frame");
        let mut frames = Vec::new();
        let mut answered = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            match socket.read() {
                Ok(tungstenite::Message::Text(text)) => {
                    let value: Value =
                        serde_json::from_str(&text).expect("every client frame is JSON");
                    if value.get("type").and_then(Value::as_str) == Some("control_request")
                        && value["request"]["subtype"] == json!("can_use_tool")
                    {
                        if let Some(request_id) = parked_control {
                            socket
                                .send(tungstenite::Message::Text(
                                    format!(
                                        "{}\n",
                                        json!({
                                            "type": "control_request",
                                            "request_id": request_id,
                                            "request": {"subtype": "interrupt"},
                                        })
                                    )
                                    .into(),
                                ))
                                .expect("send the parked interrupt");
                        }
                        if let Some(reply) = reply {
                            let request_id = value["request_id"].clone();
                            let payload = match reply {
                                PermissionReply::Allow => json!({
                                    "behavior": "allow",
                                    // Required by the legacy allow schema; an
                                    // empty map keeps the original input.
                                    "updatedInput": {},
                                }),
                                PermissionReply::Deny(message) => json!({
                                    "behavior": "deny",
                                    "message": message,
                                    "interrupt": false,
                                }),
                            };
                            socket
                                .send(tungstenite::Message::Text(
                                    format!(
                                        "{}\n",
                                        json!({
                                            "type": "control_response",
                                            "response": {
                                                "subtype": "success",
                                                "request_id": request_id,
                                                "response": payload,
                                            },
                                        })
                                    )
                                    .into(),
                                ))
                                .expect("send the can_use_tool response");
                            answered.push(request_id.as_str().unwrap().to_string());
                        }
                    }
                    let done = value.get("type").and_then(Value::as_str) == Some("result");
                    frames.push(value);
                    if done {
                        // End the session with a PERMANENT close code (1002),
                        // which legacy's WebSocketTransport treats as
                        // "server has definitively ended the session"
                        // (`WebSocketTransport.ts:423-455`): no reconnect storm,
                        // `onClose` fires, and RemoteIO's input ends. A clean
                        // 1000 close would be retried by design.
                        let _ = socket.close(Some(tungstenite::protocol::CloseFrame {
                            code: tungstenite::protocol::frame::coding::CloseCode::Protocol,
                            reason: "fixture done".into(),
                        }));
                        let _ = socket.flush();
                        break;
                    }
                }
                Ok(tungstenite::Message::Close(_)) => break,
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                // The client may exit without a WebSocket close handshake; the
                // collected frames are the assertion.
                Err(_) => break,
            }
        }
        SdkHostResult { frames, answered }
    });
    (address, handle)
}

fn run_sdk(
    dir: &std::path::Path,
    provider_url: &str,
    sdk_url: &str,
    extra: &[&str],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            provider_url,
            "--model",
            "fixture",
            "--sdk-url",
            sdk_url,
        ])
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    wait_with_timeout(child, Duration::from_secs(120))
}

/// `Child::wait_timeout` is not in std, and a hung loop must fail the fixture
/// with the child's stderr, not wedge the test process.
fn wait_with_timeout(mut child: std::process::Child, timeout: Duration) -> std::process::Output {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let status = child.wait().unwrap();
    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    let mut stderr = Vec::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .unwrap();
    std::process::Output {
        status,
        stdout,
        stderr,
    }
}

fn text_of(frames: &[Value]) -> String {
    frames
        .iter()
        .map(|frame| frame.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn sdk_url_streams_init_assistant_and_result_over_the_loopback_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (provider_url, requests, provider_handle) = provider(vec![answer("sdk answer")]);
    let (sdk_url, sdk_handle) = sdk_socket_server("hi", None, None, false);

    let output = run_sdk(dir.path(), &provider_url, &sdk_url, &[]);
    let host = sdk_handle.join().expect("SDK socket thread");
    let frames = &host.frames;
    let requests = match requests.recv() {
        Ok(requests) => requests,
        Err(error) => panic!(
            "provider requests: {error}; sdk frames: {}; stderr: {}",
            text_of(&frames),
            String::from_utf8_lossy(&output.stderr)
        ),
    };
    provider_handle.join().unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "stderr={stderr}");
    assert!(
        output.stdout.is_empty(),
        "the SDK stream must not leak to local stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(requests.len(), 1, "one provider round");
    assert!(
        !frames.is_empty(),
        "the SDK socket received no frames; stderr={stderr}"
    );

    assert_eq!(
        frames[0]["type"],
        "system",
        "first frame must be system/init: {}",
        text_of(&frames)
    );
    assert_eq!(frames[0]["subtype"], "init");

    let assistant = frames
        .iter()
        .find(|frame| frame["type"] == "assistant")
        .unwrap_or_else(|| panic!("no assistant frame: {}", text_of(&frames)));
    assert!(
        assistant.to_string().contains("sdk answer"),
        "assistant frame must carry the answer: {assistant}"
    );

    let result = frames
        .iter()
        .rev()
        .find(|frame| frame["type"] == "result")
        .expect("a terminal result frame");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "sdk answer");
}

/// The host's `allow` is honoured: the tool executes, and both the
/// `can_use_tool` request and its correlated `control_response` crossed the
/// real loopback WebSocket.
#[test]
fn sdk_url_can_use_tool_allow_executes_the_tool_and_the_request_crosses_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (provider_url, requests, provider_handle) = provider(vec![
        write_call("sdk-note.txt", "written by the SDK allow"),
        answer("done"),
    ]);
    let (sdk_url, sdk_handle) =
        sdk_socket_server("write a file", Some(PermissionReply::Allow), None, false);

    let output = run_sdk(dir.path(), &provider_url, &sdk_url, &[]);
    let host = sdk_handle.join().expect("SDK socket thread");
    let requests = match requests.recv() {
        Ok(requests) => requests,
        Err(error) => panic!(
            "provider requests: {error}; sdk frames: {}; stderr: {}",
            text_of(&host.frames),
            String::from_utf8_lossy(&output.stderr)
        ),
    };
    provider_handle.join().unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("sdk-note.txt")).unwrap(),
        "written by the SDK allow",
        "an SDK allow must let the would-ask tool execute"
    );

    let control = host
        .frames
        .iter()
        .find(|frame| {
            frame["type"] == json!("control_request")
                && frame["request"]["subtype"] == json!("can_use_tool")
        })
        .unwrap_or_else(|| {
            panic!(
                "no can_use_tool request crossed the socket: {}",
                text_of(&host.frames)
            )
        });
    assert_eq!(control["request"]["tool_name"], json!("Write"));
    assert_eq!(control["request"]["tool_use_id"], json!("write-1"));
    assert_eq!(
        control["request"]["input"]["file_path"],
        json!("sdk-note.txt")
    );
    let request_id = control["request_id"].as_str().expect("request id");
    assert!(
        host.answered.iter().any(|answered| answered == request_id),
        "the host answered a different request id: {:?}",
        host.answered
    );

    assert_eq!(
        requests.len(),
        2,
        "the allowed tool result must be fed back to the provider"
    );
    let second = requests[1].to_string();
    assert!(
        second.contains("File created successfully"),
        "the provider-bound tool result must be the real Write success: {second}"
    );
    assert!(
        host.frames
            .iter()
            .any(|frame| frame["type"] == json!("result")),
        "the turn still closes with a result frame: {}",
        text_of(&host.frames)
    );
}

/// The host's `deny` is honoured: the tool never runs, and the host's own
/// message reaches the provider as the tool result
/// (`PermissionPromptToolResultSchema.ts:123-126`).
#[test]
fn sdk_url_can_use_tool_deny_refuses_the_tool_with_the_host_message() {
    let dir = tempfile::tempdir().unwrap();
    let (provider_url, requests, provider_handle) = provider(vec![
        write_call("sdk-note.txt", "should not exist"),
        answer("done"),
    ]);
    let (sdk_url, sdk_handle) = sdk_socket_server(
        "write a file",
        Some(PermissionReply::Deny("the SDK host denied this write")),
        None,
        false,
    );

    let output = run_sdk(dir.path(), &provider_url, &sdk_url, &[]);
    let host = sdk_handle.join().expect("SDK socket thread");
    let requests = match requests.recv() {
        Ok(requests) => requests,
        Err(error) => panic!(
            "provider requests: {error}; sdk frames: {}; stderr: {}",
            text_of(&host.frames),
            String::from_utf8_lossy(&output.stderr)
        ),
    };
    provider_handle.join().unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "stderr={stderr}");
    assert!(
        !dir.path().join("sdk-note.txt").exists(),
        "a host-denied tool call must not create its file"
    );

    let control = host
        .frames
        .iter()
        .find(|frame| {
            frame["type"] == json!("control_request")
                && frame["request"]["subtype"] == json!("can_use_tool")
        })
        .unwrap_or_else(|| {
            panic!(
                "no can_use_tool request crossed the socket: {}",
                text_of(&host.frames)
            )
        });
    let request_id = control["request_id"].as_str().expect("request id");
    assert!(
        host.answered.iter().any(|answered| answered == request_id),
        "the host answered a different request id: {:?}",
        host.answered
    );

    assert_eq!(
        requests.len(),
        2,
        "the denied tool result must be fed back to the provider"
    );
    let second = requests[1].to_string();
    assert!(
        second.contains("the SDK host denied this write"),
        "the provider-bound tool result must carry the host's deny message: {second}"
    );
    assert!(
        host.frames
            .iter()
            .any(|frame| frame["type"] == json!("result")),
        "the turn still closes with a result frame: {}",
        text_of(&host.frames)
    );
}

/// A `control_request` that reaches the client while a permission prompt is
/// pending is parked by the round-trip; the loop must answer it afterwards, in
/// arrival order, and an `interrupt` stops the turn
/// (`src/cli/print.ts:2831-2849`) even though the host allowed the call. Before
/// r145 that parked frame was dropped: no `control_response` ever crossed the
/// socket.
#[test]
fn sdk_url_answers_a_parked_interrupt_after_the_permission_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    // Exactly one provider reply: a stopped turn never asks for a second round.
    let (provider_url, requests, provider_handle) =
        provider(vec![write_call("sdk-note.txt", "should not exist")]);
    // The host sends the interrupt BEFORE its allow, so the client can only
    // resolve the permission by parking the interrupt first.
    let (sdk_url, sdk_handle) = sdk_socket_server(
        "write a file",
        Some(PermissionReply::Allow),
        Some("interrupt-1"),
        false,
    );

    let output = run_sdk(dir.path(), &provider_url, &sdk_url, &[]);
    let host = sdk_handle.join().expect("SDK socket thread");
    let requests = match requests.recv() {
        Ok(requests) => requests,
        Err(error) => panic!(
            "provider requests: {error}; sdk frames: {}; stderr: {}",
            text_of(&host.frames),
            String::from_utf8_lossy(&output.stderr)
        ),
    };
    provider_handle.join().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);

    let control = host
        .frames
        .iter()
        .position(|frame| {
            frame["type"] == json!("control_request")
                && frame["request"]["subtype"] == json!("can_use_tool")
        })
        .unwrap_or_else(|| {
            panic!(
                "no can_use_tool request crossed the socket: {}",
                text_of(&host.frames)
            )
        });
    let interrupt_answer = host
        .frames
        .iter()
        .position(|frame| {
            frame["type"] == json!("control_response")
                && frame["response"]["request_id"] == json!("interrupt-1")
        })
        .unwrap_or_else(|| {
            panic!(
                "the parked interrupt was never answered: {}",
                text_of(&host.frames)
            )
        });
    assert!(
        interrupt_answer > control,
        "the interrupt answer must follow the permission request: {}",
        text_of(&host.frames)
    );
    assert_eq!(
        host.frames[interrupt_answer]["response"]["subtype"],
        json!("success"),
        "legacy answers interrupt with a success control_response: {}",
        host.frames[interrupt_answer]
    );

    // `interrupt` aborts the turn (`print.ts:2843-2845`): the host's own
    // `allow` must not execute the call, and no second provider round may
    // start.
    assert!(
        !dir.path().join("sdk-note.txt").exists(),
        "an interrupt during the permission wait must stop the tool call"
    );
    assert_eq!(
        requests.len(),
        1,
        "the interrupted turn must not reach the provider again; stderr={stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "the port reports a cancelled turn as an error: {stderr}"
    );
    assert!(
        stderr.contains("provider request cancelled"),
        "the cancelled turn must name its cause: {stderr}"
    );
}

#[test]
fn sdk_url_rejects_an_explicitly_conflicting_format_pair_with_legacy_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_sdk(
        dir.path(),
        "http://127.0.0.1:1",
        "ws://127.0.0.1:1/session",
        &["--input-format", "text", "--output-format", "stream-json"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr={stderr}");
    assert!(
        stderr.contains(
            "Error: --sdk-url requires both --input-format=stream-json and --output-format=stream-json."
        ),
        "legacy's src/main.tsx:1836 sentence must be printed verbatim: {stderr}"
    );
    assert!(
        output.stdout.is_empty(),
        "stdout must stay empty: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn sdk_url_is_hidden_from_help_and_accepted_in_both_argv_orders() {
    let dir = tempfile::tempdir().unwrap();
    let help = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        !help_text
            .lines()
            .any(|line| line.trim_start().starts_with("--sdk-url")),
        "legacy hides the flag with .hideHelp(); no option row may start with it"
    );

    // Both argv orders must be accepted by the parser. The values are refused
    // later (unsupported scheme / missing endpoint), which is what proves the
    // flag itself is no longer an unknown argument.
    for args in [
        vec!["--sdk-url", "http://127.0.0.1:1/session", "-p", "hi"],
        vec!["-p", "hi", "--sdk-url", "http://127.0.0.1:1/session"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
            .current_dir(dir.path())
            .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
            .env("CODENESS_API_KEY", "fixture-key")
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("unexpected argument") && !stderr.contains("is parked"),
            "`{args:?}` must reach the flag's consumer, not the parser guard: {stderr}"
        );
        assert_ne!(
            output.status.code(),
            Some(0),
            "an unsupported sdk scheme must still fail: {args:?}"
        );
    }
}

/// The SDK `initialize` control request is answered from the live startup
/// facts — commands, output styles, models, account — not from
/// `StructuredIo`'s empty `{}` fallback (`print.ts:4336-4520`).
#[test]
fn sdk_url_answers_initialize_with_the_live_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let (provider_url, requests, provider_handle) = provider(vec![answer("ok")]);
    let (sdk_url, sdk_handle) = sdk_socket_server("hi", None, None, true);

    let output = run_sdk(dir.path(), &provider_url, &sdk_url, &[]);
    let host = sdk_handle.join().expect("SDK socket thread");
    let _ = requests.recv().expect("provider request");
    provider_handle.join().unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "stderr={stderr}");
    let response = host
        .frames
        .iter()
        .find(|frame| {
            frame["type"] == json!("control_response")
                && frame["response"]["request_id"] == json!("init-1")
        })
        .unwrap_or_else(|| panic!("no initialize response in {}", text_of(&host.frames)));
    let body = &response["response"]["response"];
    assert_eq!(body["output_style"], json!("default"), "{body}");
    let commands = body["commands"].as_array().expect("commands array");
    assert!(
        commands
            .iter()
            .any(|command| command["name"] == json!("help")),
        "the live command catalog must name /help: {body}"
    );
    assert!(
        commands
            .iter()
            .all(|command| command["description"].is_string()),
        "every command carries a description: {body}"
    );
    let styles = body["available_output_styles"]
        .as_array()
        .expect("style-name array");
    assert!(
        styles.iter().any(|style| style == &json!("default")),
        "the style list is legacy's key list: {body}"
    );
    assert!(body["models"].is_array(), "{body}");
    assert!(body["account"].is_object(), "{body}");
    assert!(body["agents"].is_array(), "{body}");
    assert!(body["pid"].is_number(), "{body}");
}
