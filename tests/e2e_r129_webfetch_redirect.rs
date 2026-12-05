//! E2E r129 — the WebFetch REDIRECT family against loopback.
//!
//! Round 123 recorded this family as unobservable
//! (`docs/rust-rewrite/E2E_R123.md` §"BLOCKED — WebFetch cannot be driven
//! against 127.0.0.1"): a cross-host hop needs a second hostname, and the
//! preflight/upgrade gates blocked plaintext loopback in any case. Round 124
//! closed those gates (`skipWebFetchPreflight` is honoured,
//! `CODENESS_WEB_FETCH_UPGRADE_HTTP_TO_HTTPS=0` is a Rust-only test seam), and
//! this file drives the real binary (`env!("CARGO_BIN_EXE_codeness")`) through
//! the redirect matrix on ephemeral loopback ports.
//!
//! Legacy rules pinned here (`src/tools/WebFetchTool/utils.ts`,
//! `src/tools/WebFetchTool/WebFetchTool.ts`):
//!
//! * at most 10 followed hops: `if (depth > MAX_REDIRECTS)` throws
//!   ``Too many redirects (exceeded ${MAX_REDIRECTS})`` (`utils.ts:121-125`,
//!   `:262-270`); the 11th response is read but never followed.
//! * a redirect is followed only when scheme, port and host (after stripping a
//!   leading `www.`) all match (`isPermittedRedirect`, `utils.ts:212-243`).
//! * the target is resolved against the already-upgraded request URL
//!   (`new URL(redirectLocation, url)`, `utils.ts:294-295`); the `http:` to
//!   `https:` upgrade runs once, on the submitted URL (`utils.ts:375-379`).
//! * a non-permitted hop returns a successful tool result carrying
//!   `REDIRECT DETECTED: The URL redirects to a different host.` with the
//!   original URL, resolved redirect URL, status line and a retry recipe
//!   (`WebFetchTool.ts:217-249`). Status labels are
//!   `301 Moved Permanently`, `308 Permanent Redirect`,
//!   `307 Temporary Redirect`, otherwise `Found` (`:218-225`).
//! * a thrown fetch error reaches the model as `is_error: true` with the
//!   error's own text (`src/services/tools/toolExecution.ts:402`; the port's
//!   `ToolResult::failure`, `rust/tools/mod.rs:379-388`).
//!
//! Hermeticity: fake credentials, every listener on loopback, ephemeral ports.
//! `HTTPS_PROXY`/`HTTP_PROXY` point at a loopback sink that closes without an
//! answer, so a preflight regression fails on loopback instead of reaching
//! `api.anthropic.com`; `NO_PROXY` keeps the API and page endpoints direct.
//! `localhost` is asserted to resolve only to loopback before the cross-host
//! case relies on it.

use std::{
    io::{Read, Write},
    net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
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
            let Some(mut socket) = accept_before(&listener, deadline) else {
                break;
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
    fn path(&self) -> &str {
        self.request_line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

struct PageReply {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl PageReply {
    fn text(body: &str) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![(
                "content-type".to_owned(),
                "text/plain; charset=utf-8".to_owned(),
            )],
            body: body.as_bytes().to_vec(),
        }
    }

    fn redirect(status: u16, reason: &'static str, location: impl Into<String>) -> Self {
        Self {
            status,
            reason,
            headers: vec![("location".to_owned(), location.into())],
            body: Vec::new(),
        }
    }
}

/// Serve exactly `expected` plaintext HTTP requests, then stop. The receiver
/// yields every request so the fixture can prove which hops the real fetcher
/// made. `respond` receives the request path and the port the server bound, so
/// a fixture can build absolute `Location` headers.
fn page_server<F>(
    expected: usize,
    respond: F,
) -> (
    u16,
    mpsc::Receiver<Vec<PageRequest>>,
    thread::JoinHandle<()>,
)
where
    F: Fn(&str, u16) -> PageReply + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("page server binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut requests = Vec::new();
        while requests.len() < expected {
            let Some(mut socket) = accept_before(&listener, deadline) else {
                break;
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
            let reply = respond(request.path(), port);
            requests.push(request);
            write_reply(&mut socket, reply);
        }
        let _ = sender.send(requests);
    });
    (port, receiver, handle)
}

fn accept_before(listener: &TcpListener, deadline: Instant) -> Option<TcpStream> {
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Some(stream),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("page server accept: {error}"),
        }
    }
}

