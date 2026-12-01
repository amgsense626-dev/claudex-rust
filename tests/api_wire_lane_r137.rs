//! Lane r137 apiverify: loopback wire evidence for the API/streaming/retry
//! behaviours the older protocol suites do not execute.
//!
//! ## What was already covered (not duplicated here)
//!
//! * `tests/api_protocol_verification.rs` — Anthropic request shape, auth
//!   headers, tools/system/cache control, `stream` flag, tool-result pairing,
//!   non-ASCII bytes, usage/stop-reason, one `Retry-After: 0` retry,
//!   `x-should-retry: false`, OpenAI non-streaming mapping.
//! * `tests/api_stream_lane_r80.rs` — SSE split at every byte offset, UTF-8
//!   splits, CRLF/LF, trailing partial frames, heartbeats, provider error
//!   frames, and the AWS event-stream decoder.
//! * `tests/e2e_r130_api_protocol.rs` — Anthropic/OpenAI streamed text and
//!   tool-call assembly, status errors with a zero retry budget, mid-stream
//!   close, non-streaming fallback, and request timeout.
//!
//! ## What this file adds, and why each row had no wire evidence
//!
//! | behaviour | legacy | why it was uncovered |
//! |---|---|---|
//! | `x-should-retry: true` re-issues a normally fatal status | `withRetry.ts:731-751` | only `status_delay_for` unit tests and the `false` directive had wire tests |
//! | `Retry-After` HTTP-date delays the retry | RFC 9110 §10.1.3; port doc at `api.rs::retry_after_delay` | unit-tested through `status_delay`, never observed on the live loop |
//! | `anthropic-ratelimit-unified-reset` on a 429 | `withRetry.ts:803-812` | unit-tested only |
//! | `Retry-After` outranks the reset header | `withRetry.ts:530-548` | unit-tested only |
//! | exponential backoff actually waits before attempt 2 | `withRetry.ts:530-548` | `delay()` arithmetic tested, the live wait not measured |
//! | exhausted budget reports the attempt count | `withRetry.ts:170-517` | no fixture counted an exhausted run |
//! | signed `thinking`/`signature_delta` + `redacted_thinking` replay | `claude.ts:2168-2181`, `:2284-2298` | in-module `RichStream` test built the follow-up body itself; no CLI fixture proved `main.rs` keeps the blocks |
//! | `message_start` cache-input usage survives `message_delta` zeros | `claude.ts:3070-3079` (`updateUsage`) | e2e r130 asserted input/output but never the cache counts |
//!
//! Every fixture binds `127.0.0.1:0`, gives the child every base-URL spelling
//! plus a dead loopback proxy with `NO_PROXY=127.0.0.1,localhost`, and uses a
//! literal fixture key, so no resolver fall-through can reach a real provider.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Loopback fixture
// ---------------------------------------------------------------------------

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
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

    fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }
}

