//! End-to-end cancellation through a Windows pseudo-console. The loopback provider
//! never answers the marked request. After Esc or Ctrl+C, the transcript must be
//! usable, the prompt must return without a second error, and idle Ctrl+C must
//! still follow the normal two-press exit path.

#[path = "support/hanging_provider.rs"]
mod hanging_provider;
#[path = "support/terminal_view.rs"]
mod terminal_view;
use hanging_provider::HangingProvider;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use terminal_view::screen_view;

#[path = "support/pty_lifecycle.rs"]
mod lifecycle;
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
    PathBuf::from(env!("CARGO_BIN_EXE_codeness"))
}

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    thread_local! {
        static RUN: tempfile::TempDir = {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/lane-busy-turn");
            std::fs::create_dir_all(&root).unwrap();
            tempfile::tempdir_in(root).expect("isolated busy-turn fixture")
        };
    }
    RUN.with(|dir| {
        let path = dir.path().join(tag);
        std::fs::create_dir(&path).unwrap();
        path
    })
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
/// reads the real `~/.codeness`. `CLAUDE_*` experimental switches are dropped
/// too; the only credentials the child gets are the fake key and the loopback
/// endpoint pushed through `extra`.
fn isolated_env_with(config_home: &Path, home: &Path, extra: &[(&str, &str)]) -> Option<Vec<u16>> {
    let mut pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| {
            let key = key.to_ascii_uppercase();
            !key.starts_with("CODENESS_")
                && !key.starts_with("CLAUDE_")
                && !key.starts_with("ANTHROPIC_")
                && !matches!(
                    key.as_str(),
                    "HOME" | "USERPROFILE" | "OPENAI_API_KEY" | "DOGE_API_KEY" | "USER_TYPE"
                )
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
            format!("---\ndescription: Interrupt fixture command\n---\nRun the busy fixture prompt {TURN_MARKER}.\n"),
        )
        .expect("custom slash command written");

        let provider = HangingProvider::start(TURN_MARKER);
        let home = scratch(&format!("{tag}-home"));
        let env_block = isolated_env_with(
            &config,
            &home,
            &[
                // A local fake credential, never a real key: the only endpoint
                // it can authorise is the loopback mock below.
                ("CODENESS_API_KEY", "sk-ant-fake-busy-turn"),
                ("ANTHROPIC_BASE_URL", provider.address.as_str()),
                ("CODENESS_BASE_URL", provider.address.as_str()),
                ("CODENESS_MAX_RETRIES", "0"),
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
            "--base-url",
            &provider.address,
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
            .write_input(b"/busyt")
            .expect("type the command prefix");
        self.expect_text(
            "Interrupt fixture command",
            Duration::from_secs(15),
            "the custom command was not offered by the ready prompt",
        );
        self.session
            .write_input(b"urn\r")
            .expect("submit the custom command");
        assert!(
            pump_until(
                &mut self.session,
                &mut self.relayed,
                Duration::from_secs(30),
                |_| { self.provider.received_turn() }
            ),
            "the marked /busyturn request never reached the provider; relayed={}",
            sample(&self.relayed)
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

    fn expect_view(&mut self, phase: &str, ready: impl Fn(&str) -> bool) {
        assert!(
            pump_until(
                &mut self.session,
                &mut self.relayed,
                Duration::from_secs(15),
                |bytes| { ready(&screen_view(bytes)) }
            ),
            "{phase}: current screen:\n{}",
            screen_view(&self.relayed),
        );
    }

    fn expect_cancelled_turn_notices(&mut self) {
        let composer_has = |view: &str, draft: &str| {
            view.lines().any(|line| {
                line.trim_start()
                    .strip_prefix('❯')
                    .is_some_and(|text| text.trim() == draft)
            })
        };
        self.expect_view("cancellation notice", |view| {
            view.contains(CANCELLED_NOTICE)
        });
        self.session.write_input(b"\x0f").unwrap();
        self.expect_view("transcript after cancellation", |view| {
            view.contains("Showing detailed transcript")
        });
        self.session.write_input(b"\x0f").unwrap();
        self.expect_view("back to composer", |view| {
            !view.contains("Showing detailed transcript") && composer_has(view, "")
        });
        self.session.write_input(b"editable-after-cancel").unwrap();
        self.expect_view("new draft", |view| {
            composer_has(view, "editable-after-cancel")
        });
        self.session.write_input(b"\x15").unwrap();
        self.expect_view("cleared draft", |view| composer_has(view, ""));
        let text = screen_text(&self.relayed);
        assert!(
            !text.contains(PROVIDER_CANCELLED) && !text.contains("Request failed:"),
            "a cancelled turn printed a second error: {}",
            sample(&self.relayed)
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

/// Esc stops the wait and returns the prompt without printing a second provider error.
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
