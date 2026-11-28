//! End-to-end pin for the wired per-turn summarizers (`tool_use_summary`
//! specifically, `auto_dream` by absence).
//!
//! `rust/tool_use_summary.rs` and `rust/auto_dream.rs` shipped as pure
//! decision cores with zero production callers (PROGRESS round 40 parked
//! them for exactly that). This fixture runs the *real binary* against a
//! loopback provider and pins that the wiring now drives them:
//!
//! * with `CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES=true`, a tool batch causes a
//!   second provider request on the small/fast model, and its result reaches
//!   the stream-json wire as a legacy-shaped `tool_use_summary` envelope
//!   (`src/query.ts:1469` + `:1054-1060`, `src/QueryEngine.ts:959-965`);
//! * with the env off, the summarization request is never made;
//! * an ordinary `-p` run on a fresh config dir does not fire auto-dream:
//!   the GrowthBook payload is absent, so `is_auto_dream_enabled` is false
//!   and the consolidation lock is never created
//!   (`src/query/stopHooks.ts:136-156` gate ordering,
//!   `src/services/autoDream/config.ts:13-21` strict-`true` fallthrough).
//!
//! The provider branches on `body.model`: main-loop requests carry the
//! `fixture` model; anything else (the summarizer worker pins
//! `small_fast_model()` — `claude-haiku-4-5` when the env override is unset)
//! gets `summary_reply`. Replies are plain Anthropic JSON (the fixture runs
//! `--api-format anthropic`, non-streaming `send_rich`).

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

/// Loopback Anthropic provider that branches on the request model AND the
/// `stream` flag. `fixture`-model requests consume `main_replies` in order;
/// any other model (the summarizer worker pins `small_fast_model()`) answers
/// `summary_reply`. A streamed request (`stream: true`, the main loop under
/// `--output-format stream-json`) is answered as SSE — the exact event
/// sequence `live_team_fixture.rs` and the Anthropic adapter consume; a
/// non-streamed request (the summarizer's `send_rich`) gets a JSON body.
/// Every request body is reported when the loop goes quiet. A scripted reply
/// the client never asks for must not hang the suite: the accept is polled
/// against a deadline, after which the thread reports what arrived and stops.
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
        loop {
            // While a main reply is still scripted the client is owed it; a
            // missed request must fail fast. Once the script is drained, a
            // short quiet window waits for the (advisory) summarizer call.
            let deadline = std::time::Instant::now()
                + if main_replies.peek().is_some() {
                    Duration::from_secs(25)
                } else {
                    Duration::from_secs(5)
                };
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
                tx.send(bodies).unwrap();
                return;
            };
            socket.set_nonblocking(false).unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0, "connection closed before headers");
                data.extend_from_slice(&chunk[..size]);
                if let Some(end) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break end + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0, "connection closed before body");
                data.extend_from_slice(&chunk[..size]);
            }
            let body: Value =
                serde_json::from_slice(&data[header_end..header_end + length]).unwrap();
            let model = body["model"].as_str().unwrap_or_default().to_owned();
            let streamed = body["stream"] == true;
            bodies.push(body);
            let reply = if model == "fixture" {
                main_replies
                    .next()
                    .expect("a main-model request arrived with an empty script")
            } else {
                summary_reply.clone()
            };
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
    });
    (url, rx, handle)
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"content":[{"type":"tool_use","id":id,"name":name,"input":input}],"stop_reason":"tool_use"})
}

fn done(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}],"stop_reason":"end_turn"})
}

/// A complete non-streaming Anthropic message body — what `send_rich`
/// parses (`generate_with` calls it, so the summarizer reply must be JSON,
/// not just the content skeleton `anthropic_sse` consumes).
fn full_message(text: &str) -> Value {
    json!({
        "id": "msg_summary",
        "type": "message",
        "role": "assistant",
        "model": "pin-haiku-fixture",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 3}
    })
}

fn run(dir: &std::path::Path, url: &str, extra_env: &[(&str, &str)]) -> std::process::Output {
    // `ANTHROPIC_SMALL_FAST_MODEL` is pinned so the worker's model is a
    // deterministic function of THIS test's environment: the provider
    // branches main-loop traffic (`fixture`) from summarizer traffic
    // (`pin-haiku-fixture`), and the assertions read the same name back.
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CLAUDEX_API_KEY", "fixture-key")
        .env("ANTHROPIC_SMALL_FAST_MODEL", "pin-haiku-fixture")
        .envs(extra_env.iter().copied())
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
fn emit_tool_use_summaries_env_drives_the_haiku_round_trip_and_the_wire() {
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
        &[("CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES", "true")],
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "run failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();

    // The summarizer worker really called the provider: a request whose
    // model is the pinned small-fast name (`run` exports
    // ANTHROPIC_SMALL_FAST_MODEL=pin-haiku-fixture; `small_fast_model()`
    // reads it first, `model.ts:49-55`) rendering the batch prompt bytes
    // with the service's system prompt.
    let summary_request = bodies
        .iter()
        .find(|body| body["model"] != "fixture")
        .expect("no small-fast summarization request reached the provider");
    let serialized = serde_json::to_string(summary_request).unwrap();
    assert_eq!(summary_request["model"], "pin-haiku-fixture");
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
    let output = run(dir.path(), &url, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "{stdout}");
    let bodies = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    assert!(
        bodies.iter().all(|body| body["model"] == "fixture"),
        "no small-fast request without the env var: {bodies:?}"
    );
    assert!(
        !stdout.contains("tool_use_summary"),
        "nothing may be emitted without the env var: {stdout}"
    );
}
