//! `claudex context` renders the legacy per-category panel from the newest
//! persisted session, and keeps the no-session error.
//!
//! The fixture deliberately configures no provider credential: the panel then
//! exercises `api_count: None`, legacy's both-paths-null behaviour, so the run
//! performs no network I/O.
use std::{fs, path::Path, process::Command};

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CLAUDEX_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .arg("context");
    command
}

fn initialize(root: &Path) {
    for name in ["config/data/sessions", "legacy", "home"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
}

#[test]
fn context_prints_the_panel_or_the_no_session_error() {
    let dir = tempfile::tempdir().unwrap();
    initialize(dir.path());

    let missing = cli(dir.path()).output().unwrap();
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("no Rust-native session found in this working directory"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );

    let cwd = dir.path().to_string_lossy().replace('\\', "/");
    let session = serde_json::json!({
        "version": 2,
        "id": "context-fixture",
        "created_at": 1,
        "updated_at": 2,
        "messages": [{"role": "user", "content": "hello"}],
        "metadata": {"cwd": cwd}
    });
    fs::write(
        dir.path().join("config/data/sessions/context-fixture.json"),
        session.to_string(),
    )
    .unwrap();

    let output = cli(dir.path()).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Rust context summary\nmessages: 1"),
        "{stdout}"
    );
    assert!(
        stdout.contains("## Context Usage\n\n**Model:** "),
        "{stdout}"
    );
    assert!(stdout.contains("**Tokens:** 0 / "), "{stdout}");
    // With no counter every category is 0, and legacy gates the whole table on
    // one visible row (`context-noninteractive.ts:151-158`).
    assert!(
        !stdout.contains("### Estimated usage by category"),
        "{stdout}"
    );
    assert!(!stdout.contains("| Messages |"), "{stdout}");
}
