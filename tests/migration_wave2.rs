//! Process-level black-box coverage for the second migration wave's shared
//! entry points: provider selection, the lifecycle fast paths, HTTP MCP
//! transport, and the transport layer's retry/header contract.
//!
//! Every test drives the real `codeness` binary against loopback fixtures. No
//! network access, no credentials, and no writes outside the temp directory.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// One canned HTTP response served in order by [`fixture`].
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl Reply {
    fn ok(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type", "application/json".into())],
            body: body.into(),
        }
    }

    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type", "text/event-stream".into())],
            body: body.into(),
        }
    }

    fn with_status(
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            status,
            headers,
            body: body.into(),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        529 => "Overloaded",
        _ => "Status",
    }
}

fn read_request(socket: &mut std::net::TcpStream) -> String {
    // Rust propagates the listener's non-blocking flag to accepted sockets, and
    // the MCP fixture polls with a non-blocking listener; force blocking mode so
    // a read never races the client's first byte.
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    let end = loop {
        let count = socket.read(&mut buffer).unwrap();
        assert!(count > 0, "client closed before sending a complete request");
        data.extend_from_slice(&buffer[..count]);
        if let Some(position) = data.windows(4).position(|part| part == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let headers = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
    let length: usize = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map(|value| value.trim().parse().unwrap())
        .unwrap_or(0);
    while data.len() < end + length {
        let count = socket.read(&mut buffer).unwrap();
        assert!(count > 0, "client closed mid-body");
        data.extend_from_slice(&buffer[..count]);
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// Serve `replies` in order on a loopback port, capturing every raw request.
fn fixture(replies: Vec<Reply>) -> (String, mpsc::Receiver<Vec<String>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            requests.push(read_request(&mut socket));
            let mut response = format!("HTTP/1.1 {} {}\r\n", reply.status, reason(reply.status));
            for (name, value) in &reply.headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.body.len(),
                reply.body
            ));
            socket.write_all(response.as_bytes()).unwrap();
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

fn received(rx: mpsc::Receiver<Vec<String>>, handle: JoinHandle<()>) -> Vec<String> {
    let requests = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    requests
}

/// Parse the JSON body of a captured raw HTTP request.
fn request_body(request: &str) -> Value {
    serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap_or_default())
        .unwrap_or_else(|error| panic!("request body is not JSON ({error}): {request}"))
}

/// The text of every message in a captured provider request.
///
/// BOTH shapes legitimately occur, so both are read: a system message's `content`
/// is a string (`src/services/api/openaiCompat.ts:186`) and so is an assistant
/// message's joined text (`:239`), while a USER message's is legacy's ARRAY of
/// parts (`:195-198`, always an array even for a single text block). This helper
/// read `content.as_str()` alone, which stopped matching user messages the moment
/// the port stopped collapsing a single text block to a bare string.
fn request_texts(request: &str) -> Vec<String> {
    // One entry per TEXT BLOCK, not per message. Legacy's
    // `normalizeMessagesForAPI` merges adjacent user turns
    // (`messages.ts:2187-2195`), so the imported transcript's question and the
    // injected context share a message; concatenating the message's parts would
    // hide the very text these fixtures match on.
    request_body(request)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| match message["content"].as_str() {
            Some(text) => vec![text.to_owned()],
            None => message["content"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|part| part["text"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect()
}

/// Run the real binary with the fixture provider already configured.
fn cli(dir: &Path, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .output()
        .unwrap()
}

/// Run the real binary with full control over arguments and environment.
fn cli_raw(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args(args);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn response(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}

/// One OpenAI chat-completions SSE frame plus the terminating `[DONE]`.
fn sse(body: Value) -> String {
    format!("{}data: [DONE]\n\n", sse_frame(&body))
}

fn sse_frame(body: &Value) -> String {
    format!("data: {body}\n\n")
}

fn chat_tool_chunk(id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "choices": [{
            "delta": {"tool_calls": [{
                "index": 0,
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()}
            }]},
            "finish_reason": "tool_calls"
        }]
    })
}

/// An SSE frame that asks the model to call one tool.
fn tool_call_frame(id: &str, name: &str, arguments: Value) -> String {
    sse(chat_tool_chunk(id, name, arguments))
}

/// An SSE frame that finishes the turn with assistant text.
fn text_frame(text: &str) -> String {
    sse(json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]}))
}

fn chat_eof_cli(dir: &Path, url: &str, mcp: &McpHttpFixture, format: &str) -> std::process::Output {
    let config = json!({"mcpServers":{"remote":{"type":"http", "url":mcp.url}}}).to_string();
    cli_raw(
        dir,
        &[
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
            "--output-format",
            format,
            "--verbose",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--tools",
            "mcp__remote__echo",
            "--allowed-tools",
            "mcp__remote__echo",
            "-p",
            "echo once",
        ],
        &[
            ("CLAUDE_CONFIG_DIR", dir.join("legacy").to_str().unwrap()),
            ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "0"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
            ("CODENESS_MAX_RETRIES", "0"),
        ],
    )
}

#[test]
fn chat_finish_reason_at_eof_executes_the_tool_once_and_resumes_a_length_stop() {
    for format in ["text", "stream-json"] {
        let dir = tempfile::tempdir().unwrap();
        let mcp = mcp_http_fixture(&["echo"]);
        let tool = chat_tool_chunk("call-1", "mcp__remote__echo", json!({"text":"once"}));
        let partial =
            json!({"choices":[{"delta":{"content":"First line.\n"},"finish_reason":"length"}]});
        let answer =
            json!({"choices":[{"delta":{"content":"Second line.\n"},"finish_reason":"length"}]});
        let final_answer =
            json!({"choices":[{"delta":{"content":"Third line."},"finish_reason":"stop"}]});
        let usage = json!({"choices":[],"usage":{"prompt_tokens":13,"completion_tokens":7,"total_tokens":20}});
        let (url, rx, server) = fixture(vec![
            Reply::sse(sse_frame(&tool)),
            Reply::sse(sse_frame(&partial)),
            Reply::sse(sse_frame(&answer)),
            Reply::sse(sse_frame(&final_answer) + &sse_frame(&usage)),
        ]);

        let out = chat_eof_cli(dir.path(), &url, &mcp, format);
        assert!(
            out.status.success(),
            "{format}: {} {}",
            stderr(&out),
            stdout(&out)
        );
        if format == "text" {
            assert_eq!(
                stdout(&out).trim(),
                "First line.\nSecond line.\nThird line."
            );
        } else {
            let events: Vec<Value> = stdout(&out)
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            let results: Vec<_> = events
                .iter()
                .filter(|event| event["type"] == "result")
                .collect();
            assert_eq!(results.len(), 1);
            assert_eq!(
                results[0]["result"],
                "First line.\nSecond line.\nThird line."
            );
            let pieces: Vec<_> = events
                .iter()
                .filter(|event| event["type"] == "assistant")
                .filter_map(|event| event["message"]["content"].as_array())
                .flatten()
                .filter_map(|block| block["text"].as_str())
                .collect();
            assert_eq!(pieces, ["First line.\nSecond line.\nThird line."]);
            assert_eq!(results[0]["stop_reason"], "end_turn");
            assert_eq!(results[0]["usage"]["output_tokens"], 7);
        }
        let requests = received(rx, server);
        assert_eq!(requests.len(), 4);
        assert!(
            requests
                .iter()
                .all(|req| request_body(req)["stream"] == true)
        );
        assert!(
            request_texts(&requests[1])
                .iter()
                .any(|text| text.contains("mcp-echo"))
        );
        assert!(
            request_texts(&requests[2])
                .iter()
                .any(|text| text == "First line.\n")
        );
        assert!(
            request_texts(&requests[3])
                .iter()
                .any(|text| text == "Second line.\n")
        );
        let frames = mcp.frames.lock().unwrap();
        assert_eq!(
            frames
                .iter()
                .filter(|frame| frame["method"] == "tools/call")
                .count(),
            1
        );
    }
}

