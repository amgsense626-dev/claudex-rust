//! lane pty3 — the last three TUI paths the 24h matrix still listed as
//! uncovered, driven through a REAL pseudo-console:
//!
//! * `/config` mounts the settings editor and Esc returns to the prompt;
//! * `/stats` reports the current session in a fresh store and Esc restores the prompt;
//! * Ctrl+O toggles the transcript screen and back.
//!
//! The driver is deliberately a trimmed copy of `tests/tui_pty_acceptance.rs`
//! (`trusted_tui_scratch` + `spawn_tui` + `pump_until` + `screen_view`): the
//! helpers there are private to that test target, and importing the file as a
//! module would also register its tests in this binary.
//!
//! Scratch lives under the crate's `target/`, never `%TEMP%` (this host
//! denies `tempfile::tempdir()` there — see `tests/cli_lane_r80.rs`).

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/pty_lifecycle.rs"]
mod lifecycle;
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

/// Reconstruct the visible text from a PTY byte stream.
///
/// Ink emits unstyled spaces as cursor-forward moves (`ESC [ n C`) instead of
/// space bytes, so a raw `contains("two words")` misses every gap. This
/// replays the movement sequences well enough for content assertions: forward
/// moves become spaces, other CSI/OSC sequences are dropped, and CR/LF
/// survive.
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
/// they wait for is newly painted. The toggle assertions need the *current*
/// screen: Ink's diff leaves unchanged rows out of later frames, so a stream
/// fragment after a keystroke no longer describes the whole frame.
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
    PathBuf::from(env!("CARGO_BIN_EXE_codeness"))
}

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-pty3-misc")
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

/// [`isolated_env`] plus explicit overrides, applied AFTER the credential
/// removals so a fixture can supply its own fake key and loopback endpoint.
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

/// Spawn the shipped binary inside the isolated fixture environment.
fn spawn_tui(cwd: &Path, config: &Path) -> PtySession {
    let env_block = isolated_env_with(
        config,
        cwd,
        &[
            ("CODENESS_API_KEY", "sk-ant-fake-lane-pty3"),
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
    ]);
    PtySession::spawn_with_env(
        &command,
        cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block.as_deref(),
    )
    .expect("a pseudo-console child must spawn")
}

/// [`pump_until`] drains the console until `matches` sees the stream, or
/// `timeout` elapses.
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

const PROMPT_FOOTER: &str = "? for shortcuts";

/// Ctrl-C twice is the TUI's own graceful exit: the first press arms the hint,
/// the second inside the double-press window quits with code 0. If an overlay
/// still owned the keyboard, the first press would merely cancel *it* and the
/// child would never exit inside the timeout — so this doubles as the proof
/// that the prompt has the keyboard back.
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

fn wait_for_screen(
    session: &mut PtySession,
    bytes: &mut Vec<u8>,
    phase: &str,
    ready: impl Fn(&str) -> bool,
) -> String {
    assert!(
        pump_until(session, bytes, Duration::from_secs(30), |b| ready(
            &screen_view(b)
        )),
        "{phase}; current screen:\n{}",
        screen_view(&*bytes)
    );
    screen_view(&*bytes)
}

fn row_is(view: &str, expected: &str) -> bool {
    view.lines()
        .any(|row| row.split_whitespace().eq(expected.split_whitespace()))
}

fn cancel_to_prompt(session: &mut PtySession, bytes: &mut Vec<u8>, status: &str) {
    session.write_input(b"\x1b").expect("dismiss the dialog");
    wait_for_screen(session, bytes, "Esc must restore the composer", |view| {
        row_is(view, "❯") && view.lines().any(|row| row.trim_start().starts_with(status))
    });
    session.write_input(b"draft-probe").unwrap();
    wait_for_screen(
        session,
        bytes,
        "restored composer must accept input",
        |view| row_is(view, "❯ draft-probe"),
    );
    session.write_input(b"\x15").unwrap();
    wait_for_screen(session, bytes, "Ctrl+U clears the draft", |view| {
        row_is(view, "❯") && !view.contains("draft-probe")
    });
}

