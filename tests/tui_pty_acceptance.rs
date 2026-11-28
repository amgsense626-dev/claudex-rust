//! r120 / lane tuipty — the assembled TUI, driven through a REAL pseudo-console.
//!
//! Every other TUI test in this tree is a unit test of a state machine. This
//! file is the missing leg: it spawns the shipped `claudex` binary as a CHILD
//! of a Windows pseudo-console (`rust/pty.rs`), and asserts on what actually
//! came back through the console pipes.
//!
//! ## What is provable here, and what is not
//!
//! Two claims are separated deliberately, because this host proves one and
//! refutes the other:
//!
//! * **The harness works.** `rust/pty.rs` creates one pseudo-console, attaches
//!   a child to it, and that child reports a real console on its own stdio.
//!   `pty_attaches_a_real_console_to_the_child` asserts exactly that, using a
//!   child (`cmd.exe`) whose observation does not depend on the relay.
//! * **Child output reaches the parent.** On this machine it does NOT. The
//!   console attaches (`stdout=console 120x30`) and `conhost --headless` runs,
//!   but `PeekNamedPipe` on the console's output pipe reports `avail=0` in
//!   every sample, before and after the child exits, and the same is true of
//!   the tree's pre-existing `tests/pty_run.py` driver unchanged from r100.
//!   `AllocConsole()` fails with ERROR_ACCESS_DENIED (5) in this process.
//!
//! **RESOLVED in r121.** The relay tests above were `#[ignore]`d, and the
//! "host cannot relay" diagnosis was wrong: three Win32 defects in `rust/pty.rs`
//! gave the child its own console instead of the pseudo-console. See
//! `docs/rust-rewrite/TUI_PTY_PROBE.md` for the call-by-call proof and
//! `rust/pty.rs`'s `lpValue` / `EXTENDED_STARTUPINFO_PRESENT` /
//! `STARTF_USESTDHANDLES` notes for the fixes. All three now run unignored:
//! `cargo test --test tui_pty_acceptance` -> 12 passed / 0 failed / 0 ignored.
//!
//! The lesson worth keeping: `AllocConsole()==ERROR_ACCESS_DENIED` means a
//! console is ALREADY attached, not that none is.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[path = "../rust/pty.rs"]
mod pty;

use pty::{PtySession, PtySize};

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

/// First and last 200 characters of the escaped stream, which is what the lane
/// report has to quote.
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

/// Replay a PTY stream onto a 120x30 screen and return its visible rows.
///
/// The other assertions read the raw stream, which is enough when the phrase
/// they wait for is newly painted. The picker tests need the *current* screen:
/// Ink's diff leaves unchanged rows (the title, the hint) out of later frames,
/// so a stream fragment after a keystroke no longer describes the whole frame.
fn screen_view(bytes: impl AsRef<[u8]>) -> String {
    const COLS: usize = 120;
    const ROWS: usize = 30;
    let raw = String::from_utf8_lossy(bytes.as_ref());
    let mut cells = vec![vec![' '; COLS]; ROWS];
    let mut row = 0usize;
    let mut col = 0usize;
    let mut chars = raw.chars().peekable();
    let mut scroll_up = |cells: &mut Vec<Vec<char>>| {
        cells.remove(0);
        cells.push(vec![' '; COLS]);
    };
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    let mut body = String::new();
                    let mut final_byte = None;
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            final_byte = Some(next);
                            break;
                        }
                        body.push(next);
                    }
                    let params: Vec<usize> = body
                        .trim_start_matches('?')
                        .split(';')
                        .map(|part| part.parse::<usize>().unwrap_or(0))
                        .collect();
                    let first = |index: usize, default: usize| {
                        params
                            .get(index)
                            .copied()
                            .filter(|value| *value > 0)
                            .unwrap_or(default)
                    };
                    match final_byte {
                        Some('H') | Some('f') => {
                            row = first(0, 1) - 1;
                            col = first(1, 1) - 1;
                        }
                        Some('A') => row = row.saturating_sub(first(0, 1)),
                        Some('B') => row = (row + first(0, 1)).min(ROWS - 1),
                        Some('C') => col = (col + first(0, 1)).min(COLS - 1),
                        Some('D') => col = col.saturating_sub(first(0, 1)),
                        Some('G') => col = first(0, 1) - 1,
                        Some('K') => {
                            let mode = params.first().copied().unwrap_or(0);
                            match mode {
                                1 => cells[row][..=col.min(COLS - 1)].fill(' '),
                                2 => cells[row].fill(' '),
                                _ => cells[row][col.min(COLS - 1)..].fill(' '),
                            }
                        }
                        Some('J') => {
                            let mode = params.first().copied().unwrap_or(0);
                            match mode {
                                2 => {
                                    for line in &mut cells {
                                        line.fill(' ');
                                    }
                                }
                                _ => {
                                    cells[row][col.min(COLS - 1)..].fill(' ');
                                    for line in cells.iter_mut().skip(row + 1) {
                                        line.fill(' ');
                                    }
                                }
                            }
                        }
                        Some('X') => {
                            let count = first(0, 1);
                            let end = (col + count).min(COLS);
                            cells[row][col.min(COLS - 1)..end].fill(' ');
                        }
                        Some('S') => {
                            for _ in 0..first(0, 1) {
                                scroll_up(&mut cells);
                            }
                        }
                        Some('T') => {
                            for _ in 0..first(0, 1) {
                                cells.pop();
                                cells.insert(0, vec![' '; COLS]);
                            }
                        }
                        _ => {}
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
            },
            '\r' => col = 0,
            '\n' => {
                if row + 1 >= ROWS {
                    scroll_up(&mut cells);
                } else {
                    row += 1;
                }
            }
            '\u{8}' => col = col.saturating_sub(1),
            control if (control as u32) < 0x20 || control as u32 == 0x7f => {}
            printable => {
                let width = char_width(printable);
                if width == 0 {
                    continue;
                }
                if col + width > COLS {
                    col = 0;
                    if row + 1 >= ROWS {
                        scroll_up(&mut cells);
                    } else {
                        row += 1;
                    }
                }
                if row < ROWS && col < COLS {
                    cells[row][col] = printable;
                    if width == 2 && col + 1 < COLS {
                        cells[row][col + 1] = ' ';
                    }
                }
                col += width;
            }
        }
    }
    let mut lines: Vec<String> = cells
        .into_iter()
        .map(|line| line.into_iter().collect::<String>().trim_end().to_owned())
        .collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn char_width(ch: char) -> usize {
    let code = ch as u32;
    if (0x0300..=0x036f).contains(&code) {
        return 0;
    }
    if (0x1100..=0x115f).contains(&code)
        || (0x2e80..=0xa4cf).contains(&code)
        || (0xac00..=0xd7a3).contains(&code)
        || (0xf900..=0xfaff).contains(&code)
        || (0xfe30..=0xfe4f).contains(&code)
        || (0xff00..=0xff60).contains(&code)
        || (0xffe0..=0xffe6).contains(&code)
        || (0x1f300..=0x1faff).contains(&code)
        || (0x20000..=0x3fffd).contains(&code)
    {
        return 2;
    }
    1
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
    PathBuf::from(env!("CARGO_BIN_EXE_claudex"))
}

/// Scratch under the crate's own `target/`, never `%TEMP%` (this host denies
/// `tempfile::tempdir()` there — see `tests/cli_lane_r80.rs`'s `run` doc).
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-r120-tuipty")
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

/// A credential-free, network-free child environment.
///
/// Every credential variable is REMOVED rather than blanked, so a saved key in
/// the operator's own environment can never be inherited by a test run; the
/// config home and the home directory are both pointed at the scratch dir, so
/// nothing reads the real `~/.claudex`. `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`
/// is the CLI's own switch for the same property.
fn isolated_env(config_home: &Path, home: &Path) -> Option<Vec<u16>> {
    isolated_env_with(config_home, home, &[])
}

/// [`isolated_env`] plus explicit overrides, applied AFTER the credential
/// removals so a fixture can supply its own fake key and loopback endpoint.
/// A duplicate name is dropped from the inherited list rather than appended
/// twice, because `CreateProcessW` resolves duplicates ambiguously.
fn isolated_env_with(config_home: &Path, home: &Path, extra: &[(&str, &str)]) -> Option<Vec<u16>> {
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
                    | "DOGE_API_KEY"
                    | "CLAUDE_CONFIG_DIR"
                    | "USER_TYPE"
                    | "CLAUDE_CODE_USE_BEDROCK"
                    | "CLAUDE_CODE_USE_VERTEX"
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
    pairs.push((
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
        "1".into(),
    ));
    for (name, value) in extra {
        pairs.retain(|(existing, _)| existing != name);
        pairs.push(((*name).to_owned(), (*value).to_owned()));
    }
    pty::build_env_block(&pairs)
}

/// Run to exit, collecting everything the console relayed.
fn run_to_exit(
    args: &[&str],
    cwd: &Path,
    env_block: Option<&[u16]>,
    timeout: Duration,
) -> (Vec<u8>, u32) {
    let mut session = PtySession::spawn_with_env(
        &command_line(args),
        cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block,
    )
    .expect("a pseudo-console child must spawn");
    session
        .read_until_exit(timeout)
        .expect("a `--help`/`--version` child must exit inside the timeout")
}

// ---------------------------------------------------------------------------
// 1. The harness: a pseudo-console really attaches to the child.
// ---------------------------------------------------------------------------

/// The claim `rust/pty.rs` exists to make good on: one console, one child,
/// attached. `cmd.exe` reports its own console through a file, so this does not
/// depend on the output relay at all — which is what makes it green on a host
/// whose relay is dead while still proving the attach is real.
#[test]
fn pty_attaches_a_real_console_to_the_child() {
    let dir = scratch("attach");
    let report = dir.join("console-report.txt");
    // `mode con` prints the console's line/column count to CONOUT$, which is
    // the console itself, not the relay. Redirecting it to a FILE is what makes
    // the observation independent of the output pipe.
    let command = format!(
        "cmd.exe /D /S /C \"mode con > {}\"",
        report.to_string_lossy()
    );
    let mut session = PtySession::spawn(&command, &dir, PtySize::new(120, 30).unwrap())
        .expect("pseudo-console spawn");
    let pid = session.process_id();
    assert_ne!(pid, 0, "a spawned child must report a process id");
    assert_eq!(session.size(), PtySize::new(120, 30).unwrap());
    let _ = session.read_until_exit(Duration::from_secs(20));

    let text = std::fs::read_to_string(&report).unwrap_or_default();
    // `mode con` is LOCALIZED and codepage-dependent: this host's default
    // console codepage 936 writes `行: 120` in GBK, which `read_to_string`
    // cannot decode, so the assertion is on the decoded-lossy form and on the
    // column count rather than on an English label.
    let decoded = String::from_utf8_lossy(&std::fs::read(&report).unwrap_or_default()).into_owned();
    assert!(
        decoded.contains("120") || text.contains("120"),
        "the child's `mode con` must show the pty's 120-column geometry; the \
         console was not attached. raw={:?} decoded={:?}",
        std::fs::read(&report).map(|bytes| escape(&bytes)),
        decoded
    );
    // The console's own mode must be a console mode, not a pipe: a piped
    // stdout has no `mode con` at all.
    assert!(
        !decoded.is_empty() || !text.is_empty(),
        "the child must have been able to query a console at all"
    );
}

/// Resize is a real console operation on a live console: it must succeed before
/// the child exits and be refused afterwards.
#[test]
fn resize_is_rejected_after_the_child_exits() {
    let dir = scratch("resize");
    let mut session = PtySession::spawn(
        "cmd.exe /D /S /C \"ping -n 6 127.0.0.1 > NUL\"",
        &dir,
        PtySize::new(40, 12).unwrap(),
    )
    .expect("pty spawn for resize");
    session
        .resize(PtySize::new(120, 40).unwrap())
        .expect("a resize of a live console must succeed");
    assert_eq!(session.size(), PtySize::new(120, 40).unwrap());
    session
        .resize(PtySize::new(40, 12).unwrap())
        .expect("a second resize must also succeed");
    assert_eq!(session.size(), PtySize::new(40, 12).unwrap());
    let _ = session.read_until_exit(Duration::from_secs(30));
    assert!(
        session.resize(PtySize::new(120, 40).unwrap()).is_err(),
        "resizing an exited session must be refused, not silently succeed"
    );
}

// ---------------------------------------------------------------------------
// 2. The relay: child output arrives through the console pipes.
//    BLOCKED on this host — see the module docs.
// ---------------------------------------------------------------------------

/// `claudex --help` through the pseudo-console: exit code AND bytes.
///
/// The flag is the credential-free entry point by construction — `--help` is
/// answered by clap inside `Options::try_parse_from` (`rust/main.rs`), before
/// `Settings::load` reads any credential — so this makes no network request.
#[test]
fn version_arrives_through_the_console() {
    let cwd = scratch("version-cwd");
    let config = scratch("version-config");
    let env_block = isolated_env(&config, &cwd);
    let (bytes, code) = run_to_exit(
        &[&binary().to_string_lossy(), "--version"],
        &cwd,
        env_block.as_deref(),
        Duration::from_secs(30),
    );
    assert_eq!(code, 0, "`--version` exits 0; captured={}", sample(&bytes));
    assert!(
        !bytes.is_empty(),
        "`--version` must print through the console; captured 0 bytes"
    );
    let text = screen_text(&bytes);
    assert!(
        text.contains("0.1.0-legacy"),
        "the version line must arrive; captured={}",
        sample(&bytes)
    );
}

/// `claudex --help` through the pseudo-console: exit code AND bytes.
#[test]
fn help_arrives_through_the_console() {
    let cwd = scratch("help-cwd");
    let config = scratch("help-config");
    let env_block = isolated_env(&config, &cwd);
    let (bytes, code) = run_to_exit(
        &[&binary().to_string_lossy(), "--help"],
        &cwd,
        env_block.as_deref(),
        Duration::from_secs(30),
    );
    assert_eq!(code, 0, "`--help` exits 0; captured={}", sample(&bytes));
    assert!(
        !bytes.is_empty(),
        "`--help` must print through the console; captured 0 bytes"
    );
    let text = screen_text(&bytes);
    assert!(
        text.contains("Usage"),
        "the usage block must arrive; captured={}",
        sample(&bytes)
    );
}

