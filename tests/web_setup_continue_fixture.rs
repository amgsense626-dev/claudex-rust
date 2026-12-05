//! WEB-CLI lane — `/web-setup`'s explicit Continue argument, driven through the
//! shipped `codeness` binary against a loopback mock this file starts itself.
//!
//! ## What the command does
//!
//! `/web-setup` is legacy `src/commands/remote-setup/` (3 files: `index.ts`,
//! `remote-setup.tsx`, `api.ts`). The Rust port splits it three ways:
//!
//! - `rust/commands.rs:16039` `web_setup_text` owns the gates, the login /
//!   `gh` cascade and the argument switch;
//! - the `HasGhToken` arm returns the dialog text unless the argument is
//!   `continue` / `--continue` / `send` (`rust/commands.rs:16091-16098`), so the
//!   `<Select>` of `remote-setup.tsx:159-182` is an explicit argument here;
//! - with the argument, `rust/commands.rs:16099-16127` resolves the credential
//!   facts, probes environments, and calls
//!   `web_setup::continue_web_setup` (`rust/web_setup.rs:663-680`) over the real
//!   blocking transport `web_setup::WebSetupHttp` (`rust/web_setup.rs:584-643`).
//!
//! Legacy request shapes, for reference (pinned by the unit tests in
//! `rust/web_setup.rs:1244-1424`): import `POST
//! {base}/v1/code/github/import-token` with `Authorization`, `Content-Type`,
//! `anthropic-version`, `anthropic-beta: ccr-byoc-2025-07-29`,
//! `x-organization-uuid` and body `{ "token": <gh token> }`
//! (`rust/web_setup.rs:333-351`); then the best-effort `POST
//! {base}/v1/environment_providers/cloud/create` (`rust/web_setup.rs:430-458`).
//!
//! ## What this file proves, and what it cannot
//!
//! Proven end to end through `CARGO_BIN_EXE_codeness`:
//!
//! 1. `/web-setup` with no argument prints the legacy dialog text and sends no
//!    HTTP request whatsoever.
//! 2. `/web-setup continue` on a signed-in fixture WITHOUT an organization UUID
//!    reaches the upload path and prints legacy's `not_signed_in` import error
//!    (`api.ts:57-62` -> `remote-setup.tsx:62-65`) — and still sends no request,
//!    so it never reaches environment creation.
//!
//! NOT provable today: the import-token request's method/path/headers/body, i.e.
//! the `x-organization-uuid` + `anthropic-beta` + `{ "token": … }` wire shape,
//! and the 400/401/5xx status arms of `rust/web_setup.rs:379-410`. The base URL
//! the two POSTs are built from is a compile-time constant that the binary never
//! re-reads from the environment:
//!
//! - `rust/commands.rs:16124` passes `crate::teleport::PROD_BASE_API_URL` into
//!   `continue_web_setup`;
//! - `rust/commands.rs:16109` passes the same constant into
//!   `teleport::fetch_environments`;
//! - `rust/teleport.rs:91` defines it as the literal `https://api.anthropic.com`,
//!   and `rust/web_setup.rs:601-614` posts to `request.url`, so both requests can
//!   only ever leave for that host.
//!
//! There is no `CLAUDE_AI_ORIGIN` / base-URL override to point at a loopback
//! listener: `grep -n 'PROD_BASE_API_URL' rust/` returns only the constant, the
//! two `commands.rs` call sites above, `rust/main.rs:867`/`:917` and
//! `rust/tools/remote_trigger.rs:369`, and none of them consult the environment.
//! A loopback mock therefore cannot observe the import request, and this file
//! does not pretend otherwise: instead of weakening anything it makes the
//! absence airtight. The child runs with `HTTP_PROXY`/`HTTPS_PROXY` pointed at
//! the probe, and `WebSetupHttp` builds a default `reqwest` client
//! (`rust/web_setup.rs:589-595`), which reads those variables — so a request to
//! `https://api.anthropic.com` would arrive as a recorded
//! `CONNECT api.anthropic.com:443` instead of leaving the machine. "The probe
//! saw nothing" is consequently a claim about ALL egress, not just about our
//! port, and the probe proves it can record (`LoopbackProbe::prove_recording`)
//! before anything is asserted about emptiness.
//!
//! ## Hermeticity
//!
//! Everything lives under the crate's own `target/`, never `%TEMP%` (this host
//! denies `tempfile::tempdir()` there — see `tests/cli_lane_r80.rs`): the working
//! directory, the `CODENESS_CONFIG_DIR` / `CLAUDE_CONFIG_DIR` homes, `HOME`,
//! `USERPROFILE` and the fake `gh`. Trust is pre-accepted in
//! `config/config.json` for the git root, the shape
//! `tests/busy_turn_interrupt_fixture.rs:280-303` established. Credentials are a
//! fake bearer plus a fake org UUID; the only listeners are this file's own
//! `127.0.0.1:0` probes, and the model endpoint is a loopback dead end, so no
//! real network is touched and nothing real is launched.
//!
//! The console harness is the trimmed copy of `tests/busy_turn_interrupt_fixture.rs`
//! that file in turn took from `tests/tui_pty_acceptance.rs`: there is no lib
//! target, the command only exists behind an interactive session
//! (`rust/commands.rs:16043-16047` refuses a piped one, and
//! `rust/commands.rs:20326-20332` makes a non-terminal stdin non-interactive), so
//! the shipped binary has to be typed at through a real pseudo-console.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/pty_lifecycle.rs"]
mod lifecycle;
#[path = "../rust/pty.rs"]
mod pty;