#[test]
fn chat_eof_with_an_unfinished_or_damaged_tool_stream_never_calls_the_tool() {
    let mut call = chat_tool_chunk("call-1", "mcp__remote__echo", json!({"text":"once"}));
    let unfinished_usage_frame = sse_frame(&call) + "data: {\"usage\":";
    call["choices"][0]["finish_reason"] = Value::Null;
    for body in [sse_frame(&call), unfinished_usage_frame] {
        let dir = tempfile::tempdir().unwrap();
        let mcp = mcp_http_fixture(&["echo"]);
        let (url, rx, server) = fixture(vec![Reply::sse(body)]);
        let out = chat_eof_cli(dir.path(), &url, &mcp, "stream-json");
        assert!(!out.status.success(), "{}", stdout(&out));
        assert_eq!(received(rx, server).len(), 1);
        let frames = mcp.frames.lock().unwrap();
        assert!(frames.iter().any(|frame| frame["method"] == "tools/list"));
        assert!(!frames.iter().any(|frame| frame["method"] == "tools/call"));
    }
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

// ---------------------------------------------------------------------------
// provider selection
// ---------------------------------------------------------------------------

const GEMINI_SSE: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"toolUsePromptTokenCount\":3,\"candidatesTokenCount\":1,\"thoughtsTokenCount\":11,\"totalTokenCount\":17}}\n\n";
const GEMINI_JSON: &str =
    "{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]},\"finishReason\":\"STOP\"}]}";

#[test]
fn gemini_provider_is_reachable_through_the_cli_in_both_modes() {
    let dir = tempfile::tempdir().unwrap();

    // Streaming: `--output-format stream-json` selects the rich SSE path, which
    // must use `:streamGenerateContent?alt=sse`.
    let (url, rx, handle) = fixture(vec![Reply::sse(GEMINI_SSE)]);
    let out = cli_raw(
        dir.path(),
        &[
            "--provider",
            "gemini",
            "--base-url",
            &url,
            "--model",
            "gemini-2.5-pro",
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy exits 1 with
            // "When using --print, --output-format=stream-json requires --verbose".
            "--verbose",
            "--output-format",
            "stream-json",
            "hello",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let lines: Vec<Value> = stdout(&out)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.last().unwrap()["result"], "hi", "{lines:?}");
    let usage = &lines.last().unwrap()["usage"];
    assert_eq!(usage["input_tokens"], 5);
    assert_eq!(usage["output_tokens"], 12);
    let requests = received(rx, handle);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .starts_with("POST /models/gemini-2.5-pro:streamGenerateContent?alt=sse HTTP/1.1"),
        "{}",
        requests[0]
    );
    assert!(
        requests[0].contains("x-goog-api-key: fixture"),
        "{}",
        requests[0]
    );
    let body: Value = serde_json::from_str(requests[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert!(body.get("contents").is_some(), "{body}");
    assert!(
        body.get("model").is_none(),
        "Gemini carries the model in the URL"
    );
    assert!(body.get("stream").is_none(), "Gemini streams via `alt=sse`");

    // Print mode still asks the tool-capable endpoint to stream. Gateways can
    // also reply with a complete JSON turn, which is printed as plain text.
    let (url, rx, handle) = fixture(vec![Reply::ok(GEMINI_JSON)]);
    let out = cli_raw(
        dir.path(),
        &[
            "--provider",
            "gemini",
            "--base-url",
            &url,
            "--model",
            "gemini-2.5-pro",
            "-p",
            "hello",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "hi");
    let requests = received(rx, handle);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].lines().next(),
        Some("POST /models/gemini-2.5-pro:streamGenerateContent?alt=sse HTTP/1.1")
    );
}

#[test]
fn openai_responses_provider_keeps_the_responses_wire_format() {
    let dir = tempfile::tempdir().unwrap();
    let reply = json!({
        "status": "completed",
        "output": [{
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "responses-ok"}]
        }]
    })
    .to_string();
    let (url, rx, handle) = fixture(vec![Reply::ok(reply)]);
    let out = cli_raw(
        dir.path(),
        &[
            "--provider",
            "openai-responses",
            "--base-url",
            &url,
            "--model",
            "gpt-fixture",
            "-p",
            "hello",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "responses-ok");
    let requests = received(rx, handle);
    assert!(
        requests[0].starts_with("POST /v1/responses HTTP/1.1"),
        "{}",
        requests[0]
    );
    assert!(
        requests[0].contains("authorization: Bearer fixture"),
        "{}",
        requests[0]
    );
}

#[test]
fn signed_providers_fail_closed_without_credentials() {
    let dir = tempfile::tempdir().unwrap();

    // Bedrock has no SigV4 implementation, so a run without the preset bearer
    // token must refuse to send an unsigned request.
    let bedrock = cli_raw(
        dir.path(),
        &[
            "--provider",
            "bedrock",
            "--model",
            "anthropic.claude-sonnet-4-v1:0",
            "-p",
            "hello",
        ],
        &[("AWS_REGION", "us-east-1")],
    );
    assert!(!bedrock.status.success());
    assert!(
        stderr(&bedrock).contains("require a request signer"),
        "{}",
        stderr(&bedrock)
    );

    // Vertex needs a project id before it can build its base URL at all.
    let vertex = cli_raw(
        dir.path(),
        &[
            "--provider",
            "vertex",
            "--model",
            "claude-sonnet-4@20250514",
            "-p",
            "hello",
        ],
        &[],
    );
    assert!(!vertex.status.success());
    assert!(
        stderr(&vertex).contains("ANTHROPIC_VERTEX_PROJECT_ID"),
        "{}",
        stderr(&vertex)
    );
}

#[test]
fn an_unknown_provider_is_rejected_before_any_request() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli_raw(
        dir.path(),
        &[
            "--provider",
            "bogus",
            "--base-url",
            "http://127.0.0.1:1",
            "--model",
            "fixture",
            "-p",
            "hello",
        ],
        &[],
    );
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("--provider must be"),
        "{}",
        stderr(&out)
    );
}

// ---------------------------------------------------------------------------
// request correlation headers
// ---------------------------------------------------------------------------

#[test]
fn request_id_and_session_headers_reach_the_provider() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = fixture(vec![Reply::ok(response("ok"))]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--session-id",
            "c8d9e0f1-c6d7-4b42-9d6e-7f8091a2b3c4",
            "hello",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let requests = received(rx, handle);
    let request = &requests[0];
    assert!(request.contains("x-app: cli"), "{request}");
    // Legacy UA template (`http.ts:18-35`, ported as `user_agent_with`):
    // claude-cli/<version> (<USER_TYPE|undefined>, <ENTRYPOINT|cli>).
    assert!(request.contains("user-agent: claude-cli/"), "{request}");
    assert!(
        request.contains("x-claude-code-session-id: c8d9e0f1-c6d7-4b42-9d6e-7f8091a2b3c4"),
        "{request}"
    );
    // `x-client-request-id` is first-party only (`client.ts:398-401`, ported as
    // `is_first_party_base_url` in api.rs): a gateway/loopback base URL must
    // NOT receive it.
    assert!(
        !request.contains("x-client-request-id: "),
        "loopback base URLs must not receive the first-party-only header: {request}"
    );
}

// ---------------------------------------------------------------------------
// retry contract
// ---------------------------------------------------------------------------

#[test]
fn a_429_with_retry_after_is_retried_and_the_turn_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = fixture(vec![
        Reply::with_status(
            429,
            vec![
                ("Retry-After", "0".into()),
                ("Content-Type", "application/json".into()),
            ],
            json!({"error": {"type": "rate_limit_error", "message": "slow down"}}).to_string(),
        ),
        Reply::ok(response("recovered")),
    ]);
    let out = cli(dir.path(), &url, &["-p", "hello"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "recovered");
    let requests = received(rx, handle);
    assert_eq!(requests.len(), 2, "the 429 must be retried exactly once");
    // The retried request keeps the session header but never the
    // first-party-only request id (same gate as above).
    assert!(
        !requests[1].contains("x-client-request-id: "),
        "{}",
        requests[1]
    );
}

