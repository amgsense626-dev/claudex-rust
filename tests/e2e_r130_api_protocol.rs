//! Round 130 lane apiverify: the live model-API protocol path, driven through
//! the real `codeness` binary against loopback mock servers.
//!
//! ## Why this file exists
//!
//! `tests/api_protocol_verification.rs` verifies Anthropic request shape, one
//! Anthropic text SSE happy path, and OpenAI *non-streaming* request/stop
//! mapping. It does not exercise the OpenAI Chat **streaming** adapter at all,
//! does not drive streamed tool-call assembly for either protocol, and does not
//! measure the error/failure behaviour a user actually sees. The previous
//! protocol reports (`docs/api-protocol-verification-report.md`,
//! `docs/api-verification-summary.md`) describe an implementation that has since
//! moved and count tests that do not exist; this file replaces trust in those
//! reports with measurements on the shipped binary.
//!
//! ## Which streaming reader is live
//!
//! Production turns call `ApiClient::stream_rich` (`rust/api.rs:3565`), whose
//! consume closure builds a `providers::RichStream` (`rust/api.rs:3656`,
//! `rust/providers.rs:2921`). `ApiClient::stream`/`try_stream` and the
//! `api::StreamState` they use (`rust/api.rs:3318`, `:3381`, `:6230`) have no
//! caller outside `rust/api.rs`'s own tests, so every assertion here is about
//! `RichStream` — the reader the shipped CLI actually uses.
//!
//! ## Legacy anchors
//!
//! | behaviour | legacy |
//! |---|---|
//! | Anthropic event set and per-index accumulation | `src/services/api/claude.ts:2124-2325` |
//! | Anthropic `tool_use` input accumulation | `claude.ts:2200-2225` |
//! | `message_delta` usage merge / stop reason | `claude.ts:2340-2395`, `:3070-3079` |
//! | stream error → non-streaming re-issue | `claude.ts:2600-2705` |
//! | fallback disable switch | `claude.ts:2607-2612` |
//! | Chat SSE split and `[DONE]` skip | `src/services/api/openaiCompat.ts:306-317`, `:345-351` |
//! | Chat content / reasoning / tool_call deltas | `openaiCompat.ts:388-470` |
//! | Chat `finish_reason` completion | `openaiCompat.ts:484-545` |
//! | Chat empty stream throws | `openaiCompat.ts:552-557` |
//! | `finish_reason` mapping | `openaiCompat.ts:313-317` |
//! | non-streaming Chat message parse | `openaiCompat.ts` response type at `:59-86` |
//!
//! ## Containment
//!
//! Every fixture binds `127.0.0.1:0`; the child gets every base-URL spelling
//! plus a dead loopback proxy and `NO_PROXY=127.0.0.1,localhost`, so a resolver
//! fall-through cannot reach a real provider. Credentials are literal fixtures.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

mod support;

// ---------------------------------------------------------------------------
// Loopback fixture
// ---------------------------------------------------------------------------

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    headers: Vec<(&'static str, &'static str)>,
}

impl Reply {
    fn json(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: body.into().into_bytes(),
            headers: vec![],
        }
    }

    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: body.into().into_bytes(),
            headers: vec![],
        }
    }

    fn error(status: u16, kind: &str, message: &str) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: json!({
                "type": "error",
                "error": {"type": kind, "message": message}
            })
            .to_string()
            .into_bytes(),
            headers: vec![],
        }
    }
}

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

/// Serve replies in order, repeating the last one for any extra request, until
/// the returned stop guard is dropped. Repeating is deliberate: a client that
/// wrongly retries or falls back shows up as an extra captured request instead
/// of a connection error, so request counts are evidence rather than a race.
fn mock(
    replies: Vec<Reply>,
) -> (
    String,
    mpsc::Sender<()>,
    mpsc::Receiver<Vec<Captured>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        let mut index = 0usize;
        loop {
            match stop_rx.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let reply = &replies[index.min(replies.len() - 1)];
                    index += 1;
                    let (head, body) = read_request(&mut socket);
                    captured.push(parse_captured(&head, &body));
                    write_reply(&mut socket, reply);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("mock accept: {error}"),
            }
        }
        let _ = sender.send(captured);
    });
    (address, stop_tx, receiver, handle)
}

/// Accept one request, send `prefix`, then hold the connection open until the
/// test drops the guard. Used to prove timeout abort without a real network.
fn hang_mock(
    prefix: &str,
) -> (
    String,
    mpsc::Sender<()>,
    mpsc::Receiver<Value>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (sender, receiver) = mpsc::channel();
    let prefix = prefix.to_owned();
    let handle = thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("one request");
        let (head, body) = read_request(&mut socket);
        let _ = sender.send(parse_captured(&head, &body).body);
        write!(
            socket,
            "HTTP/1.1 200 Mocked\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{prefix}"
        )
        .unwrap();
        socket.flush().unwrap();
        loop {
            match stop_rx.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
            }
        }
        let _ = socket.shutdown(std::net::Shutdown::Both);
    });
    (address, stop_tx, receiver, handle)
}

/// Read one request; the blocking flip is mandatory on Windows because an
/// accepted socket inherits the listener's non-blocking mode.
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

fn parse_captured(head: &str, body_json: &str) -> Captured {
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let body = if body_json.is_empty() && request_line.starts_with("GET ") {
        Value::Null
    } else {
        serde_json::from_str(body_json).unwrap_or_else(|error| {
            panic!("the CLI sent a body that is not JSON ({error}): {body_json:.400}")
        })
    };
    Captured {
        request_line,
        headers,
        body,
    }
}

fn write_reply(socket: &mut std::net::TcpStream, reply: &Reply) {
    write!(
        socket,
        "HTTP/1.1 {} Mocked\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.content_type,
        reply.body.len()
    )
    .unwrap();
    for (name, value) in &reply.headers {
        write!(socket, "{name}: {value}\r\n").unwrap();
    }
    write!(socket, "\r\n").unwrap();
    socket.write_all(&reply.body).unwrap();
    socket.flush().unwrap();
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

fn take(receiver: mpsc::Receiver<Vec<Captured>>) -> Vec<Captured> {
    receiver
        .recv_timeout(Duration::from_secs(60))
        .expect("the mock never received a request from the CLI")
}

// ---------------------------------------------------------------------------
// CLI driver
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Anthropic,
    OpenAi,
}

impl Protocol {
    fn format(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
        }
    }

    fn model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-opus-5",
            Self::OpenAi => "lane130-gpt",
        }
    }
}

struct Run<'a> {
    work: &'a Path,
    config: &'a Path,
    base_url: &'a str,
    protocol: Protocol,
    streaming: bool,
    env: Vec<(&'a str, &'a str)>,
    args: Vec<&'a str>,
}

fn cli(run: Run<'_>) -> Output {
    let format = if run.streaming { "stream-json" } else { "json" };
    cli_with_format(run, format)
}

fn cli_with_format(run: Run<'_>, format: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(run.work)
        .env("TEMP", run.work)
        .env("TMP", run.work)
        .env("TMPDIR", run.work)
        .env("CODENESS_CONFIG_DIR", run.config)
        .env("CODENESS_API_KEY", "r130-apiverify-fixture-key")
        .env("ANTHROPIC_API_KEY", "r130-apiverify-fixture-key")
        .env("OPENAI_API_KEY", "r130-apiverify-fixture-key")
        .env("GEMINI_API_KEY", "r130-apiverify-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        // The startup bootstrap fetch is a second, non-model request. Disabling
        // nonessential traffic skips it before any socket opens
        // (`rust/bootstrap_api.rs:328`), so the fixture's only network peer is
        // the loopback mock.
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env_remove("NODE_ENV")
        // Containment: both resolver spellings plus a dead loopback proxy.
        .env("CODENESS_BASE_URL", run.base_url)
        .env("ANTHROPIC_BASE_URL", run.base_url)
        .env("OPENAI_BASE_URL", run.base_url)
        .env("GEMINI_BASE_URL", run.base_url)
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1,localhost")
        // A retry budget of zero makes every request count a policy assertion.
        // `CLAUDE_CODE_MAX_RETRIES` is removed because it outranks the native
        // name; an inherited value would silently change the count.
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env_remove("CLAUDE_CODE_MAX_OUTPUT_TOKENS")
        // This harness process may itself export the legacy fallback switch
        // (the lane environment does). Remove it so a test that wants the
        // default-on fallback really gets it; `disable_fallback()` sets it
        // explicitly for the tests that want the strict path.
        .env_remove("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("API_TIMEOUT_MS", "10000")
        .args([
            "--api-format",
            run.protocol.format(),
            "--model",
            run.protocol.model(),
            "--no-session-persistence",
        ]);
    command.args(["--output-format", format]);
    if format == "stream-json" {
        command.arg("--verbose");
    }
    for (name, value) in &run.env {
        command.env(name, value);
    }
    command
        .args(run.args)
        .output()
        .expect("the codeness binary runs")
}

fn disable_fallback<'a>() -> Vec<(&'a str, &'a str)> {
    vec![("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")]
}

fn ndjson(output: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line.trim())
                .unwrap_or_else(|error| panic!("stdout line was not JSON ({error}): {line:.400}"))
        })
        .collect()
}

fn result_envelope(lines: &[Value]) -> &Value {
    lines
        .iter()
        .find(|line| line["type"] == "result")
        .unwrap_or_else(|| panic!("no result envelope: {lines:?}"))
}