use pty::{PtySession, PtySize};

// ---------------------------------------------------------------------------
// Legacy strings under test
// ---------------------------------------------------------------------------

/// `rust/commands.rs:16093` — the first line of the dialog
/// (`remote-setup.tsx:159-182`).
const DIALOG_HEAD: &str = "Connect Claude on the web to GitHub?";

/// `rust/commands.rs:16095` — the dialog's credential sentence.
const DIALOG_CREDENTIALS: &str = "Your local credentials are used to authenticate with GitHub";

/// `rust/commands.rs:16096` — the dialog's Continue hint, the string that names
/// the argument this file exercises.
const DIALOG_HINT: &str = "Pass /web-setup continue to upload this token";

/// `rust/web_setup.rs:399-401` (`errorMessage`'s `not_signed_in` arm,
/// `remote-setup.tsx:62-65`). Split either side of the URL so a linkified or
/// wrapped row cannot hide it.
const ERROR_HEAD: &str = "Login failed. Please visit";
const ERROR_TAIL: &str = "login using the GitHub App";

/// The success arm of `onDone` (`remote-setup.tsx:150`) — must be absent from
/// the dialog run.
const CONNECTED_HEAD: &str = "Connected as";

/// `rust/web_setup.rs:408` — the transport-error arm; also absent from the
/// dialog run.
const NETWORK_ERROR: &str = "Couldn't reach the server";

/// The prompt footer: the gate for "the TUI owns the console and is at the
/// prompt" (same needle `tests/tui_pty_acceptance.rs` uses).
const PROMPT_FOOTER: &str = "? for shortcuts";

/// The token the fake `gh` prints, i.e. what the import body would carry.
const GH_TOKEN: &str = "gho_TD_TEST_web_cli_gh_token";

/// A fake claude.ai bearer: enough for `first_party_oauth`
/// (`rust/commands.rs:14744-14746`) and nothing else.
const OAUTH_BEARER: &str = "TD-TEST-web-cli-oauth-bearer";

/// A fake `oauthAccount.organizationUuid` — the header value
/// `rust/web_setup.rs:346-351` would send.
const ORG_UUID: &str = "TD-TEST-web-cli-org-uuid";

// ---------------------------------------------------------------------------
// Console helpers — trimmed copies of tests/busy_turn_interrupt_fixture.rs
// ---------------------------------------------------------------------------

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