#[test]
fn a_401_is_not_retried_and_reports_the_legacy_auth_text() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = fixture(vec![Reply::with_status(
        401,
        vec![("Content-Type", "application/json".into())],
        json!({"error": {"type": "authentication_error", "message": "bad key"}}).to_string(),
    )]);
    let out = cli(dir.path(), &url, &["-p", "hello"]);
    assert!(!out.status.success());
    // Legacy's 401 copy (`errors.ts:840-884`, ported as
    // `legacy_auth_failure_message`): a plain authentication error renders
    // `Failed to authenticate. API Error: <message>`.
    assert!(
        stderr(&out).contains("Failed to authenticate. API Error: bad key"),
        "{}",
        stderr(&out)
    );
    let requests = received(rx, handle);
    assert_eq!(
        requests.len(),
        1,
        "authentication failures are never retried"
    );
}

// ---------------------------------------------------------------------------
// version / system-prompt dump
// ---------------------------------------------------------------------------

#[test]
fn version_line_matches_the_legacy_shape() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli_raw(dir.path(), &["--version"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let line = stdout(&out);
    let line = line.trim();
    // The expected string is READ from package.json, not restated here: the
    // crate has no lib target to link, so yesterday's `env!("CARGO_PKG_VERSION")`
    // here silently pinned the pre-parity shape (`0.1.0 (CodeNess Legacy)`) the
    // moment bootstrap.rs moved to `legacyVersion` (`0.1.0-legacy
    // (CodeNess Legacy)`, src/entrypoints/cli.tsx:37-40 + bootstrapMacro.ts:14).
    // A third hardcoded copy would re-drift the same way; parsing the same file
    // the binary embeds keeps one bump point. If `legacyVersion` is dropped from
    // package.json, legacy's `?? pkg.version` falls back (bootstrapMacro.ts:14)
    // and this test falls back with it.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("package.json");
    let pkg: Value = serde_json::from_str(&std::fs::read_to_string(manifest).unwrap()).unwrap();
    let number = pkg
        .get("legacyVersion")
        .and_then(Value::as_str)
        .unwrap_or_else(|| pkg["version"].as_str().unwrap());
    assert_eq!(line, format!("{number} (CodeNess Legacy)"));
}

#[test]
fn dump_system_prompt_prints_custom_and_source_default_prompts_without_credentials() {
    let dir = tempfile::tempdir().unwrap();

    let out = cli_raw(
        dir.path(),
        &[
            "--dump-system-prompt",
            "--system-prompt",
            "base rules",
            "--append-system-prompt",
            "extra rules",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "base rules\n\nextra rules");

    let out = cli_raw(dir.path(), &["--dump-system-prompt"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let prompt = stdout(&out);
    for section in [
        "# System",
        "# Doing tasks",
        "# Executing actions with care",
        "# Using your tools",
        "# Environment",
    ] {
        assert!(prompt.contains(section), "missing {section}");
    }
    assert!(!prompt.contains("__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__"));
}

// ---------------------------------------------------------------------------
// daemon lifecycle
// ---------------------------------------------------------------------------

#[test]
fn daemon_status_stop_and_start_report_explicit_exit_codes() {
    let dir = tempfile::tempdir().unwrap();

    let status = cli_raw(dir.path(), &["daemon", "status"], &[]);
    assert_eq!(status.status.code(), Some(3), "{}", stderr(&status));
    assert!(stdout(&status).contains("stopped"), "{}", stdout(&status));

    let stop = cli_raw(dir.path(), &["daemon", "stop"], &[]);
    assert_eq!(stop.status.code(), Some(3), "{}", stderr(&stop));

    // `start` (bare `daemon`) runs the foreground supervisor over the
    // registered probe worker and exits 0 once it stops.
    let start = cli_raw(dir.path(), &["daemon"], &[]);
    assert_eq!(start.status.code(), Some(0), "{}", stderr(&start));
    assert!(
        stdout(&start).contains("daemon stopped: pid") && stdout(&start).contains("workers 1"),
        "{}",
        stdout(&start)
    );

    let unknown = cli_raw(dir.path(), &["daemon", "explode"], &[]);
    assert_eq!(unknown.status.code(), Some(2), "{}", stderr(&unknown));
    assert!(
        stderr(&unknown).contains("unknown daemon subcommand"),
        "{}",
        stderr(&unknown)
    );
}

#[test]
fn daemon_worker_probe_reports_health_and_rejects_unknown_kinds() {
    let dir = tempfile::tempdir().unwrap();
    let probe = cli_raw(dir.path(), &["--daemon-worker", "lifecycle-probe"], &[]);
    assert_eq!(probe.status.code(), Some(0), "{}", stderr(&probe));

    let unknown = cli_raw(dir.path(), &["--daemon-worker", "bogus"], &[]);
    assert!(!unknown.status.success());
    assert!(
        stderr(&unknown).contains("unknown daemon worker kind"),
        "{}",
        stderr(&unknown)
    );
}

// ---------------------------------------------------------------------------
// MCP HTTP transport through the shared entry point
// ---------------------------------------------------------------------------

/// A minimal streamable-HTTP MCP server. It answers `initialize` and
/// `tools/list` and records every JSON-RPC frame it receives.
struct McpHttpFixture {
    url: String,
    frames: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for McpHttpFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn mcp_http_fixture(tools: &[&str]) -> McpHttpFixture {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let frames = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let tools: Vec<String> = tools.iter().map(|name| (*name).to_owned()).collect();
    let thread_frames = Arc::clone(&frames);
    let thread_stop = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !thread_stop.load(Ordering::Acquire) {
            let (mut socket, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(_) => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
            };
            let request = read_request(&mut socket);
            let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
            let Ok(frame) = serde_json::from_str::<Value>(body) else {
                continue;
            };
            if let Ok(mut recorded) = thread_frames.lock() {
                recorded.push(frame.clone());
            }
            let method = frame["method"].as_str().unwrap_or_default();
            if method.starts_with("notifications/") {
                socket
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                continue;
            }
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "wave2-fixture", "version": "1.0.0"}
                }),
                "tools/list" => json!({
                    "tools": tools
                        .iter()
                        .map(|name| json!({
                            "name": name,
                            "description": format!("{name} fixture"),
                            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
                        }))
                        .collect::<Vec<_>>()
                }),
                "tools/call" => json!({
                    "content": [{"type": "text", "text": "mcp-echo"}],
                    "isError": false
                }),
                _ => json!({}),
            };
            let body =
                json!({"jsonrpc": "2.0", "id": frame["id"].clone(), "result": result}).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).unwrap();
        }
    });
    McpHttpFixture {
        url,
        frames,
        stop,
        handle: Some(handle),
    }
}

#[test]
fn http_mcp_servers_are_registered_and_called_from_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let server = mcp_http_fixture(&["echo"]);
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"remote": {"type": "http", "url": server.url}}}).to_string(),
    )
    .unwrap();

    let tool = "mcp__remote__echo";
    let (url, rx, handle) = fixture(vec![
        Reply::ok(
            json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":tool,"arguments":"{\"text\":\"hi\"}"}}]},"finish_reason":"tool_calls"}]})
                .to_string(),
        ),
        Reply::ok(response("done")),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            // The prompt leads, before the variadic tool flags: legacy declares
            // `--allowed-tools, --disallowed-tools <tools...>`
            // (`src/main.tsx:994`), so commander consumes every following bare
            // word as a tool name. A trailing `call it` becomes rules
            // `call`/`it`, which `permissions::validate_rule` rightly rejects.
            "-p",
            "call it",
            "--mcp-config",
            config.to_str().unwrap(),
            "--tools",
            tool,
            "--allowed-tools",
            tool,
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "done");

    let provider_requests = received(rx, handle);
    assert_eq!(
        request_body(&provider_requests[0])["tools"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{}",
        provider_requests[0]
    );
    let texts = request_texts(&provider_requests[1]);
    assert!(
        texts.iter().any(|text| text.contains("mcp-echo")),
        "{texts:?}"
    );

    let frames = server.frames.lock().unwrap().clone();
    let methods: Vec<&str> = frames
        .iter()
        .filter_map(|frame| frame["method"].as_str())
        .collect();
    assert!(methods.contains(&"initialize"), "{methods:?}");
    assert!(methods.contains(&"tools/list"), "{methods:?}");
    assert!(methods.contains(&"tools/call"), "{methods:?}");
}