fn assistant_blocks(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line["type"] == "assistant")
        .flat_map(|line| {
            line["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

fn result_text(output: &Output) -> String {
    let lines = ndjson(output);
    let value = result_envelope(&lines);
    value["result"].as_str().unwrap_or_default().to_owned()
}

/// A failed result envelope carries its message in `errors[]`; only a successful
/// one has `result`. Read both so an assertion cannot pass on an empty string.
fn result_errors(output: &Output) -> String {
    let lines = ndjson(output);
    let value = result_envelope(&lines);
    let mut text = value["errors"]
        .as_array()
        .map(|errors| {
            errors
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if let Some(result) = value["result"].as_str() {
        text.push_str(result);
    }
    text
}

fn describe(output: &Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// ---------------------------------------------------------------------------
// Wire builders
// ---------------------------------------------------------------------------

fn sse(event: &str, payload: &Value) -> String {
    format!("event: {event}\ndata: {payload}\n\n")
}

fn chat_data(payload: &Value) -> String {
    format!("data: {payload}\n\n")
}

/// Anthropic text turn: `message_start`, one text block opened and fed by
/// `text` events, block stop, `message_delta`, `message_stop`
/// (`src/services/api/claude.ts:2124-2325`).
fn anthropic_text_turn(id: &str, parts: &[&str], stop: &str, output_tokens: u64) -> String {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        &json!({"type":"message_start","message":{
            "id":id,"type":"message","role":"assistant","model":"r130-model",
            "content":[],"stop_reason":null,
            "usage":{"input_tokens":7,"output_tokens":0}}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        &json!({"type":"content_block_start","index":0,
            "content_block":{"type":"text","text":""}}),
    ));
    for part in parts {
        body.push_str(&sse(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":0,
                "delta":{"type":"text_delta","text":part}}),
        ));
    }
    body.push_str(&sse(
        "content_block_stop",
        &json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        &json!({"type":"message_delta","delta":{"stop_reason":stop},
            "usage":{"output_tokens":output_tokens}}),
    ));
    body.push_str(&sse("message_stop", &json!({"type":"message_stop"})));
    body
}

/// Anthropic `tool_use` turn. `content_block_start` carries `input: {}` so a
/// decoder that ignores `input_json_delta` executes a tool with no arguments.
fn anthropic_tool_turn(id: &str, name: &str, fragments: &[&str]) -> String {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        &json!({"type":"message_start","message":{
            "id":"msg_r130_tool","type":"message","role":"assistant","model":"r130-model",
            "content":[],"stop_reason":null,
            "usage":{"input_tokens":11,"output_tokens":0}}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        &json!({"type":"content_block_start","index":0,
            "content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
    ));
    for fragment in fragments {
        body.push_str(&sse(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":0,
                "delta":{"type":"input_json_delta","partial_json":fragment}}),
        ));
    }
    body.push_str(&sse(
        "content_block_stop",
        &json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        &json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
            "usage":{"output_tokens":5}}),
    ));
    body.push_str(&sse("message_stop", &json!({"type":"message_stop"})));
    body
}

fn chat_chunk(id: &str, delta: Value, finish: Option<&str>, usage: Option<Value>) -> String {
    let choices = json!([{
        "index": 0,
        "delta": delta,
        "finish_reason": finish,
    }]);
    let mut payload = json!({"id": id, "object": "chat.completion.chunk", "choices": choices});
    if let Some(usage) = usage {
        payload["usage"] = usage;
    }
    chat_data(&payload)
}

/// Chat streaming text: `choices[0].delta.content` fragments then a
/// `finish_reason` (`openaiCompat.ts:388-401`, `:484-545`).
fn chat_text_stream(id: &str, parts: &[&str], finish: &str) -> String {
    let mut body = String::new();
    body.push_str(&chat_chunk(
        id,
        json!({"role":"assistant","content":""}),
        None,
        None,
    ));
    for part in parts {
        body.push_str(&chat_chunk(id, json!({"content":part}), None, None));
    }
    body.push_str(&chat_chunk(
        id,
        json!({}),
        Some(finish),
        Some(json!({"prompt_tokens":7,"completion_tokens":9,"total_tokens":16})),
    ));
    body.push_str("data: [DONE]\n\n");
    body
}

/// Chat tool-call streaming. Legacy keys accumulation by `index`
/// (`openaiCompat.ts:441-470`); identity and argument fragments can arrive on
/// different frames, and the id is only present on the first.
fn chat_tool_stream(id: &str, calls: &[(&str, &str, &[&str])]) -> String {
    let mut body = String::new();
    for (index, (call_id, name, fragments)) in calls.iter().enumerate() {
        body.push_str(&chat_chunk(
            id,
            json!({"role":"assistant","tool_calls":[{
                "index":index,"id":call_id,"type":"function",
                "function":{"name":name,"arguments":""}
            }]}),
            None,
            None,
        ));
    }
    let widest = calls
        .iter()
        .map(|(_, _, parts)| parts.len())
        .max()
        .unwrap_or(0);
    for fragment in 0..widest {
        let calls_delta: Vec<Value> = calls
            .iter()
            .enumerate()
            .filter_map(|(index, (_, _, parts))| {
                parts
                    .get(fragment)
                    .map(|part| json!({"index":index,"function":{"arguments":part}}))
            })
            .collect();
        if !calls_delta.is_empty() {
            body.push_str(&chat_chunk(
                id,
                json!({"tool_calls":calls_delta}),
                None,
                None,
            ));
        }
    }
    body.push_str(&chat_chunk(
        id,
        json!({}),
        Some("tool_calls"),
        Some(json!({"prompt_tokens":11,"completion_tokens":5,"total_tokens":16})),
    ));
    body.push_str("data: [DONE]\n\n");
    body
}

fn ok_message(text: &str) -> Value {
    json!({
        "id": "msg_r130", "type": "message", "role": "assistant", "model": "r130-model",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 9}
    })
}

fn ok_chat(text: &str) -> Value {
    json!({
        "id": "chatcmpl-r130", "object": "chat.completion", "model": "lane130-gpt",
        "choices": [{"index":0,
            "message": {"role":"assistant","content":text},
            "finish_reason":"stop"}],
        "usage": {"prompt_tokens":7,"completion_tokens":9,"total_tokens":16}
    })
}

fn effort_exchange<'a>(
    protocol: Protocol,
    flags: &[&'a str],
    vars: &[(&'a str, &'a str)],
    replies: Vec<Reply>,
) -> (Output, Vec<Captured>) {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, server) = mock(replies);
    let home = work.path().to_str().unwrap();
    let legacy = config.path().join("legacy");
    let mut env = vec![
        ("HOME", home),
        ("USERPROFILE", home),
        ("CLAUDE_CONFIG_DIR", legacy.to_str().unwrap()),
        ("ANTHROPIC_AUTH_TOKEN", ""),
        ("CLAUDE_CODE_OAUTH_TOKEN", ""),
        ("CODENESS_AUTH_TOKEN", ""),
        ("CLAUDE_CODE_EFFORT_LEVEL", ""),
        ("MAX_THINKING_TOKENS", ""),
        ("CLAUDE_CODE_DISABLE_THINKING", "0"),
        ("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "0"),
        ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ("CODENESS_CHAT_EFFORT_MODE", "auto"),
        ("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "0"),
    ];
    env.extend_from_slice(vars);
    let mut args = vec!["-p", "verify effort on the wire"];
    args.extend_from_slice(flags);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol,
        streaming: false,
        env,
        args,
    });
    drop(stop);
    let requests = take(rx);
    server.join().unwrap();
    (output, requests)
}

fn effort_body(
    protocol: Protocol,
    flags: &[&str],
    vars: &[(&str, &str)],
    path: &str,
    reply: Value,
) -> Value {
    let (output, requests) =
        effort_exchange(protocol, flags, vars, vec![Reply::json(reply.to_string())]);
    assert!(
        output.status.success(),
        "{flags:?} {vars:?}: {}",
        describe(&output)
    );
    assert_eq!(result_text(&output), "effort receipt");
    assert_eq!(requests.len(), 1, "{flags:?} {vars:?}");
    let query = if path == "/v1/messages" {
        "?beta=true"
    } else {
        ""
    };
    assert_eq!(
        requests[0].request_line,
        format!("POST {path}{query} HTTP/1.1")
    );
    if path == "/v1/messages" {
        assert_eq!(
            requests[0].header("x-api-key"),
            Some("r130-apiverify-fixture-key")
        );
        assert!(
            requests[0]
                .header("anthropic-beta")
                .unwrap_or("")
                .split(',')
                .any(|beta| beta == "effort-2025-11-24")
        );
    } else {
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer r130-apiverify-fixture-key")
        );
        assert!(requests[0].header("anthropic-beta").is_none());
    }
    requests.into_iter().next().unwrap().body
}

#[test]
fn effort_wire_anthropic_off_beats_levels_but_preserves_the_task_budget() {
    for (effort, mode, global_off) in [
        ("none", "adaptive", "0"),
        ("high", "disabled", "0"),
        ("max", "enabled", "1"),
    ] {
        let body = effort_body(
            Protocol::Anthropic,
            &[
                "--model",
                "claude-opus-4-6",
                "--effort",
                effort,
                "--thinking",
                mode,
                "--task-budget",
                "10000",
            ],
            &[("CLAUDE_CODE_DISABLE_THINKING", global_off)],
            "/v1/messages",
            ok_message("effort receipt"),
        );
        assert!(
            body.get("thinking").is_none(),
            "{effort}/{mode}: {}",
            body["thinking"]
        );
        assert!(
            body.pointer("/output_config/effort").is_none(),
            "{effort}/{mode}: {}",
            body["output_config"]
        );
        assert_eq!(
            body["output_config"]["task_budget"],
            json!({"type":"tokens","total":10000})
        );
        assert_eq!(body["temperature"], 1);
    }
}