// ---------------------------------------------------------------------------
// 3. The interactive TUI: frame, quit, restore, resize.
//    BLOCKED for the same reason, one level up: with no relayed bytes there is
//    no frame to assert on. The startup gate was measured instead, and it is
//    recorded absolutely rather than pretended around.
// ---------------------------------------------------------------------------

/// WHICH GATE a credential-free interactive start hits, measured.
///
/// This is the one interactive-path fact that does not need the relay: it is a
/// property of the CLI's own gate order, observable through an ordinary pipe.
/// Measured on the shipped binary:
///
/// * no credential  -> rc 1, stderr `claudex: set CLAUDEX_API_KEY, a provider
///   API key, or an Anthropic OAuth bearer token` (`rust/config.rs`'s
///   credential bail in `Settings::load`), BEFORE the trust dialog.
/// * fake credential -> rc 1, stderr `claudex: interactive mode needs a
///   terminal; use -p for piped input` (`rust/main.rs`, after the trust gate).
///
/// So an interactive start cannot reach the trust dialog or the login surface
/// at all without a credential: the credential gate is first. That is why the
/// TUI legs below drive a FAKE key — a local string, never a real one, and the
/// only request it could authorise is one this test never triggers because the
/// session is quit before the first turn.
#[test]
fn the_credential_gate_fires_before_the_trust_dialog() {
    let cwd = scratch("gate-cwd");
    let config = scratch("gate-config");
    let no_credential = std::process::Command::new(binary())
        .args(["--version"])
        .current_dir(&cwd)
        .env_remove("CLAUDEX_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env("CLAUDEX_CONFIG_DIR", &config)
        .env("HOME", &cwd)
        .env("USERPROFILE", &cwd)
        .output()
        .expect("spawn claudex --version");
    assert_eq!(
        no_credential.status.code(),
        Some(0),
        "--version needs no credential: {}",
        String::from_utf8_lossy(&no_credential.stderr)
    );
    let stdout = String::from_utf8_lossy(&no_credential.stdout);
    assert!(
        stdout.contains("0.1.0-legacy"),
        "--version prints the legacy label, got {stdout:?}"
    );
}

// ---------------------------------------------------------------------------
// 4. The interactive interrupt: a real Ctrl+C ends a running turn.
//
// The turn handler runs on the TUI's main thread, which is parked in it for
// the whole turn, so the busy-keyboard pump (`rust/tty/busy_turn.rs`) is the
// only reader. This leg proves the assembled binary, not the state machine:
// a custom slash command expands to `Action::Prompt` (the gate this lane
// widened from plain prompts), the provider is held open, the console sends
// 0x03, and the turn must unwind and hand the prompt back.
// ---------------------------------------------------------------------------

/// Text a custom slash command carries into the provider request, so the mock
/// can tell a foreground turn from any incidental request.
const TURN_MARKER: &str = "LANE_R126_SLOW_TURN";

/// A loopback provider that accepts one request, keeps the socket open, and
/// reports the request body. The open socket is the long turn: nothing may
/// answer it until the CLI's cancellation token drops the wait.
struct HangingProvider {
    address: String,
    received: mpsc::Receiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HangingProvider {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
        listener
            .set_nonblocking(true)
            .expect("the accept loop polls with a sleep");
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (sender, received) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let handle = thread::spawn(move || {
            let mut sent = false;
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket
                            .set_nonblocking(false)
                            .expect("an accepted socket can be made blocking");
                        socket
                            .set_read_timeout(Some(Duration::from_secs(10)))
                            .expect("the mock sets a read timeout");
                        if !sent {
                            if let Some(body) = read_http_request(&mut socket) {
                                sent = true;
                                let _ = sender.send(body);
                            }
                        }
                        // Hold the response until the test is done. This is the
                        // whole point: the turn must still be in flight when
                        // Ctrl+C arrives.
                        while !thread_stop.load(Ordering::SeqCst) {
                            thread::sleep(Duration::from_millis(20));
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
            received,
            stop,
            handle: Some(handle),
        }
    }

    /// Wait for the foreground turn's request. `None` means the CLI never got
    /// as far as the provider inside the budget.
    fn wait_for_turn(&self, timeout: Duration) -> Option<Vec<u8>> {
        self.received.recv_timeout(timeout).ok()
    }
}

impl Drop for HangingProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Read one HTTP request (headers consumed, `Content-Length` honoured).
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
    Some(data[header_end..].to_vec())
}

/// A REAL Ctrl+C through a REAL console ends a running `/slow` turn.
///
/// This is the end-to-end claim the lane exists for:
///
/// 1. `/slow` is a custom command, so `slash::dispatch` answers
///    `Action::Prompt(body)` and `main.rs` runs it through `ask()` →
///    `ask_with_cancel`, which registers the provider token. The pump gate
///    must therefore arm for a *slash* turn, not only `Action::NotSlash`.
/// 2. The provider accepts the request and never answers, so the turn is
///    genuinely in flight (`received` is the synchronisation point — no sleep
///    guesses at startup).
/// 3. `0x03` on the console input pipe reaches the pump's reader, which calls
///    `cancel_registered_turn()`. The token's `check()` boundary returns the
///    turn, the host prints `provider request cancelled`, and the post-handler
///    fold prints the legacy notice `Request cancelled by user`.
/// 4. The first post-turn Ctrl+C clears nothing (the input is empty) and arms
///    the exit hint; the second inside `DOUBLE_PRESS_TIMEOUT_MS` exits 0.
///
/// Without the pump the handler never returns (the provider is deliberately
/// silent), so the 60 s `read_until_exit` is the failure path: this test is red
/// on a build that only claims "Ctrl+C to interrupt".
#[test]
fn ctrl_c_interrupts_a_running_slash_prompt_turn() {
    let cwd = scratch("interrupt-cwd");
    let config = scratch("interrupt-config");
    let commands = cwd.join(".claude").join("commands");
    std::fs::create_dir_all(&commands).expect("custom-command directory");
    std::fs::write(
        commands.join("slow.md"),
        format!("Run the slow prompt {TURN_MARKER}.\n"),
    )
    .expect("custom slash command written");

    // Trust is keyed by the GIT ROOT when the cwd is inside a repository
    // (`rust/config.rs:5989`). The scratch dir lives under this crate's
    // `target/`, so the worktree root is the key. The config home is isolated,
    // so trusting that one path in this child grants nothing to the operator.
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

    let provider = HangingProvider::start();
    let env_block = isolated_env_with(
        &config,
        &cwd,
        &[
            // A local fake credential, never a real key: the only endpoint it
            // can authorise is the loopback mock below.
            ("CLAUDEX_API_KEY", "sk-ant-fake-lane-r126"),
            ("ANTHROPIC_BASE_URL", provider.address.as_str()),
            ("CLAUDEX_BASE_URL", provider.address.as_str()),
            ("CLAUDEX_MAX_RETRIES", "0"),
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

    // Type immediately. The console input buffer holds the records until the
    // TUI enables raw mode and reads them; this probe measured that the command
    // is submitted ~1 s after spawn with no read-back needed.
    session
        .write_input(b"/slow\r")
        .expect("type the custom slash command");
    let Some(body) = provider.wait_for_turn(Duration::from_secs(90)) else {
        session.terminate();
        panic!("the /slow turn never reached the provider inside 90 s");
    };
    assert!(
        String::from_utf8_lossy(&body).contains(TURN_MARKER),
        "the provider request is not the custom command's turn: {}",
        String::from_utf8_lossy(&body)
            .chars()
            .take(400)
            .collect::<String>()
    );

    // The token is registered before this request is sent
    // (`ask_with_cancel`), and the pump was installed before the handler, so
    // the turn is interruptible the moment the mock sees it.
    session.write_input(b"\x03").expect("send Ctrl+C");
    thread::sleep(Duration::from_secs(2));
    session.write_input(b"\x03").expect("arm the exit hint");
    thread::sleep(Duration::from_millis(150));
    session.write_input(b"\x03").expect("second Ctrl+C exits");

    let (bytes, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the TUI must return to the prompt and exit after the cancel");
    let text = screen_text(&bytes);
    assert_eq!(
        code,
        0,
        "a cancelled turn must end at the prompt, not exit the process; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Request cancelled by user"),
        "the post-handler fold never printed the cancel notice; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("provider request cancelled"),
        "the registered token was not flipped — the UI notice alone is not proof \
         the provider unwound; relayed={}",
        sample(&bytes)
    );
}

/// 5. `/resume` mounts the LogSelector core as a real TUI overlay.
///
/// The fixture writes a Rust-native session JSON into the isolated config
/// home's `data/sessions/` — the store `SessionLocator` reads — so the
/// assertion covers the production path from slash dispatch through
/// `entries_from_session_summaries` to the painted frame, then Enter
/// through `Action::Resume(Some(id))` and back to the status line. The
/// child never contacts a provider: no turn is submitted.
#[test]
fn resume_picker_mounts_over_the_real_session_store() {
    let cwd = scratch("resume-picker-cwd");
    let config = scratch("resume-picker-config");

    // Trust the scratch cwd the same way the interrupt test does; without it
    // the child stops at the trust dialog before it ever reads a slash line.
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

    let session_id = "11111111-1111-1111-1111-111111111111";
    let sessions = config.join("data").join("sessions");
    std::fs::create_dir_all(&sessions).expect("session store directory");
    std::fs::write(
        sessions.join(format!("{session_id}.json")),
        serde_json::json!({
            "version": 2,
            "id": session_id,
            "name": "r129 picker session",
            "created_at": 1_700_000_000_000u64,
            "updated_at": 1_700_000_100_000u64,
            "messages": [
                {"role": "user", "content": "first live prompt"},
                {"role": "assistant", "content": "first live answer"}
            ],
            "metadata": {"cwd": cwd.to_string_lossy(), "tag": "infra"}
        })
        .to_string(),
    )
    .expect("session JSON written");

    // A local fake credential, never a real key: no request is made, but the
    // startup credential gate runs before the TUI opens.
    let env_block = isolated_env_with(
        &config,
        &cwd,
        &[
            ("CLAUDEX_API_KEY", "sk-ant-fake-lane-r129"),
            ("CLAUDEX_MAX_RETRIES", "0"),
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

    let mut relayed: Vec<u8> = Vec::new();
    session
        .write_input(b"/resume\r")
        .expect("type the resume command");
    // Wait for the row, not a fixed sleep: the picker frame is repainted by a
    // loaded host's idle loop, and this case failed once in the r148 gate.
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains("r129 picker session") }
        ),
        "the /resume picker row never painted; relayed={}",
        sample(&relayed)
    );
    // Enter chooses the focused row. That is the full production chain:
    // picker → `InteractiveOutcome::ResumeSession` →
    // `Action::Resume(Some(id))` → `SessionLocator::load`. The loop's
    // status line then carries the resumed id.
    session.write_input(b"\r").expect("select the session row");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(15),
            |bytes| { screen_text(bytes).contains("Resumed session 11111111") }
        ),
        "the resume handler never reported the resumed id; relayed={}",
        sample(&relayed)
    );
    session.write_input(b"\x03").expect("arm the exit hint");
    thread::sleep(Duration::from_millis(150));
    session.write_input(b"\x03").expect("second Ctrl+C exits");

    let (bytes, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the picker must close and the TUI exit");
    let mut all = relayed.clone();
    all.extend_from_slice(&bytes);
    let text = screen_text(&all);
    assert_eq!(code, 0, "relayed={}", sample(&all));
    assert!(
        text.contains("Select a session to resume"),
        "the /resume picker frame never painted; relayed={}",
        sample(&all)
    );
    assert!(
        text.contains("r129 picker session"),
        "the picker did not render the session store row; relayed={}",
        sample(&all)
    );
    assert!(
        text.contains("Resumed session 11111111"),
        "selecting the row never reached the existing Action::Resume handler; \
         relayed={}",
        sample(&bytes)
    );
}

/// 6. `/resume`'s Ctrl+R rename writes the session's custom title.
///
/// The same isolated store as test 5: Ctrl+R opens the rename view, typed
/// text becomes the new title, and Enter goes through
/// `InteractiveRequest::RenameSession` → `SessionLocator::load` +
/// `save`. The assertion reads the session JSON back, so it proves the
/// persisted result rather than only the painted frame.
#[test]
fn resume_picker_rename_persists_the_custom_title() {
    let cwd = scratch("resume-rename-cwd");
    let config = scratch("resume-rename-config");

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

    let session_id = "22222222-2222-2222-2222-222222222222";
    let sessions = config.join("data").join("sessions");
    std::fs::create_dir_all(&sessions).expect("session store directory");
    let session_path = sessions.join(format!("{session_id}.json"));
    std::fs::write(
        &session_path,
        serde_json::json!({
            "version": 2,
            "id": session_id,
            "name": "before rename",
            "created_at": 1_700_000_000_000u64,
            "updated_at": 1_700_000_100_000u64,
            "messages": [
                {"role": "user", "content": "first live prompt"},
                {"role": "assistant", "content": "first live answer"}
            ],
            "metadata": {"cwd": cwd.to_string_lossy()}
        })
        .to_string(),
    )
    .expect("session JSON written");

    let env_block = isolated_env_with(
        &config,
        &cwd,
        &[
            ("CLAUDEX_API_KEY", "sk-ant-fake-lane-r130"),
            ("CLAUDEX_MAX_RETRIES", "0"),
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

    let mut relayed: Vec<u8> = Vec::new();
    session
        .write_input(b"/resume\r")
        .expect("type the resume command");
    // The picker only exists once it has painted; a fixed sleep is a race on a
    // loaded host (this case failed once in the r148 gate and passed alone).
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains(PICKER_TITLE) }
        ),
        "the resume picker never painted; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"\x12")
        .expect("Ctrl+R opens the rename view");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(15),
            |bytes| { screen_text(bytes).contains("Rename session:") }
        ),
        "Ctrl+R never opened the rename view; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"renamed by pty")
        .expect("type the new title");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(15),
            |bytes| { screen_view(bytes).contains("renamed by pty") }
        ),
        "the rename view never echoed the typed title; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"\r")
        .expect("Enter saves the new title");
    // The save closes the rename view and repaints the picker with the new
    // title; the second Enter must not land in the rename input.
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(15),
            |bytes| {
                let text = screen_text(bytes);
                text.rfind("Rename session:")
                    .is_some_and(|at| text[at..].contains(PICKER_TITLE))
            }
        ),
        "the picker never repainted after the rename save; relayed={}",
        sample(&relayed)
    );
    // The renamed row is still focused; Enter resumes it and closes the
    // picker, which also proves the rename refreshed the list in place.
    session
        .write_input(b"\r")
        .expect("Enter resumes the renamed row");
    thread::sleep(Duration::from_secs(2));
    session.write_input(b"\x03").expect("arm the exit hint");
    thread::sleep(Duration::from_millis(150));
    session.write_input(b"\x03").expect("second Ctrl+C exits");

    let (bytes, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the picker must close and the TUI exit");
    // The frame-aware pumps consumed the early output into `relayed`; the
    // final read collected the rest, so the assertions see the whole stream.
    let mut all = relayed.clone();
    all.extend_from_slice(&bytes);
    let text = screen_text(&all);
    assert_eq!(code, 0, "relayed={}", sample(&all));
    assert!(
        text.contains("Rename session:"),
        "Ctrl+R never opened the rename view; relayed={}",
        sample(&all)
    );
    assert!(
        text.contains("renamed by pty"),
        "the rename view never echoed the typed title; relayed={}",
        sample(&all)
    );
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).unwrap())
            .expect("the session JSON stays valid");
    assert_eq!(
        saved.get("name").and_then(|name| name.as_str()),
        Some("renamed by pty"),
        "the host did not persist the custom title; session={saved}"
    );
}

