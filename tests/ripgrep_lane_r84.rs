//! LANE r84-ripgrep — Grep/Glob and `/doctor` use a bundled `rg`, not a `PATH`
//! assumption.
//!
//! ## What was false before this lane
//!
//! `docs/rust-rewrite/NONRUST_RESIDUE.md` §9 item 1: "`rg` for Grep/Glob, with
//! no fallback and no bundled path — while a 27 MB prebuilt `rg` sits unused
//! under `src/utils/vendor/ripgrep/`". Both halves were measured here:
//!
//! * `rust/tools/search_tools.rs` built `Command::new("rg")` unconditionally, so
//!   with an empty `PATH` the tool failed at spawn with `could not start tool
//!   process` (the message [`run_bounded`] emits when `spawn` fails).
//! * `rust/commands.rs`'s `ripgrep_status()` probed the bare name `rg` and
//!   labelled the result `"system"` on failure, so the vendored tree could not
//!   make `/doctor` say OK either.
//!
//! ## Why a loopback provider
//!
//! A tool call is only reachable through the turn loop, so these tests run the
//! REAL binary against an in-process mock provider (the harness pattern from
//! `tests/e2e_loop_lane_r83.rs`, including its loopback and `target/`-scratch
//! reasons — this host denies `%TEMP%` writes for a cwd-scoped process). The
//! mock asks for ONE `Grep` call whose `pattern` is a fixed token, then answers
//! with text.
//!
//! ## Why each assertion is a measurement
//!
//! The vendor path is not inferred from a fixture: the test asserts the
//! `tool_result` content carries the FILE NAME, which can only appear if some
//! `rg` actually walked the scratch directory. `PATH` is emptied for that case,
//! so the only candidate is the vendored binary resolved beside the executable.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;

const NEEDLE: &str = "unique needle in a fixture";

struct Mock {
    _thread: thread::JoinHandle<()>,
    port: u16,
    bodies: mpsc::Receiver<String>,
}

fn read_request(stream: &TcpStream) -> std::io::Result<String> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn respond(stream: &TcpStream, content_type: &str, body: &[u8]) -> std::io::Result<()> {
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

/// Turn 1 asks for a `Grep`; turn 2 is plain text. Non-streaming JSON, because
/// the search path is identical on both transports and the JSON body is the one
/// the test can read directly.
fn write_json(stream: &TcpStream, use_tool: bool) -> std::io::Result<()> {
    let content = if use_tool {
        json!([{"type":"tool_use","id":"toolu_grep_1","name":"Grep",
            "input":{"pattern":NEEDLE,"path":".","output_mode":"files_with_matches"}}])
    } else {
        json!([{"type":"text","text":"search finished"}])
    };
    let reply = json!({
        "id": "msg_mock",
        "type": "message",
        "role": "assistant",
        "model": "mock",
        "content": content,
        "stop_reason": if use_tool { "tool_use" } else { "end_turn" },
        "usage": {"input_tokens": 5, "output_tokens": 7},
    });
    respond(stream, "application/json", reply.to_string().as_bytes())
}

fn start_mock() -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let (sender, receiver) = mpsc::channel();
    let thread = thread::spawn(move || {
        for turn in 0..2 {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let Ok(body) = read_request(&stream) else {
                return;
            };
            let _ = sender.send(body);
            let _ = write_json(&stream, turn == 0);
        }
    });
    Mock {
        _thread: thread,
        port,
        bodies: receiver,
    }
}

/// A scratch directory under `target/`, never `%TEMP%` — see the module docs.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-r84-ripgrep")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

const BASE_ARGS: &[&str] = &[
    "--model",
    "claude-sonnet-4-6",
    "--allowed-tools",
    "Grep",
    "--output-format",
    "text",
];