fn write_reply(socket: &mut TcpStream, reply: PageReply) {
    let mut head = format!("HTTP/1.1 {} {}\r\n", reply.status, reply.reason);
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        reply.body.len()
    ));
    socket.write_all(head.as_bytes()).unwrap();
    socket.write_all(&reply.body).unwrap();
    socket.flush().unwrap();
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

/// A loopback listener that must never see a connection. Used to prove a
/// reported cross-host redirect was not followed even though the target
/// (`localhost:<port>`) resolves to loopback.
struct LoopbackProbe {
    listener: Option<TcpListener>,
    detail: String,
}

impl LoopbackProbe {
    /// `localhost` resolves to `::1` and `127.0.0.1` here; the page server
    /// already owns `127.0.0.1:<port>`, so this binds `::1:<port>` when the
    /// name resolves there. The assertion that the name is loopback-only is
    /// made in the cross-host test.
    fn for_localhost(port: u16) -> Self {
        let addresses: Vec<SocketAddr> = ("localhost", port)
            .to_socket_addrs()
            .map(|addresses| addresses.collect())
            .unwrap_or_default();
        let wants_ipv6 = addresses
            .iter()
            .any(|address| address.is_ipv6() && address.ip().is_loopback());
        if !wants_ipv6 {
            return Self {
                listener: None,
                detail: format!("localhost did not resolve to ::1 (addresses={addresses:?})"),
            };
        }
        match TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
            Ok(listener) => {
                listener.set_nonblocking(true).unwrap();
                Self {
                    listener: Some(listener),
                    detail: format!("::1:{port} probe"),
                }
            }
            Err(error) => Self {
                listener: None,
                detail: format!("could not bind ::1:{port}: {error}"),
            },
        }
    }

    fn assert_untouched(&self) {
        if let Some(listener) = &self.listener {
            assert!(
                listener.accept().is_err(),
                "the reported redirect target was followed: {} received a connection",
                self.detail
            );
        }
    }
}

/// Accepts one TCP connection, records the first bytes the client sends and
/// closes. Used by the upgrade-on case: a plaintext URL must be requested as
/// TLS before any redirect logic runs.
fn tls_probe() -> (u16, mpsc::Receiver<Vec<u8>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        // A Windows host can race a port scanner or an aborted loopback connect
        // onto the ephemeral port before the CLI does. That connection reads 0
        // bytes; ignoring it keeps the probe waiting for the real TLS bytes
        // instead of failing the test on an interloper.
        loop {
            let Some(mut socket) = accept_before(&listener, deadline) else {
                return;
            };
            // The listener is nonblocking; accepted sockets inherit that mode
            // on Windows. Without this, `read` returns WouldBlock immediately,
            // the probe drops the CLI's real connection, and the client sees
            // WSAECONNABORTED before its ClientHello is read.
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buffer = [0u8; 512];
            let first = socket.read(&mut buffer).unwrap_or(0);
            if first == 0 {
                continue;
            }
            let _ = sender.send(buffer[..first].to_vec());
            return;
        }
    });
    (port, receiver, handle)
}

// ---------------------------------------------------------------------------
// Loopback proxy sink
// ---------------------------------------------------------------------------

