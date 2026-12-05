//! End-to-end pin for the wired per-turn summarizers (`tool_use_summary`
//! specifically, `auto_dream` by absence).
//!
//! `rust/tool_use_summary.rs` and `rust/auto_dream.rs` shipped as pure
//! decision cores with zero production callers (PROGRESS round 40 parked
//! them for exactly that). This fixture runs the *real binary* against a
//! loopback provider and pins that the wiring now drives them:
//!
//! * with `CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES=true`, a tool batch causes a
//!   second request on the chosen summary deployment, and its result reaches
//!   the stream-json wire as a legacy-shaped `tool_use_summary` envelope
//!   (`src/query.ts:1469` + `:1054-1060`, `src/QueryEngine.ts:959-965`);
//! * with the env off, the summarization request is never made;
//! * an ordinary `-p` run on a fresh config dir does not fire auto-dream:
//!   the GrowthBook payload is absent, so `is_auto_dream_enabled` is false
//!   and the consolidation lock is never created
//!   (`src/query/stopHooks.ts:136-156` gate ordering,
//!   `src/services/autoDream/config.ts:13-21` strict-`true` fallthrough).
//!
//! Summary traffic is identified by its prompt, not its model: an unmapped
//! endpoint is expected to use the same deployment for both.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

fn summary_request(body: &Value) -> bool {
    body.to_string().contains("Write a short summary label")
}

fn anthropic_sse(reply: &Value) -> String {
    let mut events = vec![json!({"type":"message_start","message":{
        "id":"fixture-turn","role":"assistant","content":[],
        "usage":{"input_tokens":1,"output_tokens":0}
    }})];
    for (index, block) in reply["content"].as_array().unwrap().iter().enumerate() {
        let mut start = block.clone();
        if block["type"] == "tool_use" {
            start["input"] = json!({});
        }
        // The real SDK opens a text block with `text:""` and carries the reply in
        // `text_delta` events. Text sitting on the START block is the shape
        // legacy deliberately discards (`src/services/api/claude.ts:2157-2166`,
        // "the sdk sometimes returns text as part of a content_block_start
        // message, then returns the same text again in a content_block_delta"),
        // so a fixture that puts the whole reply there models a wire shape no
        // provider sends and pins the port to the wrong behaviour.
        if block["type"] == "text" {
            start["text"] = json!("");
        }
        events.push(json!({"type":"content_block_start","index":index,"content_block":start}));
        if block["type"] == "tool_use" {
            events.push(json!({"type":"content_block_delta","index":index,"delta":{
                "type":"input_json_delta","partial_json":block["input"].to_string()
            }}));
        }
        if block["type"] == "text" {
            events.push(json!({"type":"content_block_delta","index":index,"delta":{
                "type":"text_delta","text":block["text"]
            }}));
        }
        events.push(json!({"type":"content_block_stop","index":index}));
    }
    events.push(json!({"type":"message_delta","delta":{"stop_reason":reply["stop_reason"]},"usage":{"output_tokens":1}}));
    events.push(json!({"type":"message_stop"}));
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

fn read_body(socket: &mut std::net::TcpStream) -> Option<(String, Value)> {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let end = loop {
        let n = socket.read(&mut chunk).unwrap();
        if n == 0 && data.is_empty() {
            return None;
        }
        assert_ne!(n, 0, "incomplete HTTP headers");
        data.extend_from_slice(&chunk[..n]);
        if let Some(i) = data.windows(4).position(|p| p == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let headers = String::from_utf8(data[..end].to_vec())
        .unwrap()
        .to_ascii_lowercase();
    let len: usize = headers
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    while data.len() < end + len {
        let n = socket.read(&mut chunk).unwrap();
        assert_ne!(n, 0, "incomplete HTTP body");
        data.extend_from_slice(&chunk[..n]);
    }
    Some((
        headers,
        serde_json::from_slice(&data[end..end + len]).unwrap(),
    ))
}

fn provider(
    main_replies: Vec<Value>,
    summary_reply: Value,
) -> (String, Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut main_replies = main_replies.into_iter().peekable();
        let mut bodies = Vec::new();
        listener.set_nonblocking(true).unwrap();
        while main_replies.peek().is_some() {
            let deadline = std::time::Instant::now() + Duration::from_secs(25);
            let accepted = loop {
                match listener.accept() {
                    Ok(pair) => break Some(pair),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            break None;
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("provider: accept failed: {error}"),
                }
            };
            let Some((mut socket, _)) = accepted else {
                break;
            };
            let Some((_, body)) = read_body(&mut socket) else {
                continue;
            };
            let streamed = body["stream"] == true;
            let reply = if !summary_request(&body) {
                main_replies
                    .next()
                    .expect("a main-model request arrived with an empty script")
            } else {
                summary_reply.clone()
            };
            bodies.push(body);
            let (wire, kind) = if streamed {
                (anthropic_sse(&reply), "text/event-stream")
            } else {
                (reply.to_string(), "application/json")
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{wire}",
                wire.len()
            )
            .unwrap();
        }
        tx.send(bodies).unwrap();
    });
    (url, rx, handle)
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"content":[{"type":"tool_use","id":id,"name":name,"input":input}],"stop_reason":"tool_use"})
}

