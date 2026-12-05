//! Environmental hardening for the `--task-budget` wire (`output_config.task_budget`
//! plus the `task-budgets-2026-03-13` beta header, `rust/api.rs:3315-3326`).
//!
//! The unit tests in `rust/api.rs` (`anthropic_wire_carries_task_budget_body_and_beta_header`,
//! `anthropic_wire_contains_context_management_strategy_when_beta_is_enabled`,
//! `aux_disabled_thinking_also_drops_the_context_management_strategy`) and
//! `rust/providers.rs` (`task_budget_reaches_only_the_anthropic_serialized_body`) read
//! `BetaGates::from_env()` at request time, so an inherited
//! `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1` strips both the body key and the header
//! and those tests fail for an unrelated reason — the same hazard the
//! `aux_disabled_thinking_also_drops_the_context_management_strategy` panic message
//! names explicitly.
//!
//! This fixture pins the contract at the process boundary instead: it spawns the real
//! binary against a loopback Anthropic provider with `--task-budget` and asserts the
//! serialized body and beta header. Both legs scrub the disable var (matching the
//! discipline of `tests/api_key_helper_fixture.rs:314` / `tests/tool_search_fixture.rs:904`),
//! so the suite passes whether or not the developer's shell exported it — the unit
//! tests that only read through `BetaGates::from_env()` cannot.
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn read_request(socket: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    let header_end = loop {
        let n = socket.read(&mut buf).unwrap();
        assert!(n > 0, "connection closed before headers");
        data.extend_from_slice(&buf[..n]);
        if let Some(pos) = data.windows(4).position(|p| p == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
    let length: usize = headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    while data.len() < header_end + length {
        let n = socket.read(&mut buf).unwrap();
        assert!(n > 0, "connection closed before body");
        data.extend_from_slice(&buf[..n]);
    }
    String::from_utf8_lossy(&data).to_string()
}

/// Loopback provider capturing (raw_request, body) pairs; serves one Anthropic
/// text reply per connection so the single `-p` turn completes.
fn provider() -> (
    String,
    mpsc::Receiver<Vec<(String, Value)>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let mut captured = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(25);
        loop {
            let accepted = loop {
                match listener.accept() {
                    Ok(pair) => break Some(pair),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            break None;
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("provider accept: {e}"),
                }
            };
            let Some((mut socket, _)) = accepted else {
                break;
            };
            socket.set_nonblocking(false).unwrap();
            let raw = read_request(&mut socket);
            let body: Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap_or("{}"))
                .unwrap_or(json!({}));
            captured.push((raw, body));
            let reply = json!({"content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{}});
            let wire = reply.to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{wire}",
                wire.len()
            )
            .unwrap();
            // One request is the whole script; the deadline then collects it.
            if captured.len() == 1 {
                break;
            }
        }
        tx.send(captured).unwrap();
    });
    (url, rx, handle)
}

fn run(dir: &std::path::Path, url: &str, extra: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeness"));
    cmd.current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        // The hardening: the inherited developer shell exports
        // CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1 (as do several CI/agent
        // harnesses), which would strip the budget key and beta header even
        // though --task-budget was given. Scrub it like the other fixtures.
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .env_remove("CI")
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            "claude-sonnet-4-6",
            "--task-budget",
            "200000",
            "-p",
            "hi",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.spawn().unwrap().wait_with_output().unwrap()
}

#[test]
fn task_budget_reaches_the_anthropic_wire_regardless_of_inherited_disable_betas() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = provider();
    // Even if the parent shell exported the disable var, `run` scrubs it, so
    // the budget must arrive. Simulate the inherited export explicitly by
    // re-setting it after the scrub in a second leg below.
    let output = run(dir.path(), &url, &[]);
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let captured = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    assert_eq!(captured.len(), 1, "expected one provider request");
    let (raw, body) = &captured[0];
    assert_eq!(
        body["output_config"]["task_budget"],
        json!({"type":"tokens","total":200000}),
        "task_budget body key missing: {body}"
    );
    let betas = raw.to_ascii_lowercase();
    assert!(
        betas.contains("task-budgets-2026-03-13"),
        "task-budget beta header missing: {raw}"
    );
}

#[test]
fn task_budget_body_is_stripped_when_disable_betas_is_explicitly_set() {
    // The negative leg: with the disable var ON the same flag must NOT attach
    // the key — otherwise the first leg proves nothing. This is the exact
    // semantic the failing unit tests relied on (`apply_task_budget` gated by
    // `include_first_party_only_betas`).
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = provider();
    let output = run(
        dir.path(),
        &url,
        &[("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1")],
    );
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let captured = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    let (raw, body) = &captured[0];
    // `output_config` itself always carries `effort`; only the task_budget
    // key and its beta header are gated by the disable var.
    assert!(
        body.pointer("/output_config/task_budget").is_none(),
        "disable-betas must strip output_config.task_budget: {body}"
    );
    assert!(
        !raw.to_ascii_lowercase().contains("task-budgets-2026-03-13"),
        "disable-betas must strip the beta header: {raw}"
    );
}