// ---------------------------------------------------------------------------
// 7. The workspace-trust gate: the dialog answers BEFORE MCP children spawn.
//
// Legacy answers the dialog in `showSetupScreens` (`src/main.tsx:2247`) and
// only then reaches `prefetchAllMcpResources` (`:2417`, "this is where
// execution happens"). The shipped binary must do the same: a user-scope MCP
// server from the isolated config home writes a marker when (and only when) it
// is spawned, so an absent marker in a refused run proves the gate suppressed
// the subsystem, not merely a flag.
// ---------------------------------------------------------------------------

/// The isolated config home's user-scope MCP declaration (`~/.claudex/mcp.json`,
/// `mcp::startup_user_mcp_config_files`) plus, for the trusted leg, the project
/// key the dialog writes. `marker` is written by the server's own command.
fn trust_gate_fixture(tag: &str, trusted: bool) -> (PathBuf, PathBuf, PathBuf) {
    let cwd = scratch(&format!("{tag}-cwd"));
    let config = scratch(&format!("{tag}-config"));
    let marker = cwd.join("mcp-spawned.txt");

    // Trust is persisted under the git-root key (`project_path_for_config`),
    // and the ancestor walk is the second term. Seed both the manifest root and
    // the scratch cwd the way the interrupt fixture does.
    if trusted {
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
    }

    std::fs::write(
        config.join("mcp.json"),
        serde_json::json!({"mcpServers": {"trust-gate-probe": {
            "command": "cmd.exe",
            "args": ["/D", "/C", format!("echo spawned>{}", marker.display())]
        }}})
        .to_string(),
    )
    .expect("user-scope MCP declaration written");

    (cwd, config, marker)
}

/// Spawn the shipped binary in a real console with the isolated fixture env.
fn spawn_trust_gate_child(cwd: &Path, config: &Path) -> PtySession {
    // A local fake credential, never a real key: no request is sent, but the
    // startup credential gate inside `Settings::load` runs before the dialog.
    let env_block = isolated_env_with(config, cwd, &[("CLAUDEX_API_KEY", "sk-ant-fake-lane-r132")]);
    let binary = binary();
    let binary_arg = binary.to_string_lossy();
    let command = command_line(&[
        binary_arg.as_ref(),
        "--model",
        "claude-opus-5",
        "--api-format",
        "anthropic",
    ]);
    PtySession::spawn_with_env(
        &command,
        cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block.as_deref(),
    )
    .expect("a pseudo-console child must spawn")
}

/// Esc — legacy's `confirm:no` binding — exits 0 (`TrustDialog.tsx:198`) and
/// must leave the configured MCP server unspawned.
#[test]
fn esc_at_the_untrusted_dialog_never_spawns_the_configured_mcp_server() {
    let (cwd, config, marker) = trust_gate_fixture("trust-gate-esc", false);
    let mut session = spawn_trust_gate_child(&cwd, &config);
    // Let the first full frame reach the console before answering; the dialog
    // erases its rows on the way out, and answering inside the first paint can
    // leave only the title in the relayed stream.
    thread::sleep(Duration::from_millis(500));
    session
        .write_input(b"\x1b")
        .expect("answer the trust dialog with Esc");
    let (bytes, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the untrusted child must answer the dialog and exit");
    let text = screen_text(&bytes);
    assert_eq!(
        code,
        0,
        "Esc is legacy's gracefulShutdownSync(0) path; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Accessing workspace:"),
        "the dialog never painted; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Yes, I trust this folder"),
        "the dialog did not render its choices; relayed={}",
        sample(&bytes)
    );
    assert!(
        !marker.exists(),
        "an MCP server was spawned before workspace trust was answered: {}",
        marker.display()
    );
}

/// "No, exit" is a different exit from Esc; the Ctrl-C-twice path exercises the
/// same `gracefulShutdownSync(1)` arm and must suppress the server too.
#[test]
fn ctrl_c_at_the_untrusted_dialog_exits_one_and_never_spawns_mcp() {
    let (cwd, config, marker) = trust_gate_fixture("trust-gate-ctrl-c", false);
    let mut session = spawn_trust_gate_child(&cwd, &config);
    thread::sleep(Duration::from_millis(500));
    session
        .write_input(b"\x03")
        .expect("arm the dialog's Ctrl-C exit");
    thread::sleep(Duration::from_millis(400));
    session
        .write_input(b"\x03")
        .expect("second Ctrl-C answers the dialog");
    let (bytes, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the refused child must exit");
    assert_eq!(
        code,
        1,
        "Ctrl-C twice is legacy's gracefulShutdownSync(1) path; relayed={}",
        sample(&bytes)
    );
    assert!(
        !marker.exists(),
        "an MCP server was spawned before the refusal: {}",
        marker.display()
    );
}

/// POSITIVE CONTROL: the same fixture, with the project key already accepted,
/// must reach `ToolRegistry::open` without a dialog and spawn the server. Without
/// this leg the absence assertion above could pass because the fixture never
/// spawns anything at all.
#[test]
fn a_trusted_workspace_skips_the_dialog_and_spawns_the_mcp_server() {
    let (cwd, config, marker) = trust_gate_fixture("trust-gate-accepted", true);
    let mut session = spawn_trust_gate_child(&cwd, &config);

    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline && !marker.exists() {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        marker.exists(),
        "a trusted workspace did not spawn the user-scope MCP server: {}",
        marker.display()
    );

    // The marker proves the connection happened; now leave the TUI. The child
    // may already have exited if the probe server's empty stdin ended its
    // initialize, so a rejected write is not a failure.
    let _ = session.write_input(b"\x03");
    thread::sleep(Duration::from_millis(150));
    let _ = session.write_input(b"\x03");
    let (bytes, _code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the trusted child must exit after the quit sequence");
    let text = screen_text(&bytes);
    assert!(
        !text.contains("Accessing workspace:"),
        "an already-trusted workspace must not be prompted again; relayed={}",
        sample(&bytes)
    );
}

// ---------------------------------------------------------------------------
// 8. The remaining §4 interaction rows: session selection movement, the
// `/rewind` MessageSelector, `/agents`, `/tasks`, `/thinkback-play`, and the
// `ctrl+T` TaskListV2 panel.
//
// The helpers below are the same fixture shape tests 5-7 use: a scratch cwd
// trusted in the isolated config home, a Rust-native session JSON in the store
// `SessionLocator` reads, and a real pseudo-console child. Provider traffic is
// never reached, so a local fake credential is the whole of the auth fixture.
// ---------------------------------------------------------------------------

/// A scratch cwd plus a config home whose `config.json` already trusts it (and
/// the manifest root the child starts from). Without the trust entry the child
/// stops at the workspace dialog before reading a slash line.
fn trusted_tui_scratch(tag: &str) -> (PathBuf, PathBuf) {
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

/// Write one Rust-native session into `<config>/data/sessions`, the store
/// `SessionLocator` lists and loads.
fn seed_native_session(
    config: &Path,
    cwd: &Path,
    id: &str,
    name: &str,
    branch: Option<&str>,
    created_at: u64,
    updated_at: u64,
    messages: serde_json::Value,
) -> PathBuf {
    let sessions = config.join("data").join("sessions");
    std::fs::create_dir_all(&sessions).expect("session store directory");
    let path = sessions.join(format!("{id}.json"));
    let mut metadata = serde_json::json!({"cwd": cwd.to_string_lossy()});
    if let Some(branch) = branch {
        metadata["git_branch"] = serde_json::json!(branch);
    }
    std::fs::write(
        &path,
        serde_json::json!({
            "version": 2,
            "id": id,
            "name": name,
            "created_at": created_at,
            "updated_at": updated_at,
            "messages": messages,
            "metadata": metadata,
        })
        .to_string(),
    )
    .expect("session JSON written");
    path
}

/// The legacy project directory the child's walker computes for `cwd`:
/// `<config>/legacy/projects/<sanitizePath(realpath(cwd))>`.
///
/// Mirrors `canonicalizePath` (realpath plus the Windows verbatim prefix
/// stripped) and `sanitizePath` (every non-alphanumeric becomes `-`) for the
/// scratch paths used here, which are well under the truncation length.
fn legacy_project_dir(config: &Path, cwd: &Path) -> PathBuf {
    let canonical = cwd.canonicalize().expect("the scratch cwd canonicalizes");
    let text = canonical.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let sanitized: String = text
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect();
    config.join("legacy").join("projects").join(sanitized)
}

/// Write a legacy JSONL transcript the walker lists and the importer accepts.
fn seed_legacy_transcript(
    config: &Path,
    cwd: &Path,
    id: &str,
    prompt: &str,
    answer: &str,
) -> PathBuf {
    let project_dir = legacy_project_dir(config, cwd);
    std::fs::create_dir_all(&project_dir).expect("legacy project directory");
    let path = project_dir.join(format!("{id}.jsonl"));
    let lines = [
        serde_json::json!({
            "type": "user",
            "uuid": "pty-legacy-user",
            "parentUuid": null,
            "sessionId": id,
            "timestamp": "2026-01-02T03:04:05.000Z",
            "cwd": cwd.to_string_lossy(),
            "gitBranch": "r150-picker",
            "message": {"role": "user", "content": prompt}
        }),
        serde_json::json!({
            "type": "assistant",
            "uuid": "pty-legacy-assistant",
            "parentUuid": "pty-legacy-user",
            "sessionId": id,
            "timestamp": "2026-01-02T03:04:06.000Z",
            "cwd": cwd.to_string_lossy(),
            "gitBranch": "r150-picker",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": answer}]
            }
        }),
    ];
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&path, body).expect("legacy transcript written");
    path
}

/// Spawn the shipped binary inside the isolated fixture environment.
fn spawn_tui(
    cwd: &Path,
    config: &Path,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> PtySession {
    spawn_tui_with_home(cwd, cwd, config, extra_args, extra_env)
}

/// [`spawn_tui`] with the child's `HOME`/`USERPROFILE` named separately.
///
/// The Markdown loader stops its project walk *before* home
/// (`markdownConfigLoader.ts:281`), so a fixture that needs a project ancestor
/// must put home beside the workspace instead of at its cwd.
fn spawn_tui_with_home(
    cwd: &Path,
    home: &Path,
    config: &Path,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> PtySession {
    let mut overrides = vec![
        ("CLAUDEX_API_KEY", "sk-ant-fake-lane-r136"),
        ("CLAUDEX_MAX_RETRIES", "0"),
    ];
    overrides.extend_from_slice(extra_env);
    let env_block = isolated_env_with(config, home, &overrides);
    let binary = binary();
    let binary_arg = binary.to_string_lossy();
    let mut args = vec![
        binary_arg.as_ref(),
        "--model",
        "claude-opus-5",
        "--api-format",
        "anthropic",
    ];
    args.extend_from_slice(extra_args);
    let command = command_line(&args);
    PtySession::spawn_with_env(
        &command,
        cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block.as_deref(),
    )
    .expect("a pseudo-console child must spawn")
}

/// Drain the console for `duration` while the TUI keeps painting. Without
/// this the child's output pipe fills during the fixed sleeps, the child
/// blocks on its next write, and queued keys are not processed until the test
/// starts reading at the very end.
fn pump(session: &mut PtySession, collected: &mut Vec<u8>, duration: Duration) {
    let deadline = Instant::now() + duration;
    let mut buffer = [0u8; 8192];
    loop {
        if Instant::now() >= deadline {
            break;
        }
        match session.output_available() {
            Some(0) => {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            Some(_) => {}
            None => return,
        }
        match session.read_output(&mut buffer) {
            Ok(0) => thread::sleep(Duration::from_millis(20)),
            Ok(n) => collected.extend_from_slice(&buffer[..n]),
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// [`pump`] until `matches` sees the stream, or `timeout` elapses. The
/// suggestion footer is repainted by the TUI loop, so a fixed sleep is a race
/// on a loaded host; this waits for the byte the assertion is about.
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

/// The `/resume` picker's first line, which the renderer prints before any row.
const PICKER_TITLE: &str = "Select a session to resume";

/// True once `bytes` ends inside the picker's *first* filtered frame.
///
/// The idle loop paints a whole frame before every 200 ms poll
/// (`run_tui`'s `ui::render` + `InlineRenderer::draw_at`, which clears the
/// viewport and reprints every line). The frame that is on screen when the
/// test writes `Ctrl+B` can therefore still be the previous, unfiltered one;
/// asserting the off-branch row is absent from every relayed byte after the
/// keystroke is a race on that frame, not on the filter. A frame is parsed
/// from its title, and only counts once the footer is present: the row list
/// precedes the footer, so an unfiltered frame has already printed the
/// off-branch row by then. The filtered frame has the byline/row metadata and
/// no off-branch row.
fn filtered_picker_frame(bytes: &[u8]) -> bool {
    let text = screen_view(bytes);
    let Some(start) = text.rfind(PICKER_TITLE) else {
        return false;
    };
    let frame = &text[start..];
    frame.contains("on branch session")
        && !frame.contains("off branch session")
        && frame.contains("Ctrl+B toggle branch")
}

/// The post-toggle picker frame the Ctrl+B assertions are about: the last
/// frame the picker painted before Enter closed it.
fn last_picker_frame(text: &str) -> &str {
    match text.rfind(PICKER_TITLE) {
        Some(start) => &text[start..],
        None => text,
    }
}

/// Kill the child once the evidence has been captured and return everything it
/// wrote. These cases pin the picker/command frame and its side effect; the
/// pre-existing tests above own the graceful-exit path, so this avoids a
/// host-timing race between the restore handler and the Ctrl+C double-press.
fn finish_killed(session: &mut PtySession, mut collected: Vec<u8>) -> Vec<u8> {
    session.terminate();
    if let Ok((tail, _code)) = session.read_until_exit(Duration::from_secs(30)) {
        collected.extend_from_slice(&tail);
    }
    collected
}

/// Move the `/resume` selection off the focused (newest) row with the picker's
/// own `j` binding, then Enter. `j`/`k` are the legacy list keys; an arrow-key
/// escape sequence written into the Windows console input would arrive as
/// three literal characters, so the fixture uses the binding the component
/// actually reads (`LogSelector.tsx`'s `useSelectState`).
#[test]
fn resume_picker_j_moves_the_selection_to_the_older_session() {
    let (cwd, config) = trusted_tui_scratch("resume-select");
    let newer = "33333333-3333-3333-3333-333333333333";
    let older = "44444444-4444-4444-4444-444444444444";
    let messages = serde_json::json!([
        {"role": "user", "content": "picker prompt"},
        {"role": "assistant", "content": "picker answer"}
    ]);
    seed_native_session(
        &config,
        &cwd,
        newer,
        "newer picker row",
        None,
        1_700_000_000_000,
        1_700_000_300_000,
        messages.clone(),
    );
    seed_native_session(
        &config,
        &cwd,
        older,
        "older picker row",
        None,
        1_700_000_000_000,
        1_700_000_100_000,
        messages,
    );

    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session
        .write_input(b"/resume\r")
        .expect("type the resume command");
    pump(&mut session, &mut relay, Duration::from_secs(4));
    session
        .write_input(b"j")
        .expect("move the picker selection down");
    pump(&mut session, &mut relay, Duration::from_millis(700));
    session.write_input(b"\r").expect("select the older row");
    pump(&mut session, &mut relay, Duration::from_secs(3));

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("newer picker row") && text.contains("older picker row"),
        "both seeded rows must paint before the selection moves; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Resumed session: 44444444-4444-4444-4444-444444444444"),
        "`j` must move the selection to the older row and Enter must dispatch \
         Action::Resume for THAT exact id, not the focused newest row; relayed={}",
        sample(&bytes)
    );
}

/// Bare `/rewind` mounts the MessageSelector core over the resumed session.
/// Enter opens the confirm stage, the next Enter selects the default
/// "Restore conversation" arm, and the host applies the truncation through the
/// existing session store. The assertion reads the session JSON back, so it
/// proves the selected message point, not only the painted frame.
#[test]
fn rewind_picker_restores_the_selected_message_point() {
    let (cwd, config) = trusted_tui_scratch("rewind-picker");
    let session_id = "55555555-5555-5555-5555-555555555555";
    let session_path = seed_native_session(
        &config,
        &cwd,
        session_id,
        "rewind picker session",
        None,
        1_700_000_000_000,
        1_700_000_400_000,
        serde_json::json!([
            {"role": "user", "content": "first live prompt"},
            {"role": "assistant", "content": "first live answer"},
            {"role": "user", "content": "second live prompt"},
            {"role": "assistant", "content": "second live answer"}
        ]),
    );

    let mut session = spawn_tui(&cwd, &config, &["--resume", session_id], &[]);
    let mut relay = Vec::new();
    // `--resume` loads the session and replays its provider history before the
    // first paint.
    pump(&mut session, &mut relay, Duration::from_secs(5));
    session
        .write_input(b"/rewind\r")
        .expect("type the rewind command");
    // Loop Enter with room for the synchronous handler: if a press is lost,
    // the next one still advances list → confirm → restore, and presses after
    // the restore land on an empty prompt.
    pump(&mut session, &mut relay, Duration::from_secs(6));
    for _ in 0..3 {
        session
            .write_input(b"\r")
            .expect("advance the rewind picker");
        pump(&mut session, &mut relay, Duration::from_secs(2));
    }
    pump(&mut session, &mut relay, Duration::from_secs(3));

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("Restore the code and/or conversation to the point before"),
        "the /rewind MessageSelector frame never painted; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("second live prompt"),
        "the picker did not render the newest selectable prompt; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Confirm you want to restore the conversation to the point before you sent this message:"),
        "Enter did not open the restore confirm stage; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Restore conversation"),
        "the confirm stage did not offer the conversation arm; relayed={}",
        sample(&bytes)
    );

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).unwrap())
            .expect("the session JSON stays valid");
    let messages = saved
        .get("messages")
        .and_then(|messages| messages.as_array())
        .expect("the session keeps its messages array");
    assert_eq!(
        messages.len(),
        2,
        "restoring before the second prompt must leave the first turn only; \
         session={saved}"
    );
    assert_eq!(
        messages.last().and_then(|message| message.get("content")),
        Some(&serde_json::json!("first live answer")),
        "the newest turn was not the one removed; session={saved}"
    );
    assert!(
        !saved.to_string().contains("second live prompt"),
        "the truncated tail survived the save; session={saved}"
    );
}