#[test]
fn config_editor_opens_and_esc_returns_to_the_prompt() {
    let (cwd, config) = trusted_tui_scratch("config-editor");
    let mut session = spawn_tui(&cwd, &config);
    let mut relayed = Vec::new();
    wait_for_screen(&mut session, &mut relayed, "initial prompt", |view| {
        row_is(view, "❯") && view.contains(PROMPT_FOOTER)
    });
    let snapshot = || {
        [
            config.join("config.json"),
            config.join("settings.json"),
            config.join("legacy/settings.json"),
        ]
        .map(|path| match std::fs::read(&path) {
            Ok(bytes) => {
                let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if path == config.join("config.json") {
                    // The first command also records startup/tip usage, not user settings.
                    let object = value.as_object_mut().unwrap();
                    object.remove("numStartups");
                    object.remove("tipsHistory");
                }
                Some(value)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => panic!("{}: {e}", path.display()),
        })
    };
    let before = snapshot();
    assert!(before[0].is_some());
    session.write_input(b"/config\r").unwrap();
    wait_for_screen(
        &mut session,
        &mut relayed,
        "readable Config tab and settings",
        |view| {
            row_is(view, "Status Config Usage")
                && view.contains("Search settings…")
                && row_is(view, "Auto-compact true")
                && row_is(view, "Reduce motion false")
                && view.contains("Enter/↓ to select")
        },
    );
    session.write_input(b"\x1b[B").unwrap();
    wait_for_screen(
        &mut session,
        &mut relayed,
        "focus a setting without changing it",
        |view| {
            row_is(view, "❯ Current provider: Not set Not set") && view.contains("Esc to cancel")
        },
    );
    cancel_to_prompt(&mut session, &mut relayed, "Status dialog dismissed");
    assert_eq!(
        snapshot(),
        before,
        "browsing and cancelling must not save settings"
    );
    let (all, code) = quit_with_double_ctrl_c(&mut session, relayed);
    assert_eq!(code, 0, "relayed={}", sample(&all));
}

#[test]
fn stats_render_empty_report() {
    let (cwd, config) = trusted_tui_scratch("stats-empty");
    let mut session = spawn_tui(&cwd, &config);
    let mut relayed = Vec::new();
    wait_for_screen(&mut session, &mut relayed, "initial prompt", |view| {
        row_is(view, "❯") && view.contains(PROMPT_FOOTER)
    });
    session.write_input(b"/stats\r").unwrap();
    let metric = |view: &str, field: &str, value: &str| {
        view.lines().any(|row| {
            row.split_once(field)
                .is_some_and(|(_, rest)| rest.split_whitespace().next() == Some(value))
        })
    };
    let report = wait_for_screen(&mut session, &mut relayed, "stats overview", |view| {
        row_is(view, "No stats available yet. Start using Claude Code!")
            || (view.contains("Sessions:")
                && view.contains("Total tokens:")
                && view.contains("Esc to cancel"))
    });
    cancel_to_prompt(&mut session, &mut relayed, "Stats dialog dismissed");
    let (all, code) = quit_with_double_ctrl_c(&mut session, relayed);
    assert_eq!(code, 0, "relayed={}", sample(&all));
    assert!(
        metric(&report, "Sessions:", "1") && metric(&report, "Total tokens:", "0"),
        "fresh project has one current session with no model usage; /stats must display both values:\n{report}"
    );
}

#[test]
fn stats_source_and_date_switches_keep_native_totals_separate_from_legacy() {
    use std::fs;

    let (cwd, config) = trusted_tui_scratch("stats-sources");
    let sessions = config.join("data/sessions");
    let logs = config.join("legacy/projects/example");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&logs).unwrap();
    let now = chrono::Utc::now();
    let then = (now - chrono::Duration::days(14)).timestamp_millis();
    let id = "e1234567-0000-4000-8000-000000000095";
    let session = serde_json::json!({
        "version": 2, "id": id, "created_at": then, "updated_at": then,
        "messages": [{"role":"user", "content":"some earlier work"}, {"role":"assistant", "content":"done"}],
        "metadata": {"cwd": cwd, "last_usage": {"output_tokens": 999}, "cost_state": {
            "total_cost_usd":0.0, "total_api_duration_ms":0, "total_api_duration_without_retries_ms":0,
            "model_usage": {"native-fixture": {"input_tokens":11, "output_tokens":6,
                "cache_read_input_tokens":0, "cache_creation_input_tokens":0, "web_search_requests":0, "cost_usd":0.0}}
        }}
    });
    fs::write(sessions.join(format!("{id}.json")), session.to_string()).unwrap();
    for (filename, model, tokens) in [
        (id, "mirror-fixture", 777),
        ("legacy-only", "old-fixture", 32),
    ] {
        let row = serde_json::json!({"type":"assistant", "timestamp":now.to_rfc3339(),
            "message":{"role":"assistant", "model":model, "content":[], "usage":{"output_tokens":tokens}}});
        fs::write(logs.join(format!("{filename}.jsonl")), row.to_string()).unwrap();
    }

    let mut session = spawn_tui(&cwd, &config);
    let mut bytes = Vec::new();
    wait_for_screen(&mut session, &mut bytes, "initial prompt", |view| {
        view.contains(PROMPT_FOOTER)
    });
    session.write_input(b"/stats\r").unwrap();
    wait_for_screen(&mut session, &mut bytes, "all Rust sessions", |view| {
        view.contains("Rust sessions · All time")
            && row_is(view, "Sessions: 2")
            && row_is(view, "Messages: 2")
            && row_is(view, "Total tokens: 17 (input + output)")
    });
    session.write_input(b"r").unwrap();
    wait_for_screen(&mut session, &mut bytes, "recent Rust sessions", |view| {
        view.contains("Rust sessions · Last 7 days")
            && row_is(view, "Sessions: 1")
            && row_is(view, "Total tokens: 0 (input + output)")
    });
    session.write_input(b"s\t").unwrap();
    wait_for_screen(
        &mut session,
        &mut bytes,
        "legacy models without native mirrors",
        |view| {
            view.contains("Legacy logs · Last 7 days")
                && view.contains("old-fixture")
                && view.contains("In: 0 · Out: 32")
                && !view.contains("mirror-fixture")
                && !view.contains("native-fixture")
        },
    );
    session.write_input(b"sr").unwrap();
    wait_for_screen(
        &mut session,
        &mut bytes,
        "metered native model in 30-day range",
        |view| {
            view.contains("Rust sessions · Last 30 days")
                && row_is(view, "native-fixture: In: 11 · Out: 6")
                && !view.contains("old-fixture")
        },
    );
    cancel_to_prompt(&mut session, &mut bytes, "Stats dialog dismissed");
    let (all, code) = quit_with_double_ctrl_c(&mut session, bytes);
    assert_eq!(code, 0, "{}", sample(&all));
}

