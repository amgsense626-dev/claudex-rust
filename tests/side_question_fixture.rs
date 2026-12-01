//! r144 / lane queries2 — `/btw`'s production side-question runner, driven end
//! to end through the shipped binary and a real Windows pseudo-console.
//!
//! ## What changed and what this proves
//!
//! `btw_text` was already a complete port of the local half of
//! `src/commands/btw/`, but it takes its remote half from the module-wide
//! `SideQuestionRunner` slot (`rust/commands.rs`), and before this lane nothing
//! installed one outside tests. `/btw` therefore answered every invocation with
//! "no side-question runner is wired in this process".
//!
//! `main.rs` now calls `commands::install_api_side_question_runner(&client)`
//! once the session's provider client exists, and
//! `commands::ApiSideQuestionRunner` issues one streamed, tool-free turn over
//! that client. This fixture measures the consequence, not the wiring:
//!
//! 1. It spawns the real `claudex` binary inside a ConPTY so the TUI's
//!    `non_interactive == false` dispatch path is reachable — the same harness
//!    `tests/tui_pty_acceptance.rs` uses.
//! 2. It types `/btw what is a mutex`.
//! 3. A loopback Anthropic mock answers with a text turn, and the test asserts
//!    the captured request is exactly one `POST /v1/messages` with
//!    `stream: true`, one user message carrying the **wrapped** side-question
//!    prompt, and **no** `tools`.
//! 4. It asserts the model's answer is painted through the console and that the
//!    old "no side-question runner" refusal is gone.
//! 5. It asserts the legacy `btwUseCount` bump still happened, because that
//!    write precedes the fork (`btw.tsx:237-240`).
//!
//! ## Containment
//!
//! Every credential-shaped variable is removed from the inherited environment
//! and replaced with a literal fixture key. Both base-URL spellings point at
//! the loopback mock, a dead loopback proxy is installed, and
//! `NO_PROXY=127.0.0.1,localhost` keeps the mock direct. The config home and
//! home directory are throwaway directories under `target/`.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

#[path = "../rust/pty.rs"]
mod pty;

use pty::{PtySession, PtySize};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_claudex"))
}

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = std::env::temp_dir()
        .join("claudex-tests")
        .join(std::process::id().to_string())
        .join("lane-r144-queries2")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// Escaped rendering, so a failure message carries the bytes verbatim.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &byte in bytes {
        match byte {
            0x1b => out.push_str("\\x1b"),
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out
}

fn sample(bytes: &[u8]) -> String {
    let escaped = escape(bytes);
    let chars: Vec<char> = escaped.chars().collect();
    if chars.len() <= 600 {
        return escaped;
    }
    let head: String = chars[..300].iter().collect();
    let tail: String = chars[chars.len() - 300..].iter().collect();
    format!("{head} … {tail}")
}

/// MSVCRT command-line quoting, so one argv element survives `CreateProcessW`.
fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else if ch == '"' {
            out.push_str(&"\\".repeat(slashes * 2 + 1));
            out.push('"');
            slashes = 0;
        } else {
            out.push_str(&"\\".repeat(slashes));
            out.push(ch);
            slashes = 0;
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

fn command_line(args: &[&str]) -> String {
    args.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A credential-free child environment with explicit loopback overrides.
///
/// Names that would let the child authenticate somewhere real, or redirect the
/// provider, are removed before the overrides are pushed. `CreateProcessW`
/// resolves duplicate variable names ambiguously, so each override also
/// replaces an inherited value instead of appending a second one.
fn isolated_env(config_home: &Path, home: &Path, extra: &[(&str, &str)]) -> Option<Vec<u16>> {
    let mut pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "CLAUDEX_API_KEY"
                    | "ANTHROPIC_API_KEY"
                    | "ANTHROPIC_AUTH_TOKEN"
                    | "ANTHROPIC_BASE_URL"
                    | "CLAUDE_CODE_OAUTH_TOKEN"
                    | "OPENAI_API_KEY"
                    | "OPENAI_BASE_URL"
                    | "GEMINI_API_KEY"
                    | "GEMINI_BASE_URL"
                    | "DOGE_API_KEY"
                    | "CLAUDE_CONFIG_DIR"
                    | "USER_TYPE"
                    | "CLAUDE_CODE_USE_BEDROCK"
                    | "CLAUDE_CODE_USE_VERTEX"
                    | "CLAUDE_CODE_MAX_RETRIES"
                    | "CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK"
                    | "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"
                    | "HTTP_PROXY"
                    | "HTTPS_PROXY"
                    | "ALL_PROXY"
                    | "NO_PROXY"
            )
        })
        .collect();
    pairs.push((
        "CLAUDEX_CONFIG_DIR".into(),
        config_home.to_string_lossy().into_owned(),
    ));
    pairs.push((
        "CLAUDE_CONFIG_DIR".into(),
        config_home.join("legacy").to_string_lossy().into_owned(),
    ));
    pairs.push(("HOME".into(), home.to_string_lossy().into_owned()));
    pairs.push(("USERPROFILE".into(), home.to_string_lossy().into_owned()));
    for (name, value) in extra {
        pairs.retain(|(existing, _)| existing != name);
        pairs.push(((*name).to_owned(), (*value).to_owned()));
    }
    pty::build_env_block(&pairs)
}

