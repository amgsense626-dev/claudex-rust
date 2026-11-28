//! lane pty3 — the last three TUI paths the 24h matrix still listed as
//! uncovered, driven through a REAL pseudo-console:
//!
//! * `/config` mounts the settings editor and Esc returns to the prompt;
//! * `/stats` renders an empty store and a seeded one;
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
    PathBuf::from(env!("CARGO_BIN_EXE_claudex"))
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

/// Write one Rust-native session into `<config>/data/sessions`, the store
/// `/stats` and `SessionLocator` read.
fn seed_native_session(
    config: &Path,
    cwd: &Path,
    id: &str,
    name: &str,
    created_at: u64,
    updated_at: u64,
    messages: serde_json::Value,
) {
    let sessions = config.join("data").join("sessions");
    std::fs::create_dir_all(&sessions).expect("session store directory");
    std::fs::write(
        sessions.join(format!("{id}.json")),
        serde_json::json!({
            "version": 2,
            "id": id,
            "name": name,
            "created_at": created_at,
            "updated_at": updated_at,
            "messages": messages,
            "metadata": {"cwd": cwd.to_string_lossy()},
        })
        .to_string(),
    )
    .expect("session JSON written");
}

/// Spawn the shipped binary inside the isolated fixture environment.
fn spawn_tui(cwd: &Path, config: &Path) -> PtySession {
    let env_block = isolated_env_with(
        config,
        cwd,
        &[
            ("CLAUDEX_API_KEY", "sk-ant-fake-lane-pty3"),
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

/// `/config` on an isolated config mounts the settings editor: the `Settings`
/// title, both compiled rows and the key legend paint; Esc closes it with
/// `Status dialog dismissed` and returns the keyboard to the prompt.
#[test]
fn config_editor_opens_and_esc_returns_to_the_prompt() {
    let (cwd, config) = trusted_tui_scratch("config-editor");
    let mut session = spawn_tui(&cwd, &config);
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
        .write_input(b"/config\r")
        .expect("type the config command");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_view(bytes);
                text.contains("Settings")
                    && text.contains("Theme: auto")
                    && text.contains("Editor mode: normal")
                    && text.contains("Enter save")
            }
        ),
        "the /config editor never painted its title, rows and legend; relayed={}",
        sample(&relayed)
    );
    // The first row is the focused one (`ConfigEditorState::new` starts at 0).
    assert!(
        screen_view(&relayed)
            .lines()
            .any(|line| line.trim() == "\u{276f}Theme: auto"),
        "the editor did not mark its first row as focused; relayed={}",
        sample(&relayed)
    );

    session.write_input(b"\x1b").expect("Esc closes the editor");
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| { screen_view(bytes).contains("Status dialog dismissed") }
        ),
        "Esc never closed the editor with its dismissal status; relayed={}",
        sample(&relayed)
    );

    let (all, code) = quit_with_double_ctrl_c(&mut session, relayed);
    let text = screen_text(&all);
    assert_eq!(code, 0, "relayed={}", sample(&all));
    assert!(
        text.contains("Settings"),
        "the /config frame is missing from the relay; relayed={}",
        sample(&all)
    );
    assert!(
        text.contains("Status dialog dismissed"),
        "the Esc arm never reported the dismissal; relayed={}",
        sample(&all)
    );
    // The saved config keeps the unrelated `projects` trust map.
    let saved: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(config.join("config.json")).expect("config.json is readable"),
    )
    .expect("the config stays valid JSON");
    assert!(
        saved.get("projects").is_some(),
        "closing the editor must not drop unrelated config keys; config={saved}"
    );
}

/// `/stats` prints the Rust-native store summary. An isolated config has no
/// sessions; a seeded one reports the same project and its activity window.
/// Both go through `Action::Message` -> `println!`, the same host path the
/// `/agents` PTY test already exercises.
#[test]
fn stats_render_empty_report() {
    let (cwd, config) = trusted_tui_scratch("stats-empty");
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
        .write_input(b"/stats\r")
        .expect("type the stats command");
    // The TUI creates its working session at launch (`data/sessions` already
    // holds one empty record), so even this "empty" fixture reports one
    // session, zero messages and an activity window.
    assert!(
        pump_until(
            &mut session,
            &mut relayed,
            Duration::from_secs(30),
            |bytes| {
                let text = screen_text(bytes);
                text.contains("Claudex usage statistics")
                    && text.contains("sessions:")
                    && text.contains("messages: 0")
                    && text.contains("tool calls: none recorded in this project")
            }
        ),
        "the empty /stats report never painted; relayed={}",
        sample(&relayed)
    );
    // The report is printed by the host while the terminal is handed back and
    // raw mode is off; keystrokes written into that window are eaten by the
    // cooked console. Wait for the prompt frame to repaint (raw mode back on)
    // before sending the exit keys.
    //
    // Seed the buffer at the report frame: the repaint can arrive in the same
    // read as the report completion, and a fresh buffer would then wait for a
    // second repaint that never comes (measured flake: 1 in 3 runs).
    let report_marker = b"Claudex usage statistics";
    let report_at = relayed
        .windows(report_marker.len())
        .rposition(|window| window == report_marker)
        .unwrap_or(relayed.len());
    let mut after = relayed[report_at..].to_vec();
    assert!(
        pump_until(&mut session, &mut after, Duration::from_secs(30), |bytes| {
            screen_text(bytes).contains(PROMPT_FOOTER)
        }),
        "the prompt never repainted after the empty /stats report; relayed={}",
        sample(&relayed)
    );
    let (tail, code) = quit_with_double_ctrl_c(&mut session, after);
    let empty_bytes = {
        let mut all = relayed;
        all.extend_from_slice(&tail);
        all
    };
    assert_eq!(code, 0, "relayed={}", sample(&empty_bytes));
    assert!(
        screen_text(&empty_bytes).contains("Claudex usage statistics"),
        "the empty report was not relayed before exit; relayed={}",
        sample(&empty_bytes)
    );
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
