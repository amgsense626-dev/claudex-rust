//! r100 / lane PROMPTVERIFY — `--permission-prompt-tool` end to end, through the
//! REAL `codeness` binary.
//!
//! Round 99 landed the *consumer* of `--permission-prompt-tool`
//! (`tool_loop::dispatch_call_with_permission_prompt`) and its call site in
//! `rust/main.rs`, but the only evidence was unit tests that drive a live
//! `McpRegistry` directly. Nothing drove the CLI. This file is that missing leg.
//!
//! ## What the harness is
//!
//! * a loopback mock provider (OpenAI non-streaming, in-process socket — the
//!   shape `tests/cli_fixture.rs` uses) whose one turn makes a would-ask `Write`
//!   call and whose later turns are plain text;
//! * a scripted stdio MCP server (`tests/prompt_tool_stdio_fixture.py`) that
//!   registers the tool named by `--permission-prompt-tool` and answers with a
//!   JSON permission decision;
//! * a plain piped `-p` run — which IS the real scenario, because the flag is
//!   documented "--print only" (`src/main.tsx:994`).
//!
//! ## Why this file exists at all (the ordering bug it proves fixed)
//!
//! The first version of this harness had to drive the binary behind a Windows
//! ConPTY (`tests/pty_run.py`) to make `tty::interactive_terminal_available()`
//! true, because the prompt-tool branch sat AFTER an early return guarded by
//! that check — so a piped `-p` run (exactly the mode the flag is for) never
//! reached the dispatch. That ordering was reported to the orchestrator, who
//! moved the branch ahead of the check in commit `3ae938b` (cherry-picked into
//! this lane). With the branch first, the plain piped run consults the MCP tool,
//! and these tests need no PTY. Legacy never consults terminal availability or
//! `shouldAvoidPermissionPrompts` for this option (`src/cli/print.ts:4267-4278`,
//! `:4149-4263`), which is why the fix is correct and this file is now PTY-free.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// The public name the CLI resolves the prompt tool by — legacy's `tool.name`,
/// `mcp__{server}__{tool}`. The fixture server `pp` advertises a native
/// `permission_prompt`.
const PROMPT_TOOL: &str = "mcp__pp__permission_prompt";

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// The provider's tool call: a `Write` the default policy does NOT pre-allow, so
/// `hasPermissionsToUseTool` returns a `NeedsApproval` ask. The target is made
/// absolute so the check never depends on the child's cwd.
fn write_call(target: &Path) -> String {
    let path = target.to_string_lossy().replace('\\', "\\\\");
    format!(r#"{{"file_path":"{path}","content":"ORIGINAL-FROM-MODEL"}}"#)
}

/// A scratch dir under `target/`, never `%TEMP%` (this host denies those — see
/// `tests/cli_lane_r80.rs`'s `run` doc comment).
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-r100-promptverify")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

fn write_turn(target: &Path) -> String {
    let call = write_call(target);
    json!({"choices":[{"message":{"content":null,"tool_calls":[{
        "id":"write-1","type":"function",
        "function":{"name":"Write","arguments":call}}]},
        "finish_reason":"tool_calls"}]})
    .to_string()
}

fn final_turn() -> String {
    json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}).to_string()
}

/// In-process mock provider. Every request whose body already carries a
/// `tool_result` gets the plain-text turn; everything else gets the `Write`
/// turn. Records bodies so a test can assert what was sent back to the model.
struct Provider {
    url: String,
    bodies: mpsc::Receiver<String>,
    _handle: thread::JoinHandle<()>,
}

fn start_provider(target: &Path) -> Provider {
    start_provider_with_writes(target, 1)
}

fn start_provider_with_writes(target: &Path, write_turns: usize) -> Provider {
    let writes: Vec<String> = (0..write_turns)
        .map(|index| {
            let mut value: Value = serde_json::from_str(&write_turn(target)).unwrap();
            value["choices"][0]["message"]["tool_calls"][0]["id"] =
                json!(format!("write-{}", index + 1));
            value.to_string()
        })
        .collect();
    start_provider_with_replies(writes)
}