/// Accepts and immediately closes every connection. Pointing the proxy
/// variables at it keeps a preflight regression on loopback: the domain check
/// fails fast instead of reaching `api.anthropic.com`.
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
    let path = std::env::temp_dir()
        .join("codeness-e2e-r129-webfetch")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under the temp dir");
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
    upgrade_http_to_https: &str,
) -> std::process::Output {
    std::fs::create_dir_all(config).unwrap();
    std::fs::create_dir_all(legacy_config).unwrap();
    if let Some(settings) = settings {
        std::fs::write(config.join("settings.json"), settings).unwrap();
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(work)
        .env("CODENESS_CONFIG_DIR", config)
        .env("CLAUDE_CONFIG_DIR", legacy_config)
        .env("CODENESS_API_KEY", "r129-e2e-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        // Rust-only plaintext-loopback seam (not a legacy setting).
        .env(
            "CODENESS_WEB_FETCH_UPGRADE_HTTP_TO_HTTPS",
            upgrade_http_to_https,
        )
        // A preflight regression must fail on loopback, never on the internet.
        .env("HTTPS_PROXY", proxy)
        .env("https_proxy", proxy)
        .env("HTTP_PROXY", proxy)
        .env("http_proxy", proxy)
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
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
    command.output().expect("the codeness binary runs")
}

fn assistant(content: Value, stop_reason: &str) -> Value {
    json!({
        "id": "msg_r129", "type": "message", "role": "assistant", "model": "r129-model",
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

/// Run the real binary against a fresh Messages mock whose first reply asks
/// for one WebFetch of `url`. The settings file skips the preflight for every
/// case (the preflight itself is pinned by `tests/e2e_r124_webfetch.rs`).
fn run_webfetch(
    tag: &str,
    url: &str,
    prompt: &str,
    upgrade_http_to_https: &str,
) -> (std::process::Output, Vec<Captured>) {
    let root = scratch(tag);
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let config = root.join("config");
    let legacy_config = root.join("legacy-config");
    let proxy = ProxySink::new();

    let (api_url, api_rx, api_handle) = mock_messages(vec![
        Reply::json(
            assistant(
                json!([{
                    "type": "tool_use",
                    "id": "toolu_r129_webfetch_1",
                    "name": "WebFetch",
                    "input": {"url": url, "prompt": prompt}
                }]),
                "tool_use",
            )
            .to_string(),
        ),
        Reply::json(
            assistant(
                json!([{"type": "text", "text": "the redirect round trip finished"}]),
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
        prompt,
        upgrade_http_to_https,
    );
    let requests = take(api_rx);
    api_handle.join().unwrap();
    (output, requests)
}

fn assert_run_succeeded(output: &std::process::Output, requests: &[Captured]) {
    assert!(
        output.status.success(),
        "the tool loop did not complete: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2, "one WebFetch round trip is two requests");
    assert!(
        requests[1].request_line.starts_with("POST /v1/messages"),
        "unexpected request line {:?}",
        requests[1].request_line
    );
    assert_eq!(
        requests[1].header("x-api-key"),
        Some("r129-e2e-fixture-key"),
        "both requests carry the fake configured key"
    );
}

fn legacy_redirect_message(
    original: &str,
    redirect: &str,
    status: u16,
    status_text: &str,
    prompt: &str,
) -> String {
    format!(
        "REDIRECT DETECTED: The URL redirects to a different host.\n\nOriginal URL: {original}\nRedirect URL: {redirect}\nStatus: {status} {status_text}\n\nTo complete your request, I need to fetch content from the redirected URL. Please use WebFetch again with these parameters:\n- url: \"{redirect}\"\n- prompt: \"{prompt}\""
    )
}

// ---------------------------------------------------------------------------
// 1. Same-host redirect — followed, the final body is the tool result
// ---------------------------------------------------------------------------

#[test]
fn same_host_relative_redirect_is_followed_to_the_final_body() {
    const FINAL: &str = "r129-same-host-final-body";
    let (port, page_rx, page_handle) = page_server(2, |path, _port| match path {
        "/start" => PageReply::redirect(302, "Found", "/final"),
        "/final" => PageReply::text(FINAL),
        other => panic!("unexpected path {other}"),
    });

    let url = format!("http://127.0.0.1:{port}/start");
    let (output, requests) = run_webfetch("same-host", &url, "summarize the redirect target", "0");
    assert_run_succeeded(&output, &requests);
    let pages = take(page_rx);
    page_handle.join().unwrap();

    let paths: Vec<&str> = pages.iter().map(PageRequest::path).collect();
    assert_eq!(
        paths,
        ["/start", "/final"],
        "legacy follows a same-host hop (utils.ts:212-243, :297-304)"
    );
    assert_eq!(
        pages[1].header("host"),
        Some(format!("127.0.0.1:{port}").as_str()),
        "the follow keeps the same origin"
    );

    // A followed redirect surfaces the final page, never the redirect text.
    let (role, result) = tool_result_block(&requests[1].body);
    assert_eq!(role, "user");
    assert_eq!(result["tool_use_id"], "toolu_r129_webfetch_1");
    assert_eq!(result["content"], FINAL);
    assert!(
        result.get("is_error").is_none(),
        "legacy's success mapper omits is_error: {result}"
    );

    let printed = String::from_utf8_lossy(&output.stdout).to_string();
    let envelope: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {printed:.300}")
    });
    assert_eq!(envelope["result"], "the redirect round trip finished");
    assert_eq!(envelope["is_error"], false);
}

// ---------------------------------------------------------------------------
// 2. Cross-host redirect 127.0.0.1 -> localhost — reported, not followed
// ---------------------------------------------------------------------------

#[test]
fn cross_host_redirect_to_localhost_is_reported_not_followed() {
    let (port, page_rx, page_handle) = page_server(1, |_path, port| {
        PageReply::redirect(
            301,
            "Moved Permanently",
            format!("http://localhost:{port}/target"),
        )
    });

    // The redirect target really is loopback, so refusing it is a hostname
    // decision (`isPermittedRedirect`), not an unreachable-host accident.
    let addresses: Vec<SocketAddr> = ("localhost", port)
        .to_socket_addrs()
        .expect("localhost resolves")
        .collect();
    assert!(
        !addresses.is_empty() && addresses.iter().all(|address| address.ip().is_loopback()),
        "the cross-host target must resolve to loopback: {addresses:?}"
    );
    let probe = LoopbackProbe::for_localhost(port);

    let url = format!("http://127.0.0.1:{port}/start");
    let prompt = "read the target page";
    let (output, requests) = run_webfetch("cross-host", &url, prompt, "0");
    assert_run_succeeded(&output, &requests);
    let pages = take(page_rx);
    page_handle.join().unwrap();
    probe.assert_untouched();

    assert_eq!(pages.len(), 1, "a reported redirect is never followed");
    assert_eq!(pages[0].path(), "/start");

    let redirect = format!("http://localhost:{port}/target");
    let (role, result) = tool_result_block(&requests[1].body);
    assert_eq!(role, "user");
    assert_eq!(result["tool_use_id"], "toolu_r129_webfetch_1");
    assert_eq!(
        result["content"],
        legacy_redirect_message(&url, &redirect, 301, "Moved Permanently", prompt),
        "legacy's REDIRECT DETECTED text (WebFetchTool.ts:227-235)"
    );
    assert!(
        result.get("is_error").is_none(),
        "a reported redirect is a successful tool result: {result}"
    );

    let printed = String::from_utf8_lossy(&output.stdout).to_string();
    let envelope: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {printed:.300}")
    });
    assert_eq!(envelope["result"], "the redirect round trip finished");
}

// ---------------------------------------------------------------------------
// 2b. A permitted hop before a cross-host hop — the report names that hop
// ---------------------------------------------------------------------------

/// `getWithPermittedRedirects` recurses with the redirect URL as `url`
/// (`utils.ts:299-304`) and reports `originalUrl: url` from the current call
/// (`:307-311`), so a chain's cross-host report names the last permitted hop,
/// not the submitted URL.
#[test]
fn a_cross_host_hop_after_a_permitted_hop_reports_that_hop_as_the_original() {
    let (port, page_rx, page_handle) = page_server(2, |path, port| match path {
        "/first" => PageReply::redirect(302, "Found", "/second"),
        "/second" => PageReply::redirect(
            301,
            "Moved Permanently",
            format!("http://localhost:{port}/third"),
        ),
        other => panic!("unexpected path {other}"),
    });
    let probe = LoopbackProbe::for_localhost(port);

    let url = format!("http://127.0.0.1:{port}/first");
    let prompt = "follow one hop then report";
    let (output, requests) = run_webfetch("mixed-chain", &url, prompt, "0");
    assert_run_succeeded(&output, &requests);
    let pages = take(page_rx);
    page_handle.join().unwrap();
    probe.assert_untouched();

    let paths: Vec<&str> = pages.iter().map(PageRequest::path).collect();
    assert_eq!(paths, ["/first", "/second"]);

    let current = format!("http://127.0.0.1:{port}/second");
    let redirect = format!("http://localhost:{port}/third");
    let (_, result) = tool_result_block(&requests[1].body);
    assert_eq!(
        result["content"],
        legacy_redirect_message(&current, &redirect, 301, "Moved Permanently", prompt),
        "the report's Original URL is the hop that redirected (utils.ts:307-311)"
    );
    assert!(result.get("is_error").is_none(), "{result}");
}

// ---------------------------------------------------------------------------
// 3. Too many redirects — 11 responses, the 11th is not followed
// ---------------------------------------------------------------------------

#[test]
fn eleven_same_host_hops_fail_with_legacys_redirect_cap_message() {
    let (port, page_rx, page_handle) = page_server(11, |path, _port| {
        let hop: usize = path
            .strip_prefix("/hop/")
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| panic!("unexpected path {path}"));
        PageReply::redirect(301, "Moved Permanently", format!("/hop/{}", hop + 1))
    });

    let url = format!("http://127.0.0.1:{port}/hop/0");
    let (output, requests) = run_webfetch("too-many", &url, "keep going", "0");
    assert_run_succeeded(&output, &requests);
    let pages = take(page_rx);
    page_handle.join().unwrap();

    let paths: Vec<&str> = pages.iter().map(PageRequest::path).collect();
    let expected: Vec<String> = (0..11).map(|hop| format!("/hop/{hop}")).collect();
    assert_eq!(
        paths,
        expected.iter().map(String::as_str).collect::<Vec<_>>(),
        "legacy reads 11 redirects and bails before the 12th (depth > 10)"
    );

    let (_, result) = tool_result_block(&requests[1].body);
    assert_eq!(result["tool_use_id"], "toolu_r129_webfetch_1");
    assert_eq!(
        result["is_error"],
        json!(true),
        "a fetch error reaches the model as an error result: {result}"
    );
    assert_eq!(
        result["content"],
        json!("Too many redirects (exceeded 10)"),
        "legacy's exact cap message (utils.ts:268-270)"
    );

    let printed = String::from_utf8_lossy(&output.stdout).to_string();
    let envelope: Value = serde_json::from_str(printed.trim()).unwrap_or_else(|error| {
        panic!("stdout was not one JSON document ({error}): {printed:.300}")
    });
    assert_eq!(envelope["result"], "the redirect round trip finished");
    assert_eq!(envelope["is_error"], false);
}

// ---------------------------------------------------------------------------
// 4. Absolute http: Location under the plaintext seam — followed
// ---------------------------------------------------------------------------

#[test]
fn an_absolute_http_location_is_followed_under_the_plaintext_seam() {
    const FINAL: &str = "r129-absolute-http-final-body";
    let (port, page_rx, page_handle) = page_server(2, |path, port| match path {
        "/start" => PageReply::redirect(
            308,
            "Permanent Redirect",
            format!("http://127.0.0.1:{port}/final"),
        ),
        "/final" => PageReply::text(FINAL),
        other => panic!("unexpected path {other}"),
    });

    let url = format!("http://127.0.0.1:{port}/start");
    let (output, requests) = run_webfetch("absolute-http", &url, "read the absolute hop", "0");
    assert_run_succeeded(&output, &requests);
    let pages = take(page_rx);
    page_handle.join().unwrap();

    let paths: Vec<&str> = pages.iter().map(PageRequest::path).collect();
    assert_eq!(
        paths,
        ["/start", "/final"],
        "the upgrade runs once, on the submitted URL; a same-scheme absolute `http:` \
         redirect is permitted (utils.ts:220-239, :375-379)"
    );

    let (_, result) = tool_result_block(&requests[1].body);
    assert_eq!(result["content"], FINAL);
    assert!(result.get("is_error").is_none(), "{result}");
}

// ---------------------------------------------------------------------------
// 5. Scheme-changing Location — reported, not followed
// ---------------------------------------------------------------------------

#[test]
fn an_https_location_from_a_plaintext_fetch_is_reported_not_followed() {
    let (port, page_rx, page_handle) = page_server(1, |_path, port| {
        PageReply::redirect(302, "Found", format!("https://127.0.0.1:{port}/final"))
    });

    let url = format!("http://127.0.0.1:{port}/start");
    let prompt = "read the secure page";
    let (output, requests) = run_webfetch("scheme-change", &url, prompt, "0");
    assert_run_succeeded(&output, &requests);
    let pages = take(page_rx);
    page_handle.join().unwrap();

    assert_eq!(
        pages.len(),
        1,
        "a scheme change is reported, never followed"
    );

    let redirect = format!("https://127.0.0.1:{port}/final");
    let (_, result) = tool_result_block(&requests[1].body);
    assert_eq!(
        result["content"],
        legacy_redirect_message(&url, &redirect, 302, "Found", prompt),
        "isPermittedRedirect rejects a protocol change (utils.ts:220-222); 302 maps to Found \
         (WebFetchTool.ts:218-225)"
    );
    assert!(result.get("is_error").is_none(), "{result}");
}

// ---------------------------------------------------------------------------
// 6. Upgrade on — the submission is TLS before any redirect can be served
// ---------------------------------------------------------------------------

/// The mirror of row 4: with the upgrade setting on (legacy's only behaviour,
/// `utils.ts:375-379`) the plaintext submission is rewritten to `https:` and
/// the loopback server sees a TLS handshake, not an HTTP request. That is why
/// an `https:` submission redirected to an `http:` URL cannot be exercised
/// without a loopback TLS server the client would trust; the scheme-change
/// branch itself is pinned by row 5.
#[test]
fn with_the_upgrade_on_the_submission_is_tls_before_redirect_logic() {
    let (port, probe_rx, probe_handle) = tls_probe();

    let url = format!("http://127.0.0.1:{port}/start");
    let (output, requests) = run_webfetch("upgrade-on", &url, "never served", "1");
    assert_run_succeeded(&output, &requests);
    let first_bytes = take(probe_rx);
    probe_handle.join().unwrap();

    let (_, result) = tool_result_block(&requests[1].body);
    assert!(
        first_bytes.len() >= 3,
        "the loopback listener saw no request at all; tool_result={result}; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        first_bytes[0],
        0x16,
        "TLS handshake record type; got {:02x?}",
        &first_bytes[..first_bytes.len().min(8)]
    );
    assert_eq!(
        first_bytes[1],
        0x03,
        "TLS protocol major version; got {:02x?}",
        &first_bytes[..first_bytes.len().min(8)]
    );

    let (_, result) = tool_result_block(&requests[1].body);
    assert_eq!(
        result["is_error"],
        json!(true),
        "the https fetch against a plaintext socket fails: {result}"
    );
    assert_eq!(
        result["content"],
        json!(format!("could not fetch https://127.0.0.1:{port}/start")),
        "the port's fetch context names the upgraded URL (web_fetch.rs:938)"
    );
}
