//! Black-box coverage for the headless (`-p`) slash surface and stream-json
//! framing.
//!
//! Legacy's probe (2026-11-24, `tests/fast100_legacy_stall_probe.ts`, dead
//! `ANTHROPIC_BASE_URL`):
//!
//! * `-p /status --output-format stream-json --verbose` emits the
//!   `system/init` line whose `slash_commands` is exactly the 14 headless
//!   commands, then a single `result` line with `result: "Unknown skill:
//!   status"`, `is_error: false`, `subtype: "success"`, `num_turns: 1`, rc 0.
//! * `-p /status` (text) writes exactly `Unknown skill: status\n`, rc 0.
//! * `/context` writes a synthetic `assistant` line before the `result` line.
//! * `/cost` and `/heapdump` likewise carry their text in `result` and never
//!   leak a bare non-JSON line.
//!
//! These tests pin that framing so a local command can never regress into
//! plain-text stdout under `--output-format stream-json`.

use std::process::{Command, Output};

use serde_json::Value;

/// The exact headless surface legacy advertises in `system/init`
/// (`slash_commands`), captured from the probe.
const HEADLESS_SURFACE: [&str; 14] = [
    "update-config",
    "debug",
    "simplify",
    "batch",
    "compact",
    "context",
    "cost",
    "heapdump",
    "init",
    "pr-comments",
    "release-notes",
    "review",
    "security-review",
    "insights",
];

/// Result-envelope keys legacy emits for a local/unknown headless slash run.
/// Order is not asserted (JSON objects are unordered), presence is.
const RESULT_KEYS: [&str; 15] = [
    "type",
    "subtype",
    "is_error",
    "duration_ms",
    "duration_api_ms",
    "num_turns",
    "result",
    "stop_reason",
    "session_id",
    "total_cost_usd",
    "usage",
    "modelUsage",
    "permission_denials",
    "fast_mode_state",
    "uuid",
];

fn cli(dir: &std::path::Path, args: &[&str]) -> Output {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("TMP", dir.join("home"))
        .env("TEMP", dir.join("home"))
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

fn lines(output: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("non-JSON stdout line {line:?}: {error}"))
        })
        .collect()
}

fn init_line(lines: &[Value]) -> &Value {
    lines
        .iter()
        .find(|value| value["type"] == "system" && value["subtype"] == "init")
        .expect("system/init line")
}

fn result_line(lines: &[Value]) -> &Value {
    lines
        .iter()
        .find(|value| value["type"] == "result")
        .expect("result line")
}

#[test]
fn stream_json_unknown_status_is_a_result_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli(
        dir.path(),
        &[
            "-p",
            "/status",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
    );
    assert!(
        output.status.success(),
        "rc={:?} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let values = lines(&output);
    let result = result_line(&values);
    for key in RESULT_KEYS {
        assert!(
            result.get(key).is_some(),
            "result is missing {key}: {result}"
        );
    }
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "Unknown skill: status");
    assert_eq!(result["num_turns"], 1);
    assert_eq!(result["stop_reason"], Value::Null);
    assert!(result["permission_denials"].is_array());

    // Exactly one init and one result, and nothing else after the result.
    assert_eq!(
        values
            .iter()
            .filter(|value| value["type"] == "result")
            .count(),
        1
    );
    assert_eq!(values.last().unwrap()["type"], "result");
}

#[test]
fn init_advertises_exactly_the_legacy_headless_surface() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli(
        dir.path(),
        &[
            "-p",
            "/status",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
    );
    assert!(output.status.success());
    let values = lines(&output);
    let init = init_line(&values);
    let mut advertised: Vec<&str> = init["slash_commands"]
        .as_array()
        .expect("slash_commands array")
        .iter()
        .map(|value| value.as_str().expect("command name"))
        .collect();
    advertised.sort_unstable();
    let mut expected = HEADLESS_SURFACE.to_vec();
    expected.sort_unstable();
    assert_eq!(advertised, expected);
}