#[test]
fn unsupported_mcp_transports_fail_before_any_provider_request() {
    // `ws` is a legitimate legacy transport (`src/services/mcp/types.ts`
    // `McpWebSocketServerConfigSchema`, enum member `'ws'`), so it must no
    // longer be rejected as "unsupported". Asserting the negative here is the
    // regression guard against re-introducing that gap. The doomed port means
    // the run still fails, but at the connect stage rather than the parser.
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"socket": {"type": "ws", "url": "ws://127.0.0.1:1"}}}).to_string(),
    )
    .unwrap();
    let out = cli(
        dir.path(),
        "http://127.0.0.1:1",
        &["-p", "--mcp-config", config.to_str().unwrap(), "hello"],
    );
    assert!(!out.status.success());
    assert!(
        !stderr(&out).contains("unsupported transport 'ws'"),
        "`ws` is a supported legacy transport: {}",
        stderr(&out)
    );

    // `sdk` requires an in-process SDK host that a standalone Rust binary does
    // not embed, so it stays an explicit failure -- and it must fail before any
    // provider request is made. Asserted on the transport name rather than the
    // full sentence so the message can be reworded without breaking parity.
    let sdk_config = dir.path().join("sdk-mcp.json");
    std::fs::write(
        &sdk_config,
        json!({"mcpServers": {"embedded": {"type": "sdk", "name": "embedded"}}}).to_string(),
    )
    .unwrap();
    let sdk = cli(
        dir.path(),
        "http://127.0.0.1:1",
        &["-p", "--mcp-config", sdk_config.to_str().unwrap(), "hello"],
    );
    assert!(!sdk.status.success());
    assert!(
        stderr(&sdk).to_lowercase().contains("sdk"),
        "`sdk` must fail explicitly: {}",
        stderr(&sdk)
    );
}

// ---------------------------------------------------------------------------
// live tool progress
// ---------------------------------------------------------------------------

#[test]
fn a_shell_tool_call_emits_a_live_tool_progress_frame() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = fixture(vec![
        Reply::sse(tool_call_frame(
            "p1",
            "Bash",
            json!({"command": "echo tool-progress-ok"}),
        )),
        Reply::sse(text_frame("finished")),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            // Prompt first: `--allowed-tools <tools...>` is variadic
            // (`src/main.tsx:994`) and would otherwise swallow `run`/`it`.
            "-p",
            "run it",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy exits 1 with
            // "When using --print, --output-format=stream-json requires --verbose".
            "--verbose",
            "--output-format",
            "stream-json",
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let lines: Vec<Value> = stdout(&out)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let progress = lines
        .iter()
        .find(|line| line["type"] == "tool_progress")
        .unwrap_or_else(|| panic!("no tool_progress frame in {lines:#?}"));
    assert_eq!(progress["tool_use_id"], "p1");
    assert_eq!(progress["tool_name"], "Bash");
    assert_eq!(progress["elapsed_time_seconds"], 0.0);
    assert!(progress["parent_tool_use_id"].is_null());
    assert!(progress["session_id"].is_string());
    assert_eq!(lines.last().unwrap()["subtype"], "success");

    let requests = received(rx, handle);
    let texts = request_texts(&requests[1]);
    assert!(
        texts.iter().any(|text| text.contains("tool-progress-ok")),
        "{texts:?}"
    );
}

// ---------------------------------------------------------------------------
// plugin components
// ---------------------------------------------------------------------------

#[test]
fn plugin_http_mcp_servers_are_registered_from_a_plugin_directory() {
    let dir = tempfile::tempdir().unwrap();
    let server = mcp_http_fixture(&["echo"]);
    let plugin = dir.path().join("plugins/remote");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({
            "name": "remote",
            "mcpServers": {"events": {"type": "http", "url": server.url}}
        })
        .to_string(),
    )
    .unwrap();

    // Plugin servers are scoped `plugin:{plugin}:{server}` (legacy
    // `addPluginScopeToServers`), and `normalizeNameForMCP` renders the colons
    // as underscores in the public tool name.
    let tool = "mcp__plugin_remote_events__echo";
    let (url, rx, handle) = fixture(vec![
        Reply::ok(
            json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":tool,"arguments":"{\"text\":\"hi\"}"}}]},"finish_reason":"tool_calls"}]})
                .to_string(),
        ),
        Reply::ok(response("plugin done")),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            // Prompt first: `--allowed-tools <tools...>` is variadic
            // (`src/main.tsx:994`) and would otherwise swallow `call`/`it`.
            "-p",
            "call it",
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--tools",
            tool,
            "--allowed-tools",
            tool,
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "plugin done");
    let requests = received(rx, handle);
    assert_eq!(
        request_body(&requests[0])["tools"][0]["function"]["name"],
        tool,
        "{}",
        requests[0]
    );
    let frames = server.frames.lock().unwrap().clone();
    assert!(
        frames.iter().any(|frame| frame["method"] == "tools/call"),
        "the plugin's HTTP MCP server was never called: {frames:?}"
    );
}

