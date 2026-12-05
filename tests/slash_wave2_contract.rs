//! Black-box coverage for the slash-2 wave browser commands, driven against
//! the real `codeness` binary.
//!
//! `/feedback`, `/brief` and `/desktop` either draw a dialog or hand control to
//! a browser/desktop window in an interactive session. Every assertion here
//! inspects process output only; the runs are pinned to a piped (`-p`) session
//! so the commands refuse before any window logic is reached, and nothing in
//! this file can observe a launched application.
//!
//! Environment: every run gets a tempdir home — `CODENESS_CONFIG_DIR` pins the
//! `~/.codeness` chain and `CLAUDE_CONFIG_DIR` pins the legacy `~/.doge` chain,
//! so no real user settings leak in.

use std::process::{Command, Output};

/// Run the real binary against a hermetic tempdir with just enough provider
/// flags for startup to complete. The base URL deliberately has no listener:
/// these commands must exit before any request.
fn cli(dir: &std::path::Path, args: &[&str]) -> Output {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("CODENESS_API_KEY", "fixture-key")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            "http://127.0.0.1:1",
            "--model",
            "fixture",
        ])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn feedback_open_is_description_text_and_only_drafts_a_url() {
    // Legacy `/feedback` parses no options (`feedback.tsx:21-23`): the whole
    // argument is the description, so the drafted issue title is `--open` and
    // never a browser flag. The assertion is output-only — the run must print
    // the legacy draft URL, not open anything.
    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["-p", "/feedback --open"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("title=--open"), "stdout={stdout:?}");
    assert!(
        stdout.contains("https://github.com/anthropics/claude-code/issues/new?title=--open"),
        "stdout={stdout:?}"
    );
}

#[test]
fn brief_and_desktop_refuse_non_interactive_runs_without_a_deep_link() {
    // `/brief` and `/desktop` are local-jsx commands, so a piped run refuses
    // before any dialog or handoff exists. `/desktop` must refuse *before* the
    // `claude://resume?session=...` deep link (`desktopDeepLink.ts:35-41`) is
    // ever rendered.
    let dir = tempfile::tempdir().unwrap();
    for command in ["/brief", "/desktop"] {
        let output = cli(dir.path(), &["-p", command]);
        assert!(
            !output.status.success(),
            "{command} must refuse a non-interactive run; stdout={:?}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("non-interactive session"),
            "{command}: stderr={stderr:?}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            !stdout.contains("claude://resume"),
            "{command}: stdout={stdout:?}"
        );
        assert!(
            !stderr.contains("claude://resume"),
            "{command}: stderr={stderr:?}"
        );
    }
}