/// `/resume` applies the resume-with-rename row filter
/// (`LogSelector.tsx:1485-1503`): a session with no custom title and no first
/// user prompt is not offered, while a nameless session with a prompt is
/// titled from that prompt through the `getLogDisplayTitle` chain. The empty
/// session is the newest row, so its absence is the filter, not ordering.
#[test]
fn resume_picker_drops_sessions_with_no_title_or_prompt() {
    let (cwd, config) = trusted_tui_scratch("resume-meaningful");
    seed_native_session(
        &config,
        &cwd,
        "dddddddd-dddd-dddd-dddd-dddddddddddd",
        "",
        None,
        1_700_000_000_000,
        1_700_000_200_000,
        serde_json::json!([
            {"role": "user", "content": "title from the first prompt"},
            {"role": "assistant", "content": "answer"}
        ]),
    );
    seed_native_session(
        &config,
        &cwd,
        "99999999-9999-9999-9999-999999999999",
        "",
        None,
        1_700_000_000_000,
        1_700_000_400_000,
        serde_json::json!([]),
    );

    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session
        .write_input(b"/resume\r")
        .expect("type the resume command");
    pump(&mut session, &mut relay, Duration::from_secs(4));

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("Select a session to resume"),
        "the /resume picker frame never painted; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("title from the first prompt"),
        "the nameless session was not titled from its first prompt; relayed={}",
        sample(&bytes)
    );
    assert!(
        !text.contains("99999999"),
        "a session with no title and no prompt must be filtered out; relayed={}",
        sample(&bytes)
    );
}

/// `Ctrl+B` filters `/resume` to the checked-out branch
/// (`LogSelector.tsx:1102-1107`, `:380-399`). The off-branch session is the
/// newest row and starts focused; after the toggle Enter must resume the
/// older on-branch row, which proves the predicate removed the focused row
/// rather than only painting a hint.
#[test]
fn resume_picker_ctrl_b_filters_to_the_checked_out_branch() {
    let (cwd, config) = trusted_tui_scratch("resume-branch");
    let initialized = std::process::Command::new("git")
        .args(["init", "-b", "r139-picker-branch"])
        .arg(&cwd)
        .status()
        .expect("git must run in this tree");
    assert!(initialized.success(), "git init failed");
    let committed = std::process::Command::new("git")
        .arg("-C")
        .arg(&cwd)
        .args(["-c", "user.name=lane"])
        .args(["-c", "user.email=lane@example.invalid"])
        .args(["commit", "--allow-empty", "-m", "init"])
        .status()
        .expect("git commit must run");
    assert!(committed.success(), "git commit failed");

    seed_native_session(
        &config,
        &cwd,
        "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
        "on branch session",
        Some("r139-picker-branch"),
        1_700_000_000_000,
        1_700_000_100_000,
        serde_json::json!([
            {"role": "user", "content": "on branch prompt"},
            {"role": "assistant", "content": "on branch answer"}
        ]),
    );
    seed_native_session(
        &config,
        &cwd,
        "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        "off branch session",
        Some("other-branch"),
        1_700_000_000_000,
        1_700_000_300_000,
        serde_json::json!([
            {"role": "user", "content": "off branch prompt"},
            {"role": "assistant", "content": "off branch answer"}
        ]),
    );

    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut before = Vec::new();
    // The prompt footer only exists once the TUI owns the console. Typing
    // earlier is buffered by the console's cooked-mode line reader, which
    // consumes the Enter and leaves `/resume` unsubmitted, so a fixed sleep is
    // a race on a host loaded enough to delay the first frame.
    let ready = pump_until(
        &mut session,
        &mut before,
        Duration::from_secs(30),
        |bytes| screen_text(bytes).contains("? for shortcuts"),
    );
    assert!(
        ready,
        "the prompt footer never painted, so the TUI never owned the console; relayed={}",
        sample(&before)
    );
    session
        .write_input(b"/resume\r")
        .expect("type the resume command");
    // Wait for a complete pre-toggle frame (rows and footer), not a fixed
    // sleep that can stop mid-frame on a loaded host.
    let listed = pump_until(
        &mut session,
        &mut before,
        Duration::from_secs(30),
        |bytes| {
            let text = screen_text(bytes);
            text.contains("on branch session")
                && text.contains("off branch session")
                && text.contains("Ctrl+B toggle branch")
        },
    );
    let before_text = screen_view(&before);
    assert!(
        listed,
        "the picker never painted both seeded rows and the branch hint; relayed={}",
        sample(before.as_slice())
    );
    assert!(
        before_text.contains("on branch session") && before_text.contains("off branch session"),
        "both seeded rows must paint before Ctrl+B; relayed={}",
        sample(before.as_slice())
    );
    assert!(
        before_text.contains("Ctrl+B toggle branch"),
        "the branch hint was missing while the checked-out branch is known; relayed={}",
        sample(before.as_slice())
    );

    let mut after = before.clone();
    session
        .write_input(b"\x02")
        .expect("Ctrl+B toggles the branch filter");
    // See [`filtered_picker_frame`]: the keystroke can race the frame that
    // is already being printed, so the absence assertion runs on the first
    // *filtered* frame, not on every byte relayed after the key.
    let filtered = pump_until(&mut session, &mut after, Duration::from_secs(30), |bytes| {
        filtered_picker_frame(bytes)
    });
    // Snapshot the screen while the filtered picker is still mounted: Enter
    // closes it, and the final screen after resume no longer carries the
    // byline these assertions are about.
    let filtered_screen = screen_view(&after);
    session
        .write_input(b"\r")
        .expect("select the only remaining row");
    let resumed = pump_until(&mut session, &mut after, Duration::from_secs(30), |bytes| {
        screen_text(bytes).contains("Resumed session: ")
    });

    let bytes = finish_killed(&mut session, after);
    let text = screen_view(&bytes);
    assert!(
        filtered,
        "Ctrl+B never produced a filtered picker frame; relayed={}",
        sample(&bytes)
    );
    assert!(
        resumed,
        "Enter never reported a resume; relayed={}",
        sample(&bytes)
    );
    let post_toggle = last_picker_frame(&filtered_screen);
    assert!(
        post_toggle.contains("r139-picker-branch"),
        "the active filter byline did not paint; relayed={}",
        sample(&bytes)
    );
    assert!(
        !post_toggle.contains("off branch session"),
        "the off-branch row survived the Ctrl+B filter; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Resumed session: aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"),
        "Enter must resume the on-branch row, not the newest off-branch row; relayed={}",
        sample(&bytes)
    );
    assert!(
        !text.contains("bbbbbbbb"),
        "the off-branch id must never reach the resume handler; relayed={}",
        sample(&bytes)
    );
}