#[test]
fn effort_wire_budget_uses_the_final_limit_and_explicit_cli_precedence() {
    let vars = [
        ("MAX_THINKING_TOKENS", "+3000tail"),
        ("CLAUDE_CODE_EFFORT_LEVEL", "medium"),
        ("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "1"),
        ("CLAUDE_CODE_EXTRA_BODY", r#"{"max_tokens":2049}"#),
    ];
    let flags = [
        "--model",
        "claude-sonnet-4-6",
        "--max-thinking-tokens",
        "4000",
        "--effort",
        "low",
    ];
    let body = effort_body(
        Protocol::Anthropic,
        &flags,
        &vars,
        "/v1/messages",
        ok_message("effort receipt"),
    );
    assert_eq!(body["max_tokens"], 2049);
    assert_eq!(
        body["thinking"],
        json!({"type":"enabled","budget_tokens":2048})
    );
    assert_eq!(body["output_config"]["effort"], "medium");
    let body = effort_body(
        Protocol::OpenAi,
        &flags,
        &vars,
        "/v1/chat/completions",
        ok_chat("effort receipt"),
    );
    assert_eq!(body["max_tokens"], 2049);
    assert_eq!(body["enable_thinking"], true);
    assert_eq!(body["thinking_budget"], 2048);
    assert_eq!(body["reasoning_effort"], "medium");
    let body = effort_body(
        Protocol::OpenAi,
        &flags,
        &vars[..2],
        "/v1/chat/completions",
        ok_chat("effort receipt"),
    );
    assert_eq!(
        body["thinking_budget"], 4000,
        "an explicit CLI budget must override the environment fallback"
    );
    let env_flags = ["--model", "claude-sonnet-4-6", "--effort", "low"];
    let body = effort_body(
        Protocol::OpenAi,
        &env_flags,
        &vars[..2],
        "/v1/chat/completions",
        ok_chat("effort receipt"),
    );
    assert_eq!(body["enable_thinking"], true);
    assert_eq!(
        body["thinking_budget"], 3000,
        "without a CLI budget, the environment decimal prefix must reach the wire"
    );
    assert_eq!(body["reasoning_effort"], "medium");
    for raw in ["0", "-1", "not-a-number"] {
        let body = effort_body(
            Protocol::OpenAi,
            &env_flags,
            &[("MAX_THINKING_TOKENS", raw)],
            "/v1/chat/completions",
            ok_chat("effort receipt"),
        );
        assert_eq!(body["enable_thinking"], false, "env budget: {raw}");
        assert!(body.get("thinking_budget").is_none() && body.get("reasoning_effort").is_none());
        let body = effort_body(
            Protocol::OpenAi,
            &flags,
            &[("MAX_THINKING_TOKENS", raw)],
            "/v1/chat/completions",
            ok_chat("effort receipt"),
        );
        assert_eq!(body["enable_thinking"], true, "env budget: {raw}");
        assert_eq!(body["thinking_budget"], 4000, "env budget: {raw}");
        assert_eq!(body["reasoning_effort"], "low", "env budget: {raw}");
    }

    let body = effort_body(
        Protocol::Anthropic,
        &flags,
        &[
            ("MAX_THINKING_TOKENS", "2048"),
            ("CLAUDE_CODE_EFFORT_LEVEL", "auto"),
        ],
        "/v1/messages",
        ok_message("effort receipt"),
    );
    assert_eq!(body["thinking"], json!({"type":"adaptive"}));
    assert!(body.pointer("/output_config/effort").is_none());
}

#[test]
fn effort_wire_openai_standard_chat_and_responses_do_not_send_gateway_parameters() {
    for (effort, expected) in [
        ("low", Some("low")),
        ("auto", None),
        ("none", Some("none")),
        // This compatibility fixture has no model-specific effort metadata.
        ("max", Some("high")),
    ] {
        let flags = ["--effort", effort, "--max-thinking-tokens", "2048"];
        let chat = effort_body(
            Protocol::OpenAi,
            &flags,
            &[("CODENESS_CHAT_EFFORT_MODE", "standard")],
            "/v1/chat/completions",
            ok_chat("effort receipt"),
        );
        assert_eq!(
            chat.get("reasoning_effort").and_then(Value::as_str),
            expected
        );
        let cap = if effort == "max" { 32_768 } else { 8192 };
        assert_eq!(chat["max_completion_tokens"], cap);
        for key in [
            "max_tokens",
            "enable_thinking",
            "thinking_budget",
            "reasoning",
            "thinking",
        ] {
            assert!(
                chat.get(key).is_none(),
                "unexpected standard Chat field: {key}"
            );
        }
    }
    for (effort, expected) in [
        ("low", Some("low")),
        ("auto", None),
        ("none", None),
        ("max", Some("high")),
    ] {
        let response = json!({"id":"resp-effort", "status":"completed", "output":[{"type":"message", "role":"assistant", "content":[{"type":"output_text", "text":"effort receipt"}]}]});
        let body = effort_body(
            Protocol::OpenAi,
            &[
                "--api-format",
                "openai-responses",
                "--effort",
                effort,
                "--max-thinking-tokens",
                "2048",
            ],
            &[],
            "/v1/responses",
            response,
        );
        assert_eq!(
            body.pointer("/reasoning/effort").and_then(Value::as_str),
            expected
        );
        match expected {
            Some(level) => assert_eq!(
                body["reasoning"],
                json!({"effort":level,"summary":"auto"}),
                "effort: {effort}"
            ),
            None => assert!(
                body.get("reasoning").is_none(),
                "effort {effort} must omit the entire reasoning object: {body}"
            ),
        }
        let cap = if effort == "max" { 32_768 } else { 8192 };
        assert_eq!(body["max_output_tokens"], cap);
        assert!(
            body.get("reasoning_effort").is_none()
                && body.get("enable_thinking").is_none()
                && body.get("thinking_budget").is_none()
        );
    }
}

#[test]
fn effort_wire_thinking_enabled_without_effort_sends_high() {
    // The deprecated `--thinking enabled` opt-in has always meant high effort
    // in this port. It must resolve through the same request-effort entry point
    // as `--effort` rather than being overwritten by the later registry refresh.
    let body = effort_body(
        Protocol::Anthropic,
        &["--model", "claude-opus-4-6", "--thinking", "enabled"],
        &[],
        "/v1/messages",
        ok_message("effort receipt"),
    );
    assert_eq!(
        body.pointer("/output_config/effort")
            .and_then(Value::as_str),
        Some("high"),
        "{}",
        body
    );
    assert_eq!(body["thinking"], json!({"type":"adaptive"}));
    assert!(
        body.get("thinking")
            .and_then(|v| v.get("budget_tokens"))
            .is_none()
    );

    let body = effort_body(
        Protocol::OpenAi,
        &["--thinking", "enabled"],
        &[("CODENESS_CHAT_EFFORT_MODE", "standard")],
        "/v1/chat/completions",
        ok_chat("effort receipt"),
    );
    assert_eq!(body["reasoning_effort"], "high");
    assert!(body.get("thinking_budget").is_none());
}

#[test]
fn effort_wire_anthropic_agent_off_is_scoped_to_the_child_request() {
    let mut agent = ok_message("");
    agent["stop_reason"] = "tool_use".into();
    agent["content"] = json!([{"type":"tool_use", "id":"effort-agent", "name":"Agent", "input":{
        "description":"Check child effort", "prompt":"Return child receipt", "subagent_type":"general-purpose", "effort":"none"
    }}]);
    let (output, requests) = effort_exchange(
        Protocol::Anthropic,
        &[
            "--tools",
            "Agent",
            "--allowed-tools",
            "Agent",
            "--model",
            "claude-opus-4-6",
            "--effort",
            "high",
            "--max-thinking-tokens",
            "4096",
        ],
        &[("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "1")],
        vec![
            Reply::json(agent.to_string()),
            Reply::json(ok_message("CHILD-EFFORT-491").to_string()),
            Reply::json(ok_message("PARENT-EFFORT-491").to_string()),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(result_text(&output), "PARENT-EFFORT-491");
    assert_eq!(requests.len(), 3);
    for i in [0, 2] {
        assert_eq!(requests[i].body["output_config"]["effort"], "high");
        assert_eq!(
            requests[i].body["thinking"],
            json!({"type":"enabled", "budget_tokens":4096})
        );
    }
    let child = &requests[1].body;
    assert!(
        child["messages"]
            .to_string()
            .contains("Return child receipt")
    );
    assert!(child.pointer("/output_config/effort").is_none() && child.get("thinking").is_none());
    assert!(
        requests[2].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .any(|b| b["type"] == "tool_result"
                && b["tool_use_id"] == "effort-agent"
                && b["content"].to_string().contains("CHILD-EFFORT-491"))
    );
}

#[test]
fn child_output_within_the_requested_ceiling_executes_write_once() {
    let dest = support::tempdir();
    let path = dest.path().join("index.html");
    let page = "<title>Child output completed</title>\n";
    let tool = |id: &str, name: &str, args: Value, usage: u64| {
        Reply::json(
            json!({"choices":[{"index":0,"message":{"role":"assistant","tool_calls":[{
            "id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}
        }]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":30,"completion_tokens":usage,
            "completion_tokens_details":{"reasoning_tokens":usage.saturating_sub(100)}}})
            .to_string(),
        )
    };
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &[
            "--tools",
            "Agent,Write",
            "--allowed-tools",
            "Agent,Write",
            "--strict-mcp-config",
            "--effort",
            "max",
            "--max-tokens",
            "64000",
            "--permission-mode",
            "acceptEdits",
            "--add-dir",
            dest.path().to_str().unwrap(),
        ],
        &[("ENABLE_TOOL_SEARCH", "false")],
        vec![
            tool(
                "delegate",
                "Agent",
                json!({"description":"Create a page", "prompt":"Write index.html.",
                "subagent_type":"general-purpose", "model":"inherit", "effort":"max"}),
                13,
            ),
            tool(
                "write-page",
                "Write",
                json!({"file_path":path,"content":page}),
                20_000,
            ),
            Reply::json(ok_chat("CHILD-OUTPUT-DONE").to_string()),
            Reply::json(ok_chat("PARENT-OUTPUT-DONE").to_string()),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(result_text(&output), "PARENT-OUTPUT-DONE");
    assert_eq!(requests.len(), 4, "the child must finish after one Write");
    assert_eq!(requests[1].body["max_tokens"], 64_000);
    assert_eq!(requests[1].body["reasoning_effort"], "max");
    assert_eq!(std::fs::read_to_string(path).unwrap(), page);
    assert_eq!(
        requests[2].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool" && m["tool_call_id"] == "write-page")
            .count(),
        1
    );
    assert!(
        requests[3].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool"
                && m["tool_call_id"] == "delegate"
                && m["content"].to_string().contains("CHILD-OUTPUT-DONE"))
    );
}

#[test]
fn effort_wire_gateway_retries_only_the_level_and_standard_retries_once() {
    let rejection = || {
        Reply { status: 422, ..Reply::json(json!({"detail":[{
        "type":"extra_forbidden", "loc":["body","reasoning_effort"], "msg":"Extra inputs are not permitted"
    }]}).to_string()) }
    };
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "low", "--max-thinking-tokens", "10900"],
        &[],
        vec![
            rejection(),
            Reply::json(ok_chat("gateway receipt").to_string()),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2);
    let mut first = requests[0].body.clone();
    assert_eq!(first["enable_thinking"], true);
    assert_eq!(first["max_tokens"], 8192);
    assert_eq!(first["thinking_budget"], 8191);
    assert_eq!(
        first.as_object_mut().unwrap().remove("reasoning_effort"),
        Some(json!("low"))
    );
    assert_eq!(requests[1].body, first);
    // Standard Chat: the first request carries the level; an explicit
    // rejection gets exactly one transient retry without it, and nothing is
    // cached, so the next turn would try the level again.
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "none"],
        &[("CODENESS_CHAT_EFFORT_MODE", "standard")],
        vec![
            rejection(),
            Reply::json(ok_chat("standard recovery").to_string()),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body["reasoning_effort"], "none");
    assert!(
        requests[1].body.get("reasoning_effort").is_none(),
        "only the effort field may be dropped on retry: {}",
        requests[1].body
    );
    assert_eq!(requests[1].body["max_completion_tokens"], 8192);
}

#[test]
fn gateway_max_retries_at_the_highest_advertised_effort_and_returns_text() {
    let rejection = || {
        Reply {
        status: 400,
        ..Reply::json(
            json!({"error":{
                "type":"invalid_request_error", "param":"reasoning_effort", "code":"unsupported_value",
                "message":"Unsupported value 'max'. Supported values are: 'low', 'medium' and 'high'."
            }})
            .to_string(),
        )
    }
    };
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "max", "--max-thinking-tokens", "2048"],
        &[("CODENESS_MAX_RETRIES", "0")],
        vec![
            rejection(),
            Reply::json(ok_chat("visible answer after max").to_string()),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(result_text(&output), "visible answer after max");
    assert_eq!(requests.len(), 2);
    let mut expected = requests[0].body.clone();
    assert_eq!(expected["reasoning_effort"], "max");
    assert_eq!(expected["thinking_budget"], 2048);
    expected["reasoning_effort"] = json!("high");
    assert_eq!(requests[1].body, expected);

    // An operator-supplied value remains in control when the gateway rejects it.
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "max"],
        &[("CLAUDE_CODE_EXTRA_BODY", r#"{"reasoning_effort":"max"}"#)],
        vec![rejection()],
    );
    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 1);
}

#[test]
fn effort_wire_degrades_an_impossible_cap_and_respects_an_operator_budget() {
    // `max_tokens` cannot hold a budget at all: degrade to thinking-on with no
    // budget instead of failing the round before dispatch.
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--max-thinking-tokens", "5000"],
        &[("CLAUDE_CODE_EXTRA_BODY", r#"{"max_tokens":1}"#)],
        vec![Reply::json(ok_chat("degraded receipt").to_string())],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["max_tokens"], 1);
    assert_eq!(requests[0].body["enable_thinking"], true);
    assert!(
        requests[0].body.get("thinking_budget").is_none(),
        "an impossible budget is dropped, not sent: {}",
        requests[0].body
    );
    let body = effort_body(
        Protocol::OpenAi,
        &["--effort", "high", "--max-thinking-tokens", "5000"],
        &[
            ("CODENESS_CHAT_EFFORT_MODE", "toggle-only"),
            (
                "CLAUDE_CODE_EXTRA_BODY",
                r#"{"max_tokens":128,"thinking_budget":12}"#,
            ),
        ],
        "/v1/chat/completions",
        ok_chat("effort receipt"),
    );
    assert_eq!(body["thinking_budget"], 12);
    assert_eq!(body["max_tokens"], 128);
    assert!(body.get("reasoning_effort").is_none());
    let body = effort_body(
        Protocol::OpenAi,
        &["--effort", "high", "--max-thinking-tokens", "1800"],
        &[("CLAUDE_CODE_EXTRA_BODY", r#"{"enable_thinking":false}"#)],
        "/v1/chat/completions",
        ok_chat("effort receipt"),
    );
    assert_eq!(body["enable_thinking"], false);
    assert!(body.get("thinking_budget").is_none() && body.get("reasoning_effort").is_none());
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--max-thinking-tokens", "0.25"],
        &[],
        vec![Reply::json(ok_chat("unexpected").to_string())],
    );
    assert!(requests.is_empty() && !output.status.success());
    assert!(result_errors(&output).contains("whole token"));
}

#[test]
fn effort_wire_overflow_retry_shrinks_the_budget_below_its_new_output_cap() {
    let error = Reply::error(
        400,
        "invalid_request_error",
        "input length and `max_tokens` exceed context limit: 115000 + 8192 > 120000",
    );
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--max-thinking-tokens", "9000", "--effort", "low"],
        &[("CODENESS_MAX_RETRIES", "1")],
        vec![error, Reply::json(ok_chat("shrunk receipt").to_string())],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2);
    for (request, cap) in requests.iter().zip([8192, 4000]) {
        assert_eq!(request.body["reasoning_effort"], "low");
        assert_eq!(request.body["max_tokens"], cap);
        assert_eq!(request.body["thinking_budget"], cap - 1);
    }
}

/// An OpenAI-compatible 400 can reject the output allowance and publish the
/// context window in the same sentence. The output parser's fixed 8k fallback
/// is still larger than the window leaves, and the second rejection would
/// terminate because the one lowering is already spent. The retry must instead
/// use the smaller remaining-window cap and succeed.
#[test]
fn output_cap_rejection_bounded_by_context_overflow_retries_at_the_window() {
    let error = Reply::error(
        400,
        "invalid_request_error",
        "max_tokens is too large: 32768. This model's maximum context length is 20000 tokens. However, your messages resulted in 15000 tokens.",
    );
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "high", "--thinking", "adaptive"],
        &[("CODENESS_MAX_RETRIES", "1")],
        vec![error, Reply::json(ok_chat("bounded receipt").to_string())],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(result_text(&output), "bounded receipt");
    assert_eq!(requests.len(), 2, "the combined 400 must retry once");
    assert_eq!(requests[0].body["max_tokens"], 32_768);
    // 20000 - 15000 input - 1000 safety buffer: the largest cap that fits.
    assert_eq!(requests[1].body["max_tokens"], 4_000);
    assert!(
        requests[1].body["max_tokens"].as_u64().unwrap() < 8192,
        "the retry must not stop at the fixed 8k fallback"
    );
}

/// A known non-reasoning model drops `reasoning_effort` from the wire body,
/// but its cap was chosen from the requested effort. Recovery must compare the
/// rejected cap with that client choice, not with an effort recomputed from a
/// body that no longer carries the level.
#[test]
fn output_cap_rejection_lowers_the_cap_chosen_for_a_stripped_effort_field() {
    let error = Reply::error(
        400,
        "invalid_request_error",
        "max_tokens is too large: 32768. This model supports at most 8192 completion tokens, whereas you provided 32768.",
    );
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &[
            "--model",
            "gpt-4o",
            "--effort",
            "high",
            "--thinking",
            "adaptive",
        ],
        &[("CODENESS_MAX_RETRIES", "1")],
        vec![error, Reply::json(ok_chat("lowered receipt").to_string())],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(result_text(&output), "lowered receipt");
    assert_eq!(requests.len(), 2, "the too-large 400 must retry once");
    assert_eq!(requests[0].body["max_tokens"], 32_768);
    assert!(
        requests[0].body.get("reasoning_effort").is_none(),
        "gpt-4o must not receive an effort field: {}",
        requests[0].body
    );
    assert_eq!(requests[1].body["max_tokens"], 8_192);
}

fn reasoning_only_gateway_error(cap: u32) -> Reply {
    let message = format!(
        "小浣熊 Raccoon: an empty reply (the model answered nothing; try again) — cut at its length, the whole output spent on reasoning (the request's limit was {cap} tokens: raise max_tokens in the agent, or ask for less reasoning)"
    );
    Reply {
        status: 502,
        headers: vec![("retry-after", "0")],
        ..Reply::json(json!({"error":{"message":message,"type":"api_error"}}).to_string())
    }
}

fn reasoning_only_gateway_stream(cap: u32) -> Reply {
    let error = reasoning_only_gateway_error(cap);
    let data = String::from_utf8(error.body).unwrap();
    Reply::sse(format!("data: {data}\n\n"))
}

fn reasoning_gateway_catalog() -> Reply {
    Reply::json(json!({"data":[{
        "id": Protocol::OpenAi.model(), "context_length": 1_000_000, "max_output_tokens": 128_000
    }]}).to_string())
}

fn write_page_exchange(
    work: &Path,
    streaming: bool,
    replies: Vec<Reply>,
) -> (Output, Vec<Captured>) {
    let config = support::tempdir();
    let legacy = config.path().join("legacy");
    let (url, stop, rx, server) = mock(replies);
    let output = cli(Run {
        work,
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming,
        env: vec![
            ("HOME", config.path().to_str().unwrap()),
            ("USERPROFILE", config.path().to_str().unwrap()),
            ("CLAUDE_CONFIG_DIR", legacy.to_str().unwrap()),
            ("CODENESS_MAX_RETRIES", "1"),
            ("CLAUDE_CODE_EFFORT_LEVEL", ""),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("MAX_THINKING_TOKENS", ""),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
            ("CODENESS_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
        ],
        args: vec![
            "-p",
            "Write index.html and confirm.",
            "--tools",
            "Write",
            "--allowed-tools",
            "Write",
            "--effort",
            "high",
            "--thinking",
            "adaptive",
        ],
    });
    drop(stop);
    let requests = take(rx);
    server.join().unwrap();
    (output, requests)
}

#[test]
fn gateway_reasoning_502_after_write_retries_only_the_model_request() {
    let work = support::tempdir();
    let page = "<!doctype html><title>Completed write</title>";
    let args = json!({"file_path":"index.html","content":page}).to_string();
    let call_id = "write-once";
    let (output, requests) = write_page_exchange(
        work.path(),
        true,
        vec![
            Reply::sse(chat_tool_stream("page", &[(call_id, "Write", &[&args])])),
            reasoning_only_gateway_error(32_768),
            reasoning_gateway_catalog(),
            Reply::sse(chat_text_stream("receipt", &["Write confirmed."], "stop")),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(result_text(&output), "Write confirmed.");
    assert_eq!(
        std::fs::read_to_string(work.path().join("index.html")).unwrap(),
        page
    );
    let events = ndjson(&output);
    let tool_results: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "user")
        .filter_map(|event| event.pointer("/message/content")?.as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_result" && block["tool_use_id"] == call_id)
        .collect();
    assert_eq!(
        tool_results.len(),
        1,
        "Write must produce exactly one result"
    );
    assert_ne!(tool_results[0]["is_error"], true);

    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests[0].request_line,
        "POST /v1/chat/completions HTTP/1.1"
    );
    assert_eq!(requests[0].request_line, requests[1].request_line);
    assert_eq!(requests[1].request_line, requests[3].request_line);
    assert_eq!(requests[2].request_line, "GET /v1/models HTTP/1.1");
    assert!(requests[2].body.is_null());
    let original = &requests[1].body;
    let retry = &requests[3].body;
    assert_eq!(original["max_tokens"], 32_768);
    assert_eq!(original["reasoning_effort"], "high");
    assert!(
        original["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool" && message["tool_call_id"] == call_id)
    );
    assert_eq!(retry["max_tokens"], 65_536);
    let mut expected = original.clone();
    expected["max_tokens"] = retry["max_tokens"].clone();
    assert_eq!(retry, &expected);
}

#[test]
fn gateway_reasoning_502_learns_the_larger_cap_for_the_next_tool_round() {
    let work = support::tempdir();
    let page = "<!doctype html><title>Complete page</title>";
    let call_id = "write-page";
    let tool_reply = json!({"choices":[{
        "message":{"role":"assistant", "tool_calls":[{
            "id":call_id,"type":"function", "function":{"name":"Write", "arguments":
                json!({"file_path":"index.html","content":page}).to_string()}
        }]}, "finish_reason":"tool_calls"
    }]});
    let (output, requests) = write_page_exchange(
        work.path(),
        false,
        vec![
            reasoning_only_gateway_error(32_768),
            reasoning_gateway_catalog(),
            Reply::json(tool_reply.to_string()),
            Reply::json(ok_chat("The page is ready.").to_string()),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(result_text(&output), "The page is ready.");
    assert_eq!(
        std::fs::read_to_string(work.path().join("index.html")).unwrap(),
        page
    );
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[1].request_line, "GET /v1/models HTTP/1.1");
    assert_eq!(requests[0].body["max_tokens"], 32_768);
    assert_eq!(requests[0].body["messages"], requests[2].body["messages"]);
    // The retry runs on the raised override; the next turn is rebuilt from the
    // discovered 128k ceiling and the catalogue's high-effort upper bound.
    assert_eq!(requests[2].body["max_tokens"], 65_536);
    assert_eq!(requests[3].body["max_tokens"], 64_000);
    for request in &requests[2..] {
        assert_eq!(request.body["reasoning_effort"], "high");
    }
    assert!(
        requests[3].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool" && message["tool_call_id"] == call_id)
    );
}

#[test]
fn gateway_reasoning_502_repeats_only_once_and_reports_the_last_limit() {
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "low", "--thinking", "adaptive"],
        &[("CODENESS_MAX_RETRIES", "3")],
        vec![
            reasoning_only_gateway_error(8192),
            Reply::json(
                json!({"data":[
                    {"id":"another-model","max_output_tokens":128000},
                    {"id": Protocol::OpenAi.model(),"context_length":1000000}
                ]})
                .to_string(),
            ),
            reasoning_only_gateway_error(16384),
        ],
    );
    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].request_line, "GET /v1/models HTTP/1.1");
    assert_eq!(requests[0].body["max_tokens"], 8192);
    assert_eq!(requests[2].body["max_tokens"], 16384);
    let message = result_errors(&output);
    assert!(
        message.contains("reasoning") && message.contains("16384"),
        "{message}"
    );
}

/// The adaptive 16k/32k guesses are not the 8k compat default, so the old
/// no-catalogue recovery refused to raise them after a reasoning-exhausted
/// 502. One bounded doubling is still safe when `/models` publishes no output
/// ceiling; the raised cap must be what the retry sends.
#[test]
fn gateway_reasoning_502_doubles_adaptive_caps_without_a_published_output_limit() {
    for (effort, original, raised) in [
        ("medium", 16_384u32, 32_768u32),
        ("high", 32_768u32, 65_536u32),
    ] {
        let (output, requests) = effort_exchange(
            Protocol::OpenAi,
            &["--effort", effort, "--thinking", "adaptive"],
            &[("CODENESS_MAX_RETRIES", "1")],
            vec![
                reasoning_only_gateway_error(original),
                Reply::json(
                    json!({"data":[{
                        "id": Protocol::OpenAi.model(),
                        "context_length": 1_000_000
                    }]})
                    .to_string(),
                ),
                Reply::json(ok_chat("raised receipt").to_string()),
            ],
        );
        assert!(output.status.success(), "{effort}: {}", describe(&output));
        assert_eq!(result_text(&output), "raised receipt", "{effort}");
        assert_eq!(requests.len(), 3, "{effort}: the 502 must retry once");
        assert_eq!(requests[1].request_line, "GET /v1/models HTTP/1.1");
        assert_eq!(requests[0].body["max_tokens"], original, "{effort}");
        assert_eq!(requests[2].body["max_tokens"], raised, "{effort}");
    }
}

#[test]
fn gateway_reasoning_502_preserves_an_explicit_or_context_limited_ceiling() {
    for explicit_limit in [true, false] {
        let mut flags = vec!["--effort", "high", "--thinking", "adaptive"];
        let mut replies = Vec::new();
        if explicit_limit {
            flags.extend(["--max-tokens", "4000"]);
        } else {
            replies.push(Reply::error(
                400,
                "invalid_request_error",
                "input length and `max_tokens` exceed context limit: 115000 + 8192 > 120000",
            ));
        }
        replies.push(reasoning_only_gateway_error(4000));
        let (output, requests) = effort_exchange(
            Protocol::OpenAi,
            &flags,
            &[("CODENESS_MAX_RETRIES", "2")],
            replies,
        );
        assert!(!output.status.success(), "{}", describe(&output));
        let limited = if explicit_limit {
            requests.as_slice()
        } else {
            assert_eq!(requests[0].body["max_tokens"], 32_768);
            &requests[1..]
        };
        assert!(!limited.is_empty());
        for request in limited {
            assert_eq!(request.request_line, "POST /v1/chat/completions HTTP/1.1");
            assert_eq!(request.body["max_tokens"], 4000);
        }
    }
}

#[test]
fn gateway_reasoning_502_obeys_retry_settings_and_leaves_other_502s_alone() {
    for provider_veto in [false, true] {
        let mut failure = reasoning_only_gateway_error(32_768);
        if provider_veto {
            failure.headers.push(("x-should-retry", "false"));
        }
        let (output, requests) = effort_exchange(
            Protocol::OpenAi,
            &["--effort", "high", "--thinking", "adaptive"],
            &[(
                "CODENESS_MAX_RETRIES",
                if provider_veto { "2" } else { "0" },
            )],
            vec![failure],
        );
        assert!(!output.status.success(), "{}", describe(&output));
        assert_eq!(requests.len(), 1, "provider_veto={provider_veto}");
    }
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "high", "--thinking", "adaptive"],
        &[("CODENESS_MAX_RETRIES", "1")],
        vec![
            Reply::error(502, "api_error", "Bad Gateway"),
            Reply::json(ok_chat("recovered").to_string()),
        ],
    );
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body["max_tokens"], 32_768);
    assert_eq!(requests[1].body, requests[0].body);
}

#[test]
fn gateway_reasoning_sse_recovers_before_output_and_keeps_the_completed_write() {
    let page = "<!doctype html><title>Streamed receipt</title>";
    let args = json!({"file_path":"index.html", "content":page}).to_string();
    for stream_json in [false, true] {
        let work = support::tempdir();
        let (output, requests) = write_page_exchange(
            work.path(),
            stream_json,
            vec![
                Reply::sse(chat_tool_stream(
                    "page",
                    &[("write-once", "Write", &[&args])],
                )),
                reasoning_only_gateway_stream(32_768),
                reasoning_gateway_catalog(),
                Reply::sse(chat_text_stream("receipt", &["Saved."], "stop")),
            ],
        );
        assert!(output.status.success(), "{}", describe(&output));
        assert_eq!(result_text(&output), "Saved.");
        assert_eq!(
            std::fs::read_to_string(work.path().join("index.html")).unwrap(),
            page
        );
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[2].request_line, "GET /v1/models HTTP/1.1");
        let original = &requests[1].body;
        assert_eq!(original["max_tokens"], 32_768);
        assert_eq!(original["reasoning_effort"], "high");
        let receipts = original["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool" && m["tool_call_id"] == "write-once")
            .count();
        assert_eq!(receipts, 1);
        let mut expected = original.clone();
        expected["max_tokens"] = json!(65_536);
        assert_eq!(requests[3].body, expected);
    }
}

