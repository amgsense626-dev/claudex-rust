//! Loopback evidence for the turn-end memory extraction lifecycle.
//!
//! The fixture drives the real `codeness` binary against an Anthropic-format
//! loopback provider and asserts the **second** provider request — the forked
//! extraction child — rather than a string built in the test:
//!
//! 1. request 1 is the user turn (`hello`); the server answers with text;
//! 2. request 2 must be the extraction fork. Its `system` prompt is the
//!    session's auto-memory block, its `tools` list is exactly legacy's
//!    allow-listed pool, and its single user turn is the rendered parent
//!    conversation followed by the byte-faithful extraction prompt. The server
//!    answers with a `Write` into the session's auto-memory directory;
//! 3. request 3 is the child continuing after the tool result; the server
//!    answers with text and the child finishes.
//!
//! After exit the fixture asserts the memory file exists and that stderr
//! carries the lifecycle's own completion line (`1 files written` and
//! `saved 1 memories`). That line is produced only when the executor's
//! before/after snapshot observed a real write, so this is not a mock claiming
//! success — the write path and the reporting path both ran.
//!
//! ## Why the opt-in env flag is set
//!
//! `feature('EXTRACT_MEMORIES')` measures FALSE in this restored tree
//! (`.tmp-vim-probe/feature-all-gates.json`, 87/87 literals falsy), so the
//! shipped default is closed exactly as legacy's build is. The port exposes
//! `CODENESS_EXTRACT_MEMORIES` as the explicit stand-in, the same device
//! `CODENESS_TEAM_MEMORY_DIR` uses for `TEAMMEM`. Unset, the first assertion in
//! this file would fail because no second request would ever be made.
//!
//! ## Gate fixtures
//!
//! `cachedGrowthBookFeatures` is seeded in `<config>/settings.json`:
//! `tengu_passport_quail` for `isExtractModeActive`, and `tengu_slate_thimble`
//! because `-p` is a non-interactive session.

use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// Serve provider replies in order, capturing every parsed request body.
/// Replies: index 0 text, index 1 a Write tool call, index >= 2 text.
fn provider(root: PathBuf) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while requests.len() < 4 && Instant::now() < deadline {
            let accepted = loop {
                match listener.accept() {
                    Ok((socket, _)) => break Some(socket),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break None,
                }
            };
            let Some(mut socket) = accepted else { break };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut data = Vec::new();
            let mut buffer = [0; 8192];
            let headers_end = loop {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0, "client closed before headers");
                data.extend_from_slice(&buffer[..count]);
                if let Some(index) = data.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..headers_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while data.len() < headers_end + length {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0, "client closed mid-body");
                data.extend_from_slice(&buffer[..count]);
            }
            let request: Value =
                serde_json::from_slice(&data[headers_end..headers_end + length]).unwrap();
            let stream = request["stream"] == true;
            requests.push(request);
            let (content_type, body) = if requests.len() == 1 {
                reply(stream, Reply::Text("hello"))
            } else if requests.len() == 2 {
                let memory_dir = find_memory_dir(&root);
                reply(
                    stream,
                    Reply::Tool(
                        "toolu_extract_write",
                        "Write",
                        json!({
                            "file_path": memory_dir.join("topic.md").to_string_lossy(),
                            "content": "# Topic\n\nRemembered by the extraction fork.\n",
                        }),
                    ),
                )
            } else {
                reply(stream, Reply::Text("saved"))
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            if requests.len() >= 3 {
                break;
            }
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

fn find_memory_dir(root: &Path) -> PathBuf {
    let projects = root.join("config").join("projects");
    for entry in fs::read_dir(&projects).expect("the session created its project dir") {
        let path = entry.unwrap().path().join("memory");
        if path.is_dir() {
            return path;
        }
    }
    panic!("no auto-memory directory under {}", projects.display());
}

#[derive(Clone)]
enum Reply<'a> {
    Text(&'a str),
    Tool(&'a str, &'a str, Value),
}

fn reply<'a>(stream: bool, reply: Reply<'a>) -> (&'static str, String) {
    let (content, stop_reason) = match reply.clone() {
        Reply::Text(text) => (json!([{"type":"text","text":text}]), "end_turn"),
        Reply::Tool(id, name, input) => (
            json!([{"type":"tool_use","id":id,"name":name,"input":input}]),
            "tool_use",
        ),
    };
    if !stream {
        return (
            "application/json",
            json!({
                "id": "extract-fixture",
                "type": "message",
                "role": "assistant",
                "model": "claude-sonnet-4-6",
                "content": content,
                "stop_reason": stop_reason,
                "stop_sequence": null,
                "usage": {"input_tokens": 11, "output_tokens": 1}
            })
            .to_string(),
        );
    }
    let mut events = vec![
        json!({"type":"message_start","message":{"id":"extract-fixture","role":"assistant","content":[],"usage":{"input_tokens":11,"output_tokens":0}}}),
    ];
    match reply {
        Reply::Text(text) => {
            events.push(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}));
            events.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}));
        }
        Reply::Tool(id, name, input) => {
            events.push(json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}));
            events.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input.to_string()}}));
        }
    }
    events.push(json!({"type":"content_block_stop","index":0}));
    events.push(json!({"type":"message_delta","delta":{"stop_reason":stop_reason},"usage":{"output_tokens":1}}));
    events.push(json!({"type":"message_stop"}));
    (
        "text/event-stream",
        events
            .into_iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect(),
    )
}