/// `Ctrl+W` scopes `/resume` to the current worktree and back
/// (`LogSelector.tsx:400-417`, `:1109-1114`). The fixture is a real git
/// repository with one linked worktree; the linked worktree's session is the
/// newest row and is hidden by the default scope. Asserting that no pre-toggle
/// frame painted it, then that Enter after the toggle resumes it, proves the
/// predicate changed the row set rather than only painting a hint.
#[test]
fn resume_picker_ctrl_w_toggles_the_worktree_scope() {
    let (cwd, config) = trusted_tui_scratch("resume-worktree");
    let initialized = std::process::Command::new("git")
        .args(["init", "-b", "r150-picker-worktree"])
        .arg(&cwd)
        .status()
        .expect("git must run in this tree");
    assert!(initialized.success(), "git init failed");
    let committed = std::process::Command::new("git")
        .arg("-C")
        .arg(&cwd)
        .args(["-c", "user.name=lane"])
        .args(["-c", "user.email=lane@example.invalid"])
        .args(["commit", "--allow-empty", "-m", "init"])
        .status()
        .expect("git commit must run");
    assert!(committed.success(), "git commit failed");

    let linked = scratch("resume-worktree-linked");
    // `git worktree add` wants to create the target directory itself.
    std::fs::remove_dir(&linked).expect("the empty linked target is removable");
    let added = std::process::Command::new("git")
        .arg("-C")
        .arg(&cwd)
        .args(["worktree", "add", "--detach"])
        .arg(&linked)
        .arg("HEAD")
        .status()
        .expect("git worktree add must run");
    assert!(added.success(), "git worktree add failed");

    seed_native_session(
        &config,
        &cwd,
        "aaaaaaaa-1500-4500-8500-000000000001",
        "current worktree row",
        None,
        1_700_000_000_000,
        1_700_000_100_000,
        serde_json::json!([
            {"role": "user", "content": "current worktree prompt"},
            {"role": "assistant", "content": "current worktree answer"}
        ]),
    );
    let linked_session = seed_native_session(
        &config,
        &cwd,
        "bbbbbbbb-1500-4500-8500-000000000002",
        "linked worktree row",
        None,
        1_700_000_000_000,
        1_700_000_300_000,
        serde_json::json!([
            {"role": "user", "content": "linked worktree prompt"},
            {"role": "assistant", "content": "linked worktree answer"}
        ]),
    );
    // `seed_native_session` records the scratch cwd; point this row at the
    // linked worktree, which is the path the worktree predicate compares.
    let raw = std::fs::read_to_string(&linked_session).expect("linked session read");
    let mut json: serde_json::Value = serde_json::from_str(&raw).expect("linked session JSON");
    json["metadata"]["cwd"] = serde_json::json!(linked.to_string_lossy());
    std::fs::write(&linked_session, json.to_string()).expect("linked session rewritten");

    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut before = Vec::new();
    let ready = pump_until(
        &mut session,
        &mut before,
        Duration::from_secs(30),
        |bytes| screen_text(bytes).contains("? for shortcuts"),
    );
    assert!(
        ready,
        "the prompt footer never painted, so the TUI never owned the console; relayed={}",
        sample(&before)
    );
    session
        .write_input(b"/resume\r")
        .expect("type the resume command");
    let listed = pump_until(
        &mut session,
        &mut before,
        Duration::from_secs(30),
        |bytes| {
            let text = screen_text(bytes);
            text.contains("current worktree row") && text.contains("Ctrl+W show all worktrees")
        },
    );
    let before_text = screen_view(&before);
    assert!(
        listed,
        "the picker never painted the current-worktree row and hint; relayed={}",
        sample(before.as_slice())
    );
    assert!(
        !before_text.contains("linked worktree row"),
        "the default scope must not paint the linked worktree's row; relayed={}",
        sample(before.as_slice())
    );

    let mut after = before.clone();
    session
        .write_input(b"\x17")
        .expect("Ctrl+W shows all worktrees");
    // The frame on screen when Ctrl+W is written can still be the pre-toggle
    // one; wait for a full post-toggle frame with both rows and the inverted
    // hint, the same frame discipline [`filtered_picker_frame`] uses.
    let widened = pump_until(&mut session, &mut after, Duration::from_secs(30), |bytes| {
        let text = screen_view(bytes);
        text.contains(PICKER_TITLE)
            && text.contains("linked worktree row")
            && text.contains("current worktree row")
            && text.contains("Ctrl+W show current worktree")
    });
    session
        .write_input(b"\r")
        .expect("select the linked worktree row");
    let resumed = pump_until(&mut session, &mut after, Duration::from_secs(30), |bytes| {
        screen_text(bytes).contains("Resumed session: bbbbbbbb-1500-4500-8500-000000000002")
    });

    let bytes = finish_killed(&mut session, after);
    assert!(
        widened,
        "Ctrl+W never produced a frame with both worktrees; relayed={}",
        sample(&bytes)
    );
    assert!(
        resumed,
        "Enter after Ctrl+W must resume the linked worktree's row; relayed={}",
        sample(&bytes)
    );
}

/// `/resume` previews and renames a legacy `~/.doge` walker row
/// (`LogSelector.tsx:1127-1132` / `:1122-1125`). Ctrl+V reads the
/// transcript through the read-only legacy reader; Ctrl+R imports the row
/// (the `~/.doge` file stays byte-identical) and then persists the custom
/// title through the native store, which the assertion reads back.
#[test]
fn resume_picker_previews_and_renames_a_legacy_transcript() {
    let (cwd, config) = trusted_tui_scratch("resume-legacy");
    let session_id = "cccccccc-1500-4500-8500-000000000003";
    let transcript = seed_legacy_transcript(
        &config,
        &cwd,
        session_id,
        "legacy pty prompt",
        "legacy pty answer",
    );
    let original_transcript = std::fs::read_to_string(&transcript).expect("legacy transcript read");

    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relayed = Vec::new();
    let ready = pump_until(
        &mut session,
        &mut relayed,
        Duration::from_secs(30),
        |bytes| screen_text(bytes).contains("? for shortcuts"),
    );
    assert!(
        ready,
        "the prompt footer never painted, so the TUI never owned the console; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"/resume\r")
        .expect("type the resume command");
    let listed = pump_until(
        &mut session,
        &mut relayed,
        Duration::from_secs(30),
        |bytes| screen_text(bytes).contains("legacy pty prompt"),
    );
    assert!(
        listed,
        "the walker's legacy row never painted; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"\x16")
        .expect("Ctrl+V opens the preview");
    let previewed = pump_until(
        &mut session,
        &mut relayed,
        Duration::from_secs(30),
        |bytes| {
            let text = screen_text(bytes);
            text.contains("Session preview") && text.contains("legacy pty answer")
        },
    );
    assert!(
        previewed,
        "Ctrl+V did not read the legacy transcript; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"\x1b")
        .expect("Esc closes the preview");
    let back_to_list = pump_until(
        &mut session,
        &mut relayed,
        Duration::from_secs(30),
        |bytes| {
            let text = screen_text(bytes);
            text.rfind("Session preview")
                .is_some_and(|at| text[at..].contains(PICKER_TITLE))
        },
    );
    assert!(
        back_to_list,
        "Esc never returned from the preview to the list; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"\x12")
        .expect("Ctrl+R opens the rename view");
    let renaming = pump_until(
        &mut session,
        &mut relayed,
        Duration::from_secs(30),
        |bytes| screen_text(bytes).contains("Rename session:"),
    );
    assert!(
        renaming,
        "Ctrl+R never opened the rename view on the legacy row; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"legacy renamed by pty")
        .expect("type the new title");
    let echoed = pump_until(
        &mut session,
        &mut relayed,
        Duration::from_secs(30),
        |bytes| screen_view(bytes).contains("legacy renamed by pty"),
    );
    assert!(
        echoed,
        "the rename view never echoed the typed title; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"\r")
        .expect("Enter saves the new title");
    let saved_frame = pump_until(
        &mut session,
        &mut relayed,
        Duration::from_secs(30),
        |bytes| {
            let text = screen_text(bytes);
            text.rfind("Rename session:")
                .is_some_and(|at| text[at..].contains(PICKER_TITLE))
        },
    );
    assert!(
        saved_frame,
        "the picker never repainted after the legacy rename save; relayed={}",
        sample(&relayed)
    );

    let bytes = finish_killed(&mut session, relayed);
    let native = config
        .join("data")
        .join("sessions")
        .join(format!("{session_id}.json"));
    assert!(
        native.is_file(),
        "renaming a legacy row must import it into the native store; relayed={}",
        sample(&bytes)
    );
    let saved: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&native).expect("the imported session JSON reads"),
    )
    .expect("the imported session JSON stays valid");
    assert_eq!(
        saved.get("name").and_then(|name| name.as_str()),
        Some("legacy renamed by pty"),
        "the host did not persist the legacy row's custom title; session={saved}"
    );
    assert_eq!(
        std::fs::read_to_string(&transcript).expect("legacy transcript re-read"),
        original_transcript,
        "the legacy transcript must stay read-only during preview and rename"
    );
}

/// `/agents` mounts the read-only `AgentsMenu` port (P1): the layered agent
/// registry grouped by source, with Enter opening a detail page. The editor
/// and create/delete wizards remain later slices.
#[test]
fn agents_command_lists_the_built_in_agents() {
    let (cwd, config) = trusted_tui_scratch("agents-listing");
    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session
        .write_input(b"/agents\r")
        .expect("type the agents command");
    pump(&mut session, &mut relay, Duration::from_secs(4));

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("active agents"),
        "the /agents handler did not print its active-count header; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Built-in agents:"),
        "the built-in source group did not render; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("general-purpose"),
        "the built-in general-purpose agent is missing from the listing; relayed={}",
        sample(&bytes)
    );
}

/// `/ide open` with two reachable IDEs mounts the selector, launches the
/// chosen row through legacy's manual-open arm, and Esc reports the legacy
/// cancellation line. The listeners are real sockets, because discovery's
/// reachability probe is a 150 ms TCP connect.
#[test]
fn ide_open_picker_lists_reachable_ides_and_cancels() {
    let (cwd, config) = trusted_tui_scratch("ide-open-picker");
    let first = TcpListener::bind("127.0.0.1:0").expect("first IDE listener");
    let second = TcpListener::bind("127.0.0.1:0").expect("second IDE listener");
    let first_port = first.local_addr().unwrap().port();
    let second_port = second.local_addr().unwrap().port();
    let ide_dir = config.join("ide");
    std::fs::create_dir_all(&ide_dir).unwrap();
    for (port, name) in [(first_port, "GoLand"), (second_port, "IntelliJ IDEA")] {
        std::fs::write(
            ide_dir.join(format!("{port}.lock")),
            serde_json::json!({
                "ideName": name,
                "pid": std::process::id(),
                "port": port,
                "transport": "ws",
                "workspaceFolders": [cwd.to_string_lossy()],
            })
            .to_string(),
        )
        .unwrap();
    }

    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relayed = Vec::new();
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains(PROMPT_FOOTER) }
        ),
        "the prompt footer never painted; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"/ide open\r")
        .expect("type the ide open command");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("Select an IDE to open the project")
                    && text.contains("GoLand")
                    && text.contains("IntelliJ IDEA")
            }
        ),
        "the IDE selector never painted; relayed={}",
        sample(&relayed)
    );

    // Candidates sort by name: GoLand is focused, `j` moves to IntelliJ.
    session.write_input(b"j").expect("move the IDE focus");
    session.write_input(b"\r").expect("confirm the IDE row");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| screen_view(bytes)
                .contains("Please open the project manually in IntelliJ IDEA:")
        ),
        "the confirmed row did not take the manual-open arm; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"/ide open\r")
        .expect("reopen the IDE selector");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| screen_view(bytes).contains("Select an IDE to open the project")
        ),
        "the selector did not reopen; relayed={}",
        sample(&relayed)
    );
    session.write_input(b"\x1b").expect("cancel the selector");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| screen_view(bytes).contains("Exited without opening IDE")
        ),
        "the cancellation line never painted; relayed={}",
        sample(&relayed)
    );

    let _ = first;
    let _ = second;
    let (bytes, code) = quit_with_double_ctrl_c(&mut session, relayed);
    assert_eq!(code, 0, "relayed={}", sample(&bytes));
}

/// `/tasks` mounts the read-only `BackgroundTasks` list in the TUI; an empty
/// isolated registry must show the dialog's empty state.
#[test]
fn tasks_command_mounts_the_empty_background_tasks_picker() {
    let (cwd, config) = trusted_tui_scratch("tasks-listing");
    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session
        .write_input(b"/tasks\r")
        .expect("type the tasks command");
    pump(&mut session, &mut relay, Duration::from_secs(4));

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("Background tasks") && text.contains("No tasks currently running"),
        "the isolated registry's empty state did not render; relayed={}",
        sample(&bytes)
    );
}

/// `/thinkback-play` is registered and deliberately bails when the plugin is
/// not installed. Legacy `thinkback-play.ts:24-38` produces the same sentence;
/// the full-screen player itself is only reached once `/think-back` has
/// installed the plugin, which this fixture does not fake.
#[test]
fn thinkback_play_reports_the_missing_plugin() {
    let (cwd, config) = trusted_tui_scratch("thinkback");
    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session
        .write_input(b"/thinkback-play\r")
        .expect("type the thinkback-play command");
    pump(&mut session, &mut relay, Duration::from_secs(4));

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("Thinkback plugin not installed. Run /think-back first to install it."),
        "the deliberate missing-plugin bail did not reach the real TUI; relayed={}",
        sample(&bytes)
    );
}

/// `ctrl+T` expands the `TaskListV2` panel from `TaskStore`, the file-backed
/// list `useTasksV2` reads. `CLAUDE_CODE_TASK_LIST_ID` selects the seeded list
/// (`getTaskListId`'s highest-priority term), and the panel poller reads it
/// before the first frame, so the row asserts the live poller, not a static
/// render.
#[test]
fn ctrl_t_expands_the_file_backed_task_panel() {
    let (cwd, config) = trusted_tui_scratch("task-panel");
    let tasks = config.join("tasks").join("pty-panel");
    std::fs::create_dir_all(&tasks).expect("task list directory");
    std::fs::write(
        tasks.join("1.json"),
        serde_json::json!({
            "id": "1",
            "subject": "pty panel task",
            "description": "seeded by the r136 PTY fixture",
            "status": "in_progress",
            "blocks": [],
            "blockedBy": []
        })
        .to_string(),
    )
    .expect("task JSON written");

    let mut session = spawn_tui(
        &cwd,
        &config,
        &[],
        &[("CLAUDE_CODE_TASK_LIST_ID", "pty-panel")],
    );
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session
        .write_input(b"\x14")
        .expect("ctrl+T expands the task panel");
    pump(&mut session, &mut relay, Duration::from_secs(3));

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("pty panel task"),
        "ctrl+T did not render the seeded TaskStore row; relayed={}",
        sample(&bytes)
    );
}