#[test]
fn gateway_reasoning_sse_preserves_partial_output_and_honors_retry_limits() {
    let prefix = json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"unfinished","type":"function","function":{"name":"Write","arguments":"{"}}]}}]});
    for (partial, veto, retries) in [(true, false, "2"), (false, true, "2"), (false, false, "0")] {
        let mut error = reasoning_only_gateway_stream(32_768);
        if partial {
            let mut frames = format!("data: {prefix}\n\n").into_bytes();
            frames.extend(error.body);
            error.body = frames;
        }
        if veto {
            error.headers.push(("x-should-retry", "false"));
        }
        let (output, requests) = effort_exchange(
            Protocol::OpenAi,
            &["--effort", "high", "--thinking", "adaptive"],
            &[("CODENESS_MAX_RETRIES", retries)],
            vec![error],
        );
        assert!(!output.status.success(), "{}", describe(&output));
        assert_eq!(requests.len(), 1);
        assert!(result_errors(&output).contains("whole output spent on reasoning"));
    }
    let (output, requests) = effort_exchange(
        Protocol::OpenAi,
        &["--effort", "high"],
        &[("CODENESS_MAX_RETRIES", "3")],
        vec![
            reasoning_only_gateway_stream(32_768),
            reasoning_gateway_catalog(),
            reasoning_only_gateway_stream(65_536),
        ],
    );
    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].body["max_tokens"], 65_536);
    assert!(result_errors(&output).contains("65536 tokens"));
}