/// Reconstruct the visible text from a PTY byte stream.
///
/// Ink emits unstyled spaces as cursor-forward moves (`ESC [ n C`) instead of
/// space bytes, so a raw `contains("two words")` misses every gap. This replays
/// the movement sequences well enough for content assertions: forward moves
/// become spaces, other CSI/OSC sequences are dropped, and CR/LF survive.
fn screen_text(bytes: impl AsRef<[u8]>) -> String {
    let raw = String::from_utf8_lossy(bytes.as_ref());
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                let mut body = String::new();
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        if next == 'C' {
                            let count = body.parse::<usize>().unwrap_or(1).max(1);
                            out.extend(std::iter::repeat_n(' ', count));
                        }
                        break;
                    }
                    body.push(next);
                }
            }
            Some(']') => {
                chars.next();
                while let Some(next) = chars.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

fn sample(bytes: &[u8]) -> String {
    let escaped = escape(bytes);
    let chars: Vec<char> = escaped.chars().collect();
    if chars.len() <= 400 {
        return escaped;
    }
    let head: String = chars[..200].iter().collect();
    let tail: String = chars[chars.len() - 200..].iter().collect();
    format!("{head} … {tail}")
}

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codeness"))
}

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-web-cli-continue")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// MSVCRT command-line quoting, so one argv element survives `CreateProcessW`.
fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from('"');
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

/// A credential-free child environment plus explicit overrides.
///
/// Every credential variable is REMOVED rather than blanked, so a saved key in
/// the operator's own environment can never be inherited by this run; the
/// config home and the home directory both point at the scratch dir, so nothing
/// reads the real `~/.codeness`. `CLAUDE_*`/`CODENESS_*` switches are dropped too;
/// the only credentials the child gets are the fixture bearer/GH token and the
/// loopback endpoints pushed through `extra`.
fn isolated_env_with(config_home: &Path, home: &Path, extra: &[(&str, &str)]) -> Option<Vec<u16>> {
    let mut pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "CODENESS_API_KEY"
                    | "ANTHROPIC_API_KEY"
                    | "ANTHROPIC_AUTH_TOKEN"
                    | "ANTHROPIC_BASE_URL"
                    | "CLAUDE_CODE_OAUTH_TOKEN"
                    | "CLAUDE_CONFIG_DIR"
                    | "CLAUDE_CODE_USE_BEDROCK"
                    | "CLAUDE_CODE_USE_VERTEX"
                    | "OPENAI_API_KEY"
                    | "DOGE_API_KEY"
                    | "USER_TYPE"
                    | "HTTP_PROXY"
                    | "HTTPS_PROXY"
                    | "ALL_PROXY"
                    | "NO_PROXY"
            ) && !key.starts_with("CLAUDE_")
                && !key.starts_with("CODENESS_")
        })
        .collect();
    pairs.push((
        "CODENESS_CONFIG_DIR".into(),
        config_home.to_string_lossy().into_owned(),
    ));
    pairs.push((
        "CLAUDE_CONFIG_DIR".into(),
        config_home.join("legacy").to_string_lossy().into_owned(),
    ));
    pairs.push(("HOME".into(), home.to_string_lossy().into_owned()));
    pairs.push(("USERPROFILE".into(), home.to_string_lossy().into_owned()));
    pairs.push((
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
        "1".into(),
    ));
    for (name, value) in extra {
        // Case-insensitive: Windows stores the inherited variable as `Path`, and a
        // second entry spelled `PATH` would leave the child resolving names
        // against whichever copy `CreateProcessW` happened to keep.
        pairs.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        pairs.push(((*name).to_owned(), (*value).to_owned()));
    }
    pty::build_env_block(&pairs)
}