#[derive(Debug, Clone)]
struct Captured {
    request_line: String,
    headers: Vec<(String, String)>,
    body: Value,
    /// When the mock accepted this request. Two stamps are the measured delay
    /// between the server's directive and the retry attempt.
    at: Instant,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Serve replies in order, repeating the last one for every extra request, and
/// stop when the returned guard is dropped. Repeating is deliberate: a client
/// that retries or falls back too often shows up as an extra captured request
/// instead of a connection error, so the captured count is the policy verdict.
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
                    let at = Instant::now();
                    let (head, body_json) = read_request(&mut socket);
                    captured.push(parse_captured(&head, &body_json, at));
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

/// Read one HTTP request off the socket. The blocking flip belongs here: on
/// Windows an accepted socket inherits the listener's non-blocking mode, so a
/// read straight after `accept` would return `WSAEWOULDBLOCK`.
fn read_request(socket: &mut std::net::TcpStream) -> (String, String) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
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

fn parse_captured(head: &str, body_json: &str, at: Instant) -> Captured {
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let body = serde_json::from_str(body_json).unwrap_or_else(|error| {
        panic!("the CLI sent a body that is not valid JSON ({error}): {body_json:.300}")
    });
    Captured {
        request_line,
        headers,
        body,
        at,
    }
}

fn write_reply(socket: &mut std::net::TcpStream, reply: &Reply) {
    let payload = &reply.body;
    write!(
        socket,
        "HTTP/1.1 {} Mocked\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.content_type,
        payload.len()
    )
    .unwrap();
    for (name, value) in &reply.headers {
        write!(socket, "{name}: {value}\r\n").unwrap();
    }
    write!(socket, "\r\n").unwrap();
    socket.write_all(payload).unwrap();
    socket.flush().unwrap();
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

fn ok_message(text: &str) -> Value {
    json!({
        "id": "msg_r137", "type": "message", "role": "assistant", "model": "r137-model",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

fn take(receiver: mpsc::Receiver<Vec<Captured>>) -> Vec<Captured> {
    receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("the mock never received a request from the CLI")
}

// ---------------------------------------------------------------------------
// CLI driver
// ---------------------------------------------------------------------------

struct Run<'a> {
    work: &'a Path,
    config: &'a Path,
    base_url: &'a str,
    streaming: bool,
    env: Vec<(&'a str, &'a str)>,
    args: Vec<&'a str>,
}

fn cli(run: Run<'_>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(run.work)
        .env("CLAUDEX_CONFIG_DIR", run.config)
        .env("CLAUDEX_API_KEY", "r137-apiverify-fixture-key")
        .env("ANTHROPIC_API_KEY", "r137-apiverify-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        // The startup bootstrap fetch would be a second, non-model request.
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env_remove("NODE_ENV")
        .env("CLAUDEX_BASE_URL", run.base_url)
        .env("ANTHROPIC_BASE_URL", run.base_url)
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1,localhost")
        // The legacy name outranks the native one; remove an inherited value so
        // a developer shell cannot silently change the retry budget.
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env("API_TIMEOUT_MS", "20000")
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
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

fn result_text(output: &Output) -> String {
    let lines = ndjson(output);
    result_envelope(&lines)["result"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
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

/// `Retry-After` in the IMF-fixdate form, `delta` seconds in the future.
fn http_date_in(delta: i64) -> String {
    (Utc::now() + ChronoDuration::seconds(delta))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn unix_in(delta: i64) -> String {
    (Utc::now().timestamp() + delta).to_string()
}

/// Body equality for the retried request: a retry must re-issue the same
/// transcript, never a shortened or rewritten one.
fn assert_same_request_body(left: &Captured, right: &Captured) {
    assert_eq!(
        left.request_line, right.request_line,
        "a retry changed the request target"
    );
    assert_eq!(
        left.body, right.body,
        "a retry changed the request body: {} vs {}",
        left.body, right.body
    );
}

// ---------------------------------------------------------------------------
// Retry policy on the wire
// ---------------------------------------------------------------------------

/// `withRetry.ts:731-751`: the server's `x-should-retry: true` retries even a
/// status the local classifier would call fatal. `retry-after: 0` keeps the
/// fixture fast; the request count is the assertion.
#[test]
fn x_should_retry_true_reissues_a_fatal_status_on_the_wire() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, stop, rx, handle) = mock(vec![
        Reply::error(400, "invalid_request_error", "r137 directive")
            .with_header("x-should-retry", "true")
            .with_header("retry-after", "0"),
        Reply::json(ok_message("r137 recovered").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: false,
        env: vec![("CLAUDEX_MAX_RETRIES", "2")],
        args: vec!["-p", "ping"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        2,
        "`x-should-retry: true` must turn a 400 into a retry: {}",
        describe(&output)
    );
    assert!(
        requests[0].request_line.starts_with("POST /v1/messages"),
        "request line was {:?}",
        requests[0].request_line
    );
    assert_eq!(
        requests[0].header("anthropic-version"),
        Some("2023-06-01"),
        "the retried request still carries the pinned protocol headers"
    );
    assert_same_request_body(&requests[0], &requests[1]);
    assert_eq!(
        ndjson(&output)
            .iter()
            .find(|line| line["type"] == "result")
            .unwrap()["result"],
        "r137 recovered"
    );
}

/// `Retry-After` in its HTTP-date form is a server directive. The port reads it
/// (`api.rs::retry_after_delay`, a documented deliberate divergence from
/// legacy's `parseInt`), and this fixture proves the live loop waits for it:
/// the measured gap is longer than the 500-625 ms exponential backoff a
/// parse failure would fall back to.
#[test]
fn an_http_date_retry_after_delays_the_live_retry() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, stop, rx, handle) = mock(vec![
        // Five seconds, not two: an HTTP-date has one-second granularity, so a
        // date computed as "now + 2 s" can round down to a wait barely above
        // 1 s and the 900 ms floor then flips on a second boundary. The
        // assertion still proves the directive outlasts the 500-625 ms
        // exponential backoff; the larger directive only removes the rounding
        // race (measured twice failing at 2 s, green at 5 s).
        Reply::error(503, "api_error", "r137 date").with_header("retry-after", http_date_in(5)),
        Reply::json(ok_message("r137 after date").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: false,
        env: vec![("CLAUDEX_MAX_RETRIES", "2")],
        args: vec!["-p", "ping"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2, "one retry after the 503");
    assert_same_request_body(&requests[0], &requests[1]);
    assert_eq!(result_text(&output), "r137 after date");
    let waited = requests[1].at.duration_since(requests[0].at);
    assert!(
        waited >= Duration::from_millis(900),
        "the HTTP-date directive must delay the retry past the exponential \
         backoff; waited {waited:?}"
    );
}

/// `withRetry.ts:814-822` defines the reset delay, but legacy consults it only
/// on the persistent `UNATTENDED_RETRY` path (`:437-449`), and this tree's
/// feature literal is OFF (`rust/retry.rs` measures the same gate). The live
/// `RetryPolicy::status_delay_for` instead applies it to every 429, capped at
/// `MAX_SERVER_DIRECTED_WAIT` (6 h) — the port's documented server-directed
/// wait policy (r104 protocol audit, `03-api-protocol.md` §5). This fixture
/// pins the shipped behaviour so a future parity change updates it
/// consciously.
#[test]
fn a_429_unified_reset_delays_the_live_retry() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, stop, rx, handle) = mock(vec![
        Reply::error(429, "rate_limit_error", "r137 reset")
            .with_header("anthropic-ratelimit-unified-reset", unix_in(5)),
        Reply::json(ok_message("r137 after reset").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: false,
        env: vec![("CLAUDEX_MAX_RETRIES", "2")],
        args: vec!["-p", "ping"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2, "one retry after the 429");
    assert_same_request_body(&requests[0], &requests[1]);
    assert_eq!(result_text(&output), "r137 after reset");
    let waited = requests[1].at.duration_since(requests[0].at);
    assert!(
        waited >= Duration::from_millis(900),
        "the unified reset must delay the retry; waited {waited:?}"
    );
}

/// `Retry-After` is checked before the 429 reset header. With a 1-second
/// directive and an 8-second reset, honouring the reset would make this test
/// fail its upper bound (and take 8 s to do it).
#[test]
fn retry_after_outranks_the_429_reset_header_on_the_wire() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, stop, rx, handle) = mock(vec![
        Reply::error(429, "rate_limit_error", "r137 precedence")
            .with_header("retry-after", "1")
            .with_header("anthropic-ratelimit-unified-reset", unix_in(8)),
        Reply::json(ok_message("r137 after precedence").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: false,
        env: vec![("CLAUDEX_MAX_RETRIES", "2")],
        args: vec!["-p", "ping"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2);
    assert_same_request_body(&requests[0], &requests[1]);
    assert_eq!(result_text(&output), "r137 after precedence");
    let waited = requests[1].at.duration_since(requests[0].at);
    assert!(
        waited >= Duration::from_millis(900) && waited < Duration::from_secs(6),
        "`Retry-After: 1` must win over an 8-second reset; waited {waited:?}"
    );
}

/// `withRetry.ts:530-548`: with no server directive the first retry waits the
/// 500 ms base backoff. The unit test pins the arithmetic; this measures the
/// live loop actually sleeping before attempt 2.
#[test]
fn the_exponential_backoff_waits_before_the_second_attempt() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, stop, rx, handle) = mock(vec![
        Reply::error(500, "api_error", "r137 backoff"),
        Reply::json(ok_message("r137 after backoff").to_string()),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: false,
        env: vec![("CLAUDEX_MAX_RETRIES", "1")],
        args: vec!["-p", "ping"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2);
    assert_same_request_body(&requests[0], &requests[1]);
    assert_eq!(result_text(&output), "r137 after backoff");
    let waited = requests[1].at.duration_since(requests[0].at);
    assert!(
        waited >= Duration::from_millis(450),
        "the first retry must honour the 500 ms base backoff; waited {waited:?}"
    );
}

/// An exhausted budget stops at exactly `max_retries + 1` attempts, re-issues
/// the identical body every time, and surfaces the last provider error.
///
/// Legacy wraps that last error in `CannotRetryError`, whose message is the
/// original error's (`withRetry.ts:144-154`, thrown at `:516`), so a 500 run
/// ends with the 500, not an attempt-count sentence. `retry-after: 0` keeps
/// the run immediate.
#[test]
fn an_exhausted_retry_budget_stops_after_the_configured_attempts() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, stop, rx, handle) = mock(vec![
        Reply::error(500, "api_error", "r137 exhausted").with_header("retry-after", "0"),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: false,
        env: vec![("CLAUDEX_MAX_RETRIES", "2")],
        args: vec!["-p", "ping"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(
        requests.len(),
        3,
        "budget 2 means attempts 0, 1 and 2: {}",
        describe(&output)
    );
    assert_same_request_body(&requests[0], &requests[1]);
    assert_same_request_body(&requests[0], &requests[2]);
    let text = result_errors(&output);
    assert!(
        text.contains("500") && text.contains("r137 exhausted"),
        "the last provider error must surface after the budget is spent: {text}"
    );
}

// ---------------------------------------------------------------------------
// Stream assembly on the wire
// ---------------------------------------------------------------------------

fn sse(event: &str, payload: Value) -> String {
    format!("event: {event}\ndata: {payload}\n\n")
}

/// A streamed turn that carries a signed thinking block, a redacted-thinking
/// block and a tool call. Legacy rebuilds the thinking block from
/// `thinking_delta` + `signature_delta` (`claude.ts:2284-2298`), copies the
/// redacted block verbatim (`:2177-2181`), and replays all of it on the next
/// request so the provider can verify its own reasoning.
fn thinking_and_tool_turn() -> String {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        json!({"type":"message_start","message":{
            "id":"msg_r137_thinking","type":"message","role":"assistant",
            "model":"r137-model","content":[],"stop_reason":null,
            "usage":{"input_tokens":15,"output_tokens":0}}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        json!({"type":"content_block_start","index":0,
            "content_block":{"type":"thinking","thinking":"","signature":""}}),
    ));
    body.push_str(&sse(
        "content_block_delta",
        json!({"type":"content_block_delta","index":0,
            "delta":{"type":"thinking_delta","thinking":"plan the read"}}),
    ));
    body.push_str(&sse(
        "content_block_delta",
        json!({"type":"content_block_delta","index":0,
            "delta":{"type":"signature_delta","signature":"sig-r137-thinking"}}),
    ));
    body.push_str(&sse(
        "content_block_stop",
        json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "content_block_start",
        json!({"type":"content_block_start","index":1,
            "content_block":{"type":"redacted_thinking","data":"opaque-r137"}}),
    ));
    body.push_str(&sse(
        "content_block_stop",
        json!({"type":"content_block_stop","index":1}),
    ));
    body.push_str(&sse(
        "content_block_start",
        json!({"type":"content_block_start","index":2,
            "content_block":{"type":"tool_use","id":"toolu_r137","name":"Read","input":{}}}),
    ));
    for fragment in ["{\"file_path\":", "\"r137.txt\"}"] {
        body.push_str(&sse(
            "content_block_delta",
            json!({"type":"content_block_delta","index":2,
                "delta":{"type":"input_json_delta","partial_json":fragment}}),
        ));
    }
    body.push_str(&sse(
        "content_block_stop",
        json!({"type":"content_block_stop","index":2}),
    ));
    body.push_str(&sse(
        "message_delta",
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
            "usage":{"output_tokens":6}}),
    ));
    body.push_str(&sse("message_stop", json!({"type":"message_stop"})));
    body
}

fn text_turn(id: &str, parts: &[&str], usage_start: Value, usage_delta: Value) -> String {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        json!({"type":"message_start","message":{
            "id":id,"type":"message","role":"assistant","model":"r137-model",
            "content":[],"stop_reason":null,"usage":usage_start}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        json!({"type":"content_block_start","index":0,
            "content_block":{"type":"text","text":""}}),
    ));
    for part in parts {
        body.push_str(&sse(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,
                "delta":{"type":"text_delta","text":part}}),
        ));
    }
    body.push_str(&sse(
        "content_block_stop",
        json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
            "usage":usage_delta}),
    ));
    body.push_str(&sse("message_stop", json!({"type":"message_stop"})));
    body
}

/// `claude.ts:2168-2181` + `:2284-2298` + `messages.ts` orphan filter: the
/// signed thinking block and the redacted block must survive into the second
/// request, in stream order, ahead of the tool_use they belong to.
#[test]
fn signed_thinking_and_redacted_blocks_replay_on_the_follow_up_request() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("r137.txt"), "r137 file bytes").unwrap();
    let (url, stop, rx, handle) = mock(vec![
        Reply::sse(thinking_and_tool_turn()),
        Reply::sse(text_turn(
            "msg_r137_after",
            &["read complete"],
            json!({"input_tokens":20,"output_tokens":0}),
            json!({"output_tokens":3}),
        )),
    ]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: true,
        env: vec![],
        args: vec![
            "-p",
            "read r137.txt",
            "--tools",
            "Read",
            "--allowed-tools",
            "Read",
        ],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 2, "the tool loop is two requests");
    assert_eq!(requests[1].body["stream"], json!(true));

    // The assembled model-visible turn: thinking, redacted thinking, tool_use.
    let lines = ndjson(&output);
    let blocks = assistant_blocks(&lines);
    let thinking = blocks
        .iter()
        .find(|block| block["type"] == "thinking")
        .unwrap_or_else(|| panic!("no thinking block reached stdout: {blocks:?}"));
    assert_eq!(thinking["thinking"], "plan the read");
    assert_eq!(
        thinking["signature"], "sig-r137-thinking",
        "the signature_delta must be attached, not dropped"
    );
    let redacted = blocks
        .iter()
        .find(|block| block["type"] == "redacted_thinking")
        .unwrap_or_else(|| panic!("no redacted_thinking block reached stdout: {blocks:?}"));
    assert_eq!(redacted["data"], "opaque-r137");
    let tool = blocks
        .iter()
        .find(|block| block["type"] == "tool_use")
        .unwrap_or_else(|| panic!("no tool_use block reached stdout: {blocks:?}"));
    assert_eq!(tool["id"], "toolu_r137");
    assert_eq!(tool["input"], json!({"file_path": "r137.txt"}));

    // The follow-up request's assistant message carries them back verbatim.
    let messages = requests[1].body["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("no messages in the follow-up: {}", requests[1].body));
    let assistant = messages
        .iter()
        .find(|message| {
            message["role"] == "assistant"
                && message["content"]
                    .as_array()
                    .is_some_and(|content| content.iter().any(|block| block["type"] == "tool_use"))
        })
        .unwrap_or_else(|| panic!("no assistant tool_use turn in the follow-up: {messages:?}"));
    let content = assistant["content"].as_array().unwrap();
    assert_eq!(
        content[0],
        json!({"type": "thinking", "thinking": "plan the read", "signature": "sig-r137-thinking"}),
        "signed thinking must lead the assistant turn"
    );
    assert_eq!(
        content[1],
        json!({"type": "redacted_thinking", "data": "opaque-r137"}),
        "redacted thinking must keep its position and bytes"
    );
    assert_eq!(content[2]["type"], "tool_use");
    assert_eq!(content[2]["id"], "toolu_r137");
    assert!(
        content.len() >= 3,
        "thinking and tool_use must not be folded: {content:?}"
    );
    let tool_result = messages
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .find(|block| block["type"] == "tool_result")
        .unwrap_or_else(|| panic!("no tool_result in the follow-up: {messages:?}"));
    assert_eq!(tool_result["tool_use_id"], "toolu_r137");
    let rendered = tool_result["content"].to_string();
    assert!(
        rendered.contains("r137 file bytes"),
        "the tool must have read the file: {tool_result}"
    );
}

/// `claude.ts:3070-3079` (`updateUsage`): `message_start` carries the input and
/// cache counts, `message_delta` carries `output_tokens` and often repeats the
/// input fields as zero. The `> 0` guard is what keeps a streamed request from
/// billing zero input and zero cache reads.
#[test]
fn cache_input_usage_survives_the_message_delta_merge() {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, stop, rx, handle) = mock(vec![Reply::sse(text_turn(
        "msg_r137_usage",
        &["usage ", "answer"],
        json!({
            "input_tokens": 11,
            "cache_creation_input_tokens": 5,
            "cache_read_input_tokens": 3,
            "output_tokens": 0
        }),
        json!({
            "input_tokens": 0,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens": 2
        }),
    ))]);
    let output = cli(Run {
        work: work.path(),
        config: config.path(),
        base_url: &url,
        streaming: true,
        env: vec![],
        args: vec!["-p", "usage"],
    });
    drop(stop);
    let requests = take(rx);
    handle.join().unwrap();

    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["stream"], json!(true));
    let lines = ndjson(&output);
    assert_eq!(
        result_envelope(&lines)["result"],
        "usage answer",
        "the text deltas must still assemble: {}",
        describe(&output)
    );
    let usage = &result_envelope(&lines)["usage"];
    assert_eq!(usage["input_tokens"], 11, "usage was {usage}");
    assert_eq!(
        usage["cache_creation_input_tokens"], 5,
        "the start-block cache count must not be erased by the delta: {usage}"
    );
    assert_eq!(
        usage["cache_read_input_tokens"], 3,
        "the start-block cache read must not be erased by the delta: {usage}"
    );
    assert_eq!(usage["output_tokens"], 2, "usage was {usage}");
}