#[test]
fn plugin_skills_are_discoverable_and_their_prompt_reaches_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = dir.path().join("plugins/auditor");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("skills/audit")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({"name": "auditor"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        plugin.join("skills/audit/SKILL.md"),
        "---\nname: audit\ndescription: Audit a target\n---\nAudit $ARGUMENTS for session ${CLAUDE_SESSION_ID}\n",
    )
    .unwrap();

    let (url, rx, handle) = fixture(vec![
        Reply::sse(tool_call_frame(
            "s1",
            "Skill",
            json!({"skill": "audit", "args": "src/main.rs"}),
        )),
        Reply::sse(text_frame("skill done")),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            // Prompt first: `--allowed-tools <tools...>` is variadic
            // (`src/main.tsx:994`) and would otherwise swallow `audit`/`it`
            // as a permission rule.
            "-p",
            "audit it",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy exits 1 with
            // "When using --print, --output-format=stream-json requires --verbose".
            "--verbose",
            "--output-format",
            "stream-json",
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--session-id",
            "d9e0f1a2-d7e8-4c53-8e7f-8091a2b3c4d5",
            "--tools",
            "Skill",
            "--allowed-tools",
            "Skill",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let rendered = stdout(&out);
    assert!(rendered.contains("Launching skill: audit"), "{rendered}");

    // The expanded skill body is injected as a user turn, with `$ARGUMENTS` and
    // `${CLAUDE_SESSION_ID}` substituted.
    let requests = received(rx, handle);
    let joined = request_texts(&requests[1]).join("\n");
    assert!(
        joined.contains("Audit src/main.rs for session d9e0f1a2-d7e8-4c53-8e7f-8091a2b3c4d5"),
        "{joined}"
    );
}

// ---------------------------------------------------------------------------
// compact / session lifecycle hooks
// ---------------------------------------------------------------------------

fn marker_hook_script(dir: &Path, marker: &Path) -> std::path::PathBuf {
    if cfg!(windows) {
        let script = dir.join("mark-event.ps1");
        std::fs::write(
            &script,
            format!(
                "$v = [Console]::In.ReadToEnd() | ConvertFrom-Json\nAdd-Content -Path '{}' -Value $v.event\n",
                marker.display()
            ),
        )
        .unwrap();
        script
    } else {
        let script = dir.join("mark-event.py");
        std::fs::write(
            &script,
            format!(
                "import sys,json\nv=json.load(sys.stdin)\nopen(r'{}','a').write(v['event']+'\\n')\n",
                marker.display()
            ),
        )
        .unwrap();
        script
    }
}

fn marker_hook_entry(script: &Path) -> Value {
    if cfg!(windows) {
        // `-ExecutionPolicy Bypass` is load-bearing, measured on this host. The
        // user-scope policy is `RemoteSigned`, and a `.ps1` written into a fresh
        // temp directory is refused with "the file is not digitally signed"
        // (`UnauthorizedAccessException`) — so without the flag the hook never
        // ran, the marker file was never created, and this test failed reading
        // it. The flag scopes the relaxation to this one child process; it does
        // not change the machine's policy and it is not a weakened assertion —
        // the assertion is on the events the hook actually recorded.
        json!({"command": "powershell", "args": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script.to_str().unwrap()]})
    } else {
        json!({"command": "python", "args": [script.to_str().unwrap()]})
    }
}
#[test]
fn compact_and_session_end_hooks_run_at_their_documented_points() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("events.txt");
    let script = marker_hook_script(dir.path(), &marker);

    let entry = marker_hook_entry(&script);
    let hook = dir.path().join("hooks.json");
    std::fs::write(
        &hook,
        json!({"PreCompact": entry, "PostCompact": entry, "SessionEnd": entry}).to_string(),
    )
    .unwrap();
    let hook_path = hook.to_str().unwrap().to_owned();

    let (url, rx, handle) = fixture(vec![
        Reply::ok(response("first answer")),
        Reply::ok(response("second answer")),
        Reply::ok(response("Summary: kept it short")),
    ]);
    for args in [
        vec![
            "-p",
            "--session-id",
            "e0f1a2b3-e8f9-4d64-9f80-91a2b3c4d5e6",
            "first question",
        ],
        vec![
            "-p",
            "--resume",
            "e0f1a2b3-e8f9-4d64-9f80-91a2b3c4d5e6",
            "second question",
        ],
    ] {
        let out = cli(dir.path(), &url, &args);
        assert!(out.status.success(), "{}", stderr(&out));
    }
    let compact = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--resume",
            "e0f1a2b3-e8f9-4d64-9f80-91a2b3c4d5e6",
            "--hooks-config",
            &hook_path,
            "/compact keep it short",
        ],
    );
    assert!(compact.status.success(), "{}", stderr(&compact));
    assert!(
        stdout(&compact).contains("Compacted conversation: summarized 2 messages"),
        "{}",
        stdout(&compact)
    );
    let _ = received(rx, handle);

    let events = std::fs::read_to_string(&marker).unwrap();
    for expected in ["PreCompact", "PostCompact", "SessionEnd"] {
        assert!(events.contains(expected), "missing {expected} in {events}");
    }
}

// ---------------------------------------------------------------------------
// permission modes
// ---------------------------------------------------------------------------

#[test]
fn plan_mode_denies_writes_but_still_serves_reads() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "plan mode content").unwrap();
    let (url, rx, handle) = fixture(vec![
        Reply::sse(tool_call_frame(
            "w1",
            "Write",
            json!({"file_path": "blocked.txt", "content": "nope"}),
        )),
        Reply::sse(tool_call_frame(
            "r1",
            "Read",
            json!({"file_path": "notes.txt"}),
        )),
        Reply::sse(text_frame("done")),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy exits 1 with
            // "When using --print, --output-format=stream-json requires --verbose".
            "--verbose",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "plan",
            "--tools",
            "Read,Write",
            "--",
            "plan it",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let lines: Vec<Value> = stdout(&out)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let rendered = serde_json::to_string(&lines).unwrap();
    assert!(
        rendered.contains("Permission to use Write has been denied."),
        "{rendered}"
    );
    assert!(!dir.path().join("blocked.txt").exists());

    let requests = received(rx, handle);
    let texts = request_texts(&requests[2]);
    assert!(
        texts.iter().any(|text| text.contains("plan mode content")),
        "plan mode must still allow reads: {texts:?}"
    );
}

// ---------------------------------------------------------------------------
// legacy transcript fallback
// ---------------------------------------------------------------------------

/// Legacy `sanitizePath` for names short enough that no hash suffix applies:
/// every non-alphanumeric character becomes `-`.
fn legacy_project_name(path: &str) -> String {
    path.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect()
}

const LEGACY_TRANSCRIPT: &str = concat!(
    "{\"type\":\"user\",\"uuid\":\"u1\",\"sessionId\":\"legacy-session\",\"cwd\":\"C:/legacy\",",
    "\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"legacy question\"}]}}\n",
    "{\"type\":\"assistant\",\"uuid\":\"a1\",\"parentUuid\":\"u1\",\"sessionId\":\"legacy-session\",",
    "\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"legacy answer\"}]}}\n"
);

/// Write the same legacy transcript under every plausible sanitized spelling of
/// `working`, so the test does not depend on how Windows reports the temp path
/// (long form, 8.3 short form, or the `\\?\` extended-length prefix).
fn seed_legacy_transcript(legacy_home: &Path, working: &Path) -> Vec<std::path::PathBuf> {
    let mut candidates: Vec<String> = vec![working.to_string_lossy().into_owned()];
    if let Ok(canonical) = working.canonicalize() {
        let canonical = canonical.to_string_lossy().into_owned();
        candidates.push(canonical.clone());
        candidates.push(canonical.replace(r"\\?\", ""));
    }
    let mut written = Vec::new();
    for candidate in candidates {
        let project_dir = legacy_home
            .join("projects")
            .join(legacy_project_name(&candidate));
        std::fs::create_dir_all(&project_dir).unwrap();
        let path = project_dir.join("4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10.jsonl");
        std::fs::write(&path, LEGACY_TRANSCRIPT).unwrap();
        if !written.contains(&path) {
            written.push(path);
        }
    }
    written
}

#[test]
fn continue_imports_the_newest_legacy_transcript_for_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_home = dir.path().join("legacy-home");
    let working = dir.path().join("legacy-project");
    std::fs::create_dir_all(&working).unwrap();
    let transcripts = seed_legacy_transcript(&legacy_home, &working);
    let before: Vec<Vec<u8>> = transcripts
        .iter()
        .map(|path| std::fs::read(path).unwrap())
        .collect();

    let (url, rx, handle) = fixture(vec![Reply::ok(response("continued"))]);
    let out = cli_raw(
        &working,
        &[
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "-p",
            "--continue",
            "next",
        ],
        &[("CLAUDE_CONFIG_DIR", legacy_home.to_str().unwrap())],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "continued");
    let requests = received(rx, handle);
    let texts = request_texts(&requests[0]);
    assert!(
        texts.iter().any(|text| text == "legacy question"),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|text| text == "legacy answer"),
        "{texts:?}"
    );
    assert!(texts.iter().any(|text| text == "next"), "{texts:?}");
    // The legacy store is read-only.
    for (index, path) in transcripts.iter().enumerate() {
        assert_eq!(std::fs::read(path).unwrap(), before[index]);
    }
}

#[test]
fn resume_accepts_a_legacy_transcript_path_and_imports_it_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let working = dir.path().join("project");
    std::fs::create_dir_all(&working).unwrap();
    let transcript = dir.path().join("import-me.jsonl");
    std::fs::write(&transcript, LEGACY_TRANSCRIPT).unwrap();
    let before = std::fs::read(&transcript).unwrap();

    let (url, rx, handle) = fixture(vec![Reply::ok(response("imported"))]);
    let out = cli(
        &working,
        &url,
        &["-p", "--resume", transcript.to_str().unwrap(), "carry on"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "imported");
    let requests = received(rx, handle);
    let texts = request_texts(&requests[0]);
    assert!(
        texts.iter().any(|text| text == "legacy question"),
        "{texts:?}"
    );
    assert!(texts.iter().any(|text| text == "carry on"), "{texts:?}");
    assert_eq!(std::fs::read(&transcript).unwrap(), before);
}

// ---------------------------------------------------------------------------
// plugin orphan sweep at headless startup
// ---------------------------------------------------------------------------

/// Legacy `cleanupOrphanedPluginVersionsInBackground` semantics at the CLI
/// level: an orphan whose marker is older than 7 days is deleted during a
/// headless run, a fresh marker (< 7 days) is kept, and an unmarked cached
/// version is stamped rather than deleted (`cacheUtils.ts:74-116`,
/// `processOrphanedPluginVersion`; Rust `cleanup_orphaned_plugin_versions`,
/// wired at `main.rs` after plugin activation).
///
/// The sweep runs on a detached thread whose cut-short behaviour matches
/// legacy's hard exit (`gracefulShutdown.ts:522` forceExit) -- measured with
/// `.tmp-vim-probe/sweep-exit-probe.ts` -- so the deletion is polled with a
/// bounded timeout instead of asserted immediately after process exit.
#[test]
fn headless_startup_sweeps_aged_orphaned_plugin_versions() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir
        .path()
        .join("config/plugins/cache/loop-market/loop-plugin");

    let aged = cache.join("1.0.0");
    std::fs::create_dir_all(&aged).unwrap();
    std::fs::write(aged.join("content.txt"), "aged").unwrap();
    let aged_marker = aged.join(".orphaned_at");
    std::fs::write(&aged_marker, "0").unwrap();
    // The age check reads the marker's mtime (`cacheUtils.ts:157` ->
    // `std::fs::metadata` in the Rust port): back-date it 8 days.
    let eight_days = Duration::from_secs(8 * 24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(&aged_marker)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - eight_days)
        .unwrap();

    let fresh = cache.join("2.0.0");
    std::fs::create_dir_all(&fresh).unwrap();
    std::fs::write(fresh.join(".orphaned_at"), "now").unwrap();

    let unmarked = cache.join("3.0.0");
    std::fs::create_dir_all(&unmarked).unwrap();

    let (url, rx, handle) = fixture(vec![Reply::ok(response("done"))]);
    let out = cli(dir.path(), &url, &["-p", "sweep check"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "done");
    // Serving exactly one reply proves the run reached the provider with the
    // sweep already spawned.
    received(rx, handle);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while aged.exists() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !aged.exists(),
        "an orphan older than 7 days must be deleted by the startup sweep"
    );
    assert!(
        fresh.exists(),
        "a fresh orphan marker must be kept (age gate)"
    );
    assert!(
        unmarked.join(".orphaned_at").is_file(),
        "an unmarked cached version is stamped orphaned, not deleted"
    );
}

