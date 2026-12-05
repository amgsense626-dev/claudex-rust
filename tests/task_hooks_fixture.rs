//! R11 — the R10 `TaskCreated` / `TaskCompleted` hooks and the
//! `task_assignment` mailbox write, end to end through the real `codeness`
//! binary.
//!
//! ## What is driven
//!
//! * a temp project whose `$CODENESS_CONFIG_DIR/settings.json` carries a
//!   `TaskCreated` command hook (appends the payload it receives on stdin to a
//!   log and writes a sentinel) and a `TaskCompleted` command hook that writes
//!   its own sentinel, prints `the suite is red` on stderr and exits 2;
//! * a loopback-only OpenAI-format provider whose turns ask for `TaskCreate`,
//!   then `TaskUpdate({"owner":"worker"})`, then
//!   `TaskUpdate({"status":"completed"})`, then answer with text;
//! * a plain `-p --output-format stream-json --verbose` run, so every tool
//!   result is read from the binary's own stdout frames.
//!
//! ## Why the env is what it is
//!
//! `TaskCreate` and its siblings are gated on `isTodoV2Enabled()`
//! (`src/utils/tasks.ts:133-139`), which a headless run turns off unless
//! `CLAUDE_CODE_ENABLE_TASKS` is truthy (`rust/tools/mod.rs:2179-2181`). The
//! assignment mailbox is gated on `isAgentSwarmsEnabled()`
//! (`rust/tools/task_store.rs:1575`), whose environment half is
//! `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS` (`rust/tools/agent_tool.rs:497-508`).
//! `CLAUDE_CODE_TASK_LIST_ID` pins the task directory and the mailbox scope, so
//! each on-disk assertion names exactly one path.
//!
//! ## Where the wiring under test lives
//!
//! `rust/main.rs:2462-2464` installs the session's hook snapshot on the tool
//! executor (`LocalTools::set_agent_hooks`), and that setter also fills
//! `TaskToolsContext::hooks` (`rust/tools/mod.rs:3385-3388`). `TaskCreate` and
//! `TaskUpdate` dispatch with that context (`rust/tools/mod.rs:3831-3840`), so
//! the store really runs `TaskCreated` before returning
//! (`rust/tools/task_store.rs:1339-1350`) and `TaskCompleted` before applying a
//! completion (`:1549-1562`). The control test removes the two hooks and shows
//! the same call then completes the task, which is what makes the refusal
//! attributable to the hook rather than to the update never working.
//!
//! ## What this fixture deliberately does not assert
//!
//! `TaskToolsContext`'s teammate fields (`agent_name`, `agent_id`, `team_name`,
//! `teammate_color`) are filled only by `LocalTools::set_team_identity`, and
//! `main.rs` never calls it, so a CLI session carries no teammate identity into
//! the task tools. That leaves the payload's `teammate_name`/`team_name`, the
//! `TaskUpdate` auto-owner and teammate hint, and the assignment's `color`
//! unreachable from this layer; the fixture tests the wired paths (sender
//! defaults to `team-lead`) and records the gap in the lane report rather than
//! pinning behaviour the binary cannot produce.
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

/// `CLAUDE_CODE_TASK_LIST_ID`: the task directory and the mailbox scope. A
/// plain identifier so the layout below is readable and `sanitize_path_component`
/// is a no-op on it.
const TASK_LIST_ID: &str = "r11-task-hooks";

/// The stderr the blocking hook answers with. `rust/hooks.rs:3588-3609` renders
/// exit 2 as `[{command}]: {stderr}`, and `task_completed_hook_message`
/// (`:574-576`) wraps that in `TaskCompleted hook feedback:\n…`.
const BLOCKING_REASON: &str = "the suite is red";

const CREATE_CALL: &str = "task-hooks-create";
const OWNER_CALL: &str = "task-hooks-owner";
const COMPLETE_CALL: &str = "task-hooks-complete";

const SUBJECT: &str = "Hooked task";
const DESCRIPTION: &str = "detail";
const OWNER: &str = "worker";
/// `write_task_assignment` falls back to this sender when the session has no
/// teammate name (`rust/tools/task_store.rs:1271-1274`).
const SENDER: &str = "team-lead";
const FINAL_TEXT: &str = "task-hooks done";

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
        .join("lane-R11-task-hooks")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// A PowerShell single-quoted literal, doubling embedded quotes. The settings
/// hook `command` is a shell line executed as
/// `powershell -NoLogo -NoProfile -NonInteractive -Command <command>`
/// (`rust/hooks.rs:279-293`).
fn shell_literal(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn hook_shell() -> &'static str {
    if cfg!(windows) { "powershell" } else { "bash" }
}

