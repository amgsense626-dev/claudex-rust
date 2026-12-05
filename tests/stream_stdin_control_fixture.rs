//! `-p --input-format stream-json` must answer control frames the way the
//! legacy for-await does (`src/cli/print.ts:2830-2960`): `interrupt`,
//! `end_session` and `initialize` each get a `control_response` on the wire,
//! not an "unsupported stream-json input type" failure.
//!
//! The provider sits on a dead loopback port: none of these tests send a
//! prompt, so no turn may start. A regression that turns a control frame into
//! a prompt therefore fails loudly (connection refused) instead of hanging.

use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn run(dir: &std::path::Path, stdin: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            "http://127.0.0.1:9",
            "--model",
            "fixture",
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // `end_session` lets the child exit before it drains the rest of the pipe;
    // a broken-pipe write is the expected race, not a test failure.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

fn lines(out: &std::process::Output) -> Vec<Value> {
    String::from_utf8(out.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn control_response<'a>(lines: &'a [Value], request_id: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| {
            line["type"] == "control_response" && line["response"]["request_id"] == request_id
        })
        .unwrap_or_else(|| panic!("no control_response for {request_id}: {lines:?}"))
}

#[test]
fn interrupt_control_request_gets_success_response() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(
        dir.path(),
        "{\"type\":\"control_request\",\"request_id\":\"r1\",\"request\":{\"subtype\":\"interrupt\"}}\n",
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = lines(&out);
    let response = control_response(&lines, "r1");
    assert_eq!(
        response,
        &json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": "r1"},
        }),
        "legacy answers interrupt with sendControlResponseSuccess(message)"
    );
    assert!(
        !lines.iter().any(|line| line["type"] == "result"),
        "a control frame must not start a turn: {lines:?}"
    );
}

#[test]
fn end_session_control_request_answers_then_ends_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(
        dir.path(),
        "{\"type\":\"control_request\",\"request_id\":\"r2\",\"request\":{\"subtype\":\"end_session\",\"reason\":\"done\"}}\n\
         {\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"after end\"}]}}\n",
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = lines(&out);
    let response = control_response(&lines, "r2");
    assert_eq!(response["response"]["subtype"], "success");
    assert!(
        !lines.iter().any(|line| line["type"] == "assistant"),
        "end_session must break before the following prompt runs: {lines:?}"
    );
}

#[test]
fn invalid_input_still_reports_error_envelope() {
    // `run_stream_input` parses the line before it classifies it; the control
    // branch must not swallow the existing invalid-input error path
    // (`tests/main_chain_fixture.rs::stream_input_keepalive_user_blocks_and_invalid_input`).
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), "{bad}\n");
    assert!(!out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["subtype"], "error_during_execution");
}

#[test]
fn initialize_control_request_gets_success_payload() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(
        dir.path(),
        "{\"type\":\"control_request\",\"request_id\":\"r3\",\"request\":{\"subtype\":\"initialize\"}}\n",
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = lines(&out);
    let response = control_response(&lines, "r3");
    assert_eq!(response["response"]["subtype"], "success");
    assert!(
        response["response"]["response"].is_object(),
        "legacy's handleInitializeRequest writes a body: {response:?}"
    );
}