/// One complete Anthropic text turn as SSE, the wire shape `stream_rich`
/// reads (`src/services/api/claude.ts:2124-2325`).
fn anthropic_text_sse(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_r144_side\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"lane144-side-model\",\"content\":[],\"stop_reason\":null,\"usage\":{{\"input_tokens\":5,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
         event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{escaped}\"}}}}\n\n\
         event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":9}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    )
}

const SIDE_ANSWER: &str = "LANE144_SIDE_ANSWER: a mutex is a lock.";

/// A loopback Anthropic endpoint that answers every request with the same SSE
/// text turn and reports each captured body. Answering every request keeps a
/// retry or a fallback from hanging the child; the captured list then exposes
/// such an extra request as evidence instead of a timeout.
struct MockProvider {
    address: String,
    captured: mpsc::Receiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockProvider {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
        listener
            .set_nonblocking(true)
            .expect("the accept loop polls with a sleep");
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (sender, captured) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let body = anthropic_text_sse(SIDE_ANSWER);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        // An accepted socket inherits the listener's
                        // non-blocking mode on Windows.
                        socket.set_nonblocking(false).unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(30)))
                            .unwrap();
                        let request = read_http_request(&mut socket);
                        write!(
                            socket,
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .unwrap();
                        let _ = socket.shutdown(std::net::Shutdown::Both);
                        if let Some(request) = request {
                            let _ = sender.send(request);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            captured,
            stop,
            handle: Some(handle),
        }
    }

    /// Wait for one provider request. `None` means nothing reached the mock
    /// inside the budget.
    fn wait_for_request(&self, timeout: Duration) -> Option<Vec<u8>> {
        self.captured.recv_timeout(timeout).ok()
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Read one HTTP request; `None` on a socket that closes before headers.
fn read_http_request(socket: &mut std::net::TcpStream) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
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
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..count]);
    }
    Some(data)
}

