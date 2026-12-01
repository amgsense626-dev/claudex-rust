//! r142 streamtool — the streaming tool executor over the real binary.
//!
//! Legacy's `StreamingToolExecutor` (`src/services/tools/StreamingToolExecutor.ts`)
//! starts a `tool_use` block as it streams, runs concurrency-safe calls beside
//! each other, keeps exclusive calls alone, yields progress immediately, and
//! emits completed results in arrival order (breaking only at an in-flight
//! exclusive call). This fixture drives the shipped `claudex` binary against a
//! loopback Messages endpoint and asserts the observable half of that contract:
//!
//! * both calls really execute (the Read sees the file, the Bash write lands on
//!   disk — nothing is mocked);
//! * the `tool_result` blocks in request 2 keep the model's call order;
//! * the SDK stream shows the read result, then the Bash `tool_progress`
//!   frame, then the Bash result — legacy's yield order for a safe call
//!   followed by an exclusive one;
//! * interrupting the run while the exclusive call is still executing leaves no
//!   fabricated result behind (no second provider request, no file written, no
//!   `tool_result` frame on stdout);
//! * a concurrency-safe call really starts at `content_block_stop`: the mock
//!   Messages response stays open until the call's own WebFetch probe reaches
//!   a second loopback server, which is the ordered evidence that the safe
//!   group ran while the turn was still streaming (the exclusive Bash in the
//!   same batch still waits for the turn).
//!
//! The `discard()` half of the legacy executor has no binary-reachable producer
//! in this port: legacy calls it from `query.ts:723-736` when a streaming
//! attempt falls back, while the Rust transport resolves that fallback before a
//! turn (and therefore any tool call) exists. Its real-execution coverage lives
//! in `rust/streaming_tool_executor.rs`'s test module, which drives actual
//! `LocalTools` calls through a discard.
//!
//! Loopback only, fake credentials only: both `CLAUDEX_BASE_URL` and
//! `ANTHROPIC_BASE_URL` point at the mock, the same shape as
//! `tests/e2e_r123_tool_roundtrip.rs` (whose HTTP helpers this file copies —
//! `Cargo.toml` has no `[lib]`, so integration targets cannot share code).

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

struct Reply {
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn sse(body: impl Into<String>) -> Self {
        Self {
            content_type: "text/event-stream",
            body: body.into(),
        }
    }

    /// A blocking Messages response, used by the non-streaming fallback.
    fn json(body: impl Into<String>) -> Self {
        Self {
            content_type: "application/json",
            body: body.into(),
        }
    }
}

/// One SSE frame. The stream-json output format asks the transport to stream,
/// so every reply here must be an event stream: a plain JSON body is treated as
/// a failed stream and re-issued non-streaming, which would make the tool batch
/// run twice and the frames disappear.
fn sse(event: &str, payload: &Value) -> String {
    format!(
        "event: {event}
data: {payload}

"
    )
}

fn streamed_message_start(id: &str) -> String {
    sse(
        "message_start",
        &json!({"type":"message_start","message":{
            "id": id, "type": "message", "role": "assistant", "model": "r142-model",
            "content": [], "stop_reason": null,
            "usage": {"input_tokens": 7, "output_tokens": 0}}}),
    )
}

fn streamed_tool_use(index: usize, id: &str, name: &str, input: &Value) -> String {
    let mut body = sse(
        "content_block_start",
        &json!({"type":"content_block_start","index": index,
            "content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
    );
    body.push_str(&sse(
        "content_block_delta",
        &json!({"type":"content_block_delta","index": index,
            "delta":{"type":"input_json_delta","partial_json": input.to_string()}}),
    ));
    body.push_str(&sse(
        "content_block_stop",
        &json!({"type":"content_block_stop","index": index}),
    ));
    body
}

fn streamed_tool_turn(id: &str, calls: &[(&str, &str, Value)]) -> String {
    let mut body = streamed_message_start(id);
    for (index, (call_id, name, input)) in calls.iter().enumerate() {
        body.push_str(&streamed_tool_use(index, call_id, name, input));
    }
    body.push_str(&sse(
        "message_delta",
        &json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
            "usage":{"output_tokens":7}}),
    ));
    body.push_str(&sse("message_stop", &json!({"type":"message_stop"})));
    body
}

