//! E2E r124 — WebFetch against a plaintext loopback HTTP server.
//!
//! Round 123 recorded three gates that made this fixture impossible
//! (`docs/rust-rewrite/E2E_R123.md` §"BLOCKED — WebFetch cannot be driven
//! against 127.0.0.1"):
//!
//! 1. the domain preflight was hard-coded on (`rust/tools/mod.rs:2290` passed
//!    the literal `false` as `skip_preflight`, and nothing read
//!    `skipWebFetchPreflight`);
//! 2. `http:` was always upgraded to `https:` (`WebConfig` default), so a
//!    plaintext loopback server could never be reached;
//! 3. consequently no loopback fixture existed.
//!
//! This file drives the real binary (`env!("CARGO_BIN_EXE_claudex")`) against
//! both a Messages mock and a page server on ephemeral `127.0.0.1` ports. The
//! positive fixture writes `{"skipWebFetchPreflight": true}` into the child's
//! settings file and sets the Rust-only plaintext seam
//! (`CLAUDEX_WEB_FETCH_UPGRADE_HTTP_TO_HTTPS=0`), then asserts on the SECOND
//! Messages request — the one carrying the `tool_result`.
//!
//! Hermeticity: fake credentials only; every server is loopback; `HTTPS_PROXY`
//! points at a loopback sink that closes without a response, so a regression in
//! the preflight wiring cannot reach `api.anthropic.com`. `NO_PROXY` keeps the
//! loopback API/page endpoints direct.
//!
//! Legacy semantics pinned here:
//! * `skipWebFetchPreflight` is an optional boolean
//!   (`src/utils/settings/types.ts:683-688`); `true` skips the check
//!   (`src/tools/WebFetchTool/utils.ts:386-398`).
//! * a successful WebFetch `tool_result` is `{type, tool_use_id, content}`
//!   with `content` a STRING and no `is_error` key
//!   (`WebFetchTool.ts` `mapToolResultToToolResultBlockParam`, `:300-307`).
//! * the fetched body is what the tool returns when no secondary model is
//!   installed (the port's documented `None => truncated` arm,
//!   `rust/tools/web_fetch.rs:1065-1071`).

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const PAGE_MARKER: &str = "r124-webfetch-loopback-body";

// ---------------------------------------------------------------------------
// Loopback Messages endpoint
// ---------------------------------------------------------------------------

struct Reply {
    body: String,
}

impl Reply {
    fn json(body: impl Into<String>) -> Self {
        Self { body: body.into() }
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

fn mock_messages(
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
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut socket = loop {
                match listener.accept() {
                    Ok((connection, _)) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            let (head, body_text) = read_request(&mut socket);
            let mut headers = Vec::new();
            for line in head.lines().skip(1) {
                if let Some((name, value)) = line.split_once(':') {
                    headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                }
            }
            let body = serde_json::from_str(&body_text).unwrap_or_else(|error| {
                panic!("the CLI sent a body that is not JSON ({error}): {body_text:.300}")
            });
            captured.push(Captured {
                request_line: head.lines().next().unwrap_or_default().to_owned(),
                headers,
                body,
            });
            write_http(&mut socket, "application/json", reply.body.as_bytes());
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

// ---------------------------------------------------------------------------
// Plaintext page server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PageRequest {
    request_line: String,
    headers: Vec<(String, String)>,
}

impl PageRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Serve exactly one plaintext HTTP request, then stop. The receiver yields the
/// request so the fixture can prove the real fetcher made it.
fn page_server(
    body: &'static str,
) -> (String, mpsc::Receiver<PageRequest>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("page server binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut socket = loop {
            match listener.accept() {
                Ok((connection, _)) => break connection,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("page server accept: {error}"),
            }
        };
        let (head, _) = read_request(&mut socket);
        let mut headers = Vec::new();
        for line in head.lines().skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
        }
        let request = PageRequest {
            request_line: head.lines().next().unwrap_or_default().to_owned(),
            headers,
        };
        write_http(&mut socket, "text/plain", body.as_bytes());
        let _ = sender.send(request);
    });
    (address, receiver, handle)
}

/// A loopback listener that must never see a connection. Used by the negative
/// fixture to prove the refusing preflight gate ran before the page fetch.
struct PageProbe {
    address: String,
    listener: TcpListener,
}

impl PageProbe {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        Self { address, listener }
    }

    fn assert_untouched(&self) {
        assert!(
            self.listener.accept().is_err(),
            "the page was fetched even though the preflight gate refused"
        );
    }
}

// ---------------------------------------------------------------------------
// Loopback HTTPS proxy sink
// ---------------------------------------------------------------------------