fn run_cli(dir: &Path, url: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("LOCALAPPDATA", dir.join("home"))
        .env("APPDATA", dir.join("home"))
        .env("CODENESS_API_KEY", "fixture")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("API_TIMEOUT_MS", "15000")
        .env("CODENESS_EXTRACT_MEMORIES", "1")
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            "claude-sonnet-4-6",
        ])
        .args([
            "-p",
            "hello",
            "--session-id",
            "d3e4f5a6-7182-4c9d-8e1f-2a3b4c5d6e7f",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "codeness timed out;\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn system_text(system: &Value) -> String {
    match system {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[test]
fn extraction_fork_issues_the_expected_prompt_and_tool_set_and_writes_memory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(
        root.join("config").join("settings.json"),
        serde_json::to_vec_pretty(&json!({
            "cachedGrowthBookFeatures": {
                "tengu_passport_quail": true,
                "tengu_slate_thimble": true
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (url, requests, server) = provider(root.clone());
    let output = run_cli(&root, &url);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let requests = requests
        .recv_timeout(Duration::from_secs(20))
        .unwrap_or_else(|_| {
            panic!("the provider thread did not settle; stdout={stdout}\nstderr={stderr}")
        });
    server.join().unwrap();

    assert!(
        output.status.success(),
        "run failed; stdout={stdout}\nstderr={stderr}"
    );
    assert!(stdout.contains("hello"), "main answer missing: {stdout}");
    assert!(
        requests.len() >= 3,
        "expected main + extraction + tool-result turns, got {} requests; stderr={stderr}",
        requests.len()
    );

    let extraction = &requests[1];
    let tools = extraction["tools"]
        .as_array()
        .expect("the extraction request advertises a tool list")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        tools,
        vec!["Read", "Grep", "Glob", "Edit", "Write", "Bash"],
        "the fork must advertise exactly the allow-listed pool"
    );

    let memory_dir = find_memory_dir(&root);
    let system = system_text(&extraction["system"]);
    assert!(
        system.contains("# auto memory") && system.contains(memory_dir.to_string_lossy().as_ref()),
        "the extraction fork must receive its session's active memory directory: {system}"
    );

    let messages = extraction["messages"].as_array().unwrap();
    let first_user = messages
        .iter()
        .find(|message| message["role"] == "user")
        .expect("the extraction turn has a user message");
    let body = text_of(&first_user["content"]);
    assert!(
        body.starts_with("<conversation>"),
        "the parent conversation must be prepended: {}",
        &body[..body.len().min(400)]
    );
    assert!(
        body.contains("user: hello"),
        "the parent user turn is missing"
    );
    assert!(
        body.contains("You are now acting as the memory extraction subagent."),
        "the byte-faithful extraction prompt is missing"
    );
    assert!(body.contains("## Types of memory"));
    assert!(body.contains("## What NOT to save in memory"));

    let saved = fs::read_to_string(memory_dir.join("topic.md"))
        .expect("the extraction fork's Write created the memory file");
    assert!(saved.contains("Remembered by the extraction fork."));
    assert!(
        stderr.contains("[extractMemories] finished — 1 files written"),
        "the lifecycle did not report the observed write; stderr={stderr}"
    );
    assert!(
        stderr.contains("[extractMemories] saved 1 memories"),
        "the completion line is missing; stderr={stderr}"
    );
}