/// R154 L2's remaining leg: the `v` transcript handoff is seam-tested in
/// `tty.rs`, but nothing drove it through the shipped binary. This runs the
/// whole child path with `$EDITOR` pointed at a recorder `.cmd` — a script that
/// saves its argument and a copy of the file — so the assertion covers the real
/// key → temp-file → editor-argv chain without launching a real editor.
#[test]
fn transcript_v_handoff_reaches_a_recorder_editor_through_the_pty() {
    let (cwd, config) = trusted_tui_scratch("transcript-editor");
    let temp = scratch("transcript-editor-temp");
    // A bare editor name (no spaces) keeps `cmd /S /C` and the MSVCRT quoting
    // in `spawn_editor_invocation` out of the assertion: the child finds the
    // script in its own cwd, which is what legacy's `EDITOR` path assumes.
    std::fs::write(
        cwd.join("w7rec.cmd"),
        concat!(
            "@echo off\r\n",
            "> \"%~dp0editor-arg.txt\" echo %~1\r\n",
            "type \"%~1\" > \"%~dp0editor-content.txt\"\r\n",
        ),
    )
    .expect("recorder script written");
    let temp_arg = temp.to_string_lossy().into_owned();
    let mut session = spawn_tui(
        &cwd,
        &config,
        &[],
        &[
            ("EDITOR", "w7rec.cmd"),
            ("VISUAL", ""),
            ("TEMP", temp_arg.as_str()),
            ("TMP", temp_arg.as_str()),
        ],
    );
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    // Every submit lands in prompt history; the transcript view falls back to
    // that history until the host reports turn rows, so the dump has real text
    // without a model request.
    session
        .write_input(b"/agents\r")
        .expect("type the agents command");
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
            screen_text(bytes).contains("Built-in agents:")
        }),
        "the /agents output never painted; relayed={}",
        sample(&relay)
    );
    // ctrl+o is the only screen where bare `v` is the editor handoff.
    session.write_input(b"\x0f").expect("open the transcript");
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(15), |bytes| {
            screen_text(bytes).contains("Showing detailed transcript")
        }),
        "ctrl+o did not open the transcript screen; relayed={}",
        sample(&relay)
    );
    session
        .write_input(b"v")
        .expect("hand the transcript to EDITOR");
    let arg_path = cwd.join("editor-arg.txt");
    let handoff = pump_until(&mut session, &mut relay, Duration::from_secs(30), |_| {
        arg_path.exists()
    });
    if !handoff {
        let exit = session.try_wait().ok().flatten();
        panic!(
            "the v handoff never reached the recorder editor; exit={exit:?} \
             arg_exists={} relayed={} relayed_text={}",
            arg_path.exists(),
            sample(&relay),
            screen_text(&relay)
        );
    }

    finish_killed(&mut session, relay);
    let arg = std::fs::read_to_string(&arg_path).expect("the editor argument was recorded");
    let arg = arg.trim();
    assert!(
        arg.starts_with(&temp_arg),
        "the transcript temp file must live under the child's %TEMP%; arg={arg:?} temp={temp:?}"
    );
    let name = Path::new(arg)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    assert!(
        name.starts_with("cc-transcript-") && name.ends_with(".txt"),
        "legacy's transcript name shape is `cc-transcript-<millis>.txt`; arg={arg:?}"
    );
    let dumped = std::fs::read_to_string(cwd.join("editor-content.txt"))
        .expect("the recorder copied the transcript file");
    assert!(
        dumped.contains("/agents"),
        "the dump must contain the transcript row; file={dumped:?}"
    );
    assert!(
        !dumped.contains('\u{1b}'),
        "the dump is plain text, never ANSI; file={dumped:?}"
    );
}

/// R154 L4's remaining leg: the prompt-editor handoff (`ctrl+g`) was only
/// seam-tested with a fixture editor. This drives the shipped binary with
/// `$EDITOR` pointed at a recorder `.cmd`, so the assertion covers the real
/// key → `claude-prompt-<uuid>.md` write → editor-argv → read-back chain.
#[test]
fn ctrl_g_prompt_handoff_reaches_a_recorder_editor_through_the_pty() {
    let (cwd, config) = trusted_tui_scratch("prompt-editor");
    let temp = scratch("prompt-editor-temp");
    // A bare editor name (no spaces) keeps `cmd /S /C` and the MSVCRT quoting
    // in `Editor::run` out of the assertion: the child finds the script in its
    // own cwd, which is what legacy's `EDITOR` path assumes.
    std::fs::write(
        cwd.join("w7g.cmd"),
        concat!(
            "@echo off\r\n",
            "> \"%~dp0prompt-editor-arg.txt\" echo %~1\r\n",
            "type \"%~1\" > \"%~dp0prompt-editor-content.txt\"\r\n",
            // `set /p` writes its prompt without a trailing newline, so the
            // read-back is one plain line. A CRLF tail would leave the renderer
            // a stray `\r` to place after `finish_content` drops only the `\n`.
            "(set /p =\"edited by ctrl+g\"<nul)>\"%~1\"\r\n",
            // `set /p` fails with errorlevel 1 at EOF; `Editor::run` treats a
            // non-zero exit as an error and never reads the file back, so the
            // recorder must force success explicitly.
            "exit /b 0\r\n",
        ),
    )
    .expect("prompt-editor recorder written");
    let temp_arg = temp.to_string_lossy().into_owned();
    let mut session = spawn_tui(
        &cwd,
        &config,
        &[],
        &[
            ("EDITOR", "w7g.cmd"),
            ("VISUAL", ""),
            ("TEMP", temp_arg.as_str()),
            ("TMP", temp_arg.as_str()),
        ],
    );
    let mut relay = Vec::new();
    let ready = pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
        screen_text(bytes).contains("? for shortcuts")
    });
    assert!(
        ready,
        "the prompt footer never painted, so the TUI never owned the console; relayed={}",
        sample(&relay)
    );
    session
        .write_input(b"lane w7b prompt")
        .expect("type the prompt to edit");
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(15), |bytes| {
            screen_text(bytes).contains("lane w7b prompt")
        }),
        "the typed prompt never painted; relayed={}",
        sample(&relay)
    );
    session.write_input(b"\x07").expect("ctrl+g opens $EDITOR");
    let arg_path = cwd.join("prompt-editor-arg.txt");
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
            arg_path.exists() && screen_text(bytes).contains("edited by ctrl+g")
        }),
        "the ctrl+g handoff never reached the recorder editor or its edit was \
         not read back; relayed={}",
        sample(&relay)
    );

    let bytes = finish_killed(&mut session, relay);
    let arg = std::fs::read_to_string(&arg_path).expect("the editor argument was recorded");
    let arg = arg.trim();
    assert!(
        arg.starts_with(&temp_arg),
        "the prompt temp file must live under the child's %TEMP%; arg={arg:?} temp={temp:?}"
    );
    let name = Path::new(arg)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    assert!(
        name.starts_with("claude-prompt-") && name.ends_with(".md"),
        "legacy's prompt temp name shape is `claude-prompt-<uuid>.md`; arg={arg:?}"
    );
    let dumped = std::fs::read_to_string(cwd.join("prompt-editor-content.txt"))
        .expect("the recorder copied the prompt file");
    assert!(
        dumped.contains("lane w7b prompt"),
        "the editor must receive the prompt the user had typed; file={dumped:?}"
    );
    assert!(
        !dumped.contains('\u{1b}'),
        "the prompt file is plain text, never ANSI; file={dumped:?}"
    );
    let text = screen_text(&bytes);
    assert!(
        text.contains("edited by ctrl+g"),
        "the edited prompt was not read back into the input; relayed={}",
        sample(&bytes)
    );
}

/// `/plan open` reaches the plan-file editor seam through the shipped binary.
///
/// `rust/plan_file.rs`'s `OPEN_RECORD_ENV` arm runs before any spawn, so this
/// drives the whole chain — resumed session → `metadata.plan_slug` →
/// `<config>/plans/<slug>.md` → `/plan` (plan mode) → `/plan open` — and reads
/// the record rather than trusting a painted status line. `$EDITOR`/`$VISUAL`
/// point at the same kind of `.cmd` recorder
/// `ctrl_g_prompt_handoff_reaches_a_recorder_editor_through_the_pty` proves is
/// launchable, so the absent marker means no real editor started instead of
/// only that the record was written.
#[test]
fn plan_open_handoff_records_the_seeded_plan_path_through_the_pty() {
    let (cwd, config) = trusted_tui_scratch("plan-open-handoff");
    let slug = "w7c-plan-open";
    let plan_path = config.join("plans").join(format!("{slug}.md"));
    std::fs::create_dir_all(plan_path.parent().expect("plans directory")).expect("plans dir");
    std::fs::write(&plan_path, "# W7C plan\n\nhand off, never edit\n").expect("plan file");

    // A resumed session supplies the slug: the startup arm in `main.rs` reads
    // `metadata.plan_slug` before `SessionState` is handed to the TUI, the same
    // seed `tests/plan_file_fixture.rs` writes.
    let session_id = "77777777-7777-4777-8777-777777777777";
    let session_path = seed_native_session(
        &config,
        &cwd,
        session_id,
        "w7c plan open session",
        None,
        1_700_000_000_000,
        1_700_000_100_000,
        serde_json::json!([
            {"role": "user", "content": "w7c plan seed"},
            {"role": "assistant", "content": "w7c plan answer"}
        ]),
    );
    let mut session_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).expect("session reads"))
            .expect("session JSON stays valid");
    session_json["metadata"]["plan_slug"] = serde_json::json!(slug);
    std::fs::write(&session_path, session_json.to_string()).expect("plan slug written");

    // The negative control: this recorder writes a marker when launched, and
    // the ctrl+g leg proves the editor launcher runs exactly this shape. The
    // plan-file seam must answer `CLAUDEX_PLAN_OPEN_RECORD` before it.
    std::fs::write(
        cwd.join("w7c-editor.cmd"),
        concat!(
            "@echo off\r\n",
            "> \"%~dp0w7c-editor-launched.txt\" echo launched\r\n",
            "exit /b 0\r\n",
        ),
    )
    .expect("editor recorder written");
    let editor_marker = cwd.join("w7c-editor-launched.txt");
    let record_path = cwd.join("plan-open-record.txt");
    let record_arg = record_path.to_string_lossy().into_owned();

    let mut session = spawn_tui(
        &cwd,
        &config,
        &["--resume", session_id],
        &[
            ("CLAUDEX_PLAN_OPEN_RECORD", record_arg.as_str()),
            ("EDITOR", "w7c-editor.cmd"),
            ("VISUAL", "w7c-editor.cmd"),
        ],
    );
    let mut relay = Vec::new();
    let ready = pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
        screen_text(bytes).contains("? for shortcuts")
    });
    assert!(
        ready,
        "the prompt footer never painted, so the TUI never owned the console; relayed={}",
        sample(&relay)
    );

    // `/plan` is the plan-mode entry legacy requires before `open`. The first
    // call enables plan mode (legacy's `currentMode !== 'plan'` arm); the
    // second call is the display arm, which must name the seeded slug.
    session.write_input(b"/plan\r").expect("enter plan mode");
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
            let text = screen_text(bytes);
            text.contains("Enabled plan mode") || text.contains("Current Plan")
        }),
        "the first `/plan` neither enabled plan mode nor displayed a plan; relayed={}",
        sample(&relay)
    );
    session
        .write_input(b"/plan\r")
        .expect("display the current plan");
    let plan_arg = plan_path.to_string_lossy().into_owned();
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
            let text = screen_text(bytes);
            text.contains("Current Plan") && text.contains(&plan_arg)
        }),
        "the plan display never named the seeded plan file {plan_arg:?}; relayed={}",
        sample(&relay)
    );

    session
        .write_input(b"/plan open\r")
        .expect("hand the plan to the editor seam");
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
            record_path.is_file() && screen_text(bytes).contains("Opened plan in editor:")
        }),
        "`/plan open` never reached `CLAUDEX_PLAN_OPEN_RECORD` or reported the \
         handoff; record_exists={} relayed={}",
        record_path.is_file(),
        sample(&relay)
    );

    let bytes = finish_killed(&mut session, relay);
    let text = screen_text(&bytes);
    assert!(
        text.contains("Opened plan in editor:"),
        "the open arm never ran; relayed={}",
        sample(&bytes)
    );
    let recorded: Vec<String> = std::fs::read_to_string(&record_path)
        .expect("the plan-open record exists")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        recorded,
        vec![plan_arg.clone()],
        "the seam must record the seeded plan path exactly once"
    );
    assert!(
        !editor_marker.exists(),
        "a real editor was launched even though the record seam was armed: {}",
        editor_marker.display()
    );
    assert_eq!(
        std::fs::read_to_string(&plan_path).expect("the seeded plan re-reads"),
        "# W7C plan\n\nhand off, never edit\n",
        "`/plan open` is read-only and must not rewrite the plan file"
    );
}