fn text_of(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect()
}

// ---------------------------------------------------------------------------
// 1. Anthropic Messages streaming: text
// ---------------------------------------------------------------------------

#[test]
fn anthropic_stream_assembles_text_deltas_and_terminal_usage() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, handle) = mock(vec![Reply::sse(anthropic_text_turn(
        "msg_r130_text",
        &["round ", "130 ", "answer"],
        "end_turn",
        9,
    ))]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        1,
        "one prompt is one request: {}",
        describe(&output)
    );
    assert_eq!(
        requests[0].body.get("stream"),
        Some(&json!(true)),
        "the streaming path is only exercised if the request asked to stream"
    );
    assert!(
        requests[0].request_line.starts_with("POST /v1/messages"),
        "request line was {:?}",
        requests[0].request_line
    );

    let lines = ndjson(&output);
    assert_eq!(
        text_of(&assistant_blocks(&lines)),
        "round 130 answer",
        "text deltas must be accumulated in order, not replaced"
    );
    let result = result_envelope(&lines);
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "round 130 answer");
    assert_eq!(result["stop_reason"], "end_turn");
    assert_eq!(result["usage"]["input_tokens"], 7);
    assert_eq!(result["usage"]["output_tokens"], 9);
}

// ---------------------------------------------------------------------------
// 2. Anthropic streaming tool_use + tool_result continuation
// ---------------------------------------------------------------------------

