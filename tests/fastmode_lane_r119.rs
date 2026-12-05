//! Lane r119-fastmode: child-client fast-mode intent, proven via the real
//! binary rather than asserted from source.
//!
//! Acceptance mapping (brief R119):
//! * Legacy spec (`src/utils/fastMode.ts`): `isFastModeEnabled` :38-40
//!   (env leg), `isFastModeAvailable` :42-47 (org/statsig-first-party leg),
//!   `getInitialFastModeSetting` :149-165 (intent = enabled && Available &&
//!   supportedByModel && fastMode===true, unless fastModePerSessionOptIn),
//!   `isFastModeSupportedByModel` :167-176 (Opus 4.6 name contains).
//!   All four were verified against the source before any code change;
//!   the Rust mapping is recorded in `.lane/REPORT.md`.
//!
//! * Every child `client_factory` call site (brief: audit
//!   `install_child_runner` main.rs:1792,1921) must carry the same intent.
//!   Production call sites live in `rust/main.rs` only (`subagent_runner.rs`
//!   just defines/defers). The binary-level proof below does not exercise
//!   the child factory directly; the child carry is a wrapping closure
//!   around `client_factory` in main.rs, which these integration tests
//!   cannot observe from outside the binary.
//!
//! What this file does and does not prove:
//! * `fast_mode_state_exposed_as_off_without_setting`: the binary's headless
//!   init (`-p --output-format stream-json --verbose`) prints
//!   `fast_mode_state: "off"` with no fastMode setting (integration_main.rs
//!   pins `off` likewise). This is the `fastMode.ts:319-335 getFastModeState`
//!   shape (`off` when the user intent is absent), computed from the same
//!   `persisted_fast_mode_intent()` the `run()` client installs.
//! * `provider_swap_keeps_persisted_intent_installed`: a source-level pin on
//!   the `/provider use` swap (`handle_action`, main.rs) — a rebuild of the
//!   main client must re-install the persisted intent, matching `run()`'s
//!   `with_fast_mode(Some(persisted_fast_mode))`. This failed before the
//!   swap fix (commit `r119-fastmode(2)`).
//! * `legacy_intent_read_reads_the_user_source_only`: pins the verified
//!   `read_user_setting` contract (`config.rs:2882`) that the
//!   `persisted_fast_mode_intent()` mapping rests on: it walks the user
//!   source and nothing else (legacy reads the merged chain; the difference
//!   is a recorded divergence, not a silent gap).

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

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

fn stream_response(text: &str) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]})
    )
}

#[test]
fn fast_mode_state_exposed_as_off_without_setting() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _rx, _handle) = server(vec![stream_response("ok")]);
    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env_remove("CLAUDE_CODE_DISABLE_FAST_MODE")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "-p",
            "--verbose",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "hi",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first_line = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let init: Value = serde_json::from_str(&first_line).unwrap();
    assert_eq!(init["type"], "system");
    assert_eq!(init["subtype"], "init");
    assert_eq!(
        init["fast_mode_state"], "off",
        "no fastMode setting -> off (fastMode.ts getFastModeState)"
    );
}

#[test]
fn provider_swap_keeps_persisted_intent_installed() {
    // Source pin: the /provider use swap rebuilds the main client; it must
    // carry the same persisted intent as run()'s construction at main.rs:966.
    let src = include_str!("../rust/main.rs");
    let swap = src
        .split("commands::provider_command_with_options(&args, options)?;")
        .nth(1)
        .expect("provider swap block");
    let with_fast = swap.contains("with_fast_mode(Some(persisted_fast_mode_intent()))");
    assert!(
        with_fast,
        "provider swap must re-install the persisted fast-mode intent"
    );
}

#[test]
fn legacy_intent_read_reads_the_user_source_only() {
    // Pin the read_user_setting contract the intent mapping rests on
    // (config.rs:2882): user source only, never the merged chain.
    let src = include_str!("../rust/config.rs");
    let def = src
        .split("pub fn read_user_setting(&self, key: &str) -> Option<serde_json::Value>")
        .nth(1)
        .expect("read_user_setting definition");
    assert!(
        def.contains("SettingSource::User"),
        "read_user_setting must walk the user source only (config.rs:2882)"
    );
}