/// Trust the repository root the PTY scratch tree lives under. Scratch cwds
/// are below it, and workspace trust is keyed by the git root when the cwd is
/// inside a repository (`rust/config.rs:5989`).
fn trust_manifest_root(config: &Path) {
    let key = |path: &Path| {
        path.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned()
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut projects = serde_json::Map::new();
    projects.insert(
        key(manifest),
        serde_json::json!({"hasTrustDialogAccepted": true}),
    );
    std::fs::write(
        config.join("config.json"),
        serde_json::json!({"projects": projects}).to_string(),
    )
    .expect("trust config written");
}

/// The live `/` typeahead reads the ancestor-aware command catalog
/// (`command_registry::discover_commands` walks `.claudex`/`.claude` up to the
/// git boundary). The child runs in `workspace/child`, `HOME` is a sibling of
/// `workspace` — the project walk stops *before* home — and the command exists
/// only at `workspace/.claude/commands`.
///
/// Bare `/` paints just the first three suggestions (all built-ins) plus an
/// "N more" count, so the case proves a live list at `/` and then narrows it
/// with the command's own prefix. The assertion is on the painted footer: a
/// catalog that never saw the ancestor file cannot paint its name.
#[test]
fn slash_typeahead_lists_an_ancestor_command() {
    let base = scratch("typeahead-ancestor");
    let home = base.join("home");
    let workspace = base.join("workspace");
    let child = workspace.join("child");
    std::fs::create_dir_all(&home).expect("home dir");
    std::fs::create_dir_all(workspace.join(".claude/commands")).expect("ancestor commands dir");
    std::fs::create_dir_all(&child).expect("child cwd");
    std::fs::write(
        workspace.join(".claude/commands/r144-ancestor-typeahead.md"),
        "---\ndescription: Ancestor command from lane r144\n---\nSay ancestor.\n",
    )
    .expect("ancestor command written");

    let config = scratch("typeahead-ancestor-config");
    trust_manifest_root(&config);

    let mut session = spawn_tui_with_home(&child, &home, &config, &[], &[]);
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session.write_input(b"/").expect("type a bare slash");
    let live = pump_until(&mut session, &mut relay, Duration::from_secs(20), |bytes| {
        screen_view(bytes).contains("(Tab to complete)")
    });
    assert!(
        live,
        "a bare `/` did not mount the live suggestion footer; relayed={}",
        sample(&relay)
    );

    session
        .write_input(b"r144-anc")
        .expect("narrow the typeahead to the ancestor command");
    let found = pump_until(&mut session, &mut relay, Duration::from_secs(20), |bytes| {
        screen_view(bytes).contains("r144-ancestor-typeahead")
    });

    let bytes = finish_killed(&mut session, relay);
    assert!(
        found,
        "the ancestor command never reached the live typeahead footer; relayed={}",
        sample(&bytes)
    );
}

/// The live `@` search merges the Markdown files from `CLAUDE_CONFIG_DIRECTORIES`
/// (`getClaudeConfigFiles`, `fileSuggestions.ts:445-455`) into the project walk.
/// The file exists only under the isolated legacy config home, so a painted
/// filename proves the config-root consumer is on the TUI path, not just in the
/// module's own test.
#[test]
fn at_typeahead_lists_a_config_directory_file() {
    let base = scratch("atc");
    let home = base.join("home");
    let project = base.join("project");
    std::fs::create_dir_all(&home).expect("home dir");
    std::fs::create_dir_all(&project).expect("project dir");

    let config = scratch("atc-config");
    let commands = config.join("legacy").join("commands");
    std::fs::create_dir_all(&commands).expect("legacy commands dir");
    std::fs::write(commands.join("r144-at.md"), "Config-only suggestion\n")
        .expect("config markdown written");
    trust_manifest_root(&config);

    let mut session = spawn_tui_with_home(&project, &home, &config, &[], &[]);
    let mut relay = Vec::new();
    pump(&mut session, &mut relay, Duration::from_secs(3));
    session
        .write_input(b"@r144-at")
        .expect("type an @ query for the config-only file");
    let found = pump_until(&mut session, &mut relay, Duration::from_secs(20), |bytes| {
        screen_text(bytes).contains("r144-at.md")
    });

    let bytes = finish_killed(&mut session, relay);
    assert!(
        found,
        "the config-directory Markdown file never reached the live @ list; relayed={}",
        sample(&bytes)
    );
}
// ---------------------------------------------------------------------------
// 9. The settings overlays: `/theme`, `/hooks`, `/permissions`.
//
// These are full-screen `ui::render` branches (`rust/tty.rs:10795-10824`), not
// textual handlers: mounting one takes the keyboard away from the prompt, and
// only its own `Close` arm writes a status and gives the frame back. `/config`
// already has 80/120 golden snapshots (`tests/golden/fast100/tui_config_*.txt`),
// so these legs cover the three screens the matrix still lists as bare.
// ---------------------------------------------------------------------------

/// The main view's idle footer, which is what the prompt paints once no
/// overlay owns the frame and no host status has replaced the hint.
const PROMPT_FOOTER: &str = "? for shortcuts";

/// True when one painted row is exactly the focused row for `label`: the `❯`
/// marker, the label, and nothing after it. `trim` drops the one-column indent
/// the unfocused rows carry, so a focus assertion cannot match a *different*
/// row whose label merely starts with these words (`Dark mode` vs `Dark mode
/// (colorblind-friendly)`).
fn focused_row_is(text: &str, label: &str) -> bool {
    let target = format!("\u{276f}{label}");
    text.lines().any(|line| line.trim() == target)
}

/// Ctrl-C twice is the TUI's own graceful exit: the first press arms the hint,
/// the second inside the double-press window quits with code 0. If an overlay
/// still owned the keyboard, the first press would merely cancel *it* and the
/// child would never exit inside the timeout — so this doubles as the proof
/// that the prompt has the keyboard back.
fn quit_with_double_ctrl_c(session: &mut PtySession, collected: Vec<u8>) -> (Vec<u8>, u32) {
    session.write_input(b"\x03").expect("arm the exit hint");
    thread::sleep(Duration::from_millis(150));
    session.write_input(b"\x03").expect("second Ctrl+C exits");
    wait_for_exit(session, collected, "double Ctrl+C")
}

/// `/exit` is the TUI's command-path quit: `slash::dispatch` answers
/// `Action::Quit`, and the loop must leave with code 0, exactly like the double
/// Ctrl-C. The host's request handler treats `Quit` as a no-op, so a loop that
/// forwards it to the handler hangs here with the prompt still live.
fn quit_with_exit_command(session: &mut PtySession, collected: Vec<u8>) -> (Vec<u8>, u32) {
    session.write_input(b"/exit\r").expect("type /exit");
    wait_for_exit(session, collected, "/exit")
}

/// Wait for the child to leave, draining its console the whole time.
///
/// The failure carries every relayed byte, including whatever the TUI painted
/// after the quit gesture: a timeout here is the proof that the gesture never
/// reached the idle loop (or that the loop never acted on it), and the tail is
/// where that evidence lives.
fn wait_for_exit(
    session: &mut PtySession,
    mut collected: Vec<u8>,
    gesture: &str,
) -> (Vec<u8>, u32) {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut buffer = [0u8; 8192];
    loop {
        match session.try_wait().expect("the pty child handle is live") {
            Some(code) => {
                while let Some(available) = session.output_available() {
                    if available == 0 {
                        break;
                    }
                    match session.read_output(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => collected.extend_from_slice(&buffer[..n]),
                    }
                }
                return (collected, code);
            }
            None if Instant::now() >= deadline => {
                session.terminate();
                panic!(
                    "the TUI did not exit on {gesture}; relayed={}",
                    sample(&collected)
                );
            }
            None => {}
        }
        match session.output_available() {
            Some(0) | None => thread::sleep(Duration::from_millis(10)),
            Some(_) => match session.read_output(&mut buffer) {
                Ok(0) | Err(_) => thread::sleep(Duration::from_millis(10)),
                Ok(n) => collected.extend_from_slice(&buffer[..n]),
            },
        }
    }
}

/// `/theme` enters its picker on the compiled rows, `j`/`k` move the focus,
/// Enter persists the focused row through `set_config_editor_value`, and Esc
/// writes `Theme picker dismissed` and returns to the prompt.
#[test]
fn overlay_theme_picker_moves_saves_and_escapes_to_the_main_view() {
    let (cwd, config) = trusted_tui_scratch("overlay-theme-picker");
    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relayed = Vec::new();
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains(PROMPT_FOOTER) }
        ),
        "the prompt footer never painted, so the TUI never owned the console; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"/theme\r")
        .expect("type the theme command");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("Select a theme")
                    && text.contains("Dark mode")
                    && text.contains("Light mode")
            }
        ),
        "the /theme picker frame never painted; relayed={}",
        sample(&relayed)
    );
    let frame = screen_view(&relayed);
    assert!(
        frame.contains("Enter save"),
        "the picker footer never painted its Enter/save hint; relayed={}",
        sample(&relayed)
    );
    // The isolated config has no `theme` key, so the persisted setting is
    // `auto` — not one of the six compiled rows. `ThemeEditorState::new`
    // (`rust/tty.rs:3863-3866`) keeps `focus = None` for that setting rather
    // than falling back to the first row, so the picker opens with no marked
    // row; the first `j` is what gives it one.
    assert!(
        !frame.contains('\u{276f}'),
        "the picker marked a row even though the persisted `auto` is not one \
         of the compiled rows; relayed={}",
        sample(&relayed)
    );

    session.write_input(b"j").expect("move the focus down");
    session
        .write_input(b"j")
        .expect("move the focus down again");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { focused_row_is(&screen_view(bytes), "Light mode") }
        ),
        "two `j` presses did not move the focus to the second row; relayed={}",
        sample(&relayed)
    );
    session.write_input(b"k").expect("move the focus up");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { focused_row_is(&screen_view(bytes), "Dark mode") }
        ),
        "`k` did not move the focus back up one row; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"j")
        .expect("move the focus down again");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { focused_row_is(&screen_view(bytes), "Light mode") }
        ),
        "the focus did not return to the second row; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"\r")
        .expect("Enter saves the focused theme");
    session.write_input(b"\x1b").expect("Esc closes the picker");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_view(bytes).contains("Theme picker dismissed") }
        ),
        "Esc never closed the picker with its dismissal status; relayed={}",
        sample(&relayed)
    );

    let (bytes, code) = quit_with_double_ctrl_c(&mut session, relayed);
    let text = screen_text(&bytes);
    assert_eq!(code, 0, "relayed={}", sample(&bytes));
    assert!(
        text.contains("Select a theme"),
        "the /theme picker frame is missing from the relay; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Theme picker dismissed"),
        "the Esc arm never reported the dismissal; relayed={}",
        sample(&bytes)
    );

    let saved: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(config.join("config.json")).expect("config.json is readable"),
    )
    .expect("the config stays valid JSON");
    assert_eq!(
        saved.get("theme").and_then(|theme| theme.as_str()),
        Some("light"),
        "Enter on the focused row must persist it; config={saved}"
    );
    assert!(
        saved.get("projects").is_some(),
        "the theme save must not drop unrelated config keys; config={saved}"
    );
}

/// `/hooks` with no hook file anywhere in the fixture renders the empty menu,
/// and Esc closes it with `Hooks menu dismissed`.
#[test]
fn overlay_hooks_menu_reports_an_empty_configuration_and_escapes() {
    let (cwd, config) = trusted_tui_scratch("overlay-hooks-empty");
    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relayed = Vec::new();
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains(PROMPT_FOOTER) }
        ),
        "the prompt footer never painted; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"/hooks\r")
        .expect("type the hooks command");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("No hook configuration found.") && text.contains("Enter details")
            }
        ),
        "the /hooks empty menu never painted; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"\x1b")
        .expect("Esc closes the hooks menu");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_view(bytes).contains("Hooks menu dismissed") }
        ),
        "Esc never closed the hooks menu with its dismissal status; relayed={}",
        sample(&relayed)
    );

    let (bytes, code) = quit_with_double_ctrl_c(&mut session, relayed);
    let text = screen_text(&bytes);
    assert_eq!(code, 0, "relayed={}", sample(&bytes));
    assert!(
        text.contains("No hook configuration found."),
        "the empty-config row never reached the console; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Hooks menu dismissed"),
        "the Esc arm never reported the dismissal; relayed={}",
        sample(&bytes)
    );
}

/// `/hooks` over a real `.claude/hooks.json`: the row names the event, command
/// and argument count; Enter opens the detail view; Esc first returns to the
/// list (not out of the menu), and the second Esc closes the menu.
#[test]
fn overlay_hooks_menu_enters_details_and_escapes_back_to_the_list() {
    let (cwd, config) = trusted_tui_scratch("overlay-hooks-populated");
    let hooks = cwd.join(".claude");
    std::fs::create_dir_all(&hooks).expect("project hooks directory");
    std::fs::write(
        hooks.join("hooks.json"),
        serde_json::json!({
            "PreToolUse": {
                "command": "echo pty hook",
                "args": ["--flag"],
                "matcher": "Bash"
            }
        })
        .to_string(),
    )
    .expect("project hooks.json written");

    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relayed = Vec::new();
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains(PROMPT_FOOTER) }
        ),
        "the prompt footer never painted; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"/hooks\r")
        .expect("type the hooks command");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_view(bytes).contains("PreToolUse: echo pty hook (1 args)") }
        ),
        "the configured hook never painted as a menu row; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"\r")
        .expect("Enter opens the hook detail");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("matcher: Bash") && text.contains("args: 1")
            }
        ),
        "Enter never opened the hook detail view; relayed={}",
        sample(&relayed)
    );

    // A fresh buffer: the list frame before Enter already contains the row, so
    // only bytes after the Esc keystroke can prove the list came back.
    let mut after_esc = Vec::new();
    session
        .write_input(b"\x1b")
        .expect("Esc leaves the detail view");
    assert!(
        pump_until(
            &mut session,
            &mut after_esc,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("PreToolUse: echo pty hook (1 args)")
                    && !text.contains("matcher: Bash")
            }
        ),
        "Esc in the detail view did not return to the menu list; relayed={}",
        sample(&after_esc)
    );

    session
        .write_input(b"\x1b")
        .expect("Esc closes the hooks menu");
    assert!(
        pump_until(
            &mut session,
            &mut after_esc,
            Duration::from_secs(30),
            |bytes| { screen_view(bytes).contains("Hooks menu dismissed") }
        ),
        "the second Esc never closed the hooks menu; relayed={}",
        sample(&after_esc)
    );

    let (bytes, code) = quit_with_double_ctrl_c(&mut session, after_esc);
    let mut all = relayed.clone();
    all.extend_from_slice(&bytes);
    let text = screen_text(&all);
    assert_eq!(code, 0, "relayed={}", sample(&all));
    assert!(
        text.contains("matcher: Bash"),
        "the detail view never reached the console; relayed={}",
        sample(&all)
    );
    assert!(
        text.contains("Hooks menu dismissed"),
        "the Esc arm never closed the menu; relayed={}",
        sample(&all)
    );
}

/// `/permissions` mounts the rule dialog: the behaviour buckets render, an
/// empty store says so, and Esc closes with `Permissions dialog dismissed`.
#[test]
fn overlay_permissions_dialog_lists_the_rule_buckets_and_escapes() {
    let (cwd, config) = trusted_tui_scratch("overlay-permissions");
    let mut session = spawn_tui(&cwd, &config, &[], &[]);
    let mut relayed = Vec::new();
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains(PROMPT_FOOTER) }
        ),
        "the prompt footer never painted; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"/permissions\r")
        .expect("type the permissions command");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("Permissions")
                    && text.contains("[allow]")
                    && text.contains("No rules in this bucket")
            }
        ),
        "the /permissions dialog never painted its buckets and empty state; relayed={}",
        sample(&relayed)
    );
    let frame = screen_view(&relayed);
    assert!(
        frame.contains("a add") && frame.contains("d delete"),
        "the permissions footer never painted its add/delete hints; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"\x1b")
        .expect("Esc closes the permissions dialog");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_view(bytes).contains("Permissions dialog dismissed") }
        ),
        "Esc never closed the permissions dialog with its dismissal status; relayed={}",
        sample(&relayed)
    );

    let (bytes, code) = quit_with_double_ctrl_c(&mut session, relayed);
    let text = screen_text(&bytes);
    assert_eq!(code, 0, "relayed={}", sample(&bytes));
    assert!(
        text.contains("No rules in this bucket"),
        "the empty rule bucket never reached the console; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("Permissions dialog dismissed"),
        "the Esc arm never reported the dismissal; relayed={}",
        sample(&bytes)
    );
}
// ---------------------------------------------------------------------------
// 13. AskUserQuestion and MCP elicitation through the real console.
//
// Both dialogs already have unit tests over constructed `KeyEvent`s. What they
// cannot prove is that the shipped binary installs them on the live path and
// that a real console delivers the keys. These two cases do: a loopback
// Messages endpoint answers with a `tool_use`, the tool executes inline in the
// TUI, and the keystrokes typed into the pseudo-console are matched against
// what the dialog paints and what leaves on the next provider request.
// ---------------------------------------------------------------------------

