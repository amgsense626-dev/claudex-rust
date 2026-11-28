//! BUSY-TURN lane — Esc / Ctrl+C ending a turn that is in flight, end to end.
//!
//! ## The gap this file closes
//!
//! `rust/tty/busy_turn.rs` owns the keyboard while a turn runs (the host handler
//! parks the main loop, so the pump thread is the only reader). Its unit tests
//! prove the state machine (`BusyKeyboard::handle`'s `Cancel`/`Interrupt` arm,
//! `busy_turn.rs:355-367`) and the interrupt registration
//! (`register_turn_interrupt` / `cancel_registered_turn`, `busy_turn.rs:437-512`).
//! What no test pinned was the *assembled* binary: a real Esc and a real Ctrl+C
//! delivered through a real console, the provider actually unwinding, and the
//! process staying at the prompt instead of exiting.
//!
//! ## The seam: the shipped binary under a real pseudo-console
//!
//! There is no lib target (`Cargo.toml:17-19` is the only `[[bin]]`), so an
//! integration test cannot call `tty::busy_turn` — the module is `pub(crate)`
//! and its `super::` parent is the 36k-line `tty.rs`. The cheap hermetic seam
//! that still runs the production path is the one `tests/tui_pty_acceptance.rs`
//! and `tests/tui_misc_coverage_fixture.rs` already use: spawn
//! `CARGO_BIN_EXE_claudex` as a child of a Windows pseudo-console
//! (`rust/pty.rs`, `#[path]`-included verbatim), type into it, and assert on
//! what the console relays. The helpers below are a trimmed copy of those two
//! files (they are private to their test targets; importing either file as a
//! module would also register its tests here).
//!
//! The production path exercised, keystroke to exit, is:
//!
//! 1. `rust/tty.rs:17970-17975` — a prompt-bearing turn arms the busy keyboard
//!    (`busy_turn::start`) because the live band is up and the action runs a
//!    prompt turn.
//! 2. `rust/main.rs:8815-8823` — `ask_with_cancel` registers the provider's
//!    `CancellationToken` with that pump.
//! 3. `rust/pty.rs` console -> crossterm -> `busy_turn::pump_loop`
//!    (`busy_turn.rs:709-741`) -> `route_key` (`:746-758`). Esc maps to
//!    `InputEvent::Cancel` (`tty.rs:2298`) and Ctrl+C to `InputEvent::Interrupt`
//!    (`tty.rs:2380`); both land on the same `Interrupt` outcome while
//!    `turn_is_live()` (`busy_turn.rs:466-475`).
//! 4. `busy_turn::cancel_registered_turn` flips the token, so the provider's
//!    transport unwinds at its next `check()` boundary and the host prints
//!    `provider request cancelled` (`rust/api.rs:1920`, emitted at `:4363`).
//! 5. `rust/tty.rs:18078-18085` — the post-handler fold prints the legacy
//!    notice `Request cancelled by user` and keeps the draft and the queue
//!    (`useCancelRequest.ts:95-102`).
//! 6. `rust/tty.rs:11339-11352` — only *after* that, an idle Ctrl+C with an
//!    empty buffer arms `Press Ctrl+C again to exit` (`EXIT_HINT_CTRL_C`,
//!    `tty.rs:478`) and a second press inside `DOUBLE_PRESS_TIMEOUT_MS`
//!    (`tty.rs:462`) quits with code 0.
//!
//! No real provider is contacted: the model is a loopback listener that accepts
//! one request, reports its body, and never answers, so the turn is genuinely
//! in flight when the key arrives (same shape as
//! `tests/tui_pty_acceptance.rs:638-740`).
//!
//! Scratch lives under the crate's own `target/`, never `%TEMP%` (this host
//! denies `tempfile::tempdir()` there — see `tests/cli_lane_r80.rs`).

use std::io::Read;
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

/// Text the custom slash command carries into the provider request, so the mock
/// can tell this turn from any incidental request.
const TURN_MARKER: &str = "BUSY_TURN_INTERRUPT_FIXTURE";

/// The prompt footer: the gate for "the TUI owns the console and is at the
/// prompt" (same needle `tests/tui_misc_coverage_fixture.rs:493` uses).
const PROMPT_FOOTER: &str = "? for shortcuts";

