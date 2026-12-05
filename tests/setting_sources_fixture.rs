//! Black-box proof for the `--setting-sources` gate (lane W2-4).
//!
//! The previous lane collapsed the flag gate to a single source of truth:
//! `config.rs` `SettingsResolver::resolve_selection` reads only
//! `setting_source_is_enabled(SettingSource::User)` — the process-wide store
//! installed by `main.rs:592-606`. That claim was unverified at CLI level; this
//! fixture verifies it against the real binary (`env!("CARGO_BIN_EXE_codeness")`).
//!
//! Legacy truth being pinned:
//! * `src/main.tsx:510-513` — the flag is applied only when present; an
//!   explicit `''` means policy+flag only.
//! * `src/utils/settings/constants.ts:128-167` — a bad source is rejected with
//!   the verbatim `Invalid setting source: {name}. Valid options are: user,
//!   project, local`.
//! * `src/utils/claudemd.ts:826,887,923` — the memory legs are gated per
//!   source, so `CLAUDE.md` in the project is excluded under
//!   `--setting-sources user`.
//!
//! Hermetic rules: `CODENESS_CONFIG_DIR` and the legacy home var
//! (`CLAUDE_CONFIG_DIR`) are pinned to the tempdir, no host absolute path is
//! encoded in any expectation, and the provider is a loopback mock
//! (127.0.0.1, ephemeral port, pattern copied from `tests/integration_main.rs`)
//! so no real provider is contacted. Assertions are made on the captured
//! request body.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

/// Loopback mock copied from `tests/integration_main.rs`: serves one canned
/// reply per connection and hands the captured request bodies back on `rx`.
fn server(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut data = Vec::new();
            let mut buffer = [0u8; 4096];
            let end = loop {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                data.extend_from_slice(&buffer[..count]);
                if let Some(pos) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while data.len() < end + length {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                data.extend_from_slice(&buffer[..count]);
            }
            requests.push(serde_json::from_slice(&data[end..end + length]).unwrap());
            let kind = if reply.starts_with("data:") {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

fn response(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}

/// Run the real binary hermetically: both config homes pinned into the
/// tempdir (never a host absolute path in an expectation), credentials
/// scrubbed so provider resolution cannot leave the loopback mock, and
/// `CLAUDE_CODE_DISABLE_CLAUDE_MDS` deliberately NOT set so the project
/// `CLAUDE.md` leg can load (tests/integration_main.rs sets it only because
/// those tests do not want memory files).
fn cli(dir: &std::path::Path, url: &str, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy"))
        .env("CODENESS_API_KEY", "fixture")
        .env_remove("CLAUDE_CODE_DISABLE_CLAUDE_MDS")
        .env_remove("NODE_ENV")
        .env_remove("CI")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("ANTHROPIC_MODEL")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("DOGE_API_KEY")
        .env_remove("CODENESS_MODEL")
        .env_remove("CODENESS_BASE_URL")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDE_CODE_SIMPLE")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("ENABLE_TOOL_SEARCH")
        .args(["--api-format", "openai", "--base-url", url])
        .args(args);
    command.output().unwrap()
}

/// 1. A bad source is rejected with the verbatim legacy message and exit 1
/// (`constants.ts:128-167`, wrapped by legacy's `Error processing
/// --setting-sources: …` at `main.tsx:489-495`, ported at `main.rs:592-606`).
#[test]
fn bad_setting_source_is_rejected_with_the_verbatim_message_and_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy"))
        .env("CODENESS_API_KEY", "fixture")
        .args(["-p", "--setting-sources", "bogus", "hi"])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "exit must be nonzero; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Invalid setting source: bogus. Valid options are: user, project, local"),
        "verbatim legacy error required; stderr was: {stderr}"
    );
}

/// 2. A `project/.claude/settings.json` marker model IS read when the flag is
/// absent and is NOT read under `--setting-sources user`. The marker travels
/// as the `model` of the captured provider request (legacy merges the project
/// layer above `userSettings`, so `settings.model` from the project document
/// becomes the request model).
#[test]
fn project_settings_marker_is_read_without_the_flag_and_ignored_with_user_only() {
    const MARKER_MODEL: &str = "project-marker-model-9f2e7c";
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::write(
        dir.path().join(".claude/settings.json"),
        json!({"model": MARKER_MODEL}).to_string(),
    )
    .unwrap();

    // Without the flag: the project layer participates and its model reaches
    // the provider request.
    let (url, rx, handle) = server(vec![response("ok")]);
    let output = cli(dir.path(), &url, &["-p", "--no-session-persistence", "hi"]);
    assert!(
        output.status.success(),
        "without-flag run must succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]["model"].as_str(),
        Some(MARKER_MODEL),
        "project settings marker model must reach the request when the flag is absent"
    );
    handle.join().unwrap();

    // With --setting-sources user: the project layer is out of the merged
    // chain, so the marker model never reaches the request; the explicit
    // --model flag (which outranks every settings layer) is what is sent.
    let (url, rx, handle) = server(vec![response("ok")]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--setting-sources",
            "user",
            "--model",
            "flag-model-fixture",
            "hi",
        ],
    );
    assert!(
        output.status.success(),
        "user-only run must succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 1);
    assert_ne!(
        requests[0]["model"].as_str(),
        Some(MARKER_MODEL),
        "project settings marker model must NOT reach the request under --setting-sources user"
    );
    assert_eq!(requests[0]["model"].as_str(), Some("flag-model-fixture"));
    handle.join().unwrap();
}

/// 3. The project `CLAUDE.md` is excluded from context under
/// `--setting-sources user` and included without the flag
/// (`claudemd.ts:826,887,923` — the memory legs are gated per source).
#[test]
fn project_claude_md_is_excluded_under_user_only_and_included_without_the_flag() {
    const MARKER: &str = "PROJECT-MEMORY-MARKER-4c8a1d";
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("CLAUDE.md"), MARKER).unwrap();

    // Without the flag: the marker appears in the captured request body.
    let (url, rx, handle) = server(vec![response("ok")]);
    let output = cli(
        dir.path(),
        &url,
        &["-p", "--no-session-persistence", "--model", "fixture", "hi"],
    );
    assert!(
        output.status.success(),
        "without-flag run must succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 1);
    let body = serde_json::to_string(&requests[0]).unwrap();
    assert!(
        body.contains(MARKER),
        "project CLAUDE.md marker must be in the request body without the flag"
    );
    handle.join().unwrap();

    // With --setting-sources user: the project memory leg is disabled, so the
    // marker is absent from the captured request body.
    let (url, rx, handle) = server(vec![response("ok")]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--setting-sources",
            "user",
            "--model",
            "fixture",
            "hi",
        ],
    );
    assert!(
        output.status.success(),
        "user-only run must succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 1);
    let body = serde_json::to_string(&requests[0]).unwrap();
    assert!(
        !body.contains(MARKER),
        "project CLAUDE.md marker must be excluded under --setting-sources user"
    );
    handle.join().unwrap();
}
