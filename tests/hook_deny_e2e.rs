//! L4 — a `PreToolUse` hook `deny` wins over a settings ask rule, end to end
//! through the real `codeness` binary.
//!
//! ## What is driven
//!
//! * a temp project whose `$CODENESS_CONFIG_DIR/settings.json` carries BOTH
//!   `permissions.allow: ["Write"]` + `permissions.ask: ["Write"]` and a
//!   `PreToolUse` hook matching `Write` that answers
//!   `{"permissionDecision":"deny","permissionDecisionReason":…}`;
//! * a loopback-only OpenAI-format provider whose first turn asks for one
//!   `Write` and whose later turns are plain text;
//! * a plain `-p --output-format stream-json --verbose` run, so the verdict is
//!   read from the binary's own stdout frames, not from a helper.
//!
//! ## Why both a grant and an ask rule
//!
//! `permissions.ask` is evaluated before `permissions.allow` (legacy step 1b
//! before 2b, mirrored at `rust/permissions.rs:4298-4309`). Pairing them makes
//! the ask rule load-bearing: if it were ignored, the grant would let the Write
//! run. The control test below proves the ask prompt really is in force, which
//! is what makes the deny test discriminate between the two outcomes.
//!
//! ## What the deny must look like
//!
//! A `PreToolUse` `permissionDecision: deny` is a *blocking* hook result in
//! this build (`rust/hooks.rs:3382-3404`), so `HookRunResult::to_outcome`
//! renders `PreToolUse:{tool} hook error: {permissionDecisionReason}`
//! (`rust/hooks.rs:576-603`) and the tool loop prefixes it with
//! `tool blocked by hook: ` (`rust/main.rs:16400-16406`). The conflicting
//! settings-ask text is the fixed legacy sentence
//! `Claude requested permissions to use Write, but you haven't granted it yet.`
//! (`rust/permissions.rs:1099-1101`). Both are asserted on the exact bytes: the
//! deny text must appear, the ask text must not.
//!
//! Nothing here touches the network beyond the loopback mock, a GUI, a browser
//! or an editor; `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`,
//! `CODENESS_CONFIG_DIR` and `CLAUDE_CONFIG_DIR` all point inside the scratch
//! directory.

use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// The `permissionDecisionReason` the fixture hook answers with. Kept in sync
/// with `tests/fixtures/hook_deny_e2e.py`; the deny test asserts this exact
/// value reaches the model.
const DENY_REASON: &str = "L4 PreToolUse deny: writes are blocked by policy";

/// The legacy ask text a `NeedsApproval` decision renders to the model
/// (`createPermissionRequestMessage`, `rust/permissions.rs:1099-1101`).
const ASK_TEXT: &str = "Claude requested permissions to use Write, but you haven't granted it yet.";

const TOOL_USE_ID: &str = "hook-deny-write";

/// The full failure text `rust/main.rs:16400-16406` emits for the blocking hook.
fn expected_deny_text() -> String {
    format!("tool blocked by hook: PreToolUse:Write hook error: {DENY_REASON}")
}

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// The shipped binary. `CARGO_BIN_EXE_codeness` is resolved by cargo to
/// `target/debug/codeness.exe` (and built as a prerequisite of this test), so a
/// plain `cargo test --test hook_deny_e2e` drives the same artifact the user
/// gets. `CODENESS_BIN` overrides it for a packaged build.
fn binary() -> PathBuf {
    let path = std::env::var_os("CODENESS_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_codeness")));
    assert!(
        path.is_file(),
        "the shipped codeness binary is missing at {}; build it with the cargo mutex first",
        path.display()
    );
    path
}

/// A scratch project under `target/`, never `%TEMP%` (this host denies those —
/// see `tests/permission_prompt_tool_e2e.rs`'s `scratch` note).
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-L4-hook-deny")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// A PowerShell single-quoted literal, doubling embedded quotes. The settings
/// hook `command` is a shell line executed as
/// `powershell -NoLogo -NoProfile -NonInteractive -Command <command>`
/// (`rust/hooks.rs:262-276`).
fn shell_literal(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Write the temp project's settings. `with_hook` selects the deny hook; the
/// grant/ask pair stays in both runs so the control proves the ask rule is the
/// only thing that could have stopped the Write.
fn write_settings(root: &Path, with_hook: bool) {
    let config = root.join("config");
    fs::create_dir_all(&config).unwrap();
    let mut settings = json!({
        "permissions": {
            "allow": ["Write"],
            "ask": ["Write"],
        },
    });
    if with_hook {
        let script = tests_dir().join("fixtures/hook_deny_e2e.py");
        let log = root.join("hook-events.jsonl");
        let command = format!(
            "{}python {} {}",
            if cfg!(windows) { "& " } else { "" },
            shell_literal(&script),
            shell_literal(&log)
        );
        settings["hooks"] = json!({
            "PreToolUse": [{
                "matcher": "Write",
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "timeout": 20,
                }],
            }],
        });
    }
    fs::write(
        config.join("settings.json"),
        serde_json::to_string(&settings).unwrap(),
    )
    .unwrap();
}