fn start_provider_with_replies(writes: Vec<String>) -> Provider {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let done = final_turn();
    let (sender, bodies) = mpsc::channel();
    let handle = thread::spawn(move || {
        // Reply by TURN INDEX, as `tests/cli_fixture.rs` does: turn 1 asks for
        // the `Write`, every later turn is plain text. (Sniffing the body for a
        // tool-result marker is wrong here — the OpenAI shape carries the result
        // as a `role:"tool"` message, not an Anthropic `tool_result` block, so a
        // content test would never terminate and loop forever.)
        let mut turn = 0usize;
        loop {
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                match socket.read(&mut chunk) {
                    Ok(0) | Err(_) => break None,
                    Ok(count) => {
                        data.extend_from_slice(&chunk[..count]);
                        if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                            break Some(index + 4);
                        }
                    }
                }
            };
            let Some(header_end) = header_end else {
                continue;
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            while data.len() < header_end + length {
                match socket.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => data.extend_from_slice(&chunk[..count]),
                }
            }
            let body = String::from_utf8_lossy(&data[header_end..header_end + length]).into_owned();
            let _ = sender.send(body.clone());
            let reply = writes.get(turn).unwrap_or(&done);
            turn += 1;
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = socket.flush();
        }
    });
    Provider {
        url,
        bodies,
        _handle: handle,
    }
}

const REMOVE_ENV: &[&str] = &[
    "ANTHROPIC_MODEL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "CODENESS_BASE_URL",
    "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
    "CLAUDE_CODE_DISABLE_LEGACY_MODEL_REMAP",
    "CLAUDE_CODE_DISABLE_FAST_MODE",
];

