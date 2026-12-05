//! Test the persisted theme through the real TUI. For branches not reached by
//! the picker scenario, check the production painter, not the legacy color table.

use std::path::Path;

#[cfg(windows)]
#[allow(dead_code)]
#[path = "support/pty_lifecycle.rs"]
mod lifecycle;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../rust/pty.rs"]
mod pty;

const TTY: &str = include_str!("../rust/tty.rs");
const UI: &str = include_str!("../rust/tty/ui.rs");

fn code(source: &str) -> String {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(|line| line.chars().filter(|ch| !ch.is_whitespace()))
        .collect()
}

// Stop at the closing brace at the declaration's indent. Unlike counting all
// braces in the source this ignores brace characters in format strings.
fn painter(source: &str, declaration: &str) -> String {
    let mut matches = source.match_indices(declaration).filter(|(offset, _)| {
        let line = source[..*offset].rsplit('\n').next().unwrap();
        matches!(line.trim(), "" | "pub" | "pub(super)" | "pub(crate)")
    });
    let (start, _) = matches
        .next()
        .unwrap_or_else(|| panic!("missing {declaration}"));
    assert!(matches.next().is_none(), "ambiguous {declaration}");
    let prefix = source[..start].rsplit('\n').next().unwrap();
    let indent = &prefix[..prefix.len() - prefix.trim_start().len()];
    let close = format!("{indent}}}");
    let mut body = String::new();
    for line in source[start..].lines() {
        if line == close {
            return code(&body);
        }
        body.push_str(line);
        body.push('\n');
    }
    panic!("unterminated {declaration}")
}

fn requires(source: &str, declaration: &str, fragments: &[&str]) {
    let body = painter(source, declaration);
    for fragment in fragments {
        assert!(
            body.contains(&code(fragment)),
            "{declaration} lost {fragment}"
        );
    }
}

#[test]
fn transcript_roles_reach_the_rows_that_draw_them() {
    requires(
        TTY,
        "fn style(self, theme:",
        &[
            "Self::User => theme.style(\"suggestion\")",
            "theme.style(\"inactive\")",
        ],
    );
    for method in ["fn marker_style(", "fn body_style("] {
        requires(
            TTY,
            method,
            &["return theme.style(\"error\")", "self.kind.style(theme)"],
        );
    }
    requires(
        UI,
        "fn transcript_rows_tagged(",
        &[
            "entry.marker_style(&state.theme)",
            "entry.body_style(&state.theme)",
        ],
    );
}

#[test]
fn prompt_footer_and_shortcuts_resolve_their_own_roles() {
    requires(UI, "fn dim_style(", &["state.theme.style(\"inactive\")"]);
    requires(
        UI,
        "fn prompt_layout(",
        &[
            ".style(\"bashBorder\")",
            "dim_style(state).add_modifier(Modifier::ITALIC)",
        ],
    );
    requires(
        UI,
        "fn status_line(",
        &[
            "state.theme.style(\"text\")",
            "state.theme.style(\"suggestion\")",
            "permission_mode_segment(state)",
        ],
    );
    requires(
        UI,
        "fn permission_mode_segment(",
        &[
            "Mode::Plan => \"planMode\"",
            "Mode::AcceptEdits => \"autoAccept\"",
            "state.theme.style(token)",
        ],
    );
    requires(
        UI,
        "fn shortcut_menu_lines(",
        &["dim_style(state)", "Span::styled"],
    );
    requires(
        UI,
        "fn render_transcript(",
        &["transcript_header(", "dim_style(state)"],
    );
}

#[test]
fn approval_uses_the_committed_theme_for_heading_and_options() {
    requires(
        TTY,
        "fn layout(&self, width: u16, bindings:",
        &[
            "crate::tty::theme::current()",
            "Self::headline_style(&theme)",
            "Self::choice_style(&theme, focused)",
        ],
    );
    requires(TTY, "fn headline_style(", &["theme.style(\"permission\")"]);
    requires(
        TTY,
        "fn choice_style(",
        &["theme.style(\"suggestion\")", "theme.style(\"inactive\")"],
    );
    requires(
        TTY,
        "fn apply_settings_dialog(",
        &["self.apply_dialog_outcome(outcome)"],
    );
    for handler in ["fn apply_editor_outcome(", "fn apply_dialog_outcome("] {
        requires(
            TTY,
            handler,
            &[
                "set_config_editor_value(key, &value)",
                "self.theme.with_setting(&value)",
                "theme::set_current(&self.theme)",
            ],
        );
    }
}

