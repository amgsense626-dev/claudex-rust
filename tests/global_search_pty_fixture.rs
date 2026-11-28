//! GS-PTY lane — the global search dialog end to end, through the shipped binary.
//!
//! ## The gap this file closes
//!
//! `rust/tty/global_search.rs` carries the ported dialog (state, search, render)
//! and `rust/tty.rs` mounts it: the field (`tty.rs:8786`), the keyboard gate
//! (`tty.rs:10978-10982` -> `apply_global_search`, `tty.rs:10542-10588`), the
//! open arm (`tty.rs:11147-11152`), and the frame
//! (`tty.rs:12125-12127`). Its unit tests prove the pure model; what no test
//! pinned is the *assembled* binary: a real console, the dialog painted over a
//! real viewport, a real keystroke consumed by it, Esc putting the prompt back.
//!
//! ## The seam: the shipped binary under a real pseudo-console
//!
//! There is no lib target, so an integration test cannot call `tty::global_search`
//! (the module is `pub(crate)` under a 36k-line `tty.rs`). The hermetic seam that
//! still runs the production path is the one `tests/tui_pty_acceptance.rs`,
//! `tests/busy_turn_interrupt_fixture.rs` and `tests/tui_misc_coverage_fixture.rs`
//! already use: spawn `CARGO_BIN_EXE_claudex` as a child of a Windows
//! pseudo-console (`rust/pty.rs`, `#[path]`-included verbatim), type into it, and
//! assert on what the console relays. The helpers below are a trimmed copy of
//! those files (they are private to their test targets; importing either file as
//! a module would also register its tests here). No provider is contacted: no
//! turn is ever submitted, so no request can leave the fixture.
//!
//! ## How the dialog is opened, and one measured boundary
//!
//! `ctrl+shift+f` — the `app:globalSearch` binding (`tty.rs:2183`, table at
//! `tty.rs:2436`) — CANNOT be pressed through a ConPTY input pipe. A pseudo
//! console's input side is byte/VT oriented: `0x06` arrives as `Char('f')`+CTRL
//! (i.e. `InputEvent::Right`, `tty.rs:2211`), and neither kitty's `CSI ... u`
//! nor xterm's modifyOtherKeys form is parsed by the console at all. That is
//! measured, not assumed: [`ctrl_shift_f_is_not_deliverable_through_a_pseudo_console`]
//! sends five candidate encodings and pins that the dialog never paints.
//!
//! Two production facts sit behind that boundary. Both are REPORTED, not worked
//! around (nothing in `rust/**` was touched by this lane):
//!
//! 1. `map_key` lowercases a CTRL+SHIFT glyph only for `'c' | 'o' | '-'`
//!    (`tty.rs:2161-2166`), so the shifted form a console really produces —
//!    `Char('F')` + CONTROL|SHIFT, the shape the function's own doc says a
//!    console reports for `ctrl+shift+o` (`tty.rs:2147-2148`) — misses the
//!    `Char('f') if control && shift` arm at `tty.rs:2183` and falls through to
//!    `_ => InputEvent::Unhandled` (`tty.rs:2299`). In other words: even on a
//!    terminal that CAN express the chord, `ctrl+shift+F` does not open the
//!    dialog until `'f'` joins that list.
//! 2. The dialog is nonetheless reachable through the shipped binding path:
//!    `resolve_user_binding` (`tty.rs:9919-9933`) resolves a `keybindings.json`
//!    chord to `app:globalSearch` and `prompt_event_for_action` (`tty.rs:2436`)
//!    turns it into `InputEvent::GlobalSearch` — the same arm
//!    (`tty.rs:11147-11152`) the hotkey would use. That gate needs
//!    `CLAUDEX_KEYBINDING_CUSTOMIZATION=1` (`tty.rs:20944-20948`, default off),
//!    so the fixture sets it and binds one chord the console CAN carry. The
//!    dialog itself, its keyboard ownership and its close path are the shipped
//!    ones; only the trigger chord is the fixture's.
//!
//! Scratch lives under the crate's own `target/`, never `%TEMP%` (this host
//! denies `tempfile::tempdir()` there — see `tests/cli_lane_r80.rs`), and the
//! config home, `HOME` and `USERPROFILE` all point inside it, with every
//! inherited `CLAUDE_*`/`CLAUDEX_*` variable dropped.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[path = "../rust/pty.rs"]
mod pty;