/// A tool turn whose connection closes before `message_stop`. The transport has
/// already yielded the `tool_use` block at `content_block_stop`, so this is
/// exactly legacy's fallback trigger: content was streamed, then the iteration
/// failed.
fn truncated_tool_turn(id: &str, calls: &[(&str, &str, Value)]) -> String {
    let mut body = streamed_message_start(id);
    for (index, (call_id, name, input)) in calls.iter().enumerate() {
        body.push_str(&streamed_tool_use(index, call_id, name, input));
    }
    body.push_str(&sse(
        "message_delta",
        &json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
            "usage":{"output_tokens":7}}),
    ));
    body
}

/// The non-streaming answer the transport re-issues after the stream fails.
fn blocking_tool_turn(id: &str, call_id: &str, name: &str, input: &Value) -> Value {
    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": "r143-model",
        "content": [{"type":"tool_use","id":call_id,"name":name,"input":input}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 11, "output_tokens": 6}
    })
}

fn streamed_text_turn(id: &str, text: &str) -> String {
    let mut body = streamed_message_start(id);
    body.push_str(&sse(
        "content_block_start",
        &json!({"type":"content_block_start","index":0,
            "content_block":{"type":"text","text":""}}),
    ));
    body.push_str(&sse(
        "content_block_delta",
        &json!({"type":"content_block_delta","index":0,
            "delta":{"type":"text_delta","text":text}}),
    ));
    body.push_str(&sse(
        "content_block_stop",
        &json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
            "usage":{"output_tokens":4}}),
    ));
    body.push_str(&sse("message_stop", &json!({"type":"message_stop"})));
    body
}

#[derive(Debug, Clone)]
struct Captured {
    body: Value,
}

/// Serve `replies` in order, capturing every request. Ephemeral bind: a fixed
/// port would let one fixture read another's request.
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
            let mut socket = accept(&listener, Duration::from_secs(60))
                .expect("the CLI never reached the mock endpoint");
            let body_text = read_request(&mut socket);
            captured.push(Captured {
                body: serde_json::from_str(&body_text).unwrap_or_else(|error| {
                    panic!("the CLI sent a body that is not JSON ({error}): {body_text:.300}")
                }),
            });
            write_reply(&mut socket, &reply);
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

fn accept(listener: &TcpListener, timeout: Duration) -> Option<std::net::TcpStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((connection, _)) => return Some(connection),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
}

/// Read one HTTP request body, honouring `Content-Length`.
///
/// The blocking flip belongs here: on Windows an accepted socket inherits the
/// listener's non-blocking mode, so a read straight after `accept` returns
/// os error 10035 instead of blocking.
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

fn write_reply(socket: &mut std::net::TcpStream, reply: &Reply) {
    let payload = reply.body.as_bytes();
    write!(
        socket,
        "HTTP/1.1 200 Mocked
Content-Type: {}
Content-Length: {}
Connection: close

",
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

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("streamtool-r142")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

fn base_command(work: &Path, config: &Path, base_url: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(work)
        .env("CLAUDEX_CONFIG_DIR", config)
        .env("CLAUDEX_API_KEY", "r142-streamtool-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env("CLAUDEX_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ]);
    command
}

fn cli(work: &Path, config: &Path, base_url: &str, args: &[&str]) -> std::process::Output {
    base_command(work, config, base_url)
        .args(args)
        .output()
        .expect("the claudex binary runs")
}

/// Every JSON line the stream-json writer emitted, parsed.
fn ndjson(text: &str) -> Vec<Value> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line.trim())
                .unwrap_or_else(|error| panic!("stdout line was not JSON ({error}): {line:.400}"))
        })
        .collect()
}

/// The `tool_result` block for `id` in a request body, with its role.
fn tool_result<'a>(body: &'a Value, id: &str) -> Option<(&'a str, &'a Value)> {
    body["messages"]
        .as_array()?
        .iter()
        .flat_map(|message| {
            let role = message["role"].as_str().unwrap_or_default();
            message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |block| (role, block))
        })
        .find(|(_, block)| block["type"] == "tool_result" && block["tool_use_id"] == id)
}