#[test]
fn anthropic_streamed_tool_use_assembles_input_and_continues_with_tool_result() {
    let work = support::tempdir();
    let config = support::tempdir();
    let arguments = json!({"command": "echo r130-anthropic", "description": "r130"});
    let whole = arguments.to_string();
    let fragments = [&whole[..7], &whole[7..19], &whole[19..]];
    assert!(serde_json::from_str::<Value>(fragments[0]).is_err());
    assert_eq!(fragments.concat(), whole);

    let (url, stop, rx, handle) = mock(vec![
        Reply::sse(anthropic_tool_turn(
            "toolu_r130_anthropic",
            "Bash",
            &fragments,
        )),
        Reply::sse(anthropic_text_turn(
            "msg_r130_after_tool",
            &["tool finished"],
            "end_turn",
            4,
        )),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: vec![],
        args: vec!["-p", "run it", "--tools", "Bash", "--allowed-tools", "Bash"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2, "streamed tool loop is two requests");

    let lines = ndjson(&output);
    let blocks = assistant_blocks(&lines);
    let tool = blocks
        .iter()
        .find(|block| block["type"] == "tool_use")
        .unwrap_or_else(|| panic!("no tool_use reached stdout: {}", describe(&output)));
    assert_eq!(tool["id"], "toolu_r130_anthropic");
    assert_eq!(tool["name"], "Bash");
    assert_eq!(
        tool["input"], arguments,
        "input_json_delta fragments must assemble into the exact argument object"
    );

    let second = &requests[1].body;
    assert_eq!(
        second["stream"],
        json!(true),
        "the continuation streams too"
    );
    let result = second["messages"]
        .as_array()
        .expect("messages")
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
        .unwrap_or_else(|| panic!("no tool_result in the continuation: {second}"));
    assert_eq!(result.0, "user");
    assert_eq!(result.1["tool_use_id"], "toolu_r130_anthropic");
    assert!(
        result.1["content"]
            .as_str()
            .unwrap_or_default()
            .contains("r130-anthropic"),
        "the assembled command must have run: {}",
        result.1
    );
    // Bash is the one tool whose mapper emits the key explicitly:
    // `is_error: interrupted` (`src/tools/BashTool/BashTool.tsx:621`), so a
    // completed shell command sends `false`. Non-shell mappers omit it; that
    // branch is pinned by `tests/api_protocol_verification.rs`'s Read test.
    assert_eq!(
        result.1["is_error"],
        json!(false),
        "a completed Bash command sends is_error:false, not an omitted key: {}",
        result.1
    );
}

// ---------------------------------------------------------------------------
// 3. OpenAI Chat Completions streaming: text and tool_calls
// ---------------------------------------------------------------------------

#[test]
fn openai_chat_stream_assembles_content_and_maps_finish_reason() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, handle) = mock(vec![Reply::sse(chat_text_stream(
        "chatcmpl-r130-text",
        &["round ", "130 ", "chat"],
        "stop",
    ))]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming: true,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 1, "one prompt is one request");
    assert_eq!(
        requests[0].body.get("stream"),
        Some(&json!(true)),
        "Chat must be asked to stream for the SSE adapter to run"
    );
    assert!(
        requests[0]
            .request_line
            .starts_with("POST /v1/chat/completions"),
        "request line was {:?}",
        requests[0].request_line
    );

    let lines = ndjson(&output);
    assert_eq!(
        text_of(&assistant_blocks(&lines)),
        "round 130 chat",
        "choices[].delta.content must accumulate in order"
    );
    let result = result_envelope(&lines);
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["result"], "round 130 chat");
    assert_eq!(
        result["stop_reason"], "end_turn",
        "Chat `stop` maps to Anthropic `end_turn` (`openaiCompat.ts:313-317`)"
    );
    assert_eq!(result["usage"]["input_tokens"], 7);
    assert_eq!(result["usage"]["output_tokens"], 9);
}