fn done(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}],"stop_reason":"end_turn"})
}

/// A complete Anthropic reply; the fixture serves it as SSE or JSON according to the request.
fn full_message(text: &str) -> Value {
    json!({
        "id": "msg_summary",
        "type": "message",
        "role": "assistant",
        "model": "pinned-deployment",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 3}
    })
}

fn isolated_command(dir: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        command.env(key, dir.join("home"));
    }
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy"))
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("API_TIMEOUT_MS", "5000")
        .env("CODENESS_MAX_RETRIES", "0");
    command
}

fn run(
    dir: &std::path::Path,
    url: &str,
    extra_env: &[(&str, &str)],
    flags: &[&str],
) -> std::process::Output {
    isolated_command(dir)
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CODENESS_API_KEY", "fixture-key")
        .envs(extra_env.iter().copied())
        .args(flags)
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            "fixture",
            // `-p --output-format=stream-json` requires `--verbose`
            // (validation.rs:146, legacy print.ts:787-793).
            "--verbose",
            "--output-format",
            "stream-json",
            "-p",
            "read the note",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap()
}

/// The wiring pin: env ON → one small/fast request with the batch prompt,
/// one `tool_use_summary` envelope on the wire tied to the tool id, and the
/// normal answer still delivered.
#[test]
fn emit_tool_use_summaries_env_drives_the_legacy_override_and_the_wire() {
    check_summary_wire(&[]);
}

#[test]
fn a_summary_keeps_the_runtime_session_identity_without_persistence() {
    check_summary_wire(&["--no-session-persistence"]);
}

fn check_summary_wire(flags: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "visible").unwrap();
    let (url, rx, handle) = provider(
        vec![
            tool("read-1", "Read", json!({"file_path": "note.txt"})),
            done("done"),
        ],
        full_message("Read note.txt"),
    );
    let output = run(
        dir.path(),
        &url,
        &[
            ("CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES", "true"),
            ("ANTHROPIC_SMALL_FAST_MODEL", "pinned-deployment"),
        ],
        flags,
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "run failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();

    let summary_request = bodies
        .iter()
        .find(|body| summary_request(body))
        .expect("no small-fast summarization request reached the provider");
    let serialized = serde_json::to_string(summary_request).unwrap();
    assert_eq!(summary_request["model"], "pinned-deployment");
    assert!(
        serialized.contains("Tool: Read"),
        "the batch must be rendered into the user prompt: {serialized}"
    );
    assert!(
        serialized.contains("short summary label"),
        "the service's system prompt must ride along: {serialized}"
    );
    assert!(
        summary_request.get("tools").is_none_or(|tools| {
            tools.is_null() || tools.as_array().is_some_and(|tools| tools.is_empty())
        }),
        "queryHaiku sends no tools: {serialized}"
    );

    // The drained result surfaces on the stream-json wire exactly as legacy
    // yields it (`QueryEngine.ts:959-965`), keyed to the summarized tool id.
    let envelope_line = stdout
        .lines()
        .find(|line| line.contains("\"tool_use_summary\""))
        .unwrap_or_else(|| panic!("no tool_use_summary line in:\n{stdout}"));
    let envelope: Value = serde_json::from_str(envelope_line).unwrap();
    assert_eq!(envelope["type"], "tool_use_summary");
    assert_eq!(envelope["summary"], "Read note.txt");
    assert_eq!(envelope["preceding_tool_use_ids"], json!(["read-1"]));
    assert!(
        envelope["uuid"].is_string() && envelope["session_id"].is_string(),
        "the SDK schema requires uuid + session_id: {envelope}"
    );

    // The turn itself still answers normally.
    let result = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|value| value["type"] == "result")
        .expect("result envelope");
    assert_eq!(result["result"], "done");
    let session_id = result["session_id"].as_str().unwrap();
    assert!(!session_id.is_empty());
    assert_ne!(envelope["uuid"], result["uuid"]);
    assert_eq!(envelope["session_id"], session_id);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(init["subtype"], "init");
    assert_eq!(init["session_id"], session_id);
    let record = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{session_id}.json"));
    assert_eq!(
        record.is_file(),
        !flags.contains(&"--no-session-persistence")
    );

    // Auto-dream must NOT have fired on this run: the GrowthBook payload is
    // absent, so the enabled gate closes before any filesystem write
    // (`autoDream.ts:128` precedes the lock's `:133` read). No lock file
    // anywhere under the config home.
    let mut dream_locks = Vec::new();
    let mut stack = vec![dir.path().join("config")];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .is_some_and(|name| name == ".consolidate-lock")
            {
                dream_locks.push(path);
            }
        }
    }
    assert!(
        dream_locks.is_empty(),
        "a disabled install must never create the consolidation lock: {dream_locks:?}"
    );
}