/// `-p --output-format stream-json` makes the client request streaming
/// (`"stream":true` in the body). A plain JSON reply is rejected and the turn is
/// retried, which silently swallows the tool call, so both turns answer in the
/// SSE shape `tests/main_chain_fixture.rs` uses.
fn write_turn() -> String {
    let arguments = json!({"file_path": "denied.txt", "content": "SHOULD NOT LAND"}).to_string();
    let delta = json!({"choices":[{"delta":{"tool_calls":[{
        "index": 0,
        "id": TOOL_USE_ID,
        "type": "function",
        "function": {"name": "Write", "arguments": arguments},
    }]},"finish_reason":"tool_calls"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

fn final_turn() -> String {
    let delta = json!({"choices":[{"delta":{"content":"hook-deny done"},"finish_reason":"stop"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

fn read_request_body(socket: &mut TcpStream) -> Option<String> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        match socket.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(count) => {
                data.extend_from_slice(&chunk[..count]);
                if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            }
        }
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
    Some(String::from_utf8_lossy(&data[header_end..header_end + length]).into_owned())
}

/// In-process loopback provider: turn 0 asks for the `Write`, every later turn
/// is a text reply. Both are SSE because this run requests streaming. Bodies
/// are recorded so the tool result fed back to the model can be asserted
/// independently of the CLI's own stdout frames.
struct Provider {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Provider {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let recorded = Arc::clone(&bodies);
        let stopping = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut turn = 0usize;
            while !stopping.load(Ordering::Acquire) {
                let (mut socket, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => return,
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let Some(body) = read_request_body(&mut socket) else {
                    continue;
                };
                recorded.lock().unwrap().push(body);
                let reply = if turn == 0 {
                    write_turn()
                } else {
                    final_turn()
                };
                turn += 1;
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = socket.flush();
            }
        });
        Self {
            url,
            bodies,
            stop,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            handle.join().expect("provider thread");
        }
        self.bodies.lock().unwrap().clone()
    }
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Environment names kept through `env_clear`: the process loader plus the
/// shells the hook command and Python need. Everything else — provider
/// credentials, proxies, the operator's config homes — is removed.
const KEEP_ENV: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "TEMP",
    "TMP",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
];

fn run_cli(root: &Path, provider_url: &str, with_hook: bool) -> Run {
    write_settings(root, with_hook);
    let home = root.join("home");
    for name in ["home", "legacy"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    let mut command = Command::new(binary());
    command.env_clear();
    for name in KEEP_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("APPDATA", &home)
        .env("LOCALAPPDATA", &home)
        .env("CODENESS_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("API_TIMEOUT_MS", "20000")
        .env("CLAUDE_CODE_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .args([
            "-p",
            "--no-session-persistence",
            "--api-format",
            "openai",
            "--base-url",
            provider_url,
            "--model",
            "fixture",
            "--tools",
            "Write",
            "--output-format",
            "stream-json",
            "--verbose",
            "--",
            "write the file",
        ]);
    let mut child = command.spawn().expect("spawn codeness");
    let deadline = Instant::now() + Duration::from_secs(60);
    let code = loop {
        match child.try_wait().expect("wait codeness") {
            Some(status) => break status.code(),
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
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
    Run {
        code,
        stdout,
        stderr,
    }
}

/// The NDJSON frames `-p --output-format stream-json --verbose` writes.
fn frames(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("non-JSON stdout line {line:?}: {error}"))
        })
        .collect()
}

/// The `tool_result` block the CLI emitted for one tool call. Reading this from
/// stdout is the point of the fixture: it is the binary's own rendering, not a
/// helper's.
fn tool_result<'a>(frames: &'a [Value], id: &str) -> &'a Value {
    frames
        .iter()
        .filter(|frame| frame["type"] == "user")
        .filter_map(|frame| frame["message"]["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .unwrap_or_else(|| panic!("no tool_result for {id} in {frames:?}"))
}

fn result_frame<'a>(frames: &'a [Value]) -> &'a Value {
    frames
        .iter()
        .find(|frame| frame["type"] == "result")
        .unwrap_or_else(|| panic!("no result frame in {frames:?}"))
}

/// The hook's own record of what it was called with. Empty when the hook never
/// ran.
fn hook_events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join("hook-events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("hook log line"))
        .collect()
}

/// The tool result as the model sees it, in the follow-up provider request.
fn model_facing_tool_result(bodies: &[String]) -> String {
    assert!(
        bodies.len() >= 2,
        "the CLI must send a follow-up request carrying the tool result, got {} request(s)",
        bodies.len()
    );
    let follow: Value = serde_json::from_str(&bodies[1]).expect("follow-up request body");
    follow["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("follow-up request has no messages: {follow}"))
        .iter()
        .rev()
        .find(|message| message["role"] == "tool")
        .and_then(|message| message["content"].as_str())
        .unwrap_or_else(|| panic!("follow-up request carries no tool message: {follow}"))
        .to_owned()
}

/// HOOK DENY WINS. Same call, same settings ask rule, and the hook's deny is
/// the outcome: the Write never runs, the exact blocking text reaches the model
/// and the binary's own stdout frame, and the ask sentence appears nowhere.
#[test]
fn pre_tool_use_deny_hook_beats_the_settings_ask_rule_and_the_write_never_runs() {
    let root = scratch("deny");
    let provider = Provider::start();
    let run = run_cli(&root, &provider.url, true);
    let bodies = provider.finish();

    assert_eq!(
        run.code,
        Some(0),
        "the denied turn must still end successfully\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        !root.join("denied.txt").exists(),
        "a hook-denied Write must not touch the workspace\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );

    // The hook really ran, for this tool, with this input.
    let events = hook_events(&root);
    assert_eq!(
        events.len(),
        1,
        "the PreToolUse hook must fire exactly once: {events:?}"
    );
    assert_eq!(
        events[0]["hook_event_name"],
        json!("PreToolUse"),
        "{events:?}"
    );
    assert_eq!(events[0]["tool_name"], json!("Write"), "{events:?}");
    assert_eq!(
        events[0]["tool_input"]["file_path"],
        json!("denied.txt"),
        "{events:?}"
    );

    // The binary's own stdout carries the deny, byte for byte.
    let frames = frames(&run.stdout);
    let denied = tool_result(&frames, TOOL_USE_ID);
    assert_eq!(
        denied["is_error"],
        json!(true),
        "a hook denial is an error tool result: {denied}"
    );
    assert_eq!(
        denied["content"].as_str(),
        Some(expected_deny_text().as_str()),
        "the rendered denial must be the hook's blocking text, not the ask prompt"
    );

    // And the ask prompt is absent from every surface, not merely outvoted.
    for (label, text) in [
        ("stdout", run.stdout.as_str()),
        ("stderr", run.stderr.as_str()),
        (
            "tool result",
            denied["content"].as_str().unwrap_or_default(),
        ),
        (
            "follow-up request",
            bodies.get(1).map(String::as_str).unwrap_or_default(),
        ),
    ] {
        assert!(
            !text.contains(ASK_TEXT),
            "{label} must not carry the settings ask prompt, got: {text}"
        );
    }

    // The model was told exactly why, through the provider wire too.
    assert_eq!(
        model_facing_tool_result(&bodies),
        expected_deny_text(),
        "the tool result fed back to the model must be the denial"
    );

    let result = result_frame(&frames);
    assert_eq!(result["subtype"], json!("success"), "{result}");
    assert_eq!(result["result"], json!("hook-deny done"), "{result}");
}

/// CONTROL. Identical project and identical `Write` call, with the deny hook
/// removed. The settings ask rule now decides: the Write still does not run,
/// but the model-facing text is the ask prompt, not the hook's reason. This is
/// what proves the ask rule was in force in the test above and that the hook
/// deny — not the absence of a permission path — is what changed the outcome.
#[test]
fn control_without_the_hook_shows_the_settings_ask_rule_still_stops_the_write() {
    let root = scratch("ask-control");
    let provider = Provider::start();
    let run = run_cli(&root, &provider.url, false);
    let bodies = provider.finish();

    assert_eq!(
        run.code,
        Some(0),
        "a headless ask is not a CLI failure\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        !root.join("denied.txt").exists(),
        "the ask rule must stop the Write even though permissions.allow grants it"
    );
    assert!(
        hook_events(&root).is_empty(),
        "no hooks were configured, so nothing may have run"
    );

    let frames = frames(&run.stdout);
    let asked = tool_result(&frames, TOOL_USE_ID);
    assert_eq!(asked["is_error"], json!(true), "{asked}");
    let content = asked["content"].as_str().unwrap_or_default();
    assert!(
        content.contains(ASK_TEXT),
        "without the hook the ask rule must render its own prompt, got: {content}"
    );
    assert!(
        !content.contains(DENY_REASON),
        "the hook reason must not appear when no hook ran: {content}"
    );
    assert!(
        model_facing_tool_result(&bodies).contains(ASK_TEXT),
        "the ask prompt must reach the model when no hook decides"
    );
}
