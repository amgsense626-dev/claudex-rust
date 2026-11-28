//! Round 130 lane apiverify: the live model-API protocol path, driven through
//! the real `claudex` binary against loopback mock servers.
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
    let body = serde_json::from_str(body_json).unwrap_or_else(|error| {
        panic!("the CLI sent a body that is not JSON ({error}): {body_json:.400}")
    });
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(run.work)
        .env("CLAUDEX_CONFIG_DIR", run.config)
        .env("CLAUDEX_API_KEY", "r130-apiverify-fixture-key")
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
        .env("CLAUDEX_BASE_URL", run.base_url)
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
        // This harness process may itself export the legacy fallback switch
        // (the lane environment does). Remove it so a test that wants the
        // default-on fallback really gets it; `disable_fallback()` sets it
        // explicitly for the tests that want the strict path.
        .env_remove("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env("API_TIMEOUT_MS", "10000")
        .args([
            "--api-format",
            run.protocol.format(),
            "--model",
            run.protocol.model(),
            "--no-session-persistence",
        ]);
    if run.streaming {
        command.args(["--output-format", "stream-json", "--verbose"]);
    } else {
        command.args(["--output-format", "json"]);
    }
    for (name, value) in &run.env {
        command.env(name, value);
    }
    command
        .args(run.args)
        .output()
        .expect("the claudex binary runs")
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
fn anthropic_nonstreaming_parses_text_usage_and_omits_stream() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    assert_eq!(
        requests[0].body.get("stream"),
        None,
        "a JSON-mode request must not claim to be streaming"
    );
    let lines = ndjson(&output);
    let result = result_envelope(&lines);
    assert_eq!(result["result"], "plain answer");
    assert_eq!(result["stop_reason"], "end_turn");
    assert_eq!(result["usage"]["input_tokens"], 7);
    assert_eq!(result["usage"]["output_tokens"], 9);
}

#[test]
fn openai_nonstreaming_parses_text_usage_and_omits_stream() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    assert_eq!(requests[0].body.get("stream"), None);
    let lines = ndjson(&output);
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
        let work = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
        let work = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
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