const MAIN_DEPLOYMENT: &str = "Lab/Current.v2";

fn chat_round_trip(
    settings: Value,
    env: &[(&str, &str)],
    expected: Option<&str>,
    reject_summary: bool,
) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let config = dir.join("config");
    std::fs::create_dir(&config).unwrap();
    let profiles = json!({"current_provider_id":"lab", "providers":[
        {"id":"lab", "name":"Lab", "api_format":"openai", "model":"Lab/ProfileDefault", "base_url":url, "api_key_env":"LAB_TEST_KEY"},
        {"id":"other", "name":"Other", "api_format":"openai", "model":"Away/Quick", "base_url":format!("http://{}/v1", other.local_addr().unwrap()), "api_key_env":"OTHER_TEST_KEY"}
    ]});
    std::fs::write(config.join("config.json"), profiles.to_string()).unwrap();
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
    std::fs::write(dir.join("note.txt"), "receipt from a real tool call").unwrap();
    let server = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(25);
        let mut requests = Vec::new();
        let mut main = 0;
        while main < 2 && std::time::Instant::now() < deadline {
            let mut socket = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(3));
                    continue;
                }
                Err(e) => panic!("accept: {e}"),
            };
            let Some((headers, body)) = read_body(&mut socket) else {
                continue;
            };
            let summary = summary_request(&body);
            assert!(
                headers.starts_with("post /v1/chat/completions "),
                "{headers}"
            );
            assert!(
                headers
                    .lines()
                    .any(|h| h == "authorization: bearer parent-fixture-key")
            );
            let streamed = body["stream"] == true;

            let (status, reply) = if summary && reject_summary {
                (
                    "400 Bad Request",
                    json!({"error":{"message":"summary deployment unavailable"}}),
                )
            } else {
                let (message, stop) = if summary {
                    (
                        json!({"role":"assistant","content":"Read the note"}),
                        "stop",
                    )
                } else if main == 0 {
                    (
                        json!({"role":"assistant","tool_calls":[{"id":"note-id", "type":"function", "function":{"name":"Read", "arguments":r#"{"file_path":"note.txt"}"#}}]}),
                        "tool_calls",
                    )
                } else {
                    (
                        json!({"role":"assistant","content":"parent finished locally"}),
                        "stop",
                    )
                };
                (
                    "200 OK",
                    json!({"choices":[{"index":0,"message":message,"finish_reason":stop}]}),
                )
            };
            let (wire, content_type) = if streamed {
                let mut delta = reply["choices"][0]["message"].clone();
                if let Some(calls) = delta["tool_calls"].as_array_mut() {
                    for (i, call) in calls.iter_mut().enumerate() {
                        call["index"] = json!(i);
                    }
                }
                let event = json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
                let finish = json!({"choices":[{"index":0,"delta":{},"finish_reason":reply["choices"][0]["finish_reason"]}]});
                (
                    format!("data: {event}\n\ndata: {finish}\n\ndata: [DONE]\n\n"),
                    "text/event-stream",
                )
            } else {
                (reply.to_string(), "application/json")
            };
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{wire}", wire.len()).unwrap();
            main += usize::from(!summary);
            requests.push(body);
        }
        requests
    });
    let output = isolated_command(dir)
        .env("OPENAI_BASE_URL", &url)
        .env("LAB_TEST_KEY", "parent-fixture-key")
        .env("OTHER_TEST_KEY", "unused-other-key")
        .env("CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES", "true")
        .envs(env.iter().copied())
        .args([
            "-p",
            "read the note",
            "--model",
            MAIN_DEPLOYMENT,
            "--tools",
            "Read",
            "--allowed-tools",
            "Read",
            "--no-session-persistence",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let requests = server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("parent finished locally"));
    assert_eq!(
        requests.len(),
        2 + usize::from(expected.is_some()),
        "{requests:?}"
    );
    assert_eq!(requests[0]["model"], MAIN_DEPLOYMENT);
    let last = requests.last().unwrap();
    assert_eq!(last["model"], MAIN_DEPLOYMENT);
    assert!(
        last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool"
                && m["tool_call_id"] == "note-id"
                && m["content"]
                    .to_string()
                    .contains("receipt from a real tool call")),
        "{last}"
    );
    if let Some(model) = expected {
        assert!(summary_request(&requests[1]));
        assert_eq!(requests[1]["model"], model);
    }
    assert!(
        matches!(other.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "another provider was contacted"
    );
}

#[test]
fn custom_endpoint_prefers_exact_deployments_then_its_fast_tier_then_the_live_parent() {
    let fast = json!({"modelSelection":{"fast":{"providerId":"lab","model":"Lab/Fast.v1"}}});
    chat_round_trip(json!({}), &[], Some(MAIN_DEPLOYMENT), false);
    chat_round_trip(
        fast.clone(),
        &[("ANTHROPIC_DEFAULT_HAIKU_MODEL", "older-default")],
        Some("Lab/Fast.v1"),
        false,
    );
    chat_round_trip(
        fast,
        &[
            ("CODENESS_TOOL_USE_SUMMARY_MODEL", "opus"),
            ("ANTHROPIC_SMALL_FAST_MODEL", "older-override"),
        ],
        Some("opus"),
        false,
    );
    chat_round_trip(
        json!({}),
        &[("ANTHROPIC_DEFAULT_HAIKU_MODEL", "Lab/OldFast")],
        Some("Lab/OldFast"),
        false,
    );
}

#[test]
fn foreign_or_disallowed_summary_is_skipped_and_provider_failure_does_not_abort_main() {
    chat_round_trip(
        json!({"modelSelection":{"fast":{"providerId":"other","model":"Away/Quick"}}}),
        &[],
        None,
        false,
    );
    chat_round_trip(
        json!({"availableModels":[MAIN_DEPLOYMENT],"modelSelection":{"fast":"No/Access"}}),
        &[],
        None,
        false,
    );
    chat_round_trip(
        json!({"availableModels":[MAIN_DEPLOYMENT,"Lab/Allowed"],"modelSelection":{"fast":"Lab/Allowed"}}),
        &[("CODENESS_TOOL_USE_SUMMARY_MODEL", "No/Access")],
        None,
        false,
    );
    chat_round_trip(
        json!({"modelSelection":{"fast":"Lab/Retired"}}),
        &[],
        Some("Lab/Retired"),
        true,
    );
}

/// The other half of the gate: with the env off (the default), no
/// summarization request is made at all.
#[test]
fn summarizer_stays_inert_without_the_env_gate() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "visible").unwrap();
    let (url, rx, handle) = provider(
        vec![
            tool("read-1", "Read", json!({"file_path": "note.txt"})),
            done("done"),
        ],
        json!({"content":[{"type":"text","text":"MUST NOT BE REQUESTED"}],"stop_reason":"end_turn"}),
    );
    let output = run(dir.path(), &url, &[], &[]);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "{stdout}");
    let bodies = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    assert!(
        bodies.len() == 2 && !bodies.iter().any(summary_request),
        "no small-fast request without the env var: {bodies:?}"
    );
    assert!(
        !stdout.contains("tool_use_summary"),
        "nothing may be emitted without the env var: {stdout}"
    );
}