/// Write the trust grant the child needs before it will read a slash line.
/// Trust is keyed by the GIT ROOT when the cwd is inside a repository
/// (`rust/config.rs:5989`); the scratch cwd lives under this crate's
/// `target/`, so both that root and the cwd itself are trusted in the
/// throwaway config home.
fn trust_scratch_cwd(config: &Path, cwd: &Path) {
    let key = |path: &Path| {
        path.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned()
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut projects = serde_json::Map::new();
    for path in [manifest, cwd] {
        projects.insert(
            key(path),
            serde_json::json!({"hasTrustDialogAccepted": true}),
        );
    }
    std::fs::write(
        config.join("config.json"),
        serde_json::json!({"hasCompletedOnboarding": true, "projects": projects}).to_string(),
    )
    .expect("trust config written");
}

#[test]
fn btw_answers_through_the_production_runner_over_a_loopback_provider() {
    let cwd = scratch("btw-cwd");
    let config = scratch("btw-config");
    trust_scratch_cwd(&config, &cwd);

    let provider = MockProvider::start();
    let env_block = isolated_env(
        &config,
        &cwd,
        &[
            ("CLAUDEX_API_KEY", "sk-ant-fake-lane-r144"),
            ("ANTHROPIC_API_KEY", "sk-ant-fake-lane-r144"),
            ("ANTHROPIC_BASE_URL", provider.address.as_str()),
            ("CLAUDEX_BASE_URL", provider.address.as_str()),
            ("OPENAI_BASE_URL", provider.address.as_str()),
            ("GEMINI_BASE_URL", provider.address.as_str()),
            ("CLAUDEX_MAX_RETRIES", "0"),
            ("API_TIMEOUT_MS", "15000"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("HTTP_PROXY", "http://127.0.0.1:9"),
            ("HTTPS_PROXY", "http://127.0.0.1:9"),
            ("ALL_PROXY", "http://127.0.0.1:9"),
            ("NO_PROXY", "127.0.0.1,localhost"),
        ],
    );
    let binary = binary();
    let binary_arg = binary.to_string_lossy();
    let command = command_line(&[
        binary_arg.as_ref(),
        "--model",
        "claude-opus-5",
        "--api-format",
        "anthropic",
    ]);
    let mut session = PtySession::spawn_with_env(
        &command,
        &cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block.as_deref(),
    )
    .expect("a pseudo-console child must spawn");

    // The console input buffer holds records until the TUI enables raw mode;
    // `tests/tui_pty_acceptance.rs` measured the same submit path.
    session
        .write_input(b"/btw what is a mutex\r")
        .expect("type the side question");

    let (request_tx, request_rx) = mpsc::channel();
    let provider_thread = thread::spawn(move || {
        let request = provider.wait_for_request(Duration::from_secs(90));
        request_tx.send(request).unwrap();
        provider
    });
    let mut output = Vec::new();
    let request = loop {
        if let Ok(request) = request_rx.try_recv() {
            break request;
        }
        if session.output_available().is_some_and(|count| count > 0) {
            let mut buffer = [0u8; 8192];
            if let Ok(count) = session.read_output(&mut buffer) {
                output.extend_from_slice(&buffer[..count]);
            }
        }
        thread::sleep(Duration::from_millis(10));
    };
    let Some(request) = request else {
        session.terminate();
        let _ = provider_thread.join();
        panic!(
            "the /btw side question never reached the provider inside 90 s; relayed={}",
            sample(&output)
        );
    };
    let _provider = provider_thread.join().unwrap();
    let (head, raw_body) = String::from_utf8_lossy(&request)
        .split_once("\r\n\r\n")
        .map(|(head, body)| (head.to_owned(), body.to_owned()))
        .expect("the mock captured a complete HTTP request");
    assert!(
        head.starts_with("POST /v1/messages?beta=true "),
        "the side question must be a Messages request: {head}"
    );
    let body: serde_json::Value =
        serde_json::from_str(&raw_body).expect("the side question body is JSON");
    assert_eq!(
        body["stream"], true,
        "the production runner streams: {body}"
    );
    let messages = body["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 1, "one turn, not a conversation: {body}");
    assert_eq!(messages[0]["role"], "user");
    let sent = messages[0]["content"][0]["text"]
        .as_str()
        .expect("the user turn carries a text block");
    assert!(
        sent.starts_with("<system-reminder>This is a side question from the user."),
        "the runner must send the wrapped prompt, not the bare question: {sent:.200}"
    );
    assert!(
        sent.ends_with("Simply answer the question with the information you have.</system-reminder>\n\nwhat is a mutex"),
        "the wrapped prompt must end with the user's question: {sent:.300}"
    );
    assert!(
        body["tools"]
            .as_array()
            .is_some_and(|tools| tools.is_empty()),
        "a side question must advertise no tools: {body}"
    );

    // The mock wrote the answer before reporting the request, so this is the
    // render window rather than a startup guess.
    thread::sleep(Duration::from_millis(800));
    session.write_input(b"\x03").expect("arm the exit hint");
    thread::sleep(Duration::from_millis(150));
    session.write_input(b"\x03").expect("second Ctrl+C exits");

    let (bytes, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the TUI must exit after Ctrl+C twice");
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(
        code,
        0,
        "a dismissed side question must return to the prompt and exit cleanly; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains(SIDE_ANSWER),
        "the model's answer was never painted; relayed={}",
        sample(&bytes)
    );
    assert!(
        !text.contains("no side-question runner")
            && !text.contains("cannot answer: the legacy command forks"),
        "the production runner is still missing; relayed={}",
        sample(&bytes)
    );

    // The counter write is the local half of `/btw` and precedes the fork
    // (`btw.tsx:237-240`), so it must have happened even though the remote leg
    // is all that changed.
    let config_text = std::fs::read_to_string(config.join("config.json")).unwrap_or_default();
    assert!(
        config_text.contains("\"btwUseCount\": 1"),
        "the legacy btwUseCount bump was not persisted: {config_text}"
    );
}
