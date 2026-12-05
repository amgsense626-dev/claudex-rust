//! Round 83 — the end-to-end half of the port, driven through the REAL binary.
//!
//! Every other suite in this repo asserts on a unit boundary or on one wire
//! frame. This one asserts on the whole loop a user actually gets: the binary
//! starts, asks a provider for a turn, parses a streamed `tool_use`, runs the
//! tool, writes the file, sends the tool result back, and stops. It is the check
//! that would have caught a break anywhere in that chain, and until this round
//! the project had no such test at all.
//!
//! ## Why the provider is a loopback socket in-process
//!
//! A canned HTTP server inside the test process means: no network, no
//! credentials, no `%TEMP%` writes (this host denies those — see
//! `tests/cli_lane_r80.rs`'s `run` doc comment), and the request bodies are
//! available to assert on rather than being inferred from stdout. The mock
//! speaks both the non-streaming JSON shape and the SSE shape, because the two
//! code paths through `rust/api.rs` are different and a green non-streaming run
//! says nothing about the streaming one.
//!
//! ## Measured before this test existed
//!
//! Driven by hand against the release binary: the streaming run produced
//! `written-by-mock` on disk, two request bodies with `stream: true`, and the
//! second body carrying
//! `{"type":"tool_result","tool_use_id":"toolu_mock_1","content":"File created successfully at: …"}`.
//! That is the shape asserted below.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Reply the mock sends for a `Write` tool call.
const TOOL_INPUT: &str = r#"{"file_path":"__TARGET__","content":"written-by-mock\n"}"#;

fn sse(event: &str, payload: &Value) -> String {
    format!("event: {event}\ndata: {payload}\n\n")
}

/// One canned conversation: turn 1 asks for a `Write`, turn 2 is plain text.
struct Mock {
    _thread: thread::JoinHandle<()>,
    port: u16,
    bodies: mpsc::Receiver<String>,
}

/// Wait for one recorded request without hanging a broken run forever.
///
/// The mock's `accept()` is already bounded by the process ending, but a
/// regression that stops the CLI after the first turn leaves `recv()` blocked
/// forever and takes the whole suite down with it. A bounded wait turns that
/// into the fixture's own FAIL-not-skip diagnostic.
fn next_body(mock: &Mock, turn: &str) -> String {
    mock.bodies
        .recv_timeout(Duration::from_secs(45))
        .unwrap_or_else(|error| {
            panic!("{turn}: no request reached the provider mock within 45s: {error}")
        })
}

fn start_mock(target: &Path) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let (sender, receiver) = mpsc::channel();
    let tool_input = TOOL_INPUT.replace(
        "__TARGET__",
        &target.to_string_lossy().replace('\\', "\\\\"),
    );
    let thread = thread::spawn(move || {
        for turn in 0..2 {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let Ok(body) = read_request(&stream) else {
                return;
            };
            let _ = sender.send(body.clone());
            let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let streaming = parsed.get("stream").and_then(Value::as_bool) == Some(true);
            let use_tool = turn == 0;
            let _ = if streaming {
                write_streaming(&stream, use_tool, &tool_input)
            } else {
                write_json(&stream, use_tool, &tool_input)
            };
        }
    });
    Mock {
        _thread: thread,
        port,
        bodies: receiver,
    }
}

fn read_request(stream: &TcpStream) -> std::io::Result<String> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn respond(stream: &TcpStream, content_type: &str, body: &[u8]) -> std::io::Result<()> {
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_json(stream: &TcpStream, use_tool: bool, tool_input: &str) -> std::io::Result<()> {
    let input: Value = serde_json::from_str(tool_input).unwrap();
    let content = if use_tool {
        json!([{"type":"tool_use","id":"toolu_mock_1","name":"Write","input":input}])
    } else {
        json!([{"type":"text","text":"done after the tool ran"}])
    };
    let reply = json!({
        "id": "msg_mock",
        "type": "message",
        "role": "assistant",
        "model": "mock",
        "content": content,
        "stop_reason": if use_tool { "tool_use" } else { "end_turn" },
        "usage": {"input_tokens": 5, "output_tokens": 7},
    });
    respond(stream, "application/json", reply.to_string().as_bytes())
}

fn write_streaming(stream: &TcpStream, use_tool: bool, tool_input: &str) -> std::io::Result<()> {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        &json!({"type":"message_start","message":{
            "id":"msg_mock","type":"message","role":"assistant","model":"mock",
            "content":[],"stop_reason":null,"usage":{"input_tokens":5,"output_tokens":0}}}),
    ));
    if use_tool {
        body.push_str(&sse(
            "content_block_start",
            &json!({"type":"content_block_start","index":0,
                "content_block":{"type":"tool_use","id":"toolu_mock_1","name":"Write","input":{}}}),
        ));
        body.push_str(&sse(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":0,
                "delta":{"type":"input_json_delta","partial_json":tool_input}}),
        ));
        body.push_str(&sse(
            "content_block_stop",
            &json!({"type":"content_block_stop","index":0}),
        ));
        body.push_str(&sse(
            "message_delta",
            &json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
                "usage":{"output_tokens":7}}),
        ));
    } else {
        body.push_str(&sse(
            "content_block_start",
            &json!({"type":"content_block_start","index":0,
                "content_block":{"type":"text","text":""}}),
        ));
        body.push_str(&sse(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":0,
                "delta":{"type":"text_delta","text":"done after the tool ran"}}),
        ));
        body.push_str(&sse(
            "content_block_stop",
            &json!({"type":"content_block_stop","index":0}),
        ));
        body.push_str(&sse(
            "message_delta",
            &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
                "usage":{"output_tokens":3}}),
        ));
    }
    body.push_str(&sse("message_stop", &json!({"type":"message_stop"})));
    respond(stream, "text/event-stream", body.as_bytes())
}