use pty::{PtySession, PtySize};

/// The prompt footer: the gate for "the TUI owns the console and is at the
/// prompt" (the same needle `tests/tui_busy_*`/`tui_misc_coverage_fixture` use).
const PROMPT_FOOTER: &str = "? for shortcuts";

/// The prompt's own label row — the draft is painted after it.
const PROMPT_LABEL: &str = "claudex>";

/// `global_search::TITLE` (`rust/tty/global_search.rs:42`).
const DIALOG_TITLE: &str = "Global Search";

/// `global_search::PLACEHOLDER` (`rust/tty/global_search.rs:45`).
const PLACEHOLDER: &str = "Type to search\u{2026}";

/// `global_search::empty_message(false, "non-empty")` — the picker's
/// no-result arm (`rust/tty/global_search.rs:156`).
const NO_MATCHES: &str = "No matches";

/// The byline the frame prints (`rust/tty/global_search.rs:1020-1041`): at 120
/// columns `compact` is false, so the full five-hint row is the contract.
const HINTS: &str = "\u{2191}/\u{2193} navigate \u{b7} Enter open in editor \u{b7} Tab mention \u{b7} shift+tab insert path \u{b7} Esc cancel";

/// The fixture's trigger chord: Ctrl+B (`0x02`), which a console input pipe
/// carries as `Char('b')`+CTRL. Bound to `app:globalSearch` in the isolated
/// `keybindings.json` — see the module doc for why the literal hotkey cannot be
/// used here.
const OPEN_CHORD: &[u8] = b"\x02";

/// The needle file the query test searches for, and the one line in it that
/// contains the query exactly once.
const NEEDLE_FILE: &str = "needle.txt";
const NEEDLE_LINE: &str = "gspty needle line";
const QUERY: &str = "needle";

/// Characters typed while the dialog is open in the keyboard-ownership test.
/// Deliberately not a substring of anything in the workspace, so "they did not
/// reach the prompt" is not confounded by a match.
const DIALOG_TYPING: &str = "zzq";