// ---------------------------------------------------------------------------
// output-token limit: legacy's per-model default and its recovery loop
// ---------------------------------------------------------------------------

const OUTPUT_LIMIT_SESSION: &str = "ad30c32b-9de1-47a9-9067-f6af666f57c2";

/// Isolate the provider's output ceiling from the developer's shell.
fn cli_output_limit(
    dir: &Path,
    url: &str,
    max_output_tokens: Option<&str>,
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_CODE_MAX_OUTPUT_TOKENS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
            "--session-id",
            OUTPUT_LIMIT_SESSION,
            "-p",
            "write a long answer",
        ]);
    if let Some(value) = max_output_tokens {
        command.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", value);
    }
    command.output().unwrap()
}

fn cut_off(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"length"}]}).to_string()
}

#[test]
fn max_effort_recovers_a_reasoning_only_chat_response_without_saving_an_empty_reply() {
    const SESSION: &str = "a1b2c3d4-1111-4aaa-8bbb-0123456789ab";
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, server) = fixture(vec![
        Reply::ok(json!({"choices":[{"message":{"content":null,"reasoning_content":"private draft marker"},"finish_reason":"stop"}]}).to_string()),
        Reply::ok(response("Hello!")),
    ]);
    let out = cli_raw(
        dir.path(),
        &[
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "custom-gateway-model",
            "--effort",
            "max",
            "--thinking",
            "adaptive",
            "--max-turns",
            "1",
            "--tools",
            "Read",
            "--session-id",
            SESSION,
            "-p",
            "hi",
        ],
        &[
            ("CODENESS_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_EFFORT_LEVEL", "max"),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "Hello!");
    let requests = received(rx, server);
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request_body(request)["reasoning_effort"], "max");
    }
    let retry = request_body(&requests[1]);
    assert_eq!(retry["tools"], request_body(&requests[0])["tools"]);
    assert!(
        retry
            .to_string()
            .contains("give the user your final answer")
    );
    assert!(!retry.to_string().contains("private draft marker"));
    let session = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{SESSION}.json"));
    let saved: Value = serde_json::from_slice(&std::fs::read(session).unwrap()).unwrap();
    let messages = saved["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["content"], "hi");
    assert_eq!(messages[1]["content"], "Hello!");
    let history = saved["rich_history"].to_string();
    assert!(
        !history.contains("private draft marker")
            && !history.contains("give the user your final answer")
    );
}

#[test]
fn a_responses_reasoning_token_cut_prompts_for_an_answer_once() {
    let dir = tempfile::tempdir().unwrap();
    let reasoning_cut = json!({
        "status":"incomplete", "incomplete_details":{"reason":"max_output_tokens"},
        "output":[], "usage":{"output_tokens":128,"output_tokens_details":{"reasoning_tokens":128}}
    });
    let (url, rx, server) = fixture(vec![
        Reply::ok(reasoning_cut.to_string()),
        Reply::ok(json!({"status":"completed","output":[]}).to_string()),
    ]);
    let out = cli_raw(
        dir.path(),
        &[
            "--api-format",
            "openai-responses",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "-p",
            "hi",
        ],
        &[],
    );
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("no final answer after a follow-up"),
        "{}",
        stderr(&out)
    );
    let requests = received(rx, server);
    assert_eq!(requests.len(), 2);
    assert!(
        request_body(&requests[1])["input"]
            .to_string()
            .contains("give the user your final answer")
    );
}

/// Each retry gets the previous pieces. Print output and the saved assistant
/// answer must both contain the complete document, including its first byte.
#[test]
fn an_output_limit_cut_returns_and_persists_the_complete_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = fixture(vec![
        Reply::ok(cut_off("<svg>")),
        Reply::ok(cut_off("鹈鹕")),
        Reply::ok(response("</svg>")),
    ]);
    let out = cli_output_limit(dir.path(), &url, None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "<svg>鹈鹕</svg>");
    let requests = received(rx, handle);
    assert_eq!(requests.len(), 3);
    assert_eq!(request_body(&requests[0])["max_tokens"], json!(8192));
    let resumed = request_texts(&requests[1]);
    let tail: Vec<&str> = resumed
        .iter()
        .rev()
        .take(2)
        .rev()
        .map(String::as_str)
        .collect();
    assert_eq!(
        tail,
        vec![
            "<svg>",
            "Output token limit hit. Resume directly \u{2014} no apology, no recap of what you were doing. Pick up mid-thought if that is where the cut happened. Break remaining work into smaller pieces.",
        ]
    );
    let path = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{OUTPUT_LIMIT_SESSION}.json"));
    let session: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(session["messages"][1]["content"], "<svg>鹈鹕</svg>");
    assert!(
        !session["rich_history"]
            .to_string()
            .contains("Output token limit hit")
    );
}

#[test]
fn a_cut_answer_can_continue_through_a_tool_call_without_dropping_its_prefix() {
    for format in ["text", "stream-json"] {
        verify_cut_answer_through_write(format);
    }
}