/// The legacy notice a keyboard-interrupted turn ends with
/// (`rust/tty.rs:18082`).
const CANCELLED_NOTICE: &str = "Request cancelled by user";

/// The cancelled provider's own unwind message (`rust/api.rs:1920`, emitted at
/// `:4363`) — the UI notice alone would not prove the token was flipped.
const PROVIDER_CANCELLED: &str = "provider request cancelled";

/// `rust/tty.rs:478` (`EXIT_HINT_CTRL_C`): what the first *idle* Ctrl+C paints.
const EXIT_HINT: &str = "Press Ctrl-C again to exit";

// ---------------------------------------------------------------------------
// Console helpers — trimmed copies of tests/tui_pty_acceptance.rs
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
    PathBuf::from(env!("CARGO_BIN_EXE_claudex"))
}

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-busy-turn")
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

/// A credential-free, network-free child environment plus explicit overrides.
///
/// Every credential variable is REMOVED rather than blanked, so a saved key in
/// the operator's own environment can never be inherited by this run; the
/// config home and the home directory both point at the scratch dir, so nothing
/// reads the real `~/.claudex`. `CLAUDE_*` experimental switches are dropped
/// too; the only credentials the child gets are the fake key and the loopback
/// endpoint pushed through `extra`.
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
                    | "CLAUDE_CONFIG_DIR"
                    | "CLAUDE_CODE_USE_BEDROCK"
                    | "CLAUDE_CODE_USE_VERTEX"
                    | "OPENAI_API_KEY"
                    | "DOGE_API_KEY"
                    | "USER_TYPE"
            ) && !key.starts_with("CLAUDE_")
                && !key.starts_with("CLAUDEX_")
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

/// Write the trust config for `cwd`, then return both scratch roots.
///
/// Trust is keyed by the GIT ROOT when the cwd sits inside a repository
/// (`rust/config.rs:6815-6818`, `project_path_for_config`), and the scratch dir
/// `target/`, so the worktree root is the key. The config home is isolated, so
/// trusting that one path in the child grants nothing to the operator.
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

/// Drain the console until `matches` sees the accumulated stream, or `timeout`
/// elapses. Returns what the predicate said about the last read.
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