/// Characters typed at the prompt after Esc, to prove the keyboard came back.
const PROMPT_TYPING: &str = "PLK";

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
/// Emits unstyled spaces as cursor-forward moves (`ESC [ n C`) instead of space
/// bytes, so a raw `contains("two words")` misses every gap. This replays the
/// movement sequences well enough for content assertions: forward moves become
/// spaces, other CSI/OSC sequences are dropped, and CR/LF survive.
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
/// The dialog replaces the whole viewport (`rust/tty.rs:12125-12127` returns the
/// dialog's frame instead of the prompt's), and the frame height change makes
/// the renderer erase and repaint the block (`rust/tty.rs:14241-14248`), so the
/// *current* screen — not the accumulated stream — is what an assertion about
/// "the dialog is up" or "the prompt is back" has to read.
fn screen_view(bytes: impl AsRef<[u8]>) -> String {
    const COLS: usize = 120;
    const ROWS: usize = 30;
    let raw = String::from_utf8_lossy(bytes.as_ref());
    let mut cells = vec![vec![' '; COLS]; ROWS];
    let mut row = 0usize;
    let mut col = 0usize;
    let mut chars = raw.chars().peekable();
    let scroll_up = |cells: &mut Vec<Vec<char>>| {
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

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-gs-pty")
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
/// the operator's own environment can never be inherited by this run; the config
/// home and the home directory both point at the scratch dir, so nothing reads
/// the real `~/.claudex`. `CLAUDE_*`/`CLAUDEX_*` switches are dropped too, so the
/// fixture decides every one of them explicitly.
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
/// (`rust/config.rs`'s `project_path_for_config`), and the scratch dir lives
/// under `target/`, so the worktree root is the key. The config home is
/// isolated, so trusting that one path in the child grants nothing to the
/// operator.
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

/// `<config_dir>/keybindings.json` (`rust/tty.rs:20934-20938`) with one chord
/// bound to `app:globalSearch`.
fn write_global_search_binding(config: &Path) {
    std::fs::write(
        config.join("keybindings.json"),
        serde_json::json!({
            "bindings": [{
                "context": "Global",
                "bindings": {"ctrl+b": "app:globalSearch"},
            }],
        })
        .to_string(),
    )
    .expect("keybindings.json written");
}

/// The workspace the dialog searches: one file whose middle line carries
/// [`NEEDLE_LINE`].
fn seed_workspace(cwd: &Path) {
    std::fs::write(
        cwd.join(NEEDLE_FILE),
        format!("first line\n{NEEDLE_LINE}\nthird line\n"),
    )
    .expect("needle file written");
}

fn spawn_tui(cwd: &Path, config: &Path) -> PtySession {
    let env_block = isolated_env_with(
        config,
        cwd,
        &[
            // A local fake credential, never a real key. No turn is submitted by
            // any test in this file, so no request is ever made with it; the
            // startup gate in `Settings::load` is all it satisfies.
            ("CLAUDEX_API_KEY", "sk-ant-fake-gs-pty"),
            ("CLAUDEX_MAX_RETRIES", "0"),
            // Keybinding customization defaults OFF (`rust/tty.rs:20944-20948`);
            // without this switch `resolve_user_binding` never sees the fixture's
            // `app:globalSearch` row (see the module doc).
            ("CLAUDEX_KEYBINDING_CUSTOMIZATION", "1"),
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
    PtySession::spawn_with_env(
        &command,
        cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block.as_deref(),
    )
    .expect("a pseudo-console child must spawn")
}

// ---------------------------------------------------------------------------
// One TUI session and the stream it relayed
// ---------------------------------------------------------------------------

struct Gs {
    session: PtySession,
    relayed: Vec<u8>,
    cwd: PathBuf,
}

impl Gs {
    /// Isolated fixture (trusted cwd + config home, the `app:globalSearch`
    /// chord, and the needle file) and the shipped binary inside it.
    fn start(tag: &str) -> Self {
        let (cwd, config) = trusted_tui_scratch(tag);
        write_global_search_binding(&config);
        seed_workspace(&cwd);
        let session = spawn_tui(&cwd, &config);
        Self {
            session,
            relayed: Vec::new(),
            cwd,
        }
    }

    /// What the console's screen currently shows.
    fn screen(&self) -> String {
        screen_view(&self.relayed)
    }

    /// Drain the console until `pred` accepts the replayed screen, or `timeout`
    /// elapses. Returns what the predicate said about the last read.
    fn pump_until_screen(&mut self, timeout: Duration, pred: impl Fn(&str) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut buffer = [0u8; 8192];
        loop {
            if pred(&self.screen()) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            match self.session.output_available() {
                Some(0) => {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Some(_) => {}
                None => return false,
            }
            match self.session.read_output(&mut buffer) {
                Ok(0) => thread::sleep(Duration::from_millis(20)),
                Ok(n) => self.relayed.extend_from_slice(&buffer[..n]),
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// The prompt footer only exists once the TUI owns the console; typing
    /// earlier lands in the console's cooked-mode line reader, so every test
    /// waits for it instead of sleeping.
    fn wait_for_prompt(&mut self) {
        assert!(
            self.pump_until_screen(Duration::from_secs(40), |screen| {
                screen.contains(PROMPT_FOOTER)
            }),
            "the prompt footer never painted, so the TUI never owned the console; relayed={}",
            sample(&self.relayed)
        );
    }

    fn write(&mut self, bytes: &[u8]) {
        self.session
            .write_input(bytes)
            .expect("write to the console");
    }

    fn expect_screen(&mut self, needle: &str, what: &str) {
        assert!(
            self.pump_until_screen(Duration::from_secs(30), |screen| screen.contains(needle)),
            "{what}: {needle:?} never reached the screen; screen={:?}; relayed={}",
            self.screen(),
            sample(&self.relayed)
        );
    }

    /// Ctrl+C twice is the TUI's own graceful exit, and returns the child's code.
    fn quit(&mut self) -> u32 {
        self.write(b"\x03");
        thread::sleep(Duration::from_millis(150));
        self.write(b"\x03");
        match self.session.read_until_exit(Duration::from_secs(60)) {
            Ok((tail, code)) => {
                self.relayed.extend_from_slice(&tail);
                code
            }
            Err(error) => panic!(
                "the prompt never quit on the double Ctrl+C ({error}); relayed={}",
                sample(&self.relayed)
            ),
        }
    }

    /// Adversarial teardown for the tests that end mid-dialog or with a dirty
    /// draft: kill the child once the evidence has been captured.
    fn kill(&mut self) {
        self.session.terminate();
        if let Ok((tail, _code)) = self.session.read_until_exit(Duration::from_secs(30)) {
            self.relayed.extend_from_slice(&tail);
        }
    }
}

impl Drop for Gs {
    fn drop(&mut self) {
        // A panicking assertion must not leave a TUI attached to a console the
        // harness is about to reuse.
        let _ = self.session.try_wait();
        self.session.terminate();
        let _ = self.session.read_until_exit(Duration::from_secs(10));
    }
}

// ---------------------------------------------------------------------------
// (1) The hotkey: a measured boundary, and the gap behind it
// ---------------------------------------------------------------------------

/// `ctrl+shift+f` cannot be pressed through a ConPTY input pipe — measured.
///
/// The production tournament this file exists for starts at
/// `InputEvent::GlobalSearch` (`rust/tty.rs:2046-2048`), which
/// `map_key`'s `Char('f') if control && shift` arm produces (`rust/tty.rs:2183`)
/// and which the `app:globalSearch` binding table also names
/// (`rust/tty.rs:2436`). A pseudo console carries no such chord: its input side
/// is a byte/VT stream, so the five encodings a terminal could plausibly use are
/// each delivered as *something else* and the dialog never paints:
///
/// * `0x06` (the classic C0 byte for Ctrl+F) -> `Char('f')`+CTRL, i.e.
///   `InputEvent::Right` (`rust/tty.rs:2211`);
/// * kitty's `CSI 102;6u` / `CSI 70;6u` and xterm's modifyOtherKeys
///   `CSI 27;6;102~` -> not parsed by the console at all;
/// * a bare `F` -> plain text, which is why the last assertion looks for it in
///   the prompt draft (it proves the bytes did arrive and were processed).
///
/// The two production facts this boundary hides are reported by the lane, not
/// asserted here (an integration test cannot call the `pub(crate)` mapper):
/// `map_key` lowercases a CTRL+SHIFT glyph only for `'c' | 'o' | '-'`
/// (`rust/tty.rs:2161-2166`), so the shifted form a real console produces misses
/// the `'f'` arm and lands on `_ => InputEvent::Unhandled`
/// (`rust/tty.rs:2299`); and the dialog's only reachable trigger from a console
/// is a user binding (`resolve_user_binding`, `rust/tty.rs:9919-9933`, gated on
/// `CLAUDEX_KEYBINDING_CUSTOMIZATION`, `rust/tty.rs:20944-20948`). The tests
/// below therefore open the dialog through that shipped binding path.
#[test]
fn ctrl_shift_f_is_not_deliverable_through_a_pseudo_console() {
    let mut gs = Gs::start("hotkey");
    gs.wait_for_prompt();

    let candidates: &[(&str, &[u8])] = &[
        ("0x06 (Ctrl+F)", b"\x06"),
        ("kitty CSI 102;6u", b"\x1b[102;6u"),
        ("kitty CSI 70;6u", b"\x1b[70;6u"),
        ("modifyOtherKeys CSI 27;6;102~", b"\x1b[27;6;102~"),
        ("bare F (shift only)", b"F"),
    ];
    for (name, bytes) in candidates {
        gs.write(bytes);
        // Give the TUI a full poll interval (200 ms) plus a frame to react.
        gs.pump_until_screen(Duration::from_millis(600), |_| false);
        assert!(
            !screen_text(&gs.relayed).contains(DIALOG_TITLE),
            "{name} must not open the global search dialog through a console input pipe; \
             screen={:?}; relayed={}",
            gs.screen(),
            sample(&gs.relayed)
        );
        assert!(
            gs.session.try_wait().expect("poll the pty child").is_none(),
            "{name} must not kill the TUI; relayed={}",
            sample(&gs.relayed)
        );
    }
    // The bare `F` reached the prompt as text: the console delivered those bytes
    // and the app processed them, so the absence above is about the chord, not
    // about a dead relay.
    gs.expect_screen(
        &format!("{PROMPT_LABEL} F"),
        "the console's bytes never reached the prompt",
    );
    gs.kill();
}

// ---------------------------------------------------------------------------
// (2) The dialog paints its title, placeholder and hints
// ---------------------------------------------------------------------------

/// Opening the dialog replaces the whole viewport: the title
/// (`rust/tty/global_search.rs:42`), the search box's placeholder
/// (`:45`), the byline hints (`:1020-1041`), and no prompt footer.
///
/// The empty-state message and the placeholder are the same string, which is
/// legacy's own choice (`GlobalSearchDialog.tsx`'s `placeholder={"Type to
/// search…"}` and `FuzzyPicker`'s default), so one occurrence is enough.
#[test]
fn the_dialog_paints_its_title_placeholder_and_hints() {
    let mut gs = Gs::start("title");
    gs.wait_for_prompt();
    let prompt_screen = gs.screen();
    assert!(
        prompt_screen.contains(&format!("{PROMPT_LABEL}\n{PROMPT_FOOTER}")),
        "the prompt label and footer must both be painted before the chord; \
         screen={prompt_screen:?}"
    );

    gs.write(OPEN_CHORD);
    gs.expect_screen(
        DIALOG_TITLE,
        "the app:globalSearch chord never painted the dialog",
    );
    let screen = gs.screen();
    assert!(
        screen.contains(PLACEHOLDER),
        "the dialog's search box and empty list must carry the placeholder; screen={screen:?}"
    );
    assert!(
        screen.contains(HINTS),
        "the byline hints are the wide-frame contract (120 columns, compact=false); \
         screen={screen:?}"
    );
    assert!(
        !screen.contains(PROMPT_FOOTER),
        "the dialog owns the viewport, so the prompt footer must be gone; screen={screen:?}"
    );
    gs.kill();
}

// ---------------------------------------------------------------------------
// (3) A query typed into the dialog paints a result row
// ---------------------------------------------------------------------------

/// Typing [`QUERY`] runs `run_search` over the workspace
/// (`rust/tty.rs:10567-10570` -> `GlobalSearchState::run_search`,
/// `rust/tty/global_search.rs:800-819`) and paints one row per match: the file
/// and line, then the line's text (`:902-933`). The fixture's workspace holds
/// exactly one line carrying the query, so the label is `1 matches`
/// (`:140-149`) and a stale or unfiltered list is visible as `3 matches`.
#[test]
fn typing_a_query_paints_the_matching_row() {
    let mut gs = Gs::start("query");
    gs.wait_for_prompt();
    gs.write(OPEN_CHORD);
    gs.expect_screen(DIALOG_TITLE, "the dialog never opened");

    gs.write(QUERY.as_bytes());
    gs.expect_screen(
        &format!("{NEEDLE_FILE}:2"),
        "the match's file:line row never painted",
    );
    gs.expect_screen(NEEDLE_LINE, "the match's line of text never painted");
    gs.expect_screen("1 matches", "the match label never counted the hit");
    let screen = gs.screen();
    assert!(
        !screen.contains(NO_MATCHES),
        "the search found its own needle, so the empty state must be gone; screen={screen:?}"
    );
    // The dialog is still mounted and still owns the viewport.
    assert!(
        screen.contains(DIALOG_TITLE) && !screen.contains(PROMPT_FOOTER),
        "the dialog must still own the viewport after the query; screen={screen:?}"
    );
    // Nothing was spawned and nothing was written: the results are read-only
    // (`search_workspace`, `rust/tty/global_search.rs:233-243`), and Enter was
    // never pressed.
    assert_eq!(
        std::fs::read_to_string(gs.cwd.join(NEEDLE_FILE)).expect("the needle file survives"),
        format!("first line\n{NEEDLE_LINE}\nthird line\n"),
        "the search must not rewrite the file it found"
    );
    gs.kill();
}

// ---------------------------------------------------------------------------
// (4) Esc closes the dialog and the prompt comes back
// ---------------------------------------------------------------------------

/// `Esc` -> `SearchKey::Escape` (`rust/tty.rs:10559-10561`) ->
/// `SearchOutcome::Cancel` (`rust/tty/global_search.rs:707`) -> the dialog is
/// dropped and the prompt repaints (`rust/tty.rs:10572`). The process must still
/// be at the prompt, and quit cleanly on the TUI's own double Ctrl+C.
#[test]
fn esc_closes_the_dialog_and_the_prompt_returns() {
    let mut gs = Gs::start("esc");
    gs.wait_for_prompt();
    gs.write(OPEN_CHORD);
    gs.expect_screen(DIALOG_TITLE, "the dialog never opened");

    gs.write(b"\x1b");
    assert!(
        gs.pump_until_screen(Duration::from_secs(30), |screen| {
            screen.contains(PROMPT_FOOTER) && !screen.contains(DIALOG_TITLE)
        }),
        "Esc did not put the prompt back; screen={:?}; relayed={}",
        gs.screen(),
        sample(&gs.relayed)
    );
    let screen = gs.screen();
    assert!(
        screen.contains(&format!("{PROMPT_LABEL}\n{PROMPT_FOOTER}")),
        "the prompt label and footer must both return after Esc; screen={screen:?}"
    );
    assert!(
        !screen.contains(HINTS),
        "the dialog's byline must not survive its close; screen={screen:?}"
    );
    assert!(
        gs.session.try_wait().expect("poll the pty child").is_none(),
        "Esc closes the dialog, never the REPL; relayed={}",
        sample(&gs.relayed)
    );
    let code = gs.quit();
    assert_eq!(
        code,
        0,
        "the session must quit cleanly from the restored prompt; relayed={}",
        sample(&gs.relayed)
    );
}

// ---------------------------------------------------------------------------
// (5) The dialog owns the keyboard
// ---------------------------------------------------------------------------

/// While the dialog is open the keyboard gate at `rust/tty.rs:10978-10982`
/// routes every non-tick event to `apply_global_search`, so a character typed
/// then edits the dialog's query and NOT the prompt's draft.
///
/// Both halves are asserted, because either alone is weaker than it looks: the
/// typed characters must show up as the dialog's own (no-match) query, and after
/// Esc the prompt's draft must be empty — then the very next characters typed at
/// the prompt must land there. A build that forwarded keystrokes to both, or one
/// that left the prompt consuming them and only *painted* a dialog, fails.
#[test]
fn the_dialog_owns_the_keyboard_so_typed_characters_never_reach_the_prompt() {
    let mut gs = Gs::start("keyboard");
    gs.wait_for_prompt();
    gs.write(OPEN_CHORD);
    gs.expect_screen(DIALOG_TITLE, "the dialog never opened");

    gs.write(DIALOG_TYPING.as_bytes());
    // The dialog's own reader took the characters: the list goes to the
    // no-result arm for a query nothing in the workspace contains.
    gs.expect_screen(NO_MATCHES, "the dialog's query never reached its search");
    let dialog_screen = gs.screen();
    assert!(
        !dialog_screen.contains(&format!("{PROMPT_LABEL} {DIALOG_TYPING}")),
        "the prompt must not have taken the keystrokes while the dialog was up; \
         screen={dialog_screen:?}"
    );
    assert!(
        !dialog_screen.contains(PROMPT_FOOTER),
        "the prompt must not be painted under the dialog; screen={dialog_screen:?}"
    );

    gs.write(b"\x1b");
    assert!(
        gs.pump_until_screen(Duration::from_secs(30), |screen| {
            screen.contains(PROMPT_FOOTER) && !screen.contains(DIALOG_TITLE)
        }),
        "Esc did not restore the prompt; screen={:?}; relayed={}",
        gs.screen(),
        sample(&gs.relayed)
    );
    let restored = gs.screen();
    assert!(
        !restored.contains(DIALOG_TYPING),
        "the characters typed while the dialog was up leaked into the restored prompt; \
         screen={restored:?}"
    );

    // The keyboard really is back: the same channel now reaches the draft.
    gs.write(PROMPT_TYPING.as_bytes());
    gs.expect_screen(
        &format!("{PROMPT_LABEL} {PROMPT_TYPING}"),
        "the prompt could not be typed into after the dialog closed",
    );
    gs.kill();
}