#[test]
fn openai_chat_stream_assembles_tool_calls_by_index_and_continues() {
    let work = support::tempdir();
    let config = support::tempdir();
    let first = json!({"command": "echo r130-openai-one", "description": "one"});
    let second = json!({"command": "echo r130-openai-two", "description": "two"});
    let first_wire = first.to_string();
    let second_wire = second.to_string();
    let first_parts = [&first_wire[..6], &first_wire[6..18], &first_wire[18..]];
    let second_parts = [&second_wire[..5], &second_wire[5..17], &second_wire[17..]];
    let (url, stop, rx, handle) = mock(vec![
        Reply::sse(chat_tool_stream(
            "chatcmpl-r130-tools",
            &[
                ("call_r130_one", "Bash", &first_parts),
                ("call_r130_two", "Bash", &second_parts),
            ],
        )),
        Reply::sse(chat_text_stream(
            "chatcmpl-r130-after-tools",
            &["both tools finished"],
            "stop",
        )),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming: true,
        env: vec![],
        args: vec![
            "-p",
            "run both",
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        2,
        "two streamed calls run, then one continuation"
    );

    let lines = ndjson(&output);
    let blocks = assistant_blocks(&lines);
    let calls: Vec<&Value> = blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .collect();
    assert_eq!(
        calls.len(),
        2,
        "both Chat tool_calls must surface: {blocks:?}"
    );
    assert_eq!(calls[0]["id"], "call_r130_one");
    assert_eq!(calls[0]["name"], "Bash");
    assert_eq!(calls[0]["input"], first);
    assert_eq!(calls[1]["id"], "call_r130_two");
    assert_eq!(calls[1]["name"], "Bash");
    assert_eq!(calls[1]["input"], second);

    // Chat encodes a tool result as a `tool` role keyed by tool_call_id
    // (`openaiCompat.ts:208-215`), NOT as an Anthropic `tool_result` block.
    let second_body = &requests[1].body;
    let messages = second_body["messages"].as_array().expect("messages");
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant" && message.get("tool_calls").is_some())
        .unwrap_or_else(|| panic!("no assistant tool_calls message: {second_body}"));
    let wire_calls = assistant["tool_calls"].as_array().expect("tool_calls");
    assert_eq!(wire_calls.len(), 2);
    assert_eq!(wire_calls[0]["id"], "call_r130_one");
    assert_eq!(wire_calls[0]["type"], "function");
    assert_eq!(
        serde_json::from_str::<Value>(wire_calls[0]["function"]["arguments"].as_str().unwrap())
            .unwrap(),
        first
    );
    assert_eq!(wire_calls[1]["id"], "call_r130_two");

    let tool_messages: Vec<&Value> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(tool_messages.len(), 2, "two tool messages: {second_body}");
    assert_eq!(tool_messages[0]["tool_call_id"], "call_r130_one");
    assert_eq!(tool_messages[1]["tool_call_id"], "call_r130_two");
    assert!(
        tool_messages[0]["content"]
            .as_str()
            .unwrap_or_default()
            .contains("r130-openai-one"),
        "the first assembled command must have run: {}",
        tool_messages[0]
    );
    assert!(
        tool_messages[1]["content"]
            .as_str()
            .unwrap_or_default()
            .contains("r130-openai-two"),
        "the second assembled command must have run: {}",
        tool_messages[1]
    );
    assert_eq!(
        text_of(&assistant_blocks(&lines)),
        "both tools finished",
        "the final streamed text must reach the result"
    );
}

// ---------------------------------------------------------------------------
// 4. Non-streaming mode, both protocols
// ---------------------------------------------------------------------------

#[test]
fn print_formats_preserve_markdown_source_and_code_indentation() {
    let work = support::tempdir();
    let config = support::tempdir();
    let answer = "## 中文回答\n\n**步骤**\n```rust\n    let  x = 1;\n```";
    for format in ["text", "json", "stream-json"] {
        let streaming = format == "stream-json";
        let reply = if streaming {
            Reply::sse(anthropic_text_turn(
                "msg_markdown",
                &[answer],
                "end_turn",
                9,
            ))
        } else {
            Reply::json(ok_message(answer).to_string())
        };
        let (url, stop, requests, server) = mock(vec![reply]);
        let output = cli_with_format(
            Run {
                work: work.path(),
                config: config.path(),
                base_url: &url,
                protocol: Protocol::Anthropic,
                streaming,
                env: vec![("FORCE_COLOR", "3")],
                args: vec!["-p", "return the Markdown example"],
            },
            format,
        );
        drop(stop);
        let requests = take(requests);
        server.join().unwrap();
        assert!(output.status.success(), "{format}: {}", describe(&output));
        assert_eq!(requests.len(), 1, "{format}");
        assert!(!output.stdout.contains(&0x1b), "{format}");
        if format == "text" {
            assert_eq!(output.stdout, format!("{answer}\n").as_bytes());
        } else {
            let lines = ndjson(&output);
            assert_eq!(result_envelope(&lines)["result"], answer, "{format}");
            if streaming {
                assert_eq!(text_of(&assistant_blocks(&lines)), answer);
            }
        }
    }
}

#[test]
fn anthropic_primary_request_accepts_a_json_reply_and_writes_one_result() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, handle) = mock(vec![Reply::json(ok_message("plain answer").to_string())]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: false,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["stream"], json!(true));
    let lines = ndjson(&output);
    assert_eq!(lines.len(), 1, "JSON output is a single completed result");
    let result = result_envelope(&lines);
    assert_eq!(result["result"], "plain answer");
    assert_eq!(result["stop_reason"], "end_turn");
    assert_eq!(result["usage"]["input_tokens"], 7);
    assert_eq!(result["usage"]["output_tokens"], 9);
}

#[test]
fn openai_primary_request_accepts_a_json_reply_and_writes_one_result() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, handle) = mock(vec![Reply::json(ok_chat("plain chat").to_string())]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming: false,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["stream"], json!(true));
    let lines = ndjson(&output);
    assert_eq!(lines.len(), 1, "JSON output is a single completed result");
    let result = result_envelope(&lines);
    assert_eq!(result["result"], "plain chat");
    assert_eq!(
        result["stop_reason"], "end_turn",
        "non-streaming `finish_reason: stop` maps to `end_turn`"
    );
    assert_eq!(result["usage"]["input_tokens"], 7);
    assert_eq!(result["usage"]["output_tokens"], 9);
}