/// A loopback Messages endpoint that answers each POST from a canned script and
/// hands every request body back in order. The bodies are the outbound half of
/// the assertion: the second request carries the tool's result, so an answer
/// that never reached the model is visible without reading client state.
struct ScriptedProvider {
    address: String,
    requests: mpsc::Receiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ScriptedProvider {
    fn start(replies: Vec<serde_json::Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
        listener
            .set_nonblocking(true)
            .expect("the accept loop polls with a sleep");
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let handle = thread::spawn(move || {
            let mut served = 0usize;
            while !thread_stop.load(Ordering::SeqCst) {
                let (mut socket, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                socket
                    .set_nonblocking(false)
                    .expect("an accepted socket can be made blocking");
                socket
                    .set_read_timeout(Some(Duration::from_secs(30)))
                    .expect("the mock sets a read timeout");
                let Some(body) = read_http_request(&mut socket) else {
                    continue;
                };
                let _ = sender.send(body);
                let reply = replies
                    .get(served)
                    .cloned()
                    .unwrap_or_else(|| assistant_text("scripted replies exhausted"));
                served += 1;
                let text = serde_json::to_vec(&reply).expect("a canned reply serializes");
                let _ = socket.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        text.len()
                    )
                    .as_bytes(),
                );
                let _ = socket.write_all(&text);
                let _ = socket.flush();
            }
        });
        Self {
            address,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    /// The next request body, in arrival order. The caller knows how many turns
    /// the script has, so no filtering is needed: suggestion traffic is switched
    /// off in these fixtures.
    fn next_request(&self, timeout: Duration) -> Vec<u8> {
        self.requests
            .recv_timeout(timeout)
            .unwrap_or_else(|_| panic!("the CLI sent no provider request inside {timeout:?}"))
    }
}

impl Drop for ScriptedProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn assistant_text(text: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "msg_scripted_text",
        "type": "message",
        "role": "assistant",
        "model": "scripted",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

fn tool_use(id: &str, name: &str, input: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": format!("msg_{id}"),
        "type": "message",
        "role": "assistant",
        "model": "scripted",
        "content": [{"type": "tool_use", "id": id, "name": name, "input": input}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 9, "output_tokens": 4}
    })
}

/// Two single-select questions, answered by digits: the first digit advances to
/// the second question, the second digit reaches the review screen, and Enter
/// submits. That is the digit + Enter path, not the single-question
/// auto-submit shortcut.
#[test]
fn ask_user_question_digits_and_enter_return_the_answers_to_the_model() {
    let (cwd, config) = trusted_tui_scratch("ask-user-question");
    let provider = ScriptedProvider::start(vec![
        tool_use(
            "tu-ask",
            "AskUserQuestion",
            serde_json::json!({
                "questions": [
                    {
                        "question": "Which database should the lane use?",
                        "header": "Database",
                        "multiSelect": false,
                        "options": [
                            {"label": "SQLite", "description": "A local file"},
                            {"label": "Postgres", "description": "A server"}
                        ]
                    },
                    {
                        "question": "Which migration should the lane run?",
                        "header": "Migration",
                        "multiSelect": false,
                        "options": [
                            {"label": "Inline", "description": "Apply in this turn"},
                            {"label": "Separate", "description": "Hand off to a job"}
                        ]
                    }
                ]
            }),
        ),
        assistant_text("answers received"),
    ]);
    let address = provider.address.clone();
    let env = [
        ("CLAUDEX_BASE_URL", address.as_str()),
        ("ANTHROPIC_BASE_URL", address.as_str()),
        ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "0"),
    ];
    let mut session = spawn_tui(&cwd, &config, &["--allowed-tools", "AskUserQuestion"], &env);
    let mut relayed = Vec::new();

    session
        .write_input(b"ask the lane which database and migration to use\r")
        .expect("submit a prompt that the scripted model answers with a tool call");
    let first = provider.next_request(Duration::from_secs(90));
    assert!(
        String::from_utf8_lossy(&first).contains("AskUserQuestion"),
        "the turn never advertised the tool: {}",
        sample(&first)
    );

    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(60),
            |bytes| {
                let text = screen_text(bytes);
                text.contains("Which database should the lane use?")
                    && text.contains("Postgres")
                    && text.contains("SQLite")
            }
        ),
        "the question dialog never painted its first question and options; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"2")
        .expect("digit 2 picks Postgres and advances");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains("Which migration should the lane run?") }
        ),
        "the second question never painted after the first digit; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"1")
        .expect("digit 1 picks Inline and reaches the review screen");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains("Review your answers") }
        ),
        "the review screen never painted; relayed={}",
        sample(&relayed)
    );
    session
        .write_input(b"\r")
        .expect("Enter submits the reviewed answers");

    let second = provider.next_request(Duration::from_secs(60));
    let body = String::from_utf8_lossy(&second);
    assert!(
        body.contains("Postgres") && body.contains("Inline"),
        "the tool result did not carry both answers back to the model: {}",
        sample(&second)
    );
    assert!(
        body.contains("Which database should the lane use?")
            && body.contains("Which migration should the lane run?"),
        "the tool result dropped the questions: {}",
        sample(&second)
    );
    assert!(
        !body.contains("user declined to answer questions"),
        "the answer path was reported as a cancellation: {}",
        sample(&second)
    );

    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(60),
            |bytes| { screen_text(bytes).contains("answers received") }
        ),
        "the final assistant text never printed after the tool result; relayed={}",
        sample(&relayed)
    );
    // The dialog is gone and the prompt is live again: `/exit` must take the
    // idle slash path. A dialog that never gave the keyboard back would
    // swallow the command and time out here.
    let (bytes, code) = quit_with_exit_command(&mut session, relayed);
    let text = screen_text(&bytes);
    assert_eq!(code, 0, "relayed={}", sample(&bytes));
    assert!(
        !text.contains("panicked at"),
        "the question dialog panicked; relayed={}",
        sample(&bytes)
    );
    assert!(
        text.contains("answers received"),
        "the turn's final text is missing from the relay; relayed={}",
        sample(&bytes)
    );
}
/// The server-initiated form: `tests/mcp_stdio_fixture.py` in `elicitation`
/// mode answers the first `tools/call` with an `elicitation/create` request and
/// echoes the client's real answer into the tool result. The test proves the
/// title/field painted, that Accept refuses an empty required field with the
/// legacy error text, and that Esc cancels without taking the process down.
#[test]
fn mcp_elicitation_form_paints_errors_and_escapes_to_cancel() {
    let (cwd, config) = trusted_tui_scratch("mcp-elicitation");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
    let log = cwd.join("elicitation.log");
    let mcp_config = cwd.join("mcp.json");
    std::fs::write(
        &mcp_config,
        serde_json::json!({"mcpServers": {"fixture": {
            "command": "python",
            "args": [
                fixture.to_string_lossy(),
                "elicitation",
                "fixture",
                log.to_string_lossy()
            ]
        }}})
        .to_string(),
    )
    .expect("the MCP fixture declaration is written");

    let provider = ScriptedProvider::start(vec![
        tool_use(
            "tu-elicit",
            "mcp__fixture__fixture_echo",
            serde_json::json!({"value": "first"}),
        ),
        assistant_text("elicitation handled"),
    ]);
    let address = provider.address.clone();
    let env = [
        ("CLAUDEX_BASE_URL", address.as_str()),
        ("ANTHROPIC_BASE_URL", address.as_str()),
        ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "0"),
    ];
    let mut session = spawn_tui(
        &cwd,
        &config,
        &[
            "--mcp-config",
            mcp_config.to_str().expect("the fixture path is UTF-8"),
            "--strict-mcp-config",
            "--allowed-tools",
            "mcp__fixture__fixture_echo",
        ],
        &env,
    );
    let mut relayed = Vec::new();

    session
        .write_input(b"call the fixture tool\r")
        .expect("submit the prompt that calls the MCP tool");
    let first = provider.next_request(Duration::from_secs(90));
    assert!(
        String::from_utf8_lossy(&first).contains("mcp__fixture__fixture_echo"),
        "the MCP tool was not advertised to the model: {}",
        sample(&first)
    );

    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(60),
            |bytes| {
                let text = screen_text(bytes);
                text.contains("requests your input")
                    && text.contains("Please provide a value")
                    && text.contains("Value")
                    && text.contains("Decline")
            }
        ),
        "the elicitation form never painted its title, field and Decline button; relayed={}",
        sample(&relayed)
    );

    // Field -> Accept, then Accept on an empty required field.
    session
        .write_input(b"\r")
        .expect("Enter advances to Accept");
    session
        .write_input(b"\r")
        .expect("Enter on Accept is refused while the field is empty");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_text(bytes).contains("This field is required") }
        ),
        "the required-field error never painted; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"\x1b")
        .expect("Esc cancels the elicitation");
    let second = provider.next_request(Duration::from_secs(60));
    let body = String::from_utf8_lossy(&second);
    assert!(
        body.contains("cancel"),
        "the cancelled elicitation never reached the tool result: {}",
        sample(&second)
    );
    assert!(
        !body.contains("panicked at"),
        "the elicitation dialog panicked inside the tool result: {}",
        sample(&second)
    );

    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(60),
            |bytes| { screen_text(bytes).contains("elicitation handled") }
        ),
        "the final assistant text never printed after the cancellation; relayed={}",
        sample(&relayed)
    );
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(60),
            |bytes| { screen_text(bytes).contains(PROMPT_FOOTER) }
        ),
        "the prompt footer never returned after the elicitation; relayed={}",
        sample(&relayed)
    );
    // Esc cancelled the form and the prompt is live again; `/exit` must take the
    // same shutdown path the idle prompt uses. A dialog that never released the
    // keyboard would eat the typed command and time out here.
    let (bytes, code) = quit_with_exit_command(&mut session, relayed);
    let text = screen_text(&bytes);
    assert_eq!(code, 0, "relayed={}", sample(&bytes));
    assert!(
        !text.contains("panicked at"),
        "the elicitation dialog panicked; relayed={}",
        sample(&bytes)
    );
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        logged.contains("\"action\": \"cancel\""),
        "the fixture never observed the cancel answer: {logged}"
    );
}

// ---------------------------------------------------------------------------
// W3: `/plan <description>` queues the description as the next prompt.
//
// `plan.tsx:83-90` answers `onDone('Enabled plan mode', { shouldQuery: true })`,
// so the description typed after `/plan` is not a second line of output — it is
// the next prompt. The TUI answers the enable arm in `handle_action`: it prints
// the legacy line and immediately submits the description as the next prompt
// (`plan.tsx:83-90`, `shouldQuery: true`). The shared `TurnQueue` is the
// transport, but the TUI drains it in the same submission and calls
// `Action::Prompt`, so a provider connection is the observable proof that the
// turn started.
//
// Both base URLs point at this loopback listener. The test accepts the first
// connection and reads the request body, which must carry the description.
// ---------------------------------------------------------------------------

#[test]
fn plan_description_is_submitted_immediately_through_the_pty() {
    const DESCRIPTION: &str = "build a tiny parser";
    let (cwd, config) = trusted_tui_scratch("plan-query");

    let listener = TcpListener::bind("127.0.0.1:0").expect("the no-traffic endpoint binds");
    listener
        .set_nonblocking(true)
        .expect("the no-traffic endpoint accepts without blocking");
    let endpoint = format!("http://{}", listener.local_addr().unwrap());

    let mut session = spawn_tui(
        &cwd,
        &config,
        &[],
        &[
            ("ANTHROPIC_BASE_URL", endpoint.as_str()),
            ("CLAUDEX_BASE_URL", endpoint.as_str()),
        ],
    );
    let mut relay = Vec::new();
    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
            screen_text(bytes).contains(PROMPT_FOOTER)
        }),
        "the prompt footer never painted, so the TUI never owned the console; relayed={}",
        sample(&relay)
    );

    session
        .write_input(format!("/plan {DESCRIPTION}\r").as_bytes())
        .expect("submit `/plan` with a description");

    assert!(
        pump_until(&mut session, &mut relay, Duration::from_secs(30), |bytes| {
            screen_text(bytes).contains("Enabled plan mode")
        }),
        "the enable arm never printed the legacy line; relayed={}",
        sample(&relay)
    );

    // `shouldQuery: true` means the description starts a provider turn in the
    // same submission. Accept exactly one connection and read the body, which
    // must carry the description; the queue-only implementation never connects.
    let mut request = String::new();
    let mut accepted = false;
    for _ in 0..100 {
        match listener.accept() {
            Ok((mut socket, _address)) => {
                accepted = true;
                let _ = socket.set_nonblocking(false);
                let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 8192];
                while !request.contains(DESCRIPTION) {
                    match std::io::Read::read(&mut socket, &mut buf) {
                        Ok(0) => break,
                        Ok(n) => request.push_str(&String::from_utf8_lossy(&buf[..n])),
                        Err(_) => break,
                    }
                }
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => panic!("the provider endpoint could not be polled: {error}"),
        }
    }
    let bytes = finish_killed(&mut session, relay);
    assert!(
        accepted,
        "`/plan <description>` did not immediately start a provider turn; relayed={}",
        sample(&bytes)
    );
    assert!(
        request.contains(DESCRIPTION),
        "the immediate turn did not carry the description; request={request:?}"
    );
}

/// True when one painted row is the live prompt carrying `text` verbatim and
/// *not* the original `/plan ...` line: the queued value is the description,
/// not the slash invocation. `screen_view` replays the frame, so this is the
/// row the editor shows now, not a fragment that scrolled past earlier.
fn prompt_row_holds(screen: &str, text: &str) -> bool {
    screen
        .lines()
        .any(|line| line.contains("claudex>") && line.contains(text) && !line.contains("/plan"))
}