/// Accepts and immediately closes every connection. Pointing `HTTPS_PROXY` at
/// it keeps a preflight regression on loopback: the domain check fails fast
/// instead of reaching `api.anthropic.com`.
struct ProxySink {
    address: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ProxySink {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if thread_stop.load(Ordering::SeqCst) || Instant::now() > deadline {
                    break;
                }
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut buffer = [0u8; 1024];
                        let _ = socket.read(&mut buffer);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for ProxySink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP plumbing
// ---------------------------------------------------------------------------

fn read_request(socket: &mut TcpStream) -> (String, String) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).expect("reads the request");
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
        let count = socket.read(&mut chunk).expect("reads the body");
        assert!(count > 0, "request body truncated mid-read");
        data.extend_from_slice(&chunk[..count]);
    }
    (
        head,
        String::from_utf8_lossy(&data[header_end..header_end + length]).to_string(),
    )
}

fn write_http(socket: &mut TcpStream, content_type: &str, payload: &[u8]) {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    )
    .unwrap();
    socket.write_all(payload).unwrap();
    socket.flush().unwrap();
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

// ---------------------------------------------------------------------------
// CLI plumbing
// ---------------------------------------------------------------------------

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("e2e-r124")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

fn cli(
    work: &Path,
    config: &Path,
    legacy_config: &Path,
    base_url: &str,
    proxy: &str,
    settings: Option<&str>,
    prompt: &str,
) -> std::process::Output {
    std::fs::create_dir_all(config).unwrap();
    std::fs::create_dir_all(legacy_config).unwrap();
    if let Some(settings) = settings {
        std::fs::write(config.join("settings.json"), settings).unwrap();
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(work)
        .env("CLAUDEX_CONFIG_DIR", config)
        .env("CLAUDE_CONFIG_DIR", legacy_config)
        .env("CLAUDEX_API_KEY", "r124-e2e-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env("CLAUDEX_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        // Rust-only plaintext-loopback seam (not a legacy setting).
        .env("CLAUDEX_WEB_FETCH_UPGRADE_HTTP_TO_HTTPS", "0")
        // A preflight regression must fail on loopback, never on the internet.
        .env("HTTPS_PROXY", proxy)
        .env("https_proxy", proxy)
        .env("HTTP_PROXY", proxy)
        .env("http_proxy", proxy)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--no-session-persistence",
            "--tools",
            "WebFetch",
            "--allowed-tools",
            "WebFetch",
            "-p",
            prompt,
        ]);
    command.output().expect("the claudex binary runs")
}