fn verify_cut_answer_through_write(format: &str) {
    const SESSION: &str = "07f4f032-bc16-4962-8fc2-1c10ff22dc60";
    let dir = tempfile::tempdir().unwrap();
    let page = "<svg>鹈鹕</svg>";
    let call = json!({"id":"draw-page", "type":"function", "function":{
        "name":"Write", "arguments":json!({"file_path":"index.html","content":page}).to_string()
    }});
    let replies = if format == "stream-json" {
        let frame = |delta: Value, finish: &str| {
            Reply::sse(sse(
                json!({"choices":[{"delta":delta,"finish_reason":finish}]}),
            ))
        };
        let mut streamed_call = call;
        streamed_call["index"] = json!(0);
        vec![
            frame(json!({"content":"<svg>"}), "length"),
            frame(json!({"content":"鹈鹕"}), "length"),
            frame(
                json!({"content":"</svg>","tool_calls":[streamed_call]}),
                "tool_calls",
            ),
            frame(json!({"content":"Complete."}), "stop"),
        ]
    } else {
        vec![Reply::ok(cut_off("<svg>")), Reply::ok(cut_off("鹈鹕")), Reply::ok(json!({"choices":[{"message":{"content":"</svg>","tool_calls":[call]},"finish_reason":"tool_calls"}]}).to_string()), Reply::ok(response("Complete."))]
    };
    let (url, rx, server) = fixture(replies);
    let out = cli_raw(
        dir.path(),
        &[
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "--session-id",
            SESSION,
            "--output-format",
            format,
            "--verbose",
            "--permission-mode",
            "acceptEdits",
            "--tools",
            "Write",
            "-p",
            "draw the SVG",
        ],
        &[
            ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("CODENESS_MAX_RETRIES", "0"),
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let requests = received(rx, server);
    let expected = format!("{page}Complete.");
    if format == "text" {
        assert_eq!(stdout(&out).trim(), expected);
    } else {
        let events: Vec<Value> = stdout(&out)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let assistant_text: Vec<_> = events
            .iter()
            .filter(|event| event["type"] == "assistant")
            .flat_map(|event| event["message"]["content"].as_array().unwrap())
            .filter_map(|block| block["text"].as_str())
            .collect();
        assert_eq!(assistant_text, [expected.as_str()]);
        let results: Vec<_> = events
            .iter()
            .filter(|event| event["type"] == "result")
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["result"], expected);
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("index.html")).unwrap(),
        page
    );
    assert_eq!(requests.len(), 4);
    let resumed = request_texts(&requests[1]);
    assert!(resumed.iter().any(|text| text == "<svg>"));
    assert!(
        resumed
            .iter()
            .any(|text| text.contains("Output token limit hit"))
    );
    let tool_call_request = request_texts(&requests[2]);
    assert!(tool_call_request.iter().any(|text| text == "<svg>"));
    assert!(tool_call_request.iter().any(|text| text == "鹈鹕"));
    assert!(
        tool_call_request
            .iter()
            .any(|text| text.contains("Output token limit hit"))
    );
    let final_history = &request_body(&requests[3])["messages"];
    let messages = final_history.as_array().unwrap();
    let mut calls = messages.iter().enumerate().flat_map(|(index, message)| {
        message["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(move |call| (index, call))
    });
    let (index, call) = calls.next().expect("Write call");
    assert!(calls.next().is_none());
    assert_eq!(call["id"], "draw-page");
    assert_eq!(call["function"]["name"], "Write");
    let arguments: Value =
        serde_json::from_str(call["function"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(arguments, json!({"file_path":"index.html","content":page}));
    assert_eq!(messages[index + 1]["tool_call_id"], "draw-page");
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .count(),
        1
    );
    assert!(!final_history.to_string().contains("Output token limit hit"));
    let path = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{SESSION}.json"));
    let session: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(session["messages"][1]["content"], expected);
    assert!(session["rich_history"].to_string().contains("draw-page"));
    assert!(
        !session["rich_history"]
            .to_string()
            .contains("Output token limit hit")
    );
}

/// After MAX_OUTPUT_TOKENS_RECOVERY_LIMIT (3) resumes the withheld error is the
/// result, with legacy's text (`src/services/api/claude.ts:2408-2414`) naming the
/// request budget — here the bounded `CLAUDE_CODE_MAX_OUTPUT_TOKENS` value.
#[test]
fn output_limit_recovery_gives_up_after_three_resumes_with_the_legacy_error() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = fixture(
        (0..4)
            .map(|index| Reply::ok(cut_off(&format!("chunk {index}"))))
            .collect(),
    );
    let out = cli_output_limit(dir.path(), &url, Some("1000"));
    assert!(!out.status.success(), "a fourth cut must fail the run");
    assert!(
        stderr(&out).contains(
            "API Error: Claude's response exceeded the 1000 output token maximum. To configure this behavior, set the CLAUDE_CODE_MAX_OUTPUT_TOKENS environment variable."
        ),
        "{}",
        stderr(&out)
    );
    let requests = received(rx, handle);
    assert_eq!(requests.len(), 4, "one request plus exactly three resumes");
    assert_eq!(request_body(&requests[0])["max_tokens"], json!(1000));
}

fn chat_cut_write(id: &str, args: &str) -> Value {
    json!({"type":"function", "id":id, "function":{"name":"Write", "arguments":args}})
}

fn chat_cut_reply(mut calls: Vec<Value>, finish: &str, stream: bool) -> Reply {
    if stream {
        for (index, call) in calls.iter_mut().enumerate() {
            call["index"] = json!(index);
        }
        Reply::sse(sse(
            json!({"choices":[{"delta":{"tool_calls":calls}, "finish_reason":finish}]}),
        ))
    } else {
        Reply::ok(
            json!({"choices":[{"message":{"tool_calls":calls}, "finish_reason":finish}]})
                .to_string(),
        )
    }
}

#[test]
fn reasoning_only_recovery_can_make_the_first_write_and_protects_a_completed_write() {
    for (write_first, effort, stop) in [(false, "max", "length"), (true, "high", "stop")] {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str| {
            chat_cut_reply(
                vec![chat_cut_write(
                    name,
                    &json!({"file_path":name, "content":"<title>Saved</title>"}).to_string(),
                )],
                "tool_calls",
                false,
            )
        };
        let thinking = Reply::ok(
            json!({"choices":[{
                "message":{"content":null,"reasoning_content":"private-draft-sentinel"},
                "finish_reason":stop
            }]})
            .to_string(),
        );
        let replies = if write_first {
            vec![write("page.html"), thinking, write("duplicate.html")]
        } else {
            vec![thinking, write("page.html"), Reply::ok(response("Saved."))]
        };
        let (url, rx, server) = fixture(replies);
        let legacy = dir.path().join("legacy");
        let output = cli_raw(
            dir.path(),
            &[
                "--api-format",
                "openai",
                "--model",
                "fixture",
                "--base-url",
                &url,
                "--effort",
                effort,
                "--thinking",
                "adaptive",
                "--tools",
                "Write",
                "--allowed-tools",
                "Write",
                "--strict-mcp-config",
                "--no-session-persistence",
                "-p",
                "Create page.html and confirm.",
            ],
            &[
                ("CLAUDE_CONFIG_DIR", legacy.to_str().unwrap()),
                ("CLAUDE_CODE_EFFORT_LEVEL", effort),
                ("CODENESS_CHAT_EFFORT_MODE", "auto"),
                ("CLAUDE_CODE_DISABLE_THINKING", "0"),
                ("CLAUDE_CODE_EXTRA_BODY", "{}"),
            ],
        );
        if write_first {
            assert!(!output.status.success());
            assert!(
                stderr(&output).contains("requested another tool"),
                "{}",
                stderr(&output)
            );
        } else {
            assert!(output.status.success(), "{}", stderr(&output));
            assert_eq!(stdout(&output).trim(), "Saved.");
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("page.html")).unwrap(),
            "<title>Saved</title>"
        );
        assert!(!dir.path().join("duplicate.html").exists());
        let requests: Vec<Value> = received(rx, server)
            .iter()
            .map(|raw| request_body(raw))
            .collect();
        assert_eq!(requests.len(), 3);
        assert!(
            requests
                .iter()
                .all(|body| body["reasoning_effort"] == effort)
        );
        let retry = &requests[if write_first { 2 } else { 1 }];
        assert!(!retry.to_string().contains("private-draft-sentinel"));
        if write_first {
            assert!(retry.get("tools").is_none());
        } else {
            assert_eq!(retry["tools"], requests[0]["tools"]);
            assert_eq!(retry["tools"][0]["function"]["name"], "Write");
        }
        let receipts = requests[2]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "tool" && message["tool_call_id"] == "page.html")
            .count();
        assert_eq!(receipts, 1);
    }
}