/// Ctrl+O swaps the prompt for the transcript screen and back. The isolated
/// session has no conversation, so the transcript's header names the empty
/// count and its footer names both toggles; the second Ctrl+O repaints the
/// prompt frame, and the double Ctrl-C exit proves that frame owns the
/// keyboard again.
#[test]
fn ctrl_o_toggles_the_transcript_screen_and_back() {
    let (cwd, config) = trusted_tui_scratch("ctrl-o-transcript");
    let mut session = spawn_tui(&cwd, &config);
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
        .write_input(b"\x0f")
        .expect("Ctrl+O opens the transcript");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("Showing detailed transcript")
                    && text.contains("to toggle")
                    && text.contains("to show all")
                    && text.contains("0 message(s) shown")
            }
        ),
        "Ctrl+O never painted the transcript screen; relayed={}",
        sample(&relayed)
    );

    session
        .write_input(b"\x0f")
        .expect("Ctrl+O returns to the prompt");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains(PROMPT_FOOTER) && !text.contains("Showing detailed transcript")
            }
        ),
        "the second Ctrl+O did not repaint the prompt frame; relayed={}",
        sample(&relayed)
    );

    let (bytes, code) = quit_with_double_ctrl_c(&mut session, relayed);
    let text = screen_text(&bytes);
    assert_eq!(code, 0, "relayed={}", sample(&bytes));
    assert!(
        text.contains("Showing detailed transcript"),
        "the transcript frame never reached the console; relayed={}",
        sample(&bytes)
    );
}