fn assistant(content: Value, stop_reason: &str) -> Value {
    json!({
        "id": "msg_r124", "type": "message", "role": "assistant", "model": "r124-model",
        "content": content,
        "stop_reason": stop_reason,
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

fn take<T>(receiver: mpsc::Receiver<T>) -> T {
    receiver
        .recv_timeout(Duration::from_secs(120))
        .expect("the fixture server never received a request")
}

fn tool_result_block(body: &Value) -> (String, Value) {
    body["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("messages must be an array: {body}"))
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
        .unwrap_or_else(|| panic!("no tool_result block was sent back: {body}"))
}

// ---------------------------------------------------------------------------
// Positive fixture
// ---------------------------------------------------------------------------

#[test]
fn webfetch_fetches_plaintext_loopback_with_the_preflight_skipped() {
    let work = scratch("webfetch-loopback/work");
    let config = scratch("webfetch-loopback/config");
    let legacy_config = scratch("webfetch-loopback/legacy-config");
    let (page_url, page_rx, page_handle) = page_server(PAGE_MARKER);
    let proxy = ProxySink::new();

    let (api_url, api_rx, api_handle) = mock_messages(vec![
        Reply::json(
            assistant(
                json!([{
                    "type": "tool_use",
                    "id": "toolu_r124_webfetch_1",
                    "name": "WebFetch",
                    "input": {"url": format!("{page_url}/page"), "prompt": "what does it say?"}
                }]),
                "tool_use",
            )
            .to_string(),
        ),
        Reply::json(
            assistant(
                json!([{"type": "text", "text": "the page was read"}]),
                "end_turn",
            )
            .to_string(),
        ),
    ]);

    let output = cli(
        &work,
        &config,
        &legacy_config,
        &api_url,
        &proxy.address,
        Some(r#"{"skipWebFetchPreflight": true}"#),
        "fetch the loopback page",
    );
    let requests = take(api_rx);
    api_handle.join().unwrap();
    let page = take(page_rx);
    page_handle.join().unwrap();

    assert!(
        output.status.success(),
        "the tool loop did not complete: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // (a) The page was really fetched over plaintext HTTP: the real binary's
    // request reached the loopback server. `page_server` answers only after a
    // complete request line + headers arrived.
    assert_eq!(
        page.request_line, "GET /page HTTP/1.1",
        "the fetcher must send a GET to the loopback path"
    );
    assert_eq!(
        page.header("accept"),
        Some("text/markdown, text/html, */*"),
        "legacy's Accept header (utils.ts:278-281)"
    );
    assert!(
        page.header("user-agent")
            .is_some_and(|value| value.starts_with("claudex/")),
        "the real WebFetch client sent the request, got {:?}",
        page.header("user-agent")
    );

    assert_eq!(requests.len(), 2, "one tool round trip is two requests");
    assert!(
        requests[1].request_line.starts_with("POST /v1/messages"),
        "unexpected request line {:?}",
        requests[1].request_line
    );
    assert_eq!(
        requests[1].header("x-api-key"),
        Some("r124-e2e-fixture-key"),
        "both requests carry the fake configured key"
    );

    let second = &requests[1].body;

    // The assistant's tool_use is replayed unchanged.
    let replay = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .find(|block| block["type"] == "tool_use")
        .unwrap_or_else(|| panic!("the assistant tool_use was never replayed: {second}"));
    assert_eq!(replay["id"], "toolu_r124_webfetch_1");
    assert_eq!(replay["name"], "WebFetch");
    assert_eq!(replay["input"]["prompt"], "what does it say?");
    assert_eq!(replay["input"]["url"], format!("{page_url}/page"));

    // (c) Legacy's tool-result shape: a plain string `content`, paired by id,
    // and NO `is_error` key on success (`WebFetchTool.ts` mapper).
    let (role, result) = tool_result_block(second);
    assert_eq!(role, "user", "a tool_result is delivered in a user message");
    assert_eq!(result["tool_use_id"], "toolu_r124_webfetch_1");
    assert_eq!(
        result["content"], PAGE_MARKER,
        "the tool_result carries the real page body"
    );
    assert_eq!(
        result["content"].as_str().map(str::len),
        Some(PAGE_MARKER.len())
    );
    assert!(
        result.get("is_error").is_none(),
        "legacy's WebFetch success mapper omits is_error: {result}"
    );

    let printed = String::from_utf8_lossy(&output.stdout).to_string();
    let envelope: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {printed:.300}")
    });
    assert_eq!(envelope["result"], "the page was read");
    assert_eq!(envelope["is_error"], false);
}

// ---------------------------------------------------------------------------
// Negative fixture
// ---------------------------------------------------------------------------

/// With `skipWebFetchPreflight` absent (legacy's default), the domain gate is
/// consulted BEFORE the page fetch. The gate here is the production
/// `AnthropicDomainGate`; `HTTPS_PROXY` points at a loopback sink, so the check
/// fails without any real egress, and the page listener must stay untouched.
#[test]
fn with_the_preflight_enabled_the_gate_refuses_before_the_page_fetch() {
    let work = scratch("webfetch-preflight/work");
    let config = scratch("webfetch-preflight/config");
    let legacy_config = scratch("webfetch-preflight/legacy-config");
    let page = PageProbe::new();
    let proxy = ProxySink::new();

    let (api_url, api_rx, api_handle) = mock_messages(vec![
        Reply::json(
            assistant(
                json!([{
                    "type": "tool_use",
                    "id": "toolu_r124_webfetch_2",
                    "name": "WebFetch",
                    "input": {"url": format!("{}/blocked", page.address), "prompt": "read it"}
                }]),
                "tool_use",
            )
            .to_string(),
        ),
        Reply::json(
            assistant(
                json!([{"type": "text", "text": "the fetch was refused"}]),
                "end_turn",
            )
            .to_string(),
        ),
    ]);

    let output = cli(
        &work,
        &config,
        &legacy_config,
        &api_url,
        &proxy.address,
        None,
        "try the loopback page",
    );
    let requests = take(api_rx);
    api_handle.join().unwrap();

    assert!(
        output.status.success(),
        "a refused tool call must not fail the run: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "the loop still reports the refusal back");

    let (_, result) = tool_result_block(&requests[1].body);
    assert_eq!(result["tool_use_id"], "toolu_r124_webfetch_2");
    assert_eq!(
        result["is_error"],
        json!(true),
        "a failed preflight reaches the model as an error result: {result}"
    );
    assert_eq!(
        result["content"],
        json!(
            "Unable to verify if domain 127.0.0.1 is safe to fetch. This may be due to network restrictions or enterprise security policies blocking claude.ai."
        ),
        "legacy's DomainCheckFailedError text (utils.ts:28-34)"
    );

    page.assert_untouched();

    let printed = String::from_utf8_lossy(&output.stdout).to_string();
    let envelope: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {printed:.300}")
    });
    assert_eq!(envelope["result"], "the fetch was refused");
    assert_eq!(envelope["is_error"], false);
}
