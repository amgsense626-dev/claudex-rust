//! CLI-level black-box coverage for the tool-pool gate landed in `e794cf4`.
//!
//! The unit tests in `rust/tools/mod.rs::tools::tests::advertised_set` call
//! `definitions_advertised_for(swarms, interactive, enable_tasks_env)` with the
//! two inputs handed to it by the test. What they cannot show is that the CLI
//! actually derives those inputs from the real invocation: that `-p` reaches the
//! pool as non-interactive, that `CLAUDE_CODE_ENABLE_TASKS` and
//! `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS` reach it through the process
//! environment, and that `--tools` filters the already-gated pool instead of
//! aborting on an unknown name.
//!
//! Every case here therefore spawns the built binary and reads the `tools` array
//! out of the request body an in-process mock provider receives: what the model
//! is offered, with nothing between it and the assertion but the provider
//! encoder.
//!
//! The spec is legacy measured under bun (task table; `src/tools.ts:218-220`,
//! `src/utils/tasks.ts:133-139`, `TodoWriteTool.ts:52-54`, `src/tools.ts:228-230`
//! + `src/utils/agentSwarmsEnabled.ts:24-43`, `SendMessageTool.ts:535-537`; and
//! `src/main.tsx:994` + `permissionSetup.ts:902-909` for `--tools`).
//!
//! | invocation                                    | Task quartet | TodoWrite | team trio |
//! |-----------------------------------------------|--------------|-----------|-----------|
//! | interactive (`--input-format stream-json`)    | IN           | OUT       | OUT       |
//! | `-p`                                          | OUT          | IN        | OUT       |
//! | `-p` + `CLAUDE_CODE_ENABLE_TASKS=1`           | IN           | OUT       | OUT       |
//! | `-p` + `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS` | OUT          | IN        | IN        |
//!
//! `env_clear()` is not decoration: `is_ant_user()` (`rust/skills.rs:1553`) also
//! opens the swarms gate on `USER_TYPE=ant`, so a machine that sets it would
//! otherwise turn the two trio-OFF cells green for the wrong reason.

use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// The full built-in table `definitions()` is contracted to return
/// (`rust/tools/mod.rs`, `advertised_set::ALL_ADVERTISED`), in declaration
/// order. Every expected set below is derived from this one list, so a tool
/// added to the table moves all cells at once rather than silently dropping out
/// of a hand-copied literal.
const FULL_TABLE: [&str; 28] = [
    "Agent",
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "Bash",
    "PowerShell",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "Skill",
    "TaskOutput",
    "TaskStop",
    "Config",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "EnterWorktree",
    "ExitWorktree",
    "SendMessage",
    "TeamCreate",
    "TeamDelete",
];

/// The four task-CRUD tools (`src/tools.ts:218-220`).
const TASK_QUARTET: [&str; 4] = ["TaskCreate", "TaskGet", "TaskUpdate", "TaskList"];
/// `TodoWrite`, the v1 todo tool: the exact complement of the quartet
/// (`TodoWriteTool.ts:52-54`, `isEnabled() { return !isTodoV2Enabled() }`).
const TODO_WRITE: &str = "TodoWrite";
/// The swarm-gated trio. `SendMessage` is in the *candidate* pool regardless,
/// but `SendMessageTool.ts:535-537` gates it out of what is advertised.
const TEAM_TRIO: [&str; 3] = ["TeamCreate", "TeamDelete", "SendMessage"];

/// The two tools legacy's `getAllBaseTools()` builds inline — `Config` behind
/// `USER_TYPE === 'ant'` (`src/tools.ts:214`) and `PowerShell` behind
/// `isPowerShellToolEnabled()` (`src/tools.ts:242`,
/// `src/utils/shell/shellToolUtils.ts:17-22`). Both are list-building spreads,
/// not `isEnabled()` gates, so they leave the *candidate* pool too.
///
/// `cli()` calls `env_clear()` and re-exports only `PATH`/`SystemRoot`/`WINDIR`/
/// `TEMP`/`TMP` plus its own list (`:220-236`), so neither `USER_TYPE` nor
/// `CLAUDE_CODE_USE_POWERSHELL_TOOL` can reach the spawned binary: for this
/// fixture both gates are **deterministically off** in every cell, on every
/// host, and these two names are therefore always absent from what is advertised.
const ALWAYS_GATED_OFF: [&str; 2] = ["Config", "PowerShell"];