#[test]
fn openai_nonstreaming_tool_calls_are_parsed_and_continued() {
    let work = support::tempdir();
    let config = support::tempdir();
    let arguments = json!({"command": "echo r130-plain-tool", "description": "plain"});
    let (url, stop, rx, handle) = mock(vec![
        Reply::json(
            json!({
                "id":"chatcmpl-r130-call","object":"chat.completion","model":"lane130-gpt",
                "choices":[{"index":0,
                    "message":{"role":"assistant","content":null,"tool_calls":[{
                        "id":"call_r130_plain","type":"function",
                        "function":{"name":"Bash","arguments":arguments.to_string()}
                    }]},
                    "finish_reason":"tool_calls"}],
                "usage":{"prompt_tokens":11,"completion_tokens":5,"total_tokens":16}
            })
            .to_string(),
        ),
        Reply::json(ok_chat("plain tool done").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming: false,
        env: vec![],
        args: vec![
            "-p",
            "run plain",
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        2,
        "the non-streaming tool loop is two requests"
    );
    let lines = ndjson(&output);
    // JSON mode prints only the terminal envelope, so the parsed turn is proven
    // on the FOLLOW-UP request: an unparsed `tool_calls` body could not produce
    // the assistant call or the tool result below.
    let second = &requests[1].body;
    let messages = second["messages"].as_array().expect("messages");
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant" && message.get("tool_calls").is_some())
        .unwrap_or_else(|| panic!("no assistant tool_calls message: {second}"));
    let call = &assistant["tool_calls"][0];
    assert_eq!(call["id"], "call_r130_plain");
    assert_eq!(call["type"], "function");
    assert_eq!(call["function"]["name"], "Bash");
    assert_eq!(
        serde_json::from_str::<Value>(call["function"]["arguments"].as_str().unwrap()).unwrap(),
        arguments
    );
    let tool_message = messages
        .iter()
        .find(|message| message["role"] == "tool")
        .unwrap_or_else(|| panic!("no Chat tool message: {second}"));
    assert_eq!(tool_message["tool_call_id"], "call_r130_plain");
    assert!(
        tool_message["content"]
            .as_str()
            .unwrap_or_default()
            .contains("r130-plain-tool")
    );
    assert_eq!(result_envelope(&lines)["result"], "plain tool done");
}

// ---------------------------------------------------------------------------
// 5. Error paths
// ---------------------------------------------------------------------------

#[test]
fn anthropic_status_errors_are_not_retried_and_surface() {
    for (status, kind) in [
        (400, "invalid_request_error"),
        (401, "authentication_error"),
        (429, "rate_limit_error"),
        (500, "api_error"),
    ] {
        let work = support::tempdir();
        let config = support::tempdir();
        let marker = format!("r130 injected {status}");
        let (url, stop, rx, handle) = mock(vec![Reply::error(status, kind, &marker)]);
        let output = cli(Run {
            work: work.path(),
            config: config.path(),
            base_url: &url,
            protocol: Protocol::Anthropic,
            streaming: true,
            env: disable_fallback(),
            args: vec!["-p", "hello"],
        });
        drop(stop);
        let requests = take(rx);
        handle.join().unwrap();
        assert!(
            !output.status.success(),
            "HTTP {status} must not exit zero: {}",
            describe(&output)
        );
        assert_eq!(
            requests.len(),
            1,
            "retry budget is zero, so HTTP {status} must be one request: {}",
            describe(&output)
        );
        let lines = ndjson(&output);
        let result = result_envelope(&lines);
        assert_eq!(result["is_error"], true, "HTTP {status}: {result}");
        let rendered = result.to_string();
        assert!(
            rendered.contains(&status.to_string()) && rendered.contains(&marker),
            "HTTP {status} and the server's message must reach the user: {rendered}"
        );
        assert!(
            assistant_blocks(&lines).is_empty(),
            "a failed request must not emit an assistant message: {lines:?}"
        );
    }
}

#[test]
fn openai_status_error_surfaces_without_retry() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, handle) = mock(vec![Reply::error(
        401,
        "authentication_error",
        "r130 openai 401",
    )]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming: true,
        env: disable_fallback(),
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 1);
    let lines = ndjson(&output);
    let result = result_envelope(&lines);
    assert_eq!(result["is_error"], true);
    assert!(
        result.to_string().contains("401") && result.to_string().contains("r130 openai 401"),
        "the status and provider message must reach the user: {result}"
    );
}

#[test]
fn anthropic_midstream_close_is_an_error_not_a_truncated_success() {
    let work = support::tempdir();
    let config = support::tempdir();
    // A complete message_start and one text delta, then EOF before
    // `message_delta`/`message_stop`. Legacy treats this as a failed stream and
    // (by default) re-issues non-streaming; with the fallback disabled it is
    // terminal (`claude.ts:2480-2540`, `:2607-2612`).
    let mut partial = anthropic_text_turn("msg_r130_partial", &["partial garbage"], "end_turn", 3);
    let cut = partial
        .find("event: content_block_stop")
        .expect("the fixture has a block stop");
    partial.truncate(cut);
    let (url, stop, rx, handle) = mock(vec![Reply::sse(partial)]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: disable_fallback(),
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        1,
        "a terminal stream failure is not replayed"
    );
    let lines = ndjson(&output);
    let result = result_envelope(&lines);
    assert_eq!(result["is_error"], true);
    assert_ne!(result["subtype"], "success");
    assert!(
        assistant_blocks(&lines).is_empty(),
        "a stream that never completed must not become an assistant message: {lines:?}"
    );
    let errors = result_errors(&output);
    assert!(
        !errors.is_empty() && !errors.contains("partial garbage"),
        "the partial text must not be reported as the answer; errors were {errors:?}: {}",
        describe(&output)
    );
}

#[test]
fn malformed_sse_and_empty_streams_are_errors() {
    let cases: Vec<(&str, Reply, &str)> = vec![
        (
            "anthropic invalid JSON",
            Reply::sse("event: content_block_delta\ndata: {not json}\n\n"),
            "JSON",
        ),
        (
            "anthropic empty body",
            Reply::sse(": keep-alive\n\n"),
            "completion",
        ),
        (
            "openai chunk without choices",
            Reply::sse("data: {\"id\":\"c1\"}\n\n"),
            "choices",
        ),
        ("openai empty body", Reply::sse(""), "completion"),
    ];
    for (label, reply, needle) in cases {
        let work = support::tempdir();
        let config = support::tempdir();
        let protocol = if label.starts_with("openai") {
            Protocol::OpenAi
        } else {
            Protocol::Anthropic
        };
        let (url, stop, rx, handle) = mock(vec![reply]);
        let output = cli(Run {
            work: work.path(),
            config: config.path(),
            base_url: &url,
            protocol,
            streaming: true,
            env: disable_fallback(),
            args: vec!["-p", "hello"],
        });
        drop(stop);
        let requests = take(rx);
        handle.join().unwrap();
        assert!(
            !output.status.success(),
            "{label} must fail: {}",
            describe(&output)
        );
        assert_eq!(
            requests.len(),
            1,
            "{label}: a retry budget of zero means one request"
        );
        let lines = ndjson(&output);
        let result = result_envelope(&lines);
        assert_eq!(result["is_error"], true, "{label}: {result}");
        assert_ne!(result["subtype"], "success", "{label}");
        assert!(
            result_errors(&output)
                .to_lowercase()
                .contains(&needle.to_lowercase()),
            "{label}: the user-visible error must name the failure ({needle}): {}",
            describe(&output)
        );
        assert!(
            assistant_blocks(&lines).is_empty(),
            "{label}: no partial assistant message may be emitted"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Streaming → non-streaming fallback
// ---------------------------------------------------------------------------

#[test]
fn anthropic_stream_failure_falls_back_to_a_blocking_request() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, handle) = mock(vec![
        Reply::sse(""),
        Reply::json(ok_message("fallback answer").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        2,
        "legacy re-issues a failed stream once as a blocking request: {}",
        describe(&output)
    );
    assert_eq!(requests[0].body["stream"], json!(true));
    assert_eq!(
        requests[1].body.get("stream"),
        None,
        "the fallback must not itself stream"
    );
    let lines = ndjson(&output);
    assert_eq!(result_envelope(&lines)["result"], "fallback answer");
    assert_eq!(text_of(&assistant_blocks(&lines)), "fallback answer");
}

#[test]
fn a_midstream_close_falls_back_and_the_partial_text_is_not_the_answer() {
    let work = support::tempdir();
    let config = support::tempdir();
    // The stream dies after a text delta and before its block stop, so legacy
    // has already surfaced deltas to the renderer but never completed a
    // content block. The blocking re-issue must replace that with its complete
    // answer; the partial text must not become the result.
    let mut partial =
        anthropic_text_turn("msg_r130_partial_fb", &["partial garbage"], "end_turn", 3);
    let cut = partial
        .find("event: content_block_stop")
        .expect("the fixture has a block stop");
    partial.truncate(cut);
    let (url, stop, rx, handle) = mock(vec![
        Reply::sse(partial),
        Reply::json(ok_message("complete fallback answer").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].body.get("stream"), None);
    let lines = ndjson(&output);
    let result = result_envelope(&lines);
    assert_eq!(result["result"], "complete fallback answer");
    assert!(
        !result["result"]
            .as_str()
            .unwrap_or_default()
            .contains("partial garbage"),
        "the partial stream text must not survive into the answer: {result}"
    );
    assert_eq!(
        text_of(&assistant_blocks(&lines)),
        "complete fallback answer",
        "only the blocking answer may become an assistant message"
    );
}

#[test]
fn openai_stream_failure_falls_back_to_a_blocking_request() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, rx, handle) = mock(vec![
        Reply::sse(""),
        Reply::json(ok_chat("fallback chat").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming: true,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2, "stream + one blocking fallback");
    assert_eq!(requests[0].body["stream"], json!(true));
    assert_eq!(requests[1].body.get("stream"), None);
    assert_eq!(result_envelope(&ndjson(&output))["result"], "fallback chat");
}

#[test]
fn a_404_stream_endpoint_falls_back_to_a_blocking_request() {
    let work = support::tempdir();
    let config = support::tempdir();
    // Legacy's second documented trigger: a gateway with no streaming endpoint
    // answers 404 at stream creation and is re-issued non-streaming
    // (`src/services/api/claude.ts:2720-2790`).
    let (url, stop, rx, handle) = mock(vec![
        Reply::error(404, "not_found_error", "r130 no streaming endpoint"),
        Reply::json(ok_message("404 fallback answer").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2, "404 stream + one blocking retry");
    assert_eq!(requests[0].body["stream"], json!(true));
    assert_eq!(requests[1].body.get("stream"), None);
    assert_eq!(
        result_envelope(&ndjson(&output))["result"],
        "404 fallback answer"
    );
}

#[test]
fn status_errors_do_not_trigger_the_nonstreaming_fallback() {
    let work = support::tempdir();
    let config = support::tempdir();
    // Legacy falls back only for errors raised AFTER the stream was acquired
    // (`claude.ts:2600-2705`); a 400 at stream creation is rethrown by the
    // outer retry layer (`claude.ts:2720-2790`). So this must stay one request
    // even with the fallback enabled.
    let (url, stop, rx, handle) = mock(vec![Reply::error(
        400,
        "invalid_request_error",
        "r130 no fallback on 400",
    )]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: vec![],
        args: vec!["-p", "hello"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();
    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        1,
        "an HTTP status error must not be re-issued as a blocking turn: {}",
        describe(&output)
    );
}

// ---------------------------------------------------------------------------
// 7. Abort / cancellation
// ---------------------------------------------------------------------------

#[test]
fn request_timeout_aborts_a_hung_stream_without_success() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, request, handle) = hang_mock(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"content\":[],\"usage\":{\"input_tokens\":1}}}\n\n",
    );
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::Anthropic,
        streaming: true,
        env: vec![
            ("API_TIMEOUT_MS", "300"),
            ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
        ],
        args: vec!["-p", "hello"],
    });
    let body = request
        .recv_timeout(Duration::from_secs(30))
        .expect("request");
    assert_eq!(body["stream"], json!(true));
    drop(stop);
    handle.join().unwrap();
    assert!(!output.status.success(), "{}", describe(&output));
    let lines = ndjson(&output);
    let result = result_envelope(&lines);
    assert_eq!(result["is_error"], true);
    assert_ne!(result["subtype"], "success");
    assert!(
        assistant_blocks(&lines).is_empty(),
        "a timed-out stream must not become an assistant message"
    );
    let text = result_errors(&output).to_lowercase();
    assert!(
        text.contains("timed out") || text.contains("timeout") || text.contains("error"),
        "the user must see a transport failure, got {text:?}"
    );
}

/// The child never gets a response, so `API_TIMEOUT_MS` is the only way it can
/// stop. This also proves the parent-side wait does not outlive the fixture.
#[test]
fn a_hung_connection_does_not_leave_the_cli_running_forever() {
    let work = support::tempdir();
    let config = support::tempdir();
    let (url, stop, request, handle) = hang_mock("");
    let started = Instant::now();
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        protocol: Protocol::OpenAi,
        streaming: true,
        env: vec![
            ("API_TIMEOUT_MS", "300"),
            ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
        ],
        args: vec!["-p", "hello"],
    });
    let _ = request
        .recv_timeout(Duration::from_secs(30))
        .expect("request");
    drop(stop);
    handle.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the CLI must honour API_TIMEOUT_MS, elapsed {:?}",
        started.elapsed()
    );
    assert!(!output.status.success(), "{}", describe(&output));
}