/// The `TaskCreated` hook: record the payload and write the sentinel. The
/// `[Console]::In.ReadToEnd()` idiom is the one `rust/hooks.rs:10194-10205`
/// measures for a settings hook — the hook document arrives on stdin, and the
/// writer closes the pipe after one write (`rust/hooks.rs:3051-3060`).
fn created_hook_command(root: &Path) -> String {
    let log = shell_literal(&root.join("hook-events.jsonl"));
    let sentinel = shell_literal(&root.join("task-created.sentinel"));
    if cfg!(windows) {
        format!(
            "$j=[Console]::In.ReadToEnd(); [IO.File]::AppendAllText({log}, $j + \"`n\"); [IO.File]::WriteAllText({sentinel}, 'fired')"
        )
    } else {
        format!("payload=$(cat); printf '%s\\n' \"$payload\" >> {log}; printf 'fired' > {sentinel}")
    }
}

/// The `TaskCompleted` hook: same record-then-sentinel shape, then the legacy
/// blocking exit. `exit 2` with a non-empty stderr is what
/// `rust/hooks.rs:3588-3609` turns into `HookRunOutcome::Blocking`.
fn completed_hook_command(root: &Path) -> String {
    let log = shell_literal(&root.join("hook-events.jsonl"));
    let sentinel = shell_literal(&root.join("task-completed.sentinel"));
    if cfg!(windows) {
        format!(
            "$j=[Console]::In.ReadToEnd(); [IO.File]::AppendAllText({log}, $j + \"`n\"); [IO.File]::WriteAllText({sentinel}, 'fired'); [Console]::Error.WriteLine('{BLOCKING_REASON}'); exit 2"
        )
    } else {
        format!(
            "payload=$(cat); printf '%s\\n' \"$payload\" >> {log}; printf 'fired' > {sentinel}; echo '{BLOCKING_REASON}' >&2; exit 2"
        )
    }
}

/// Write the temp project's settings. `with_hooks` selects the two task hooks;
/// the permission grant stays in both runs so the control differs only by the
/// hooks it is meant to isolate.
fn write_settings(root: &Path, with_hooks: bool) {
    let config = root.join("config");
    fs::create_dir_all(&config).unwrap();
    let mut settings = json!({
        "permissions": {
            "allow": ["TaskCreate", "TaskUpdate"],
        },
    });
    if with_hooks {
        settings["hooks"] = json!({
            "TaskCreated": [{
                "hooks": [{
                    "type": "command",
                    "command": created_hook_command(root),
                    "shell": hook_shell(),
                    "timeout": 60,
                }],
            }],
            "TaskCompleted": [{
                "hooks": [{
                    "type": "command",
                    "command": completed_hook_command(root),
                    "shell": hook_shell(),
                    "timeout": 60,
                }],
            }],
        });
    }
    fs::write(
        config.join("settings.json"),
        serde_json::to_string_pretty(&settings).unwrap(),
    )
    .unwrap();
}