#[test]
fn renderers_encode_resolved_cell_styles_at_the_requested_depth() {
    requires(UI, "fn lines_at(", &["ansi_at(level, cell.style())"]);
    requires(UI, "fn ansi_at(", &["colour::encode(level, style)"]);
    requires(
        TTY,
        "fn frame_from(",
        &["cell.style()", "ink::style_codes(level, style)"],
    );
    let ink = include_str!("../rust/tty/ink.rs");
    requires(
        ink,
        "fn style_codes(",
        &[
            "colour_code(level, style.fg, false)",
            "colour_code(level, style.bg, true)",
        ],
    );
    let encoder = code(
        include_str!("../rust/tty/colour.rs")
            .split("#[cfg(test)]\nmod tests")
            .next()
            .unwrap(),
    );
    for forbidden in ["theme::", "tty::theme", "theme_corpus"] {
        assert!(
            !encoder.contains(forbidden),
            "color-depth encoder now consults {forbidden}"
        );
    }
}

#[test]
fn in_memory_states_do_not_read_the_operators_theme() {
    let body = painter(TTY, "fn with_history(");
    assert!(body.contains("Theme::from_name(crate::tty::theme::DEFAULT_THEME)"));
    assert!(!body.contains("theme::current()") && !body.contains("Theme::from_settings()"));
}

#[cfg(windows)]
fn start_tui(home: &Path) -> pty::PtySession {
    let mut vars: Vec<_> = ["SystemRoot", "WINDIR", "PATH", "COMSPEC", "TEMP", "TMP"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect();
    vars.extend(
        [
            ("HOME", home.to_path_buf()),
            ("USERPROFILE", home.to_path_buf()),
            ("CODENESS_CONFIG_DIR", home.to_path_buf()),
            ("CLAUDE_CONFIG_DIR", home.join("legacy")),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_string_lossy().into_owned())),
    );
    vars.extend(
        [
            ("CODENESS_API_KEY", "fake-theme-fixture"),
            ("CODENESS_MAX_RETRIES", "0"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("FORCE_COLOR", "3"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned())),
    );
    let block = pty::build_env_block(&vars).expect("isolated environment");
    let command = format!(
        "\"{}\" --model claude-opus-5 --api-format anthropic --base-url http://127.0.0.1:1",
        env!("CARGO_BIN_EXE_codeness")
    );
    pty::PtySession::spawn_with_env(
        &command,
        home,
        pty::PtySize::new(120, 35).unwrap(),
        Some(&block),
    )
    .unwrap()
}

#[cfg(windows)]
fn wait_for(session: &mut pty::PtySession, expected: &str) {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut output = Vec::new();
    let mut chunk = [0; 8192];
    while Instant::now() < deadline {
        match session.output_available() {
            Some(0) => std::thread::sleep(Duration::from_millis(20)),
            None => break,
            Some(_) => {
                let n = session.read_output(&mut chunk).unwrap();
                output.extend_from_slice(&chunk[..n]);
                if output
                    .windows(expected.len())
                    .any(|bytes| bytes == expected.as_bytes())
                {
                    return;
                }
            }
        }
    }
    panic!(
        "theme TUI never emitted {expected:?}: {:?}",
        String::from_utf8_lossy(&output)
    );
}

#[cfg(windows)]
#[test]
fn persisted_theme_paints_the_prompt_and_picker_commits_live() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let path = home.join("config.json");
    // Accept trust only for this empty workspace in the child console.
    let overrides = serde_json::json!({
        "dark": {"inactive": "#9371C5"},
        "light": {"promptBorder": "#375B73", "syntaxKeyword": "#652D81"}
    });
    std::fs::write(
        &path,
        serde_json::json!({"theme":"dark", "themeOverrides": overrides}).to_string(),
    )
    .unwrap();
    let mut session = start_tui(home);
    wait_for(&mut session, "Enter to confirm");
    session.write_input(b"\r").unwrap();
    wait_for(&mut session, "38;2;147;113;197");
    let config =
        || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
    let committed = config()["theme"].clone();
    session.write_input(b"/theme\r").unwrap();
    wait_for(&mut session, "Dark mode");
    session.write_input(b"j").unwrap();
    wait_for(&mut session, "38;2;101;45;129");
    assert_eq!(config()["theme"], committed, "focus must only preview");
    session.write_input(b"\r").unwrap();
    wait_for(&mut session, "38;2;55;91;115");
    assert_eq!(config()["theme"], "light");
    assert_eq!(config()["themeOverrides"], overrides);
    drop(session);
    wait_for(&mut start_tui(home), "38;2;55;91;115");
}