/// Two name lists as one, so expected sets stay composed from the named groups
/// instead of re-typed literals.
fn union<'a>(a: &'a [&'a str], b: &'a [&'a str]) -> Vec<&'a str> {
    a.iter().copied().chain(b.iter().copied()).collect()
}

/// The full table minus `excluded` and minus [`ALWAYS_GATED_OFF`], plus
/// `included`, as a set — so the comparison against the observed (sorted)
/// request array is order-free.
fn pool(excluded: &[&str], included: &[&str]) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = FULL_TABLE
        .iter()
        .map(|name| (*name).to_owned())
        .filter(|name| {
            !excluded.iter().any(|drop| *drop == name.as_str())
                && !ALWAYS_GATED_OFF.contains(&name.as_str())
        })
        .collect();
    for name in included {
        set.insert((*name).to_owned());
    }
    set
}

/// The headless default: TodoWrite world, no teams.
fn headless_default_pool() -> BTreeSet<String> {
    pool(&union(&TASK_QUARTET, &TEAM_TRIO), &[])
}

fn accept(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                return socket;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    panic!("fixture: no request reached the mock provider");
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("fixture accept: {error}"),
        }
    }
}

fn read_request(socket: &mut TcpStream) -> Value {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).unwrap();
        assert!(count > 0, "fixture: request ended before headers");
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
        assert!(count > 0, "fixture: request body truncated");
        data.extend_from_slice(&chunk[..count]);
    }
    serde_json::from_slice(&data[header_end..header_end + length]).unwrap()
}

fn reply(socket: &mut TcpStream, body: &str, sse: bool) {
    let kind = if sse {
        "text/event-stream"
    } else {
        "application/json"
    };
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    socket.flush().unwrap();
}

fn body(text: &str, sse: bool) -> String {
    if sse {
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]})
        )
    } else {
        json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
    }
}