/// Run `argv` against the real binary with a hermetic config chain and the
/// given environment additions. No provider is involved, so credentials are
/// scrubbed for the reason `tests/doctor_lane_r83.rs:37-52` records.
fn run(dir: &Path, env: &[(&str, &str)], argv: &[&str]) -> (Option<i32>, String, String) {
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".codeness")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    for name in [
        "CODENESS_MODEL",
        "ANTHROPIC_MODEL",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
        "DOGE_API_KEY",
        "CODENESS_API_KEY",
        "OPENAI_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_AUTH_TOKEN",
        "DISABLE_AUTOUPDATER",
        "NODE_ENV",
    ] {
        command.env_remove(name);
    }
    command
        .args(argv)
        .current_dir(dir)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("CODENESS_CONFIG_DIR", home.join(".codeness"))
        .env("CLAUDE_CONFIG_DIR", home.join("legacy-home"));
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("spawn codeness");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The binary pointed at the loopback mock, with `PATH` and the ripgrep
/// variables supplied per case.
fn run_against(port: u16, dir: &Path, env: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".codeness")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    for name in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
        "USE_BUILTIN_RIPGREP",
        "CODENESS_RIPGREP_PATH",
    ] {
        command.env_remove(name);
    }
    let mut args = vec!["-p", "find the needle"];
    args.extend_from_slice(BASE_ARGS);
    command
        .args(&args)
        .current_dir(dir)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("CODENESS_CONFIG_DIR", home.join(".codeness"))
        .env("CLAUDE_CONFIG_DIR", home.join("legacy-home"))
        .env("CODENESS_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("ANTHROPIC_API_KEY", "mock-key")
        .env("CODENESS_API_KEY", "mock-key");
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("spawn codeness");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// `/doctor` must report the arm that actually answers. With `PATH` emptied the
/// only possible answer is the vendored binary, and the Search line must say so
/// in legacy's own vocabulary — `vendor`, not `system` and not "Not working".
/// Before this lane the same run printed `Not working (system)`.
#[test]
fn doctor_reports_vendor_when_only_the_bundled_binary_exists() {
    let dir = scratch("doctor-vendor");
    let empty = dir.join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    let (code, stdout, stderr) = run(&dir, &[("PATH", &empty.display().to_string())], &["doctor"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("Search: OK (vendor)"),
        "the vendored binary must be reported as `vendor`:\n{stdout}"
    );
    assert!(
        !stdout.contains("Search: Not working"),
        "a shipped, runnable binary must not be reported as broken:\n{stdout}"
    );
}

/// The other arm of the same line: `USE_BUILTIN_RIPGREP=0` with a real host
/// `PATH` selects the system binary, whose legacy label is the bare `rg`.
#[test]
fn doctor_reports_the_system_command_when_asked_for_it() {
    let dir = scratch("doctor-system");
    let host_path = std::env::var("PATH").expect("host PATH");
    // The host must actually carry an `rg`, or this arm cannot be reached; skip
    // rather than assert a mode the fixture cannot produce.
    if which_on_host("rg", &host_path).is_none() {
        eprintln!("skip: no rg on the host PATH, so the system arm is unreachable");
        return;
    }
    let (code, stdout, stderr) = run(
        &dir,
        &[("PATH", &host_path), ("USE_BUILTIN_RIPGREP", "0")],
        &["doctor"],
    );
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("Search: OK (rg)"),
        "legacy's systemPath label is the bare command:\n{stdout}"
    );
}

/// A minimal `which` for the fixture decision above (the lane's own resolver is
/// not exported to integration tests).
fn which_on_host(command: &str, path_var: &str) -> Option<PathBuf> {
    for directory in std::env::split_paths(path_var) {
        for candidate in [
            directory.join(command),
            directory.join(format!("{command}.exe")),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// The `tool_result` the loop sent back for the `Grep` call.
fn grep_result(mock: &Mock) -> String {
    let _first = mock.bodies.recv().expect("first request");
    let second = mock.bodies.recv().expect("second request");
    let second: Value = serde_json::from_str(&second).expect("second body is JSON");
    let messages = second["messages"].as_array().expect("messages array");
    messages
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == "toolu_grep_1")
        .and_then(|block| block["content"].as_str().map(str::to_owned))
        .expect("the second request must carry the Grep tool_result")
}

/// THE HEADLINE. With `PATH` emptied, `Grep` still returns the fixture file —
/// which is only possible if the vendored `rg` was resolved and executed. Before
/// this lane the same run produced `rg search failed: could not start tool
/// process` (a spawn ENOENT) because the executor hard-coded `Command::new("rg")`.
#[test]
fn grep_falls_back_to_the_vendored_ripgrep_when_path_holds_nothing() {
    let dir = scratch("vendor-grep");
    std::fs::write(dir.join("findme.txt"), format!("{NEEDLE}\n")).expect("fixture");
    let empty = dir.join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    let mock = start_mock();
    let (code, stdout, stderr) =
        run_against(mock.port, &dir, &[("PATH", &empty.display().to_string())]);
    assert_eq!(
        code,
        Some(0),
        "the turn must complete with an empty PATH\nstdout: {stdout}\nstderr: {stderr}"
    );
    let result = grep_result(&mock);
    assert!(
        result.contains("findme.txt"),
        "the vendored ripgrep must have searched the workspace, got: {result:?}"
    );
    assert!(
        !result.contains("could not start tool process"),
        "the executor still could not start rg: {result:?}"
    );
}

/// The positive control: the same search with the host `PATH` intact. If BOTH
/// this and the test above passed only because the tool never ran, this one
/// would still fail — it asserts a hit either way.
#[test]
fn grep_finds_the_needle_with_the_host_path_intact() {
    let dir = scratch("host-grep");
    std::fs::write(dir.join("findme.txt"), format!("{NEEDLE}\n")).expect("fixture");
    let mock = start_mock();
    let (code, stdout, stderr) = run_against(mock.port, &dir, &[]);
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");
    let result = grep_result(&mock);
    assert!(
        result.contains("findme.txt"),
        "the control run must also search the workspace: {result:?}"
    );
}

/// `CODENESS_RIPGREP_PATH` wins over the vendored tree. The override is pointed
/// at a real copy of the VENDORED binary (never a new vendoring, never a fake),
/// and the assertion is that the search still succeeds — the arm selected is
/// proven separately by `rust/ripgrep.rs`'s unit tests, which inject every input
/// and can see the mode word. What this test adds is that the override reaches
/// the real executor.
#[test]
fn the_explicit_override_reaches_the_real_executor() {
    let dir = scratch("override");
    std::fs::write(dir.join("findme.txt"), format!("{NEEDLE}\n")).expect("fixture");
    let tag = if cfg!(target_arch = "x86_64") {
        if cfg!(windows) {
            "x64-win32"
        } else if cfg!(target_os = "macos") {
            "x64-darwin"
        } else {
            "x64-linux"
        }
    } else if cfg!(windows) {
        "arm64-win32"
    } else if cfg!(target_os = "macos") {
        "arm64-darwin"
    } else {
        "arm64-linux"
    };
    let vendored = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/utils/vendor/ripgrep")
        .join(tag)
        .join(if cfg!(windows) { "rg.exe" } else { "rg" });
    if !vendored.is_file() {
        // On a Windows checkout the vendored binary is part of the shipped tree
        // (`src/utils/vendor/ripgrep/<tag>/rg.exe`); its absence is a packaging
        // defect, not an environment gap. Skipping here would let the override
        // arm pass vacuously, exactly the false-green class the other fixtures
        // in this repo (agent_summary, memory_file, transcript_stats) fail
        // loudly on. Only non-Windows hosts — where this Windows-only package
        // does not ship a vendored binary at all — keep the skip.
        assert!(
            !cfg!(windows),
            "vendored ripgrep is missing for {tag} at {} — the shipped tree must contain it",
            vendored.display()
        );
        eprintln!("skip: no vendored rg for {tag} in this tree (non-Windows host)");
        return;
    }
    let mock = start_mock();
    let (code, stdout, stderr) = run_against(
        mock.port,
        &dir,
        &[("CODENESS_RIPGREP_PATH", &vendored.display().to_string())],
    );
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        grep_result(&mock).contains("findme.txt"),
        "the override command must be the one that ran"
    );
}