#[test]
fn a_completed_write_survives_a_failed_followup_and_resume() {
    const SESSION: &str = "0b2df55b-b145-4f8e-ae78-9170c0de7aa2";
    let dir = tempfile::tempdir().unwrap();
    let write = chat_cut_write(
        "write-receipt",
        &json!({
            "file_path":"receipt.txt", "content":"recorded once\n"
        })
        .to_string(),
    );
    let (url, rx, server) = fixture(vec![
        Reply::ok(response("Original answer.")),
        Reply::ok(
            json!({"choices":[{"message":{"content":"Creating the requested file.", "tool_calls":[write]}, "finish_reason":"tool_calls"}]})
            .to_string(),
        ),
        Reply::with_status(
            502,
            vec![("x-should-retry", "false".into())],
            json!({"error":{"message":"gateway unavailable after Write"}}).to_string(),
        ),
        Reply::ok(response("The earlier write succeeded.")),
    ]);
    let legacy = dir.path().join("legacy");
    let env = [
        ("CODENESS_MAX_RETRIES", "0"),
        ("CLAUDE_CODE_MAX_RETRIES", "0"),
        ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
        ("CLAUDE_CONFIG_DIR", legacy.to_str().unwrap()),
    ];
    let run = |session_arg, prompt| {
        cli_raw(
            dir.path(),
            &[
                "--api-format",
                "openai",
                "--base-url",
                &url,
                "--model",
                "fixture",
                session_arg,
                SESSION,
                "--tools",
                "Write",
                "--allowed-tools",
                "Write",
                "-p",
                "--",
                prompt,
            ],
            &env,
        )
    };
    let first = run("--session-id", "Original question");
    assert!(first.status.success(), "{}", stderr(&first));
    let failed = run("--resume", "Create receipt.txt");
    assert!((stdout(&failed) + &stderr(&failed)).contains("gateway unavailable after Write"));
    let file = dir.path().join("receipt.txt");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "recorded once\n");

    let persisted = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{SESSION}.json"));
    let saved: Value = serde_json::from_slice(&std::fs::read(persisted).unwrap()).unwrap();
    assert!(
        saved["rich_history"].as_array().is_some_and(|history| {
            history.iter().any(|turn| {
                turn["content"].as_array().unwrap().iter().any(|block| {
                    block.pointer("/ToolResult/id").and_then(Value::as_str) == Some("write-receipt")
                })
            })
        }),
        "the local write succeeded, but its result was lost"
    );

    std::fs::write(&file, "change made after the failure\n").unwrap();
    let resumed = run("--resume", "Was the earlier write completed?");
    assert!(resumed.status.success(), "{}", stderr(&resumed));
    assert_eq!(stdout(&resumed).trim(), "The earlier write succeeded.");
    let requests = received(rx, server);
    assert_eq!(requests.len(), 4);
    assert!(
        request_texts(&requests[3])
            .iter()
            .any(|text| text == "Original answer.")
    );
    let replay = request_body(&requests[3]);
    let rows = replay["messages"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .filter(
                |row| row.pointer("/tool_calls/0/id").and_then(Value::as_str)
                    == Some("write-receipt")
            )
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["role"] == "tool" && row["tool_call_id"] == "write-receipt")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "change made after the failure\n"
    );
}

#[test]
fn chat_cutoff_reissues_whole_tool_batches_without_replaying_side_effects() {
    for stream in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let protected = dir.path().join("keep.html");
        std::fs::write(&protected, "original\n").unwrap();
        let page = "<!doctype html><title>New page</title>\n";
        let whole = |id: &str, file: &str, s: &str| {
            chat_cut_write(id, &json!({"file_path":file, "content":s}).to_string())
        };
        let (url, rx, handle) = fixture(vec![
            chat_cut_reply(
                vec![whole("prior", "already-done.html", "first turn")],
                "tool_calls",
                stream,
            ),
            chat_cut_reply(
                vec![
                    whole("discard-first", "keep.html", "incorrect"),
                    chat_cut_write(
                        "discard-tail",
                        r#"{"file_path":"index.html","content":"<half"#,
                    ),
                ],
                "length",
                stream,
            ),
            chat_cut_reply(
                vec![whole("reissued", "index.html", page)],
                "tool_calls",
                stream,
            ),
            if stream {
                Reply::sse(text_frame("COMPLETE"))
            } else {
                Reply::ok(response("COMPLETE"))
            },
        ]);
        let legacy = dir.path().join("legacy");
        let mut args = vec![
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "--max-turns",
            "3",
            "--permission-mode",
            "acceptEdits",
            "--tools",
            "Write",
            "--effort",
            "high",
        ];
        if stream {
            args.extend(["--verbose", "--output-format", "stream-json"]);
        }
        args.extend(["-p", "write index.html"]);
        let out = cli_raw(
            dir.path(),
            &args,
            &[
                ("CLAUDE_CONFIG_DIR", legacy.to_str().unwrap()),
                ("CODENESS_MAX_RETRIES", "0"),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
                ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "0"),
            ],
        );
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(stdout(&out).contains("COMPLETE"));
        assert_eq!(std::fs::read_to_string(protected).unwrap(), "original\n");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("already-done.html")).unwrap(),
            "first turn"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("index.html")).unwrap(),
            page
        );
        let requests = received(rx, handle);
        assert_eq!(requests.len(), 4);
        let retry = request_body(&requests[2]);
        assert!(
            retry["messages"]
                .to_string()
                .contains("Reissue the required calls")
        );
        for raw in &requests {
            let body = request_body(raw);
            assert_eq!(body["reasoning_effort"], "high");
            let history = body["messages"].to_string();
            assert!(!history.contains("discard-first") && !history.contains("discard-tail"));
        }
        let final_body = request_body(&requests[3]);
        let ids: Vec<_> = final_body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.get("tool_call_id")?.as_str())
            .collect();
        assert_eq!(ids, ["prior", "reissued"]);
    }
}

#[test]
fn chat_cutoff_is_bounded_without_committing_or_consuming_max_turns() {
    for stream in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.html");
        std::fs::write(&file, "existing page").unwrap();
        let (url, rx, handle) = fixture(
            (0..4)
                .map(|_| {
                    chat_cut_reply(
                        vec![chat_cut_write(
                            "cut",
                            r#"{"file_path":"index.html","content":"incomplete"#,
                        )],
                        "length",
                        stream,
                    )
                })
                .collect(),
        );
        let legacy = dir.path().join("legacy");
        let mut args = vec![
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "--max-turns",
            "1",
            "--permission-mode",
            "acceptEdits",
            "--tools",
            "Write",
        ];
        if stream {
            args.extend(["--verbose", "--output-format", "stream-json"]);
        }
        args.extend(["-p", "update the page"]);
        let out = cli_raw(
            dir.path(),
            &args,
            &[
                ("CLAUDE_CONFIG_DIR", legacy.to_str().unwrap()),
                ("CODENESS_MAX_RETRIES", "0"),
                ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "15000"),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ],
        );
        assert!(!out.status.success());
        let log = format!("{}{}", stdout(&out), stderr(&out));
        assert!(
            log.contains("15000 output token maximum")
                && log.contains("No tools from that batch ran"),
            "{log}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "existing page");
        let requests = received(rx, handle);
        assert_eq!(requests.len(), 4);
        for request in requests {
            assert_eq!(request_body(&request)["max_tokens"], 15_000);
        }
        if stream {
            let lines: Vec<Value> = stdout(&out)
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            let results: Vec<_> = lines.iter().filter(|v| v["type"] == "result").collect();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0]["is_error"], true);
        }
    }
}