/// Does one stream-json line carry the `tool_result` for `id`?
///
/// Stream frames and request bodies put the blocks in different places
/// (`message.content` vs `messages[].content`), and the line-level assertion
/// must not confuse the two.
fn stream_has_tool_result(line: &Value, id: &str) -> bool {
    line["type"] == "user"
        && line["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
}

/// The position in `messages[].content[]` of the `tool_result` for `id`, in
/// wire order.
fn result_position(body: &Value, id: &str) -> Option<usize> {
    let mut position = 0;
    for message in body["messages"].as_array()? {
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_result" {
                if block["tool_use_id"] == id {
                    return Some(position);
                }
                position += 1;
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// The ordering fixture
// ---------------------------------------------------------------------------

#[test]
fn a_safe_read_and_an_exclusive_write_run_in_call_order_with_progress_between() {
    let work = scratch("order/work");
    let config = scratch("order/config");
    // Read-only arm: the tool the executor may start beside later calls.
    let read_marker = "r142-read-marker-7f3";
    std::fs::write(work.join("note.txt"), format!("{read_marker}\n")).unwrap();
    // Exclusive arm: a Bash write, which also owns the `tool_progress` frame
    // (the SDK gate is Bash/PowerShell — legacy's Read emits no progress).
    let write_marker = "r142-write-marker-b21";
    let (url, rx, handle) = mock(vec![
        Reply::sse(streamed_tool_turn(
            "msg_r142_order",
            &[
                ("toolu_r142_read", "Read", json!({"file_path": "note.txt"})),
                (
                    "toolu_r142_write",
                    "Bash",
                    json!({
                        "command": format!("printf '%s' '{write_marker}' > written.txt"),
                        "description": "r142 streamtool write"
                    }),
                ),
            ],
        )),
        Reply::sse(streamed_text_turn("msg_r142_order_done", "batch finished")),
    ]);

    let output = cli(
        &work,
        &config,
        &url,
        &[
            "-p",
            "read then write",
            "--tools",
            "Read,Bash",
            "--allowed-tools",
            "Read,Bash",
        ],
    );
    let requests = take(rx);
    handle.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "the streaming tool batch failed: stdout={stdout:.1200} stderr={stderr:.800}"
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    // --- both calls really ran -------------------------------------------
    let (write_role, write_result) = tool_result(&requests[1].body, "toolu_r142_write")
        .unwrap_or_else(|| {
            panic!(
                "the Bash call produced no tool_result: {}",
                requests[1].body
            )
        });
    assert_eq!(write_role, "user");
    let written = std::fs::read_to_string(work.join("written.txt")).unwrap_or_else(|error| {
        panic!("the Bash write did not land ({error}); result={write_result}")
    });
    assert_eq!(
        written, write_marker,
        "the exclusive call must have executed for real; result={write_result}"
    );
    let (read_role, read_result) = tool_result(&requests[1].body, "toolu_r142_read")
        .unwrap_or_else(|| panic!("the Read produced no tool_result: {}", requests[1].body));
    assert_eq!(read_role, "user", "a tool_result travels in a user message");
    assert!(
        read_result["content"]
            .as_str()
            .unwrap_or_default()
            .contains(read_marker),
        "the Read result must carry the file bytes: {read_result}"
    );
    assert_ne!(read_result["is_error"], json!(true));

    assert_ne!(
        write_result["is_error"],
        json!(true),
        "the write succeeded: {write_result}"
    );

    // --- model-facing order is the call order ----------------------------
    let read_at = result_position(&requests[1].body, "toolu_r142_read").unwrap();
    let write_at = result_position(&requests[1].body, "toolu_r142_write").unwrap();
    assert!(
        read_at < write_at,
        "the safe Read was received first and completed before the exclusive \
         Bash could start, so its result must come first ({read_at} < {write_at})"
    );

    // --- the stream frames ------------------------------------------------
    let lines = ndjson(&stdout);
    let assistant_blocks: Vec<&Value> = lines
        .iter()
        .filter(|line| line["type"] == "assistant")
        .flat_map(|line| {
            line["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        })
        .collect();
    let tool_use_ids: Vec<&str> = assistant_blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .filter_map(|block| block["id"].as_str())
        .collect();
    assert_eq!(
        tool_use_ids,
        ["toolu_r142_read", "toolu_r142_write"],
        "the assistant frame keeps the model's block order"
    );

    let line_index = |predicate: &dyn Fn(&Value) -> bool| -> Option<usize> {
        lines.iter().position(|line| predicate(line))
    };
    let read_result_line = line_index(&|line| stream_has_tool_result(line, "toolu_r142_read"))
        .unwrap_or_else(|| panic!("no user frame for the Read result: {stdout:.2000}"));
    let progress_line = line_index(&|line| {
        line["type"] == "tool_progress" && line["tool_use_id"] == "toolu_r142_write"
    })
    .unwrap_or_else(|| {
        panic!("the exclusive Bash call emitted no tool_progress frame: {stdout:.2000}")
    });
    let write_result_line = line_index(&|line| stream_has_tool_result(line, "toolu_r142_write"))
        .unwrap_or_else(|| panic!("no user frame for the Bash result: {stdout:.2000}"));
    assert!(
        read_result_line < progress_line,
        "the Read result is yielded while the exclusive Bash is still queued; \
         its progress frame can only follow ({read_result_line} < {progress_line})"
    );
    assert!(
        progress_line < write_result_line,
        "progress is nonterminal and must precede its own result \
         ({progress_line} < {write_result_line})"
    );
    // Legacy emits progress only for the tools that produce it; a Read has no
    // `tool_progress` frame of its own.
    assert!(
        !lines.iter().any(|line| {
            line["type"] == "tool_progress" && line["tool_use_id"] == "toolu_r142_read"
        }),
        "Read must not gain an invented tool_progress frame: {stdout:.2000}"
    );
    assert_eq!(
        lines.iter().filter(|line| line["type"] == "result").count(),
        1,
        "the run ends with exactly one terminal envelope"
    );
}

// ---------------------------------------------------------------------------
// The streaming-fallback discard fixture
// ---------------------------------------------------------------------------

#[test]
fn a_streaming_fallback_discards_the_failed_attempts_queued_tool() {
    let work = scratch("fallback/work");
    let config = scratch("fallback/config");
    let failed_marker = "r143-failed-attempt";
    let fallback_marker = "r143-fallback-call";
    let (url, rx, handle) = mock(vec![
        // 1. The streaming attempt yields a complete `tool_use` block, then the
        //    connection dies before `message_stop`.
        Reply::sse(truncated_tool_turn(
            "msg_r143_failed",
            &[(
                "toolu_r143_fail",
                "Bash",
                json!({
                    "command": format!("printf '%s' '{failed_marker}' > failed.txt"),
                    "description": "r143 discarded attempt"
                }),
            )],
        )),
        // 2. The non-streaming fallback, carrying the call that must actually
        //    run. Its id differs from the failed attempt's.
        Reply::json(
            blocking_tool_turn(
                "msg_r143_fallback",
                "toolu_r143_ok",
                "Bash",
                &json!({
                    "command": format!("printf '%s' '{fallback_marker}' > ok.txt"),
                    "description": "r143 fallback call"
                }),
            )
            .to_string(),
        ),
        // 3. The turn after the fallback call's result.
        Reply::sse(streamed_text_turn(
            "msg_r143_done",
            "fallback batch finished",
        )),
    ]);

    let output = cli(
        &work,
        &config,
        &url,
        &[
            "-p",
            "streaming fallback",
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ],
    );
    let requests = take(rx);
    handle.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "the fallback run failed: stdout={stdout:.1600} stderr={stderr:.1000}"
    );
    assert_eq!(
        requests.len(),
        3,
        "stream, non-streaming fallback, then the post-tool turn"
    );
    assert_ne!(
        requests[1].body.get("stream"),
        Some(&json!(true)),
        "request 2 must be the non-streaming fallback: {}",
        requests[1].body
    );

    // --- the failed attempt's call never executed ------------------------
    assert!(
        !work.join("failed.txt").exists(),
        "the discarded streaming call must not have run: {stderr:.800}"
    );
    let written = std::fs::read_to_string(work.join("ok.txt")).unwrap_or_else(|error| {
        panic!(
            "the fallback turn's call did not run ({error}); request 3={}",
            requests[2].body
        )
    });
    assert_eq!(written, fallback_marker);

    // --- and no result for it reached the provider or the stream ---------
    assert!(
        tool_result(&requests[2].body, "toolu_r143_fail").is_none(),
        "no tool_result may be sent for the discarded call: {}",
        requests[2].body
    );
    let (role, result) = tool_result(&requests[2].body, "toolu_r143_ok")
        .unwrap_or_else(|| panic!("the fallback call produced no result: {}", requests[2].body));
    assert_eq!(role, "user");
    assert_ne!(result["is_error"], json!(true), "{result}");

    let lines = ndjson(&stdout);
    assert!(
        !lines
            .iter()
            .any(|line| stream_has_tool_result(line, "toolu_r143_fail")),
        "no tool_result for the discarded call may reach stdout: {stdout:.2000}"
    );
    assert!(
        !lines.iter().any(|line| {
            line["type"] == "assistant"
                && line["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|block| block["type"] == "tool_use" && block["id"] == "toolu_r143_fail")
        }),
        "the failed attempt's assistant message was tombstoned; it must not be emitted: {stdout:.2000}"
    );
    assert!(
        lines
            .iter()
            .any(|line| stream_has_tool_result(line, "toolu_r143_ok")),
        "the fallback call's result must be emitted: {stdout:.2000}"
    );
    assert_eq!(
        lines.iter().filter(|line| line["type"] == "result").count(),
        1,
        "the run ends with exactly one terminal envelope"
    );
}

// ---------------------------------------------------------------------------
// The mid-stream start fixture
// ---------------------------------------------------------------------------

/// Write an SSE response whose connection stays open. No `Content-Length`:
/// the body is delimited by the close that `finish_sse` performs, which is
/// exactly what lets the test hold the turn open between two writes.
fn begin_sse(socket: &mut std::net::TcpStream) {
    write!(
        socket,
        "HTTP/1.1 200 Mocked
Content-Type: text/event-stream
Connection: close

"
    )
    .unwrap();
    socket.flush().unwrap();
}

fn write_chunk(socket: &mut std::net::TcpStream, body: &str) {
    socket.write_all(body.as_bytes()).unwrap();
    socket.flush().unwrap();
}

fn finish_sse(socket: &mut std::net::TcpStream) {
    let _ = socket.shutdown(std::net::Shutdown::Write);
}

/// A plaintext page server for the WebFetch probe.
///
/// It signals `arrived` after the GET's headers have been read, i.e. at the
/// moment the tool really issued its request. The fixture uses that signal as
/// the clock: it can only arrive while the Messages response is still open if
/// the safe call started mid-stream.
fn page_server(marker: &'static str) -> (String, mpsc::Receiver<()>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("page server binds");
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut socket = accept(&listener, Duration::from_secs(60))
            .expect("the WebFetch probe never reached the page server");
        let _ = read_request(&mut socket);
        write!(
            socket,
            "HTTP/1.1 200 OK
Content-Type: text/markdown
Content-Length: {}
Connection: close

{}",
            marker.len(),
            marker
        )
        .unwrap();
        socket.flush().unwrap();
        let _ = socket.shutdown(std::net::Shutdown::Both);
        let _ = sender.send(());
    });
    (url, receiver, handle)
}

#[test]
fn a_safe_call_starts_while_the_provider_stream_is_still_open() {
    let work = scratch("midstream/work");
    let config = scratch("midstream/config");
    // WebFetch has a domain preflight that would otherwise call out; skip it,
    // exactly like `tests/e2e_r124_webfetch.rs`.
    std::fs::write(
        config.join("settings.json"),
        r#"{"skipWebFetchPreflight": true}"#,
    )
    .unwrap();
    let read_marker = "r144-midstream-read-bytes";
    std::fs::write(work.join("note.txt"), format!("{read_marker}\n")).unwrap();
    let page_marker = "r144-midstream-page-body";
    let write_marker = "r144-midstream-bash-write";
    let (page_url, page_rx, page_handle) = page_server(page_marker);

    let api_listener = TcpListener::bind("127.0.0.1:0").expect("api mock binds");
    api_listener.set_nonblocking(true).unwrap();
    let api_url = format!("http://{}", api_listener.local_addr().unwrap());
    let (server_tx, server_rx) = mpsc::channel::<(Vec<Captured>, bool)>();

    let mut head = streamed_message_start("msg_r144_midstream");
    head.push_str(&streamed_tool_use(
        0,
        "toolu_r144_read",
        "Read",
        &json!({"file_path": "note.txt"}),
    ));
    head.push_str(&streamed_tool_use(
        1,
        "toolu_r144_fetch",
        "WebFetch",
        &json!({"url": format!("{page_url}/page"), "prompt": "what does it say?"}),
    ));
    head.push_str(&streamed_tool_use(
        2,
        "toolu_r144_slow",
        "Bash",
        &json!({
            "command": format!("ping -n 3 127.0.0.1 >/dev/null && printf '%s' '{write_marker}' > written.txt"),
            "description": "r144 slow exclusive call"
        }),
    ));
    let tail = format!(
        "{}{}",
        sse(
            "message_delta",
            &json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
                "usage":{"output_tokens":9}}),
        ),
        sse("message_stop", &json!({"type":"message_stop"})),
    );

    let server = thread::spawn(move || {
        let mut captured = Vec::new();
        let mut socket = accept(&api_listener, Duration::from_secs(60))
            .expect("the CLI never reached the messages endpoint");
        let body = read_request(&mut socket);
        captured.push(Captured {
            body: serde_json::from_str(&body).expect("request 1 is JSON"),
        });
        begin_sse(&mut socket);
        write_chunk(&mut socket, &head);
        // The turn stays open until the WebFetch probe arrives (or the probe
        // window closes). A post-turn WebFetch cannot reach the page server
        // during this wait, because the post-turn driver only runs after the
        // rest of this response is written.
        let probe_before_stop = page_rx.recv_timeout(Duration::from_secs(15)).is_ok();
        write_chunk(&mut socket, &tail);
        finish_sse(&mut socket);
        let _ = socket.shutdown(std::net::Shutdown::Both);

        let mut socket = accept(&api_listener, Duration::from_secs(60))
            .expect("the CLI never sent the post-tool request");
        let body = read_request(&mut socket);
        captured.push(Captured {
            body: serde_json::from_str(&body).expect("request 2 is JSON"),
        });
        write_reply(
            &mut socket,
            &Reply::sse(streamed_text_turn(
                "msg_r144_midstream_done",
                "mid-stream batch finished",
            )),
        );
        let _ = server_tx.send((captured, probe_before_stop));
    });

    let output = base_command(&work, &config, &api_url)
        .env("CLAUDEX_WEB_FETCH_UPGRADE_HTTP_TO_HTTPS", "0")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .args([
            "-p",
            "read, fetch and run slowly",
            "--tools",
            "Read,WebFetch,Bash",
            "--allowed-tools",
            "Read,WebFetch,Bash",
        ])
        .output()
        .expect("the claudex binary runs");
    let (requests, probe_before_stop) = server_rx
        .recv_timeout(Duration::from_secs(120))
        .expect("the mock never finished");
    let _ = server.join();
    let _ = page_handle.join();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "the mid-stream batch failed: stdout={stdout:.1600} stderr={stderr:.1000}"
    );
    assert_eq!(requests.len(), 2, "one tool round trip is two requests");

    // --- the WebFetch probe proves a safe call ran mid-stream -------------
    assert!(
        probe_before_stop,
        "the safe WebFetch never reached its loopback page while the Messages \
         response was open: the safe group started only after the turn"
    );

    // --- all three calls really ran --------------------------------------
    let (_, read_result) = tool_result(&requests[1].body, "toolu_r144_read")
        .unwrap_or_else(|| panic!("the Read produced no tool_result: {}", requests[1].body));
    assert!(
        read_result["content"]
            .as_str()
            .unwrap_or_default()
            .contains(read_marker),
        "the Read result must carry the file bytes: {read_result}"
    );
    let (_, fetch_result) = tool_result(&requests[1].body, "toolu_r144_fetch")
        .unwrap_or_else(|| panic!("the WebFetch produced no tool_result: {}", requests[1].body));
    assert!(
        fetch_result["content"]
            .as_str()
            .unwrap_or_default()
            .contains(page_marker),
        "the WebFetch result must carry the page body: {fetch_result}"
    );
    let written = std::fs::read_to_string(work.join("written.txt")).unwrap_or_else(|error| {
        panic!(
            "the slow Bash did not write its file ({error}); request 2={}",
            requests[1].body
        )
    });
    assert_eq!(written, write_marker);

    // --- arrival order is preserved --------------------------------------
    let read_at = result_position(&requests[1].body, "toolu_r144_read").unwrap();
    let fetch_at = result_position(&requests[1].body, "toolu_r144_fetch").unwrap();
    let slow_at = result_position(&requests[1].body, "toolu_r144_slow").unwrap();
    assert!(
        read_at < fetch_at && fetch_at < slow_at,
        "results keep the model's call order ({read_at}, {fetch_at}, {slow_at})"
    );

    // --- the stream: the safe results precede the exclusive call ----------
    let lines = ndjson(&stdout);
    let line_index = |predicate: &dyn Fn(&Value) -> bool| -> Option<usize> {
        lines.iter().position(|line| predicate(line))
    };
    let read_line = line_index(&|line| stream_has_tool_result(line, "toolu_r144_read"))
        .unwrap_or_else(|| panic!("no user frame for the Read result: {stdout:.3000}"));
    let fetch_line = line_index(&|line| stream_has_tool_result(line, "toolu_r144_fetch"))
        .unwrap_or_else(|| panic!("no user frame for the WebFetch result: {stdout:.3000}"));
    let progress_line = line_index(&|line| {
        line["type"] == "tool_progress" && line["tool_use_id"] == "toolu_r144_slow"
    })
    .unwrap_or_else(|| panic!("the slow Bash emitted no tool_progress frame: {stdout:.3000}"));
    let slow_line = line_index(&|line| stream_has_tool_result(line, "toolu_r144_slow"))
        .unwrap_or_else(|| panic!("no user frame for the Bash result: {stdout:.3000}"));
    assert!(
        read_line < progress_line && fetch_line < progress_line,
        "both safe results are yielded before the exclusive call starts \
         ({read_line}, {fetch_line} < {progress_line})"
    );
    assert!(
        progress_line < slow_line,
        "progress is nonterminal and precedes its own result ({progress_line} < {slow_line})"
    );
    assert!(
        !lines.iter().any(|line| line["type"] == "tool_progress"
            && (line["tool_use_id"] == "toolu_r144_read"
                || line["tool_use_id"] == "toolu_r144_fetch")),
        "Read/WebFetch must not gain invented tool_progress frames: {stdout:.3000}"
    );
    assert_eq!(
        lines.iter().filter(|line| line["type"] == "result").count(),
        1,
        "the run ends with exactly one terminal envelope"
    );
}

// ---------------------------------------------------------------------------
// The cancel fixture
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod windows_interrupt {
    use super::*;
    use std::{os::windows::process::CommandExt, process::Stdio};

    /// `CREATE_NEW_PROCESS_GROUP`: required for `CTRL_BREAK_EVENT` to be routed
    /// to the child instead of every process on the console.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    /// `CTRL_BREAK_EVENT`. The console control handler maps it to the same
    /// `ShutdownReason::Interrupt` as Ctrl+C (`rust/lifecycle.rs:70-87`).
    const CTRL_BREAK_EVENT: u32 = 1;

    unsafe extern "system" {
        fn GenerateConsoleCtrlEvent(ctrl_event: u32, process_group_id: u32) -> i32;
    }

    #[test]
    fn an_interrupted_batch_never_fabricates_the_queued_calls_result() {
        let work = scratch("interrupt/work");
        let config = scratch("interrupt/config");
        let slow_marker = "r142-interrupt-slow";
        let queued_marker = "r142-interrupt-queued";
        // The exclusive first call keeps the second one queued: the executor
        // may not start `Write` while `Bash` is executing.
        let slow = Reply::sse(streamed_tool_turn(
            "msg_r142_interrupt",
            &[
                (
                    "toolu_r142_slow",
                    "Bash",
                    json!({
                        "command": format!("ping -n 30 127.0.0.1 >/dev/null; printf '%s' '{slow_marker}' > slow.txt"),
                        "description": "r142 interrupt slow"
                    }),
                ),
                (
                    "toolu_r142_queued",
                    "Write",
                    json!({"file_path": "queued.txt", "content": queued_marker}),
                ),
            ],
        ));
        let final_reply = Reply::sse(streamed_text_turn(
            "msg_r142_interrupt_done",
            "never reached",
        ));

        let listener = TcpListener::bind("127.0.0.1:0").expect("interrupt mock binds");
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (captured_tx, captured_rx) = mpsc::channel::<Vec<Captured>>();
        let (first_tx, first_rx) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let mut captured = Vec::new();
            // The first turn is mandatory: the test cannot interrupt a run that
            // never asked the model for tools.
            let Some(mut socket) = accept(&listener, Duration::from_secs(60)) else {
                let _ = captured_tx.send(captured);
                return;
            };
            let body = read_request(&mut socket);
            captured.push(Captured {
                body: serde_json::from_str(&body).expect("first request is JSON"),
            });
            write_reply(&mut socket, &slow);
            let _ = first_tx.send(());
            // A second request means the batch ran to completion: capture and
            // answer it so the child can exit instead of hanging on retries.
            if let Some(mut socket) = accept(&listener, Duration::from_secs(8)) {
                let body = read_request(&mut socket);
                if let Ok(body) = serde_json::from_str(&body) {
                    captured.push(Captured { body });
                }
                write_reply(&mut socket, &final_reply);
            }
            let _ = captured_tx.send(captured);
        });

        let child = base_command(&work, &config, &url)
            .args([
                "-p",
                "interrupt me",
                "--tools",
                "Bash,Write",
                "--allowed-tools",
                "Bash,Write",
            ])
            .creation_flags(CREATE_NEW_PROCESS_GROUP)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null())
            .spawn()
            .expect("the claudex binary spawns");

        first_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the mock never served the tool turn");
        // Give the executor a moment to start the slow Bash (the process group
        // event is only meaningful once the run is inside the tool batch).
        thread::sleep(Duration::from_millis(800));
        let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) };
        assert_ne!(
            sent, 0,
            "CTRL_BREAK_EVENT could not be delivered to the child's group"
        );

        let output = child.wait_with_output().expect("the interrupted run exits");
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let requests = captured_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the mock never finished");
        let _ = server.join();

        // --- the queued call never ran ---------------------------------------
        assert!(
            !work.join("queued.txt").exists(),
            "the queued Write must not have started after the interrupt: {stderr:.800}"
        );
        assert!(
            !work.join("slow.txt").exists(),
            "the interrupted Bash must not have completed its trailing write: {stderr:.800}"
        );

        // --- and nothing was fabricated for the model ------------------------
        assert_eq!(
            requests.len(),
            1,
            "an interrupted batch must not send a second provider request: \
             stdout={stdout:.1200} stderr={stderr:.800}"
        );
        let lines = ndjson(&stdout);
        for id in ["toolu_r142_slow", "toolu_r142_queued"] {
            assert!(
                !lines.iter().any(|line| {
                    line["type"] == "user"
                        && line["message"]["content"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|block| {
                                block["type"] == "tool_result" && block["tool_use_id"] == id
                            })
                }),
                "the interrupt ended the run with an error, so no tool_result for {id} \
                 may reach the stream: {stdout:.2000}"
            );
        }
        assert!(
            !output.status.success(),
            "a cancelled run reports failure, not success: stdout={stdout:.800}"
        );
    }
}