#[test]
fn every_command_outside_the_surface_is_unknown_skill() {
    for name in ["status", "help", "config", "doctor", "frobnicate"] {
        let dir = tempfile::tempdir().unwrap();
        let prompt = format!("/{name}");
        let output = cli(
            dir.path(),
            &["-p", &prompt, "--output-format", "stream-json", "--verbose"],
        );
        assert!(
            output.status.success(),
            "/{name} rc={:?} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let values = lines(&output);
        let result = result_line(&values);
        assert_eq!(result["is_error"], false, "/{name}: {result}");
        assert_eq!(result["result"], format!("Unknown skill: {name}"));
        assert_eq!(values.last().unwrap()["type"], "result");
    }
}

#[test]
fn bundled_skills_match_legacy_unauthenticated_frames() {
    for name in ["update-config", "debug", "simplify", "batch"] {
        let dir = tempfile::tempdir().unwrap();
        let prompt = format!("/{name}");
        let output = cli(
            dir.path(),
            &["-p", &prompt, "--output-format", "stream-json", "--verbose"],
        );
        assert_eq!(output.status.code(), Some(1), "/{name}: legacy rc is 1");
        assert!(
            output.stderr.is_empty(),
            "/{name} stderr={:?}",
            String::from_utf8_lossy(&output.stderr)
        );
        let values = lines(&output);
        let result = result_line(&values);
        assert_eq!(result["subtype"], "success");
        assert_eq!(result["is_error"], true);
        assert_eq!(result["result"], "Not logged in · Please run /login");
        assert_eq!(result["stop_reason"], "stop_sequence");
        assert_eq!(result["num_turns"], 1);
        assert_eq!(values.last().unwrap()["type"], "result");
        let assistant = values
            .iter()
            .find(|value| value["type"] == "assistant")
            .unwrap_or_else(|| panic!("/{name} must emit an assistant frame"));
        assert_eq!(assistant["message"]["model"], "<synthetic>");
        assert_eq!(
            assistant["message"]["content"][0]["text"],
            "Not logged in · Please run /login"
        );
    }
}

#[test]
fn text_mode_unknown_status_is_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["-p", "/status"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "Unknown skill: status\n"
    );
}

#[test]
fn text_mode_local_commands_keep_plain_text() {
    // Legacy text mode writes only the command's text (no JSON), and an empty
    // result is a bare newline (probed `/compact`, `/update-config`).
    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["-p", "/release-notes"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "See the full changelog at: https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md\n"
    );

    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["-p", "/context"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.starts_with("## Context Usage"), "stdout={text:?}");
    assert!(!text.contains("Rust context summary"), "stdout={text:?}");
}

#[test]
fn empty_compact_matches_legacy_frames() {
    // stream-json: assistant error sentence + empty result.
    let dir = tempfile::tempdir().unwrap();
    let output = cli(
        dir.path(),
        &[
            "-p",
            "/compact",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
    );
    assert!(output.status.success());
    let values = lines(&output);
    let result = result_line(&values);
    assert_eq!(result["result"], "");
    assert_eq!(result["is_error"], false);
    let assistant = values
        .iter()
        .find(|value| value["type"] == "assistant")
        .expect("assistant frame");
    assert_eq!(
        assistant["message"]["content"][0]["text"],
        "Error: No messages to compact"
    );

    // text: exactly one newline, rc 0.
    let dir = tempfile::tempdir().unwrap();
    let output = cli(dir.path(), &["-p", "/compact"]);
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "\n");
}

#[test]
fn context_emits_assistant_then_result() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli(
        dir.path(),
        &[
            "-p",
            "/context",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
    );
    assert!(
        output.status.success(),
        "rc={:?} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let values = lines(&output);
    let result = result_line(&values);
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(values.last().unwrap()["type"], "result");
    let assistant = values
        .iter()
        .position(|value| value["type"] == "assistant")
        .expect("assistant line before result");
    let result_at = values
        .iter()
        .position(|value| value["type"] == "result")
        .unwrap();
    assert!(assistant < result_at, "assistant must precede result");
    assert!(
        result["result"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "context result must carry markdown text: {result}"
    );
}

#[test]
fn cost_and_heapdump_and_release_notes_carry_text_in_result() {
    for (name, needle) in [
        ("cost", "cost"),
        ("heapdump", "heapsnapshot"),
        (
            "release-notes",
            "https://github.com/anthropics/claude-code/blob/main/changelog.md",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let prompt = format!("/{name}");
        let output = cli(
            dir.path(),
            &["-p", &prompt, "--output-format", "stream-json", "--verbose"],
        );
        assert!(
            output.status.success(),
            "/{name} rc={:?} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let values = lines(&output);
        let result = result_line(&values);
        assert_eq!(result["is_error"], false, "/{name}: {result}");
        let text = result["result"].as_str().unwrap_or_default();
        assert!(
            text.to_lowercase().contains(needle),
            "/{name} result={text:?}"
        );
        // No bare non-JSON line: every line parsed above.
    }
}