/// A fake `gh` that answers `gh auth token` with a token and exit 0 — the two
/// spawns `rust/web_setup.rs:281-312` makes (`ghAuthStatus.ts:16-29` and
/// `remote-setup.tsx:43-50`). The executable goes on the child's `PATH`, so the
/// binary's own by-name lookup finds it and no real `gh` is consulted.
///
/// It is compiled by `rustc` rather than written as a `.cmd`, because Windows'
/// `Command::new("gh")` resolves by name only to a `.exe`: a `gh.cmd` on `PATH`
/// is reported as "program not found" (measured on this host — the run printed
/// `GitHub CLI not found`, `rust/web_setup.rs:283`). Compiling six lines costs
/// well under a second and keeps the fixture hermetic: no network, and the
/// binary only ever lands under `target/`.
fn write_fake_gh(bin_dir: &Path) -> PathBuf {
    std::fs::create_dir_all(bin_dir).expect("fake gh directory");
    let source = bin_dir.join("gh_fixture.rs");
    std::fs::write(
        &source,
        format!("fn main() {{\n    println!(\"{GH_TOKEN}\");\n}}\n"),
    )
    .expect("fake gh source");
    let exe = bin_dir.join("gh.exe");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let output = std::process::Command::new(&rustc)
        .arg("--crate-name")
        .arg("gh_fixture")
        .arg(&source)
        .arg("-o")
        .arg(&exe)
        .current_dir(bin_dir)
        .output()
        .unwrap_or_else(|error| panic!("the fake gh must compile with {rustc}: {error}"));
    assert!(
        output.status.success(),
        "the fake gh did not compile with {rustc}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(exe.is_file(), "the fake gh must exist: {exe:?}");
    exe
}

/// Write the trust config for `cwd`, returning the working directory and the
/// config home.
///
/// Trust is keyed by the GIT ROOT when the cwd sits inside a repository
/// (`rust/config.rs:6815-6818`, `project_path_for_config`), and the scratch dir
/// lives under `target/`, so the worktree root is the key. The config home is
/// isolated, so trusting that one path in the child grants nothing to the
/// operator.
fn trusted_scratch(tag: &str) -> (PathBuf, PathBuf) {
    let cwd = scratch(&format!("{tag}-cwd"));
    let config = scratch(&format!("{tag}-config"));
    let key = |path: &Path| {
        path.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned()
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut projects = serde_json::Map::new();
    for path in [manifest, cwd.as_path()] {
        projects.insert(
            key(path),
            serde_json::json!({"hasTrustDialogAccepted": true}),
        );
    }
    std::fs::write(
        config.join("config.json"),
        serde_json::json!({"projects": projects}).to_string(),
    )
    .expect("trust config written");
    (cwd, config)
}

/// Drain the console until `matches` sees the accumulated stream, or `timeout`
/// elapses.
fn pump_until(
    session: &mut PtySession,
    collected: &mut Vec<u8>,
    timeout: Duration,
    matches: impl Fn(&[u8]) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    let mut buffer = [0u8; 8192];
    loop {
        if matches(collected) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        match session.output_available() {
            Some(0) => {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            Some(_) => {}
            None => return false,
        }
        match session.read_output(&mut buffer) {
            Ok(0) => thread::sleep(Duration::from_millis(20)),
            Ok(n) => collected.extend_from_slice(&buffer[..n]),
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

// ---------------------------------------------------------------------------
// The loopback probe: a mock server AND the child's egress proxy
// ---------------------------------------------------------------------------

/// One request the probe saw.
#[derive(Clone, Debug)]
struct Seen {
    /// `METHOD target HTTP/1.1` verbatim.
    request_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    /// `ANTHROPIC_PROXY: CONNECT api.anthropic.com:443` style one-liner.
    fn summary(&self) -> String {
        format!(
            "{} ({} headers, {} body bytes)",
            self.request_line,
            self.headers.len(),
            self.body.len()
        )
    }
}

/// A loopback HTTP endpoint that records every request it receives.
///
/// It plays two roles so the "sends nothing" assertions are about all egress and
/// not just about this port:
///
/// - the mock server the import/create posts would target if the base URL were
///   overridable;
/// - the child's `HTTP_PROXY`/`HTTPS_PROXY`. `WebSetupHttp` builds a default
///   `reqwest` client (`rust/web_setup.rs:589-595`), which reads those variables,
///   so an upload to the hardcoded `https://api.anthropic.com` would arrive here
///   as `CONNECT api.anthropic.com:443` and be recorded instead of leaving the
///   machine. `NO_PROXY` covers the loopback provider endpoint, so only genuine
///   external egress reaches this listener.
///
/// A `CONNECT` is refused with 502 and everything else answered with the fixture
/// JSON, so even a *reachable* run would finish instead of hanging on a timeout.
///
/// [`Self::prove_recording`] runs before every assertion, so "the probe saw
/// nothing" can never be an artifact of a listener that never recorded.
struct LoopbackProbe {
    address: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LoopbackProbe {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("probe binds an ephemeral port");
        listener
            .set_nonblocking(true)
            .expect("the accept loop polls with a sleep");
        let address = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_seen = Arc::clone(&seen);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket
                            .set_nonblocking(false)
                            .expect("an accepted socket can be made blocking");
                        socket
                            .set_read_timeout(Some(Duration::from_secs(10)))
                            .expect("the probe sets a read timeout");
                        if let Some(request) = read_http_request(&mut socket) {
                            let is_connect = request
                                .request_line
                                .to_ascii_uppercase()
                                .starts_with("CONNECT ");
                            thread_seen.lock().unwrap().push(request);
                            if is_connect {
                                // Nothing may tunnel: the child must fail at
                                // the proxy, not reach the real host.
                                let _ = socket.write_all(
                                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                            } else {
                                let body = "{\"github_username\":\"TD-TEST-web-cli-user\",\"environments\":[]}";
                                let response = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = socket.write_all(response.as_bytes());
                            }
                        }
                        let _ = socket.shutdown(std::net::Shutdown::Both);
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
            seen,
            stop,
            handle: Some(handle),
        }
    }

    /// `http://127.0.0.1:<port>` — what the provider flags get.
    fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Every request the probe received, in arrival order.
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// The failure message: the exact requests observed, verbatim.
    fn describe(&self) -> String {
        let seen = self.seen();
        if seen.is_empty() {
            return "no request reached the loopback probe".to_owned();
        }
        seen.iter()
            .map(Seen::summary)
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// Send one request to the probe and require it to be recorded.
    ///
    /// The recorder is then cleared, so the assertion that follows is made
    /// against a listener already known to capture — an empty log means the
    /// child sent nothing, not that the mock never worked.
    fn prove_recording(&self) {
        let mut socket = std::net::TcpStream::connect(&self.address)
            .expect("the probe accepts a self-check connection");
        socket
            .write_all(b"GET /webcli-self-check HTTP/1.1\r\nHost: loopback\r\n\r\n")
            .expect("the self-check request is written");
        let mut reply = Vec::new();
        let _ = socket.read_to_end(&mut reply);
        assert!(
            reply.starts_with(b"HTTP/1.1 200"),
            "the probe must answer the self-check: {:?}",
            escape(&reply)
        );
        let seen = self.seen();
        assert!(
            seen.iter()
                .any(|request| request.request_line.contains("/webcli-self-check")),
            "the probe did not record its own self-check, so an empty log would prove nothing: \
             {seen:?}"
        );
        self.seen.lock().unwrap().clear();
    }
}

impl Drop for LoopbackProbe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Read one HTTP request: request line, headers, and `Content-Length` bytes.
fn read_http_request(socket: &mut std::net::TcpStream) -> Option<Seen> {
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
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    let mut length = 0usize;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = match line.split_once(':') {
            Some((name, value)) => (name.trim().to_owned(), value.trim().to_owned()),
            None => continue,
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap_or(0);
        }
        headers.push((name, value));
    }
    while data.len() < header_end + length {
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..count]);
    }
    Some(Seen {
        request_line,
        headers,
        body: String::from_utf8_lossy(&data[header_end..]).into_owned(),
    })
}

// ---------------------------------------------------------------------------
// One `/web-setup` run: fixture, child, probes, and the stream so far
// ---------------------------------------------------------------------------

/// The credential facts the fixture persists. The org UUID is optional so the
/// `prepareApiRequest` failure leg (`api.ts:57-62`) can be exercised.
struct Credentials {
    bearer: &'static str,
    org_uuid: Option<&'static str>,
}
struct WebSetupRun {
    session: PtySession,
    /// The mock + egress proxy: must stay empty for every assertion here.
    probe: LoopbackProbe,
    /// The provider endpoint. Nothing prompts it; it exists so no run can reach
    /// a real model host.
    _model: LoopbackProbe,
    relayed: Vec<u8>,
}

impl WebSetupRun {
    /// Build the isolated fixture and spawn the shipped binary inside it.
    fn start(tag: &str, credentials: &Credentials) -> Self {
        let (cwd, config) = trusted_scratch(tag);
        let home = scratch(&format!("{tag}-home"));
        let bin_dir = scratch(&format!("{tag}-bin"));
        let fake_gh = write_fake_gh(&bin_dir);
        assert!(fake_gh.is_file(), "the fake gh must exist: {fake_gh:?}");

        // `SlashState::with_resolved_credentials` (`rust/commands.rs:14600-14625`)
        // reads the bearer from `CLAUDE_CODE_OAUTH_TOKEN` and the org UUID from
        // the persisted account record (`resolve_organization_uuid`,
        // `rust/tools/remote_trigger.rs:450-471`).
        if let Some(org_uuid) = credentials.org_uuid {
            std::fs::write(
                config.join("oauth.json"),
                serde_json::json!({
                    "accessToken": credentials.bearer,
                    "account": { "organizationUuid": org_uuid },
                })
                .to_string(),
            )
            .expect("credential record written");
        }

        let probe = LoopbackProbe::start();
        // The empty-log assertions below are only worth anything against a
        // recorder this test has already seen work.
        probe.prove_recording();
        let model = LoopbackProbe::start();
        let inherited_path = std::env::var("PATH").unwrap_or_default();
        let child_path = format!("{};{inherited_path}", bin_dir.to_string_lossy());
        let env_block = isolated_env_with(
            &config,
            &home,
            &[
                // A local fake credential, never a real key: the only endpoint
                // it can authorise is a loopback probe.
                ("CODENESS_API_KEY", "sk-ant-fake-web-cli"),
                ("ANTHROPIC_BASE_URL", model.url().as_str()),
                ("CODENESS_BASE_URL", model.url().as_str()),
                ("CLAUDE_CODE_OAUTH_API_BASE_URL", model.url().as_str()),
                ("CLAUDE_CODE_OAUTH_TOKEN_URL", model.url().as_str()),
                ("CODENESS_MAX_RETRIES", "0"),
                // The GrowthBook / policy stand-in (`rust/commands.rs:14438-14447`,
                // `:14520`, `rust/commands.rs:16057-16060`).
                ("CODENESS_WEB_SETUP_ALLOWED", "1"),
                // The signed-in fixture: `first_party_oauth`
                // (`rust/commands.rs:14744-14746`).
                ("CLAUDE_CODE_OAUTH_TOKEN", credentials.bearer),
                // The fake `gh auth token` (`rust/web_setup.rs:281-312`).
                ("PATH", child_path.as_str()),
                // All egress is the probe: a real `https://api.anthropic.com`
                // attempt becomes a recorded `CONNECT` (see `LoopbackProbe`).
                ("HTTP_PROXY", probe.url().as_str()),
                ("HTTPS_PROXY", probe.url().as_str()),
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
        let session = PtySession::spawn_with_env(
            &command,
            &cwd,
            // Wide enough that the dialog's long sentences stay on one row.
            PtySize::new(160, 40).expect("160x40 is a valid pty size"),
            env_block.as_deref(),
        )
        .expect("a pseudo-console child must spawn");
        Self {
            session,
            probe,
            _model: model,
            relayed: Vec::new(),
        }
    }

    fn wait_for(&mut self, needle: &str, timeout: Duration) -> bool {
        pump_until(&mut self.session, &mut self.relayed, timeout, |bytes| {
            screen_text(bytes).contains(needle)
        })
    }

    /// The visible text, for assertions and failure messages.
    fn text(&self) -> String {
        screen_text(&self.relayed)
    }

    /// Assert the console relayed `needle`.
    ///
    /// On failure the last 1500 visible characters are quoted (the raw stream,
    /// full of escape sequences, hides the answer) and the whole stream is left
    /// under `target/` for inspection.
    fn expect_text(&mut self, needle: &str, timeout: Duration, what: &str) {
        if self.wait_for(needle, timeout) {
            return;
        }
        let screen = self.text();
        let tail: String = {
            let chars: Vec<char> = screen.chars().collect();
            let start = chars.len().saturating_sub(1500);
            chars[start..].iter().collect()
        };
        let dump = self.dump(needle);
        panic!(
            "{what}: {needle:?} never appeared; screen tail={tail:?}; raw stream={}",
            dump.display()
        );
    }

    /// Write the escaped console stream next to the fixture, so a failed
    /// assertion can be read back instead of guessed at.
    fn dump(&self, what: &str) -> PathBuf {
        let dir = scratch("relay");
        let stem: String = what
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
            .collect();
        let path = dir.join(format!("{stem}.txt"));
        let _ = std::fs::write(&path, escape(&self.relayed));
        path
    }

    /// Wait for the prompt, then submit `command` (`/web-setup` + argument).
    fn submit(&mut self, command: &str) {
        self.expect_text(
            PROMPT_FOOTER,
            Duration::from_secs(90),
            "the prompt footer never painted, so the TUI never owned the console",
        );
        let typed = format!("{command}\r");
        self.session
            .write_input(typed.as_bytes())
            .expect("type the slash command");
    }

    /// Whether the child is still running (a non-blocking exit check).
    fn is_alive(&mut self) -> bool {
        self.session
            .try_wait()
            .expect("poll the pty child")
            .is_none()
    }

    /// Leave the prompt with the TUI's own `/exit`, and return the child's exit
    /// code.
    ///
    /// `/exit` is used rather than the double Ctrl+C of
    /// `tests/busy_turn_interrupt_fixture.rs:342-352` because the Ctrl+C route
    /// ends in `lifecycle`'s console-control bridge on this build
    /// (`rust/lifecycle.rs:380-399` maps Ctrl+C to `Interrupt` (130)), which
    /// would assert the signal bridge rather than `/web-setup`. `/exit` is the
    /// prompt's ordinary quit, so a clean `0` here is the command's own leave.
    fn quit(&mut self) -> u32 {
        self.session
            .write_input(b"/exit\r")
            .expect("type /exit at the prompt");
        let (tail, code) = self
            .session
            .read_until_exit(Duration::from_secs(90))
            .expect("the prompt must quit on /exit");
        let mut all = std::mem::take(&mut self.relayed);
        all.extend_from_slice(&tail);
        self.relayed = all;
        code
    }
}

// ---------------------------------------------------------------------------
// (1) No argument: the dialog, and no request at all
// ---------------------------------------------------------------------------

/// `/web-setup` with no argument stops at the legacy dialog and uploads nothing.
///
/// `rust/commands.rs:16091-16098` returns the `<Select>`'s text
/// (`remote-setup.tsx:159-182`) before the credential facts are even resolved,
/// so the run must print the dialog, must NOT print either `onDone` arm, and the
/// probe must see zero requests — including the `CONNECT` a would-be upload to
/// the hardcoded `https://api.anthropic.com` would produce. The process stays at
/// the prompt afterwards: the dialog is a message, not an exit.
#[test]
fn web_setup_without_continue_prints_the_dialog_and_sends_no_request() {
    let mut run = WebSetupRun::start(
        "dialog",
        &Credentials {
            bearer: OAUTH_BEARER,
            org_uuid: Some(ORG_UUID),
        },
    );
    run.submit("/web-setup");
    run.expect_text(
        DIALOG_HEAD,
        Duration::from_secs(90),
        "the dialog's first line (commands.rs:16093) never printed",
    );
    run.expect_text(
        DIALOG_CREDENTIALS,
        Duration::from_secs(30),
        "the dialog's credential sentence (commands.rs:16095) never printed",
    );
    run.expect_text(
        DIALOG_HINT,
        Duration::from_secs(30),
        "the dialog's Continue hint (commands.rs:16096) never printed",
    );
    let text = run.text();
    assert!(
        !text.contains(CONNECTED_HEAD),
        "the dialog arm must not print the upload's success text (remote-setup.tsx:150); relayed={}",
        sample(&run.relayed)
    );
    assert!(
        !text.contains(NETWORK_ERROR),
        "the dialog arm must not reach the transport at all; relayed={}",
        sample(&run.relayed)
    );
    assert!(
        run.is_alive(),
        "the dialog is a message, not an exit; relayed={}",
        sample(&run.relayed)
    );
    let code = run.quit();
    assert_eq!(
        code,
        0,
        "the run must quit cleanly from the prompt; relayed={}",
        sample(&run.relayed)
    );
    // Strictly after the child is gone, so nothing can still be in flight.
    let seen = run.probe.seen();
    assert!(
        seen.is_empty(),
        "without `continue` the command must send no HTTP request; observed {}",
        run.probe.describe()
    );
}

// ---------------------------------------------------------------------------
// (2) `continue` on a fixture with no organization UUID: the legacy import
//     error, and still no request
// ---------------------------------------------------------------------------

/// `/web-setup continue` is the argument switch this lane added: it must reach
/// the upload path (not the dialog) and stop at `prepareApiRequest`'s org-UUID
/// leg (`rust/web_setup.rs:522-527`, `api.ts:57-62`), printing legacy's
/// `not_signed_in` text (`rust/web_setup.rs:399-401`) and sending nothing — so
/// no import POST and, a fortiori, no `createDefaultEnvironment` POST
/// (`remote-setup.tsx:132-139` returns before `:144`).
///
/// The credential fixture is signed in (`CLAUDE_CODE_OAUTH_TOKEN`) but persists
/// no account record, so `SlashCredentials::organization_uuid` is `None`
/// (`rust/tools/remote_trigger.rs:450-471`) while the bearer exists — exactly the
/// half-signed-in state `prepareApiRequest` distinguishes.
#[test]
fn web_setup_continue_without_an_org_uuid_prints_the_import_error_and_sends_nothing() {
    let mut run = WebSetupRun::start(
        "continue-no-org",
        &Credentials {
            bearer: OAUTH_BEARER,
            org_uuid: None,
        },
    );
    run.submit("/web-setup continue");
    run.expect_text(
        ERROR_HEAD,
        Duration::from_secs(90),
        "the legacy `not_signed_in` import error (web_setup.rs:399-401) never printed, \
         so `continue` did not reach the upload path",
    );
    run.expect_text(
        ERROR_TAIL,
        Duration::from_secs(30),
        "the import error's second half never printed",
    );
    let text = run.text();
    assert!(
        !text.contains(DIALOG_HINT),
        "`continue` must not fall back to the dialog arm (commands.rs:16091); relayed={}",
        sample(&run.relayed)
    );
    assert!(
        !text.contains(CONNECTED_HEAD),
        "a failed credential lookup must not report the connected arm; relayed={}",
        sample(&run.relayed)
    );
    assert!(
        run.is_alive(),
        "the error text is a message, not an exit; relayed={}",
        sample(&run.relayed)
    );
    let code = run.quit();
    assert_eq!(
        code,
        0,
        "the run must quit cleanly from the prompt; relayed={}",
        sample(&run.relayed)
    );
    let seen = run.probe.seen();
    assert!(
        seen.is_empty(),
        "a failed credential lookup must send no request at all - neither the import POST nor \
         the best-effort environment create; observed {}",
        run.probe.describe()
    );
}