/// Ctrl-C twice is the TUI's own graceful exit: the first press arms the hint,
/// the second inside the double-press window quits with code 0. If an overlay
/// still owned the keyboard, the first press would merely cancel *it* and the
/// child would never exit inside the timeout.
fn quit_with_double_ctrl_c(session: &mut PtySession, collected: Vec<u8>) -> (Vec<u8>, u32) {
    session.write_input(b"\x03").expect("arm the exit hint");
    thread::sleep(Duration::from_millis(150));
    session.write_input(b"\x03").expect("second Ctrl+C exits");
    let (tail, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the prompt must quit on the double Ctrl+C");
    let mut all = collected;
    all.extend_from_slice(&tail);
    (all, code)
}

// ---------------------------------------------------------------------------
// The loopback provider: accepts one request, holds it open, never answers
// ---------------------------------------------------------------------------

/// A loopback provider that accepts one request, keeps the socket open, and
/// reports the request body. The open socket *is* the busy turn: nothing may
/// answer it until the CLI's cancellation token drops the wait, which is what
/// makes the interrupt observable instead of a race with a fast reply.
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
                        // Hold the response until the test is done: the turn
                        // must still be in flight when the key arrives.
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

// ---------------------------------------------------------------------------
// One busy turn: fixture, child, mock, and the stream collected so far
// ---------------------------------------------------------------------------

struct BusyTurn {
    session: PtySession,
    provider: HangingProvider,
    relayed: Vec<u8>,
}

impl BusyTurn {
    /// Build the isolated fixture and spawn the shipped binary inside it.
    fn start(tag: &str) -> Self {
        let (cwd, config) = trusted_tui_scratch(tag);
        // A custom slash command expands to `Action::Prompt`
        // (`rust/tty.rs:17962-17964`), so this turn ends in `ask()` and
        // registers the token the pump cancels.
        let commands = cwd.join(".claude").join("commands");
        std::fs::create_dir_all(&commands).expect("custom-command directory");
        std::fs::write(
            commands.join("busyturn.md"),
            format!("Run the busy fixture prompt {TURN_MARKER}.\n"),
        )
        .expect("custom slash command written");

        let provider = HangingProvider::start();
        let env_block = isolated_env_with(
            &config,
            &cwd,
            &[
                // A local fake credential, never a real key: the only endpoint
                // it can authorise is the loopback mock below.
                ("CLAUDEX_API_KEY", "sk-ant-fake-busy-turn"),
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
        let session = PtySession::spawn_with_env(
            &command,
            &cwd,
            PtySize::new(120, 30).expect("120x30 is a valid pty size"),
            env_block.as_deref(),
        )
        .expect("a pseudo-console child must spawn");
        Self {
            session,
            provider,
            relayed: Vec::new(),
        }
    }

    /// Wait for the prompt, submit the custom command, and block until the mock
    /// provider is holding the request open — the "turn is busy" rendezvous, so
    /// no keystroke below is a sleep guess.
    fn begin_busy_turn(&mut self) {
        assert!(
            self.wait_for(PROMPT_FOOTER, Duration::from_secs(30)),
            "the prompt footer never painted, so the TUI never owned the console; relayed={}",
            sample(&self.relayed)
        );
        self.session
            .write_input(b"/busyturn\r")
            .expect("type the custom slash command");
        let Some(body) = self.provider.wait_for_turn(Duration::from_secs(90)) else {
            panic!(
                "the /busyturn turn never reached the provider inside 90 s; relayed={}",
                sample(&self.relayed)
            );
        };
        assert!(
            String::from_utf8_lossy(&body).contains(TURN_MARKER),
            "the provider request is not the custom command's turn: {}",
            String::from_utf8_lossy(&body)
                .chars()
                .take(400)
                .collect::<String>()
        );
    }

    fn wait_for(&mut self, needle: &str, timeout: Duration) -> bool {
        pump_until(&mut self.session, &mut self.relayed, timeout, |bytes| {
            screen_text(bytes).contains(needle)
        })
    }

    /// Assert the console relayed `needle`, quoting the stream on failure.
    fn expect_text(&mut self, needle: &str, timeout: Duration, what: &str) {
        assert!(
            self.wait_for(needle, timeout),
            "{what}: {needle:?} never appeared; relayed={}",
            sample(&self.relayed)
        );
    }

    /// Whether the child is still running (a non-blocking exit check).
    fn is_alive(&mut self) -> bool {
        self.session
            .try_wait()
            .expect("poll the pty child")
            .is_none()
    }

    /// The interrupt notices every keyboard-cancelled turn must end with.
    fn expect_cancelled_turn_notices(&mut self) {
        // `rust/tty.rs:18078-18085`: printed by the fold *after* the pump is
        // gone, so this doubles as "the turn is over and the prompt has the
        // keyboard back".
        self.expect_text(
            CANCELLED_NOTICE,
            Duration::from_secs(60),
            "the post-handler fold never printed the legacy cancel notice",
        );
        // `rust/api.rs:1920` / `:4363`: the token really was flipped, not just
        // painted over.
        self.expect_text(
            PROVIDER_CANCELLED,
            Duration::from_secs(60),
            "the registered token was not flipped - the UI notice alone is not \
             proof the provider unwound",
        );
    }

    /// Quit from the prompt and return the child's exit code.
    fn quit(&mut self) -> u32 {
        let (all, code) =
            quit_with_double_ctrl_c(&mut self.session, std::mem::take(&mut self.relayed));
        self.relayed = all;
        code
    }

    /// Ctrl+C at the prompt: the first press arms the hint and must NOT exit;
    /// the next press inside `DOUBLE_PRESS_TIMEOUT_MS` (`rust/tty.rs:462`)
    /// must. The extra presses only absorb console relay latency — every press
    /// re-arms the same 800 ms window — so a build that never escalates still
    /// fails after the bound.
    fn escalate_to_exit(&mut self) -> u32 {
        self.session
            .write_input(b"\x03")
            .expect("the first idle Ctrl+C");
        self.expect_text(
            EXIT_HINT,
            Duration::from_millis(1500),
            "the first idle Ctrl+C never armed the exit hint (`EXIT_HINT_CTRL_C`)",
        );
        assert!(
            self.is_alive(),
            "arming the exit hint is not an exit: the process must still run; relayed={}",
            sample(&self.relayed)
        );
        for _ in 0..3 {
            self.session
                .write_input(b"\x03")
                .expect("the escalating Ctrl+C");
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Some(code) = self.session.try_wait().expect("poll the pty child") {
                    return code;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        panic!(
            "the second Ctrl+C inside the double-press window never exited; relayed={}",
            sample(&self.relayed)
        );
    }
}

// ---------------------------------------------------------------------------
// (a) Esc during a busy turn
// ---------------------------------------------------------------------------

/// Esc while the turn is in flight interrupts it and records the legacy text.
///
/// `KeyCode::Esc` -> `InputEvent::Cancel` (`rust/tty.rs:2298`) reaches the
/// pump, which answers `BusyKeyAction::Interrupt` (`busy_turn.rs:355-367`) and
/// fires `cancel_registered_turn` (`:486-505`, routed at `:746-758`). The
/// prompt must come back with `Request cancelled by user` and the provider's
/// own `provider request cancelled`, and the process must still be running.
#[test]
fn esc_during_a_busy_turn_interrupts_the_turn_and_records_the_legacy_text() {
    let mut turn = BusyTurn::start("esc");
    turn.begin_busy_turn();
    turn.session.write_input(b"\x1b").expect("send Esc");
    turn.expect_cancelled_turn_notices();
    assert!(
        turn.is_alive(),
        "Esc aborts the turn, never the REPL (`useCancelRequest.ts:95-102`); relayed={}",
        sample(&turn.relayed)
    );
    let code = turn.quit();
    assert_eq!(
        code,
        0,
        "the interrupted turn must end back at the prompt and quit cleanly; relayed={}",
        sample(&turn.relayed)
    );
}

// ---------------------------------------------------------------------------
// (b) Ctrl+C during a busy turn
// ---------------------------------------------------------------------------

/// Ctrl+C while the turn is in flight cancels the turn; it is not a plain exit.
///
/// `KeyCode::Char('c')` with CONTROL -> `InputEvent::Interrupt`
/// (`rust/tty.rs:2380`), and the pump answers the same `Interrupt` outcome as
/// Esc. The distinguishing claim is that the busy Ctrl+C is claimed by the
/// turn (`rust/tty.rs:11312-11315` is the idle twin): the exit hint, which the
/// idle path paints at `:11347-11351`, must NOT appear, and the process must
/// still be alive with the provider unwound.
#[test]
fn ctrl_c_during_a_busy_turn_cancels_the_turn_instead_of_exiting() {
    let mut turn = BusyTurn::start("ctrl-c");
    turn.begin_busy_turn();
    turn.session.write_input(b"\x03").expect("send Ctrl+C");
    turn.expect_cancelled_turn_notices();
    assert!(
        turn.is_alive(),
        "Ctrl+C during a turn cancels the task, not the process; relayed={}",
        sample(&turn.relayed)
    );
    assert!(
        !screen_text(&turn.relayed).contains(EXIT_HINT),
        "the busy Ctrl+C was claimed by the turn, so the idle exit hint must \
         never paint before it; relayed={}",
        sample(&turn.relayed)
    );
    let code = turn.quit();
    assert_eq!(
        code,
        0,
        "a cancelled turn must end at the prompt, not exit the process; relayed={}",
        sample(&turn.relayed)
    );
}

// ---------------------------------------------------------------------------
// (c) The escalation: a second Ctrl+C
// ---------------------------------------------------------------------------

/// After the cancel the prompt has the keyboard again, and the legacy
/// double-press escalation still works: the first idle Ctrl+C only arms
/// `Press Ctrl+C again to exit` (`rust/tty.rs:478`, armed at `:11344-11352`)
/// and the second press inside `DOUBLE_PRESS_TIMEOUT_MS` (`:462`) exits 0.
#[test]
fn a_second_ctrl_c_escalates_from_the_cancel_to_the_exit() {
    let mut turn = BusyTurn::start("escalate");
    turn.begin_busy_turn();
    turn.session.write_input(b"\x03").expect("send Ctrl+C");
    turn.expect_cancelled_turn_notices();
    let code = turn.escalate_to_exit();
    assert_eq!(
        code,
        0,
        "the escalated exit is the TUI's own graceful quit, not a signal death; relayed={}",
        sample(&turn.relayed)
    );
}