/// One mock provider answering `turns` requests, capturing each body.
fn provider(
    turns: usize,
    sse: bool,
) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..turns {
            let mut socket = accept(&listener);
            requests.push(read_request(&mut socket));
            reply(&mut socket, &body("pool probe done", sse), sse);
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

/// Spawn the CLI against `url` with a fully cleared environment. The pool is
/// env-driven, so anything inherited from this machine is a confound.
fn cli(
    dir: &std::path::Path,
    url: &str,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: &str,
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("LOCALAPPDATA", dir.join("home"))
        .env("APPDATA", dir.join("home"))
        .env("CODENESS_API_KEY", "fixture")
        .env("API_TIMEOUT_MS", "8000")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// The advertised names in one captured request body, in the wire format this
/// fixture drives (`tools[].function.name`, as `cli_fixture.rs` asserts).
///
/// A body with **no** `tools` key reads as "nothing advertised": measured here,
/// the provider encoder omits the key entirely when the pool intersects away,
/// rather than sending `"tools": []`. The other cells in this file each expect
/// ~27 names, so a key that went missing by accident fails there loudly; only
/// the empty-pool case can satisfy this branch.
fn advertised(request: &Value) -> BTreeSet<String> {
    let Some(tools) = request["tools"].as_array() else {
        assert!(
            request.get("tools").is_none(),
            "present-but-not-an-array tools field: {}",
            request["tools"]
        );
        return BTreeSet::new();
    };
    tools
        .iter()
        .map(|tool| {
            tool["function"]["name"]
                .as_str()
                .or_else(|| tool["name"].as_str())
                .unwrap_or_else(|| panic!("tool entry has no name: {tool}"))
                .to_owned()
        })
        .collect()
}

fn assert_pool(got: &BTreeSet<String>, expected: &BTreeSet<String>, cell: &str) {
    let missing: Vec<&str> = expected
        .iter()
        .filter(|name| !got.contains(*name))
        .map(String::as_str)
        .collect();
    let extra: Vec<&str> = got
        .iter()
        .filter(|name| !expected.contains(*name))
        .map(String::as_str)
        .collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "{cell}: missing {missing:?}, unexpected {extra:?}\ngot = {got:?}"
    );
}

fn captured(rx: mpsc::Receiver<Vec<Value>>, handle: thread::JoinHandle<()>) -> Vec<Value> {
    let requests = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    requests
}

/// A single-request `-p` run, returning what the provider was shown.
fn headless_pool(dir: &std::path::Path, env: &[(&str, &str)], extra: &[&str]) -> BTreeSet<String> {
    let mut args = vec!["-p"];
    args.extend(extra.iter().copied());
    args.extend(["--", "hi"]);
    let (url, rx, handle) = provider(1, false);
    let output = cli(dir, &url, &args, env, "");
    assert!(
        output.status.success(),
        "stderr = {}\nstdout = {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    advertised(&captured(rx, handle)[0])
}

/// Cell 2 of the table: a plain `-p` run is non-interactive, so
/// `isTodoV2Enabled()` is false: the four task-CRUD tools are gone and
/// `TodoWrite` is the only one of the pair that remains. With no teams opt-in
/// the trio is gone too.
#[test]
fn headless_p_advertises_todo_write_and_drops_the_quartet_and_trio() {
    let dir = tempfile::tempdir().unwrap();
    let got = headless_pool(dir.path(), &[], &[]);
    assert_pool(&got, &headless_default_pool(), "`-p` (no opt-ins)");
    for name in TASK_QUARTET {
        assert!(!got.contains(name), "{name} must not reach a headless run");
    }
    for name in TEAM_TRIO {
        assert!(
            !got.contains(name),
            "{name} must not reach a swarms-off run"
        );
    }
    assert!(
        got.contains(TODO_WRITE),
        "the headless pool must be the TodoWrite world"
    );
    // `TaskOutput`/`TaskStop` are background-task tools, not task-CRUD: the gate
    // takes the quartet and leaves these two alone.
    assert!(got.contains("TaskOutput") && got.contains("TaskStop"));
}

/// Cell 3: `CLAUDE_CODE_ENABLE_TASKS=1` moves a headless run into the Task
/// world (the env check precedes the interactivity check in
/// `isTodoV2Enabled()`), and because the two halves are complementary the same
/// flag evicts `TodoWrite`.
#[test]
fn headless_p_with_enable_tasks_env_swaps_todo_write_for_the_quartet() {
    let dir = tempfile::tempdir().unwrap();
    let got = headless_pool(dir.path(), &[("CLAUDE_CODE_ENABLE_TASKS", "1")], &[]);
    assert_pool(
        &got,
        &pool(&union(&[TODO_WRITE], &TEAM_TRIO), &TASK_QUARTET),
        "`-p` + CLAUDE_CODE_ENABLE_TASKS=1",
    );
    for name in TASK_QUARTET {
        assert!(got.contains(name), "{name} must return via the env gate");
    }
    assert!(
        !got.contains(TODO_WRITE),
        "TodoWrite is the complement of the task world, so it must leave"
    );
}

/// A falsey `CLAUDE_CODE_ENABLE_TASKS` is not "unset-but-present": `isEnvTruthy`
/// is an allowlist (`envUtils.ts:32-37`), so `0` keeps the run in the TodoWrite
/// world exactly like cell 2.
#[test]
fn headless_p_with_falsey_enable_tasks_env_stays_in_the_todo_write_world() {
    let dir = tempfile::tempdir().unwrap();
    let got = headless_pool(dir.path(), &[("CLAUDE_CODE_ENABLE_TASKS", "0")], &[]);
    assert_pool(
        &got,
        &headless_default_pool(),
        "`-p` + CLAUDE_CODE_ENABLE_TASKS=0",
    );
}

/// Cell 4: `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` opens only the swarms axis.
/// It brings back all three, `TeamCreate`, `TeamDelete` and `SendMessage`, and
/// must not disturb the mode axis: the quartet is still out and `TodoWrite`
/// still in.
#[test]
fn headless_p_with_agent_teams_env_adds_the_trio_and_keeps_the_mode_axis() {
    let dir = tempfile::tempdir().unwrap();
    let got = headless_pool(
        dir.path(),
        &[("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS", "1")],
        &[],
    );
    assert_pool(
        &got,
        &pool(&TASK_QUARTET, &TEAM_TRIO),
        "`-p` + CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1",
    );
    for name in TEAM_TRIO {
        assert!(
            got.contains(name),
            "{name} must reach the model with teams on"
        );
    }
    assert!(
        got.contains(TODO_WRITE) && !got.contains("TaskCreate"),
        "the teams flag drives the swarms axis only"
    );
}

/// The two axes are independent, which only shows when both are on: the widest
/// pool the CLI can produce is the whole table minus `TodoWrite` and minus
/// [`ALWAYS_GATED_OFF`], never all 28, because legacy always lives in exactly
/// one of the two todo worlds and because `Config`/`PowerShell` are off in every
/// cell this fixture can spawn (see [`ALWAYS_GATED_OFF`] for why the gates are
/// deterministic here).
#[test]
fn headless_p_with_both_opt_ins_reaches_the_widest_pool_and_still_drops_todo_write() {
    let dir = tempfile::tempdir().unwrap();
    let got = headless_pool(
        dir.path(),
        &[
            ("CLAUDE_CODE_ENABLE_TASKS", "true"),
            ("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS", "on"),
        ],
        &[],
    );
    assert_pool(&got, &pool(&[TODO_WRITE], &[]), "`-p` + both env opt-ins");
    assert_eq!(got.len(), FULL_TABLE.len() - 1 - ALWAYS_GATED_OFF.len());
}

/// Cell 1: the interactive pool. `-p` is the only thing that sets
/// `Options::print`, and the TUI branch needs a real terminal, so this is the
/// one headless-spawnable route that reaches the CLI with `print == false` and
/// therefore `interactive == true` at `rust/main.rs:2732`:
/// `--input-format stream-json` with piped stdin (`rust/main.rs:494`).
///
/// This is the cell the unit tests model by passing `true` as an argument; here
/// the CLI has to derive it.
#[test]
fn interactive_stream_input_run_advertises_the_quartet_and_drops_todo_write() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = provider(1, true);
    let output = cli(
        dir.path(),
        &url,
        &[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--no-session-persistence",
        ],
        &[],
        "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
    );
    assert!(
        output.status.success(),
        "stderr = {}\nstdout = {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let got = advertised(&captured(rx, handle)[0]);
    assert_pool(
        &got,
        &pool(&union(&[TODO_WRITE], &TEAM_TRIO), &TASK_QUARTET),
        "interactive (no -p)",
    );
    for name in TASK_QUARTET {
        assert!(
            got.contains(name),
            "{name} is a task tool of an interactive session"
        );
    }
    assert!(!got.contains(TODO_WRITE));
    for name in TEAM_TRIO {
        assert!(!got.contains(name), "{name} needs an explicit opt-in");
    }
}

/// The second half of `e794cf4`: `--tools` is a restrictor, never a validator.
/// Legacy declares the option with no `argParser` (`src/main.tsx:994`) and its
/// only consumer deny-expands `allToolNames \ baseToolsSet`
/// (`permissionSetup.ts:902-909`), so a name that matches nothing is silently
/// ignored. The run must succeed and advertise the intersection that survived.
#[test]
fn tools_flag_with_an_unknown_name_does_not_abort_and_advertises_the_intersection() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = provider(1, false);
    let output = cli(
        dir.path(),
        &url,
        &["-p", "--tools", "NotARealTool,Read", "--", "hi"],
        &[],
        "",
    );
    assert!(
        output.status.success(),
        "exit = {:?}\nstderr = {}\nstdout = {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("unknown") && !stderr.contains("unavailable"),
        "legacy never rejects a `--tools` name, so no such diagnostic may appear: {stderr}"
    );
    let request = captured(rx, handle).remove(0);
    let names: Vec<&str> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["Read"],
        "the unknown name is ignored and only the survivor is advertised"
    );
}