/// `-p --output-format stream-json` makes the client request streaming
/// (`"stream":true` in the body). A plain JSON reply is rejected and the turn is
/// retried, which silently swallows the tool call, so every turn answers in the
/// SSE shape `tests/hook_deny_e2e.rs` uses.
fn tool_turn(id: &str, name: &str, input: &Value) -> String {
    let delta = json!({"choices":[{"delta":{"tool_calls":[{
        "index": 0,
        "id": id,
        "type": "function",
        "function": {"name": name, "arguments": input.to_string()},
    }]},"finish_reason":"tool_calls"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

fn text_turn(text: &str) -> String {
    let delta = json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]});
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

/// In-process loopback provider with a scripted turn list. Each arrival is
/// answered with the next script entry (or a text reply once the script is
/// exhausted, so a retry can never hang the fixture), and the request bodies
/// are recorded so the model-facing tool results can be asserted independently
/// of the CLI's own stdout frames.
struct Provider {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Provider {
    fn start(script: Vec<String>) -> Self {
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
                let reply = script
                    .get(turn)
                    .cloned()
                    .unwrap_or_else(|| text_turn(FINAL_TEXT));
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
/// shells the hook command needs. Everything else — provider credentials,
/// proxies, the operator's config homes — is removed.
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

fn run_cli(root: &Path, provider_url: &str, with_hooks: bool) -> Run {
    write_settings(root, with_hooks);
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
        // Both task-list id and mailbox scope (see the module docs).
        .env("CLAUDE_CODE_TASK_LIST_ID", TASK_LIST_ID)
        // `isTodoV2Enabled()`'s headless opt-in.
        .env("CLAUDE_CODE_ENABLE_TASKS", "1")
        // `isAgentSwarmsEnabled()`'s environment half.
        .env("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS", "1")
        .env("ENABLE_TOOL_SEARCH", "false")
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
            // `--tools` only names the restrictor set; `--allowed-tools` grants
            // them, exactly as `tests/live_team_fixture.rs` does for the same
            // quartet. The prompt goes last behind `--` because both flags are
            // variadic.
            "--tools",
            "TaskCreate,TaskUpdate",
            "--allowed-tools",
            "TaskCreate,TaskUpdate",
            "--output-format",
            "stream-json",
            "--verbose",
            "--",
            "create a task, assign it to worker, then complete it",
        ]);
    let mut child = command.spawn().expect("spawn codeness");
    // Drain both pipes from their own threads: the `system/init` frame carries
    // the advertised tool table, and a poll-then-read loop can deadlock on a
    // full pipe.
    let mut out = child.stdout.take().expect("stdout");
    let mut err = child.stderr.take().expect("stderr");
    let stdout_thread = thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let stderr_thread = thread::spawn(move || {
        let mut text = String::new();
        let _ = err.read_to_string(&mut text);
        text
    });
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
    let stdout = stdout_thread.join().expect("stdout reader");
    let stderr = stderr_thread.join().expect("stderr reader");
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

/// The payloads the two hooks appended, in execution order. Empty when neither
/// ran.
fn hook_events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join("hook-events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("hook log line"))
        .collect()
}

/// Every tool result the CLI sent back to the provider, in wire order. The
/// OpenAI-format adapter carries them as `role: "tool"` messages with string
/// content (`tests/hook_deny_e2e.rs` pins that shape).
fn model_visible_tool_results(bodies: &[String]) -> Vec<String> {
    bodies
        .iter()
        .filter_map(|body| serde_json::from_str::<Value>(body).ok())
        .flat_map(|request| request["messages"].as_array().cloned().unwrap_or_default())
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .collect()
}

/// `<CODENESS_CONFIG_DIR>/tasks/<task list id>/<id>.json` — `TaskStore::tasks_dir`
/// plus `sanitize_path_component` (`rust/tools/task_store.rs:114-125`,
/// `:433-444`).
fn task_file(root: &Path, id: &str) -> Value {
    let path = root
        .join("config")
        .join("tasks")
        .join(TASK_LIST_ID)
        .join(format!("{id}.json"));
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("task file {} is not JSON: {error}", path.display()))
}

/// `<CODENESS_CONFIG_DIR>/teams/<task list id>/inboxes/<owner>.json` — the
/// `getInboxPath` layout (`rust/tools/team.rs:114-124`) that
/// `TeamStore::write_to_mailbox` (`:205-239`) appends to.
fn inbox_entries(root: &Path, owner: &str) -> Vec<Value> {
    let path = root
        .join("config")
        .join("teams")
        .join(TASK_LIST_ID)
        .join("inboxes")
        .join(format!("{owner}.json"));
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("inbox {} is not JSON: {error}", path.display()))
}

/// The three tool calls every run issues, in order.
fn script() -> Vec<String> {
    vec![
        tool_turn(
            CREATE_CALL,
            "TaskCreate",
            &json!({"subject": SUBJECT, "description": DESCRIPTION}),
        ),
        tool_turn(
            OWNER_CALL,
            "TaskUpdate",
            &json!({"taskId": "1", "owner": OWNER}),
        ),
        tool_turn(
            COMPLETE_CALL,
            "TaskUpdate",
            &json!({"taskId": "1", "status": "completed"}),
        ),
        text_turn(FINAL_TEXT),
    ]
}

/// HOOKS ARE LIVE. `TaskCreate` runs the `TaskCreated` hook before it returns,
/// the owner change writes the `task_assignment` message, and the blocking
/// `TaskCompleted` hook refuses the completion: the status stays `pending`, the
/// tool result is the legacy feedback text, and that same text reaches the
/// model.
#[test]
fn task_hooks_fire_and_a_blocking_completion_refuses_through_the_cli() {
    let root = scratch("hooks");
    let provider = Provider::start(script());
    let run = run_cli(&root, &provider.url, true);
    let bodies = provider.finish();

    assert_eq!(
        run.code,
        Some(0),
        "the refused completion must still end the turn successfully\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );

    // 1. `TaskCreated` really ran, for this task, with the session identity.
    let sentinel = root.join("task-created.sentinel");
    assert!(
        sentinel.is_file(),
        "the configured TaskCreated hook must have run\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(fs::read_to_string(&sentinel).unwrap().trim(), "fired");
    let events = hook_events(&root);
    assert_eq!(
        events.len(),
        2,
        "one TaskCreated batch then one TaskCompleted batch: {events:?}"
    );
    assert_eq!(events[0]["hook_event_name"], json!("TaskCreated"));
    assert_eq!(events[0]["task_id"], json!("1"));
    assert_eq!(events[0]["task_subject"], json!(SUBJECT));
    assert_eq!(events[0]["task_description"], json!(DESCRIPTION));
    assert_eq!(
        events[0]["session_id"],
        json!(TASK_LIST_ID),
        "with no session record the payload falls back to the task list id"
    );
    assert_eq!(events[1]["hook_event_name"], json!("TaskCompleted"));
    assert_eq!(events[1]["task_id"], json!("1"));
    assert_eq!(
        events[1]["task_subject"],
        json!(SUBJECT),
        "legacy passes the pre-update task"
    );
    assert!(
        root.join("task-completed.sentinel").is_file(),
        "the blocking hook ran too; it refused rather than being skipped"
    );

    // The two calls before the completion took effect, as the binary rendered
    // them.
    let frames = frames(&run.stdout);
    assert_eq!(
        tool_result(&frames, CREATE_CALL)["content"],
        json!(format!("Task #1 created successfully: {SUBJECT}"))
    );
    assert_eq!(
        tool_result(&frames, OWNER_CALL)["content"],
        json!("Updated task #1 owner")
    );

    // 2. The completion was refused with the legacy feedback text, as a plain
    //    (non-error) tool result.
    let refused = tool_result(&frames, COMPLETE_CALL);
    assert_ne!(
        refused["is_error"],
        json!(true),
        "a refused completion is a plain tool_result, not an error: {refused}"
    );
    let text = refused["content"].as_str().unwrap_or_default();
    assert!(
        text.starts_with("TaskCompleted hook feedback:"),
        "the result must be `getTaskCompletedHookMessage`, got: {text}"
    );
    assert!(text.contains(BLOCKING_REASON), "{text}");
    let model_facing = model_visible_tool_results(&bodies);
    assert!(
        model_facing
            .iter()
            .any(|result| result.contains("TaskCompleted hook feedback:")
                && result.contains(BLOCKING_REASON)),
        "the refusal must reach the model, got: {model_facing:?}"
    );
    let task = task_file(&root, "1");
    assert_eq!(
        task["status"],
        json!("pending"),
        "a blocked completion must not change the status: {task}"
    );
    assert_eq!(
        task["owner"],
        json!(OWNER),
        "the earlier owner change is already applied: {task}"
    );

    // 3. The owner change wrote the assignment message under the temp home.
    let inbox = inbox_entries(&root, OWNER);
    assert_eq!(inbox.len(), 1, "one assignment, nothing from the refusal");
    assert_eq!(inbox[0]["from"], json!(SENDER));
    assert_eq!(inbox[0]["read"], json!(false));
    let assignment: Value =
        serde_json::from_str(inbox[0]["text"].as_str().unwrap()).expect("assignment text");
    assert_eq!(assignment["type"], json!("task_assignment"));
    assert_eq!(assignment["taskId"], json!("1"));
    assert_eq!(assignment["subject"], json!(SUBJECT));
    assert_eq!(assignment["description"], json!(DESCRIPTION));
    assert_eq!(assignment["assignedBy"], json!(SENDER));
    assert!(assignment["timestamp"].as_str().is_some());

    let result = result_frame(&frames);
    assert_eq!(result["subtype"], json!("success"), "{result}");
    assert_eq!(result["result"], json!(FINAL_TEXT), "{result}");
}

/// CONTROL. The same project, the same three calls, the hooks removed. The
/// completion now applies, no hook file is written and the assignment message
/// still lands — which is what proves the refusal above came from the
/// `TaskCompleted` hook and not from a `TaskUpdate` that never worked.
#[test]
fn control_without_the_task_hooks_completes_the_same_task() {
    let root = scratch("control");
    let provider = Provider::start(script());
    let run = run_cli(&root, &provider.url, false);
    let bodies = provider.finish();

    assert_eq!(
        run.code,
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        hook_events(&root).is_empty(),
        "no hooks were configured, so nothing may have run"
    );
    assert!(!root.join("task-created.sentinel").exists());
    assert!(!root.join("task-completed.sentinel").exists());

    let frames = frames(&run.stdout);
    assert_eq!(
        tool_result(&frames, COMPLETE_CALL)["content"],
        json!("Updated task #1 status"),
        "without the hook the transition is applied"
    );
    assert!(
        !model_visible_tool_results(&bodies)
            .iter()
            .any(|result| result.contains("hook feedback")),
        "no hook feedback text may appear when no hook is installed"
    );
    let task = task_file(&root, "1");
    assert_eq!(task["status"], json!("completed"), "{task}");
    assert_eq!(task["owner"], json!(OWNER), "{task}");

    let inbox = inbox_entries(&root, OWNER);
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    let assignment: Value = serde_json::from_str(inbox[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(assignment["type"], json!("task_assignment"));
    assert_eq!(result_frame(&frames)["subtype"], json!("success"));
}