/// The argv after the binary path. `prompt_tool` is the flag value (`None` ⇒
/// absent). `strict-mcp-config` makes ONLY the fixture server count.
fn cli_args(
    dir: &Path,
    provider_url: &str,
    mcp_mode: &str,
    prompt_tool: Option<&str>,
) -> Vec<String> {
    let log = dir.join("prompt-calls.jsonl");
    let mcp_config = json!({
        "mcpServers": {
            "pp": {
                "command": "python",
                "args": [
                    tests_dir().join("prompt_tool_stdio_fixture.py").to_string_lossy(),
                    mcp_mode,
                    log.to_string_lossy(),
                ],
            }
        }
    })
    .to_string();
    let mut args: Vec<String> = vec![
        "-p".into(),
        "--no-session-persistence".into(),
        "--api-format".into(),
        "openai".into(),
        "--base-url".into(),
        provider_url.into(),
        "--model".into(),
        "fixture".into(),
        // `--tools` RESTRICTS the pool to `Write` (it stays would-ask);
        // `--allowed-tools` would GRANT it and the prompt tool would never be
        // consulted. This is the would-ask setup.
        "--tools".into(),
        "Write".into(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        mcp_config,
    ];
    if let Some(name) = prompt_tool {
        args.push("--permission-prompt-tool".into());
        args.push(name.into());
    }
    args.push("--".into());
    args.push("write the file".into());
    args
}

struct Run {
    code: Option<i32>,
    output: String,
    prompt_calls: Vec<Value>,
    written: Option<String>,
    provider_bodies: Vec<String>,
}

fn read_calls(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .map(|text| {
            text.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                // The fixture logs only `tools/call`s, but filter defensively.
                .filter(|entry| entry["name"] == "permission_prompt")
                .collect()
        })
        .unwrap_or_default()
}

/// Run the real binary on the given argv, stdout/stderr piped (a real
/// non-terminal `-p` run), with every ambient provider/credential var removed.
fn run_cli(dir: &Path, provider: &Provider, mcp_mode: &str, prompt_tool: Option<&str>) -> Run {
    run_cli_with_tool(dir, provider, mcp_mode, prompt_tool, "Write")
}

fn run_cli_with_tool(
    dir: &Path,
    provider: &Provider,
    mcp_mode: &str,
    prompt_tool: Option<&str>,
    tool: &str,
) -> Run {
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".codeness")).unwrap();
    let log = dir.join("prompt-calls.jsonl");
    let target = dir.join("prompt-target.txt");
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&target);

    let mut args = cli_args(dir, &provider.url, mcp_mode, prompt_tool);
    let tool_index = args
        .iter()
        .position(|argument| argument == "--tools")
        .unwrap()
        + 1;
    args[tool_index] = tool.to_owned();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .args(&args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("CODENESS_CONFIG_DIR", home.join(".codeness"))
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_USE_POWERSHELL_TOOL", "1")
        .env("API_TIMEOUT_MS", "15000");
    for name in REMOVE_ENV {
        command.env_remove(name);
    }
    let mut child = command.spawn().expect("spawn codeness");
    let deadline = Instant::now() + Duration::from_secs(40);
    let code = loop {
        match child.try_wait().expect("wait codeness") {
            Some(status) => break status.code(),
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            None => {
                let _ = child.kill();
                break None;
            }
        }
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    let mut provider_bodies = Vec::new();
    while let Ok(body) = provider.bodies.try_recv() {
        provider_bodies.push(body);
    }
    Run {
        code,
        output: format!("{stdout}\n{stderr}"),
        prompt_calls: read_calls(&log),
        written: std::fs::read_to_string(&target).ok(),
        provider_bodies,
    }
}

/// FLAG ON → the would-ask `Write` RUNS with the tool's `updatedInput`
/// (`REWRITTEN-BY-PROMPT-TOOL`), and the raw ask bytes never appear.
#[test]
fn flag_on_runs_the_tool_with_the_prompt_tools_updated_input() {
    let dir = scratch("on");
    let provider = start_provider(&dir.join("prompt-target.txt"));
    let run = run_cli(&dir, &provider, "allow", Some(PROMPT_TOOL));

    assert!(
        run.prompt_calls
            .iter()
            .any(|call| call["name"] == "permission_prompt"),
        "the prompt tool must have been invoked: {:?}\noutput: {}",
        run.prompt_calls,
        run.output
    );
    assert_eq!(
        run.written.as_deref(),
        Some("REWRITTEN-BY-PROMPT-TOOL"),
        "the Write must have run with the prompt tool's updatedInput\noutput: {}\ncalls: {:?}",
        run.output,
        run.prompt_calls
    );
    assert!(
        !run.output.contains("granted it yet"),
        "the raw ask bytes must never appear: {}",
        run.output
    );
    assert_eq!(run.code, Some(0), "run must succeed: {}", run.output);
}

/// FLAG ABSENT → the same would-ask `Write` does NOT run and the prompt tool is
/// never consulted; the headless ask text is returned to the model. This is the
/// control that proves the flag is the cause.
#[test]
fn flag_absent_does_not_run_the_tool() {
    let dir = scratch("off");
    let provider = start_provider(&dir.join("prompt-target.txt"));
    let run = run_cli(&dir, &provider, "allow", None);

    assert!(
        run.written.is_none(),
        "without the flag the Write must NOT run\noutput: {}",
        run.output
    );
    assert!(
        run.prompt_calls.is_empty(),
        "the prompt tool must never be invoked without the flag: {:?}",
        run.prompt_calls
    );
    assert!(
        run.provider_bodies
            .iter()
            .any(|body| body.contains("granted it yet")),
        "the headless ask text must be sent back to the provider: {:?}",
        run.provider_bodies
    );
}

/// FLAG ON + prompt tool DENIES → the `Write` does NOT run, though the tool WAS
/// consulted.
#[test]
fn flag_on_denied_by_the_prompt_tool_does_not_run_the_tool() {
    let dir = scratch("deny");
    let provider = start_provider(&dir.join("prompt-target.txt"));
    let run = run_cli(&dir, &provider, "deny", Some(PROMPT_TOOL));

    assert!(
        run.prompt_calls
            .iter()
            .any(|call| call["name"] == "permission_prompt"),
        "the prompt tool must have been consulted before denying: {:?}",
        run.prompt_calls
    );
    assert!(
        run.written.is_none(),
        "a denied Write must NOT run\noutput: {}",
        run.output
    );
}

#[test]
fn prompt_session_permission_update_preapproves_the_next_model_turn() {
    let dir = scratch("session-update");
    let provider = start_provider_with_writes(&dir.join("prompt-target.txt"), 2);
    let run = run_cli(&dir, &provider, "allow_session", Some(PROMPT_TOOL));
    assert_eq!(run.code, Some(0), "{}", run.output);
    assert_eq!(run.provider_bodies.len(), 3, "{}", run.output);
    assert_eq!(
        run.prompt_calls.len(),
        1,
        "the session grant must suppress a second prompt: {:?}",
        run.prompt_calls
    );
    assert_eq!(run.written.as_deref(), Some("ORIGINAL-FROM-MODEL"));
    assert!(
        !dir.join("home/.codeness/settings.json").exists(),
        "a session grant must not be persisted"
    );
}

#[test]
fn prompt_user_permission_update_is_saved_and_preapproves_the_next_turn() {
    let dir = scratch("user-update");
    let provider = start_provider_with_writes(&dir.join("prompt-target.txt"), 2);
    let run = run_cli(&dir, &provider, "allow_user", Some(PROMPT_TOOL));
    assert_eq!(run.code, Some(0), "{}", run.output);
    assert_eq!(run.prompt_calls.len(), 1, "{:?}", run.prompt_calls);
    let saved: Value =
        serde_json::from_slice(&std::fs::read(dir.join("home/.codeness/settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved["permissions"]["allow"], json!(["Write"]));
}

#[test]
fn shell_command_grant_cannot_read_a_path_denied_by_file_rules() {
    const CONTENT: &str = "private-dummy-for-permission-regression";
    for denied in [false, true] {
        let dir = scratch(if denied {
            "shell-deny"
        } else {
            "shell-control"
        });
        std::fs::create_dir_all(dir.join("sensitive")).unwrap();
        std::fs::write(dir.join("sensitive/probe.txt"), CONTENT).unwrap();
        std::fs::create_dir_all(dir.join("home/.codeness")).unwrap();
        std::fs::write(
            dir.join("home/.codeness/settings.json"),
            json!({"permissions":{
                "allow":["PowerShell(Get-Content:*)"],
                "deny":if denied { vec!["Read(sensitive/**)"] } else { Vec::new() }
            }})
            .to_string(),
        )
        .unwrap();
        let call = json!({"choices":[{"message":{"content":null,"tool_calls":[{
            "id":"read-private","type":"function","function":{
                "name":"PowerShell",
                "arguments":json!({"command":"Get-Content -LiteralPath sensitive/probe.txt"}).to_string()
            }
        }]},"finish_reason":"tool_calls"}]}).to_string();
        let provider = start_provider_with_replies(vec![call]);
        let run = run_cli_with_tool(&dir, &provider, "allow", None, "PowerShell");
        assert_eq!(run.code, Some(0), "{}", run.output);
        assert_eq!(run.provider_bodies.len(), 2, "{}", run.output);
        assert_eq!(
            run.provider_bodies[1].contains(CONTENT),
            !denied,
            "{}",
            run.provider_bodies[1]
        );
        if denied {
            assert!(
                run.provider_bodies[1].contains("denied"),
                "{}",
                run.provider_bodies[1]
            );
        }
    }
}