/// The interaction the removed `bail!` made impossible: naming a tool that is
/// gated out of *this session's* pool must not abort either. `TaskCreate` is a
/// real tool that a headless run simply does not have, so `--tools
/// TaskCreate,Read` narrows to `Read` and the run proceeds. The same flag
/// interactively keeps both, which is what makes the headless narrowing a pool
/// effect rather than a name check.
#[test]
fn tools_flag_naming_a_task_tool_in_a_headless_run_does_not_abort() {
    let dir = tempfile::tempdir().unwrap();
    let got = headless_pool(dir.path(), &[], &["--tools", "TaskCreate,Read"]);
    assert_eq!(
        got,
        ["Read".to_owned()].into_iter().collect::<BTreeSet<_>>(),
        "TaskCreate is gated out of the headless pool, so it cannot survive the intersection"
    );

    let (url, rx, handle) = provider(1, true);
    let output = cli(
        dir.path(),
        &url,
        &[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--no-session-persistence",
            "--tools",
            "TaskCreate,Read",
        ],
        &[],
        "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
    );
    assert!(
        output.status.success(),
        "stderr = {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let got = advertised(&captured(rx, handle)[0]);
    assert_eq!(
        got,
        ["Read".to_owned(), "TaskCreate".to_owned()]
            .into_iter()
            .collect::<BTreeSet<_>>(),
        "the identical flag keeps both interactively"
    );
}

/// An unknown name alone leaves nothing to advertise: legacy's silent ignore
/// means the request still goes out with an empty tool list, not an error.
#[test]
fn tools_flag_with_only_an_unknown_name_proceeds_with_an_empty_pool() {
    let dir = tempfile::tempdir().unwrap();
    let got = headless_pool(dir.path(), &[], &["--tools", "NotARealTool"]);
    assert!(
        got.is_empty(),
        "the whole pool intersected away, and the run still talked to the provider: {got:?}"
    );
}