/// A scratch directory under `target/`, never `%TEMP%` — see the module docs.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-r83-e2e")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// The binary with the ambient provider environment cleared, then pointed at the
/// loopback mock. `CODENESS_BASE_URL` is what the resolver reads for the CodeNess
/// dialect; `ANTHROPIC_BASE_URL` is set as well because both are consulted.
fn run_against(port: u16, scratch: &Path, extra: &[&str]) -> (Option<i32>, String, String) {
    let home = scratch.join("home");
    std::fs::create_dir_all(home.join(".codeness")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    for name in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
    ] {
        command.env_remove(name);
    }
    let output = command
        .args(extra)
        .current_dir(scratch)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("CODENESS_CONFIG_DIR", home.join(".codeness"))
        .env("CODENESS_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("ANTHROPIC_API_KEY", "mock-key")
        .env("CODENESS_API_KEY", "mock-key")
        .output()
        .expect("spawn codeness");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const BASE_ARGS: &[&str] = &[
    "--model",
    "claude-sonnet-4-6",
    "--allowed-tools",
    "Write",
    "--output-format",
    "text",
];

/// The headline: a real `Write` tool call completes and the file is on disk.
#[test]
fn a_real_turn_runs_the_write_tool_and_reports_back() {
    let dir = scratch("write");
    let target = dir.join("out.txt");
    let mock = start_mock(&target);
    let mut args = vec!["-p", "write the file"];
    args.extend_from_slice(BASE_ARGS);
    let (code, stdout, stderr) = run_against(mock.port, &dir, &args);

    assert_eq!(
        code,
        Some(0),
        "run must succeed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).ok().as_deref(),
        Some("written-by-mock\n"),
        "the Write tool must have run and produced the model's content\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("done after the tool ran"),
        "the second turn's text must be printed: {stdout}"
    );
}

/// The tool result must be sent back, not merely executed. This is the assertion
/// that separates "the loop ran the tool" from "the loop told the model".
#[test]
fn the_tool_result_is_sent_back_to_the_provider() {
    let dir = scratch("result");
    let target = dir.join("out.txt");
    let mock = start_mock(&target);
    let mut args = vec!["-p", "write the file"];
    args.extend_from_slice(BASE_ARGS);
    let _ = run_against(mock.port, &dir, &args);

    let first = next_body(&mock, "first request");
    let second = next_body(&mock, "second request");
    let second: Value = serde_json::from_str(&second).expect("second body is JSON");
    let messages = second["messages"].as_array().expect("messages array");
    let result = messages
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .find(|block| block["type"] == "tool_result")
        .expect("the second request must carry a tool_result block");
    assert_eq!(result["tool_use_id"], "toolu_mock_1");
    assert!(
        result["content"]
            .as_str()
            .unwrap_or_default()
            .contains("File created successfully"),
        "tool_result content: {result}"
    );

    let first: Value = serde_json::from_str(&first).expect("first body is JSON");
    let first_messages = first["messages"]
        .as_array()
        .expect("the first request has a message array");
    assert_eq!(
        first_messages.len(),
        1,
        "legacy's normalizeMessagesForAPI merges the system-reminder turn into \
         the prompt turn (messages.ts:2187-2195): {first_messages:#?}"
    );
    let first_blocks = first_messages[0]["content"]
        .as_array()
        .expect("the merged turn carries a block array");
    assert_eq!(
        first_blocks.len(),
        2,
        "the merged turn keeps the two text blocks separate: {first_blocks:#?}"
    );
    assert!(
        first_blocks[0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("<system-reminder>")),
        "the reminder is the first block: {first_blocks:#?}"
    );
    assert!(
        first_blocks[1]["text"]
            .as_str()
            .is_some_and(|text| text.contains("write the file")),
        "the prompt is the second block: {first_blocks:#?}"
    );
}

/// The streaming path is a different decoder; a green JSON run proves nothing
/// about it. Legacy's real provider call is streamed, so this is the shape that
/// actually ships.
#[test]
fn the_streamed_path_runs_the_same_tool_loop() {
    let dir = scratch("stream");
    let target = dir.join("out.txt");
    let mock = start_mock(&target);
    let mut args = vec!["-p", "write the file"];
    args.extend_from_slice(&[
        "--model",
        "claude-sonnet-4-6",
        "--allowed-tools",
        "Write",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let (code, stdout, stderr) = run_against(mock.port, &dir, &args);

    assert_eq!(
        code,
        Some(0),
        "streamed run must succeed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).ok().as_deref(),
        Some("written-by-mock\n"),
        "the streamed tool_use must have produced the file"
    );
    let bodies: Vec<Value> = [
        next_body(&mock, "first request"),
        next_body(&mock, "second request"),
    ]
    .into_iter()
    .map(|body| serde_json::from_str::<Value>(&body).expect("JSON"))
    .collect();
    assert_eq!(
        bodies[0]["stream"].as_bool(),
        Some(true),
        "stream-json must ask the provider to stream"
    );
    let streamed = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    assert!(
        streamed.iter().any(|event| event["subtype"] == "success"),
        "stream-json must terminate with a success result event:\n{stdout}"
    );
    assert!(
        streamed.iter().any(|event| event["type"] == "assistant"
            && serde_json::to_string(&event["message"]["content"])
                .unwrap_or_default()
                .contains("toolu_mock_1")),
        "the assistant event must carry the tool_use block:\n{stdout}"
    );
}
