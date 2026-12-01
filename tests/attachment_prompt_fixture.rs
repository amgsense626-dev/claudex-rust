//! CLI-level coverage for the `@`-mention attachment expansion added to
//! `ask_rich` (`.loop/wave6-integration-queue.md`, "attachment wiring").
//!
//! These two tests are the reason that wiring can be called behaviourally
//! verified rather than compile-verified. Everything before them was
//! byte-compared inside `rust/attachments.rs` against a bun-run legacy oracle,
//! which proves the *computation* is right but not that anything *calls* it —
//! and `inject_prompt_attachments` sat with zero callers across several waves
//! for exactly that reason.

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// Serves one canned OpenAI-format completion per element and records every
/// request body. Copied from `tests/cli_fixture.rs:12` rather than shared: Cargo
/// compiles each integration file as its own binary, so a `mod` would have to be
/// duplicated anyway.
fn fixture(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(12);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request ended before headers");
                data.extend_from_slice(&chunk[..count]);
                if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request body truncated");
                data.extend_from_slice(&chunk[..count]);
            }
            requests.push(serde_json::from_slice(&data[header_end..header_end + length]).unwrap());
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .unwrap();
            socket.flush().unwrap();
        }
        sender.send(requests).unwrap();
    });
    (address, receiver, handle)
}

fn cli(dir: &std::path::Path, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDEX_API_KEY", "fixture-key")
        // `rust/context.rs:32` suppresses injected meta-context under
        // NODE_ENV=test, and `rust/api.rs:3838` gates experimental betas on
        // CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS; an inherited harness value
        // would silently change the request shape these tests read. Pin the
        // environment instead of the assertion so the run is deterministic.
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn stop_reply() -> String {
    json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}).to_string()
}

/// The CONTROL, and the reason the deny test below is not vacuous.
///
/// Without this assertion a `Read(...)` deny test would pass for the wrong
/// reason: if expansion never happened at all, nothing would leak and the file
/// would look "denied". So this pins the positive case first — an `@file`
/// mention puts the file's BYTES on the wire — before anything claims the
/// negative.
#[test]
fn at_mention_sends_file_bytes_not_the_literal_text() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("visible.txt"), "VISIBLE-CONTENT-7788\n").unwrap();
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let result = cli(
        dir.path(),
        &url,
        &[
            // The prompt precedes the variadic tool flags: legacy declares
            // them `<tools...>` (`src/main.tsx:994`), so commander consumes
            // every following bare word as a tool name. Measured with the
            // commander 13.1.0 oracle: `--allowed-tools Read @file what is
            // this` parses the prompt INTO the list.
            "-p",
            "@visible.txt what is this",
            "--no-session-persistence",
            "--tools",
            "Read",
            "--allowed-tools",
            "Read",
        ],
    );
    assert!(
        result.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&result.stderr)
    );
    let received = requests.recv_timeout(Duration::from_secs(10)).unwrap();
    handle.join().unwrap();
    let wire = serde_json::to_string(&received[0]).unwrap();
    assert!(
        wire.contains("VISIBLE-CONTENT-7788"),
        "the @-mention was not expanded; the model received the literal path instead. \
         request sent: {wire}"
    );
    // The user's own words still ride along — expansion appends, it does not
    // replace. Legacy's `processAtMentionedFiles` yields attachments that
    // `normalizeMessagesForAPI` merges into the same user turn.
    assert!(
        wire.contains("what is this"),
        "expansion replaced the prompt instead of adding to it: {wire}"
    );
}

/// A `Read(...)` deny rule must stop `@secrets/key.txt` from being expanded.
///
/// This is the security-relevant half of the wiring, and it is the reason
/// `PromptAttachmentHooks::is_read_denied` had to be backed by the real matcher
/// instead of the `None` default that compiled happily for waves: `None` means
/// "nothing is denied", so `@`-mention expansion was the one read path that
/// ignored `permissions.deny`. Legacy checks `isFileReadDenied` at
/// `attachments.ts:1906-1910` and nowhere else on that path.
#[test]
fn a_read_deny_rule_blocks_at_mention_expansion() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hidden.txt"), "DENIED-CONTENT-9911\n").unwrap();
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let result = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "@hidden.txt what is this",
            "--no-session-persistence",
            "--tools",
            "Read",
            "--allowed-tools",
            "Read",
            "--disallowed-tools",
            "Read(hidden.txt)",
        ],
    );
    assert!(
        result.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&result.stderr)
    );
    let received = requests.recv_timeout(Duration::from_secs(10)).unwrap();
    handle.join().unwrap();
    let wire = serde_json::to_string(&received[0]).unwrap();
    assert!(
        !wire.contains("DENIED-CONTENT-9911"),
        "a denied path was expanded into the request anyway: {wire}"
    );
    // The prompt must still go out — a deny drops the attachment, not the turn.
    assert!(
        wire.contains("what is this"),
        "the whole turn vanished with the attachment: {wire}"
    );
}
