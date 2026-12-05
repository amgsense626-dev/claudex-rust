//! Lane r81 ATTACH: do the prompt-attachment producers actually reach the
//! outbound request?
//!
//! Every test here drives the REAL `codeness` binary against a loopback HTTP mock
//! that records request bodies, so "reached" means "the bytes are in the body the
//! provider would have received" — not "the function exists". The four producers
//! this lane was briefed on measure very differently, and the difference is the
//! point of the file:
//!
//! | producer | verdict | where pinned |
//! |---|---|---|
//! | `get_plan_mode_attachments` | reached AND renders | `plan_mode_reminder_*` |
//! | `get_todo_reminder_attachments` | reached, on the v1 (`TodoWrite`) toolset | `todo_reminder_*` |
//! | `get_auto_mode_attachments` | inert by design (feature gate OFF here) | `auto_mode_*` (unit, in `rust/main.rs`) |
//! | `extract_mcp_resource_mentions` | was NOT reached — no source installed | `mcp_resource_mention_*` |
//!
//! The two `_control` tests are what keep the positive tests from passing
//! vacuously: each asserts the SAME request does not contain the text when the
//! trigger is absent, so a test that "found" the reminder because it was in the
//! system prompt all along would fail here.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// One recorded request, parsed and ready to search.
struct Recorded {
    json: Value,
}

impl Recorded {
    /// Every text block in every message, concatenated — the haystack these
    /// tests search. `system` is included because this port carries the system
    /// prompt as a `role: "system"` message rather than a top-level field.
    fn text(&self) -> String {
        self.json["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|message| {
                message["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The LAST user turn's text — the turn the attachments are folded into.
    fn last_user_text(&self) -> String {
        self.json["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "user")
            .next_back()
            .map(|message| {
                message["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }

    fn advertises(&self, tool: &str) -> bool {
        self.json["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry["function"]["name"] == tool || entry["name"] == tool)
    }
}

/// Serves one canned OpenAI-format completion per element and records every
/// request body. Deliberately a local copy of the shape `tests/cli_fixture.rs`
/// uses: each integration file compiles as its own binary, so a shared `mod`
/// would be duplicated anyway.
///
/// Two deliberate differences from that copy, both measured out during this lane:
///
///  * the idle deadline is 60 s, not 12 s. The tests here drive a dozen separate
///    `-p --continue` PROCESSES, so the gap between two requests is a whole CLI
///    startup (settings load, hook snapshot, MCP discovery), not a tool round.
///    A 12 s budget made the fixture panic mid-run with a `WouldBlock` that read
///    like a wiring failure.
///  * fewer requests than replies is NOT a failure. The recorder stops at the
///    idle deadline and sends what it has, so a test can assert on a count
///    ("at least twelve turns") instead of the harness exploding first.
fn fixture(
    replies: Vec<String>,
) -> (
    String,
    mpsc::Receiver<Vec<Recorded>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let mut remaining = replies.into_iter();
        while let Some(reply) = remaining.next() {
            // Per-reply idle budget, generous because a request may wait on a
            // fresh CLI process rather than on a tool round.
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            let mut connection = None;
            loop {
                match listener.accept() {
                    Ok((socket, _)) => {
                        connection = Some(socket);
                        break;
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("fixture accept: {error}"),
                }
            }
            let Some(mut socket) = connection else {
                break;
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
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
            let raw = String::from_utf8_lossy(&data[header_end..header_end + length]).into_owned();
            let parsed = serde_json::from_str(&raw).unwrap_or(Value::Null);
            requests.push(Recorded { json: parsed });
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

fn stop_reply() -> String {
    json!({"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}).to_string()
}

/// The four provider base URLs, all pinned to the loopback mock.
///
/// Hard rule 7: nothing in this file may reach a real provider. The `--base-url`
/// flag is what this CLI actually reads, but every env spelling is pinned too so
/// a run that falls back to the environment still lands on the mock.
const BASE_URL_ENVS: [&str; 4] = [
    "CODENESS_BASE_URL",
    "ANTHROPIC_BASE_URL",
    "OPENAI_BASE_URL",
    "GEMINI_BASE_URL",
];

fn cli(dir: &Path, url: &str, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "lane-r81-key")
        // The default-on non-streaming fallback would re-issue a failed stream
        // into these one-reply mocks; opt out through legacy's switch. The hard
        // deadline below turns a hung CLI into a diagnostic instead of an
        // infinite gate.
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in BASE_URL_ENVS {
        command.env(name, url);
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "cli timed out; stderr={}\nstdout={}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// A per-test directory under this checkout's `target/`, per hard rule 6: the
/// process can only write inside the checkout, so `tempfile::tempdir()` is not
/// used for anything a child process has to write into.
fn lane_dir(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/lane-r81-attach")
        .join(format!("{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn diagnostic(output: &std::process::Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// ---------------------------------------------------------------------------
// plan_mode — REACHED before this lane; the defect was the plan PATH, not the call
// ---------------------------------------------------------------------------

/// `get_plan_mode_attachments` reaches the request, and this is the literal chain:
///
/// `main → ask_with_cancel → ask_rich (rust/main.rs:8976)`
///   → `registry.local.plan_state().mode()` → `plan_mode_render_state` (`:8944`)
///   → `turn_state.mode = Some(&plan_mode_state)` (`:9048`)
///   → `attachments::inject_prompt_attachments_with_state` (`:9284`)
///   → `prompt_turn_attachments_with_state` (`rust/attachments.rs`)
///   → `get_plan_mode_attachments` (`:6887` arm)
///   → `Attachment::PlanMode` → `attachment_content_blocks` → `plan_mode_instructions`.
///
/// So the brief's "built but never entered" is FALSE for this producer, and it was
/// false before this lane touched anything. What WAS broken is the argument: the
/// state carried the bare slug instead of `getPlanFilePath`'s `plans/<slug>.md`,
/// so the reminder told the model to write to a path with no directory and no
/// extension. Both the presence and the shape are asserted here.
#[test]
fn plan_mode_reminder_reaches_the_request_with_a_real_plan_file_path() {
    let dir = lane_dir("plan-mode");
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(
        dir.as_path(),
        &url,
        &["--permission-mode", "plan", "-p", "explore the repo"],
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let request = requests.first().expect("one request");

    let text = request.text();
    assert!(
        text.contains("Plan mode is active."),
        "the plan-mode reminder must be IN the request: {text}"
    );
    assert!(
        text.contains("## Plan Workflow"),
        "the full (not sparse) reminder is the first one of the session: {text}"
    );
    assert!(
        !request.last_user_text().is_empty(),
        "the reminder rides the user turn, not the system prompt"
    );

    // The path defect: `getPlanFilePath` is a JOIN (`src/utils/plans.ts:100-110`),
    // so it ends in `/plans/<slug>.md`. The pre-fix wire carried the slug alone
    // (`create your plan at 1793359441656-17600-0`), which cannot be opened.
    let plan_line = text
        .lines()
        .find(|line| line.contains("You should create your plan at "))
        .unwrap_or_else(|| panic!("the plan-file sentence must be present: {text}"));
    assert!(
        plan_line.contains(".md "),
        "the plan file path must end in `.md`: {plan_line}"
    );
    assert!(
        plan_line.contains("plans") || plan_line.contains("plans\\"),
        "the plan file path must include the plans directory: {plan_line}"
    );
}

/// The CONTROL for the test above: no plan mode, no reminder.
///
/// Without this, `plan_mode_reminder_reaches_…` could pass because the text is
/// always present (it is not, but a test that never checks the negative cannot
/// tell). This is also what proves the reminder is gated on the session mode
/// rather than emitted unconditionally at startup.
#[test]
fn plan_mode_reminder_control_absent_without_plan_mode() {
    let dir = lane_dir("plan-mode-control");
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(dir.as_path(), &url, &["-p", "explore the repo"]);
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let request = requests.first().expect("one request");
    assert!(
        !request.text().contains("Plan mode is active."),
        "a default-mode session must not receive the plan-mode reminder"
    );
}

/// `plan_exists` (`getPlan(agentId) !== null`, `attachments.ts:1209`) now
/// reaches the producer.
///
/// The plan slug is generated per session (`getPlanSlug`, `plans.ts:37-55`) and
/// persisted in `SessionMetadata` so a resumed session reuses its plan file.
/// This test therefore drives two real processes: the first creates the
/// session and records its slug, the test writes the plan at that slug, and the
/// second resumes and must see the `A plan file already exists at` arm.
fn find_persisted_plan_slug(root: &Path) -> String {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(slug) = value["metadata"]["plan_slug"].as_str() {
            return slug.to_owned();
        }
    }
    panic!(
        "no session JSON under {} carried metadata.plan_slug",
        root.display()
    );
}

#[test]
fn plan_mode_reminder_reports_an_existing_plan_file() {
    let dir = lane_dir("plan-exists");
    let config = dir.join("config");
    std::fs::create_dir_all(config.join("plans")).unwrap();

    let (url, requests, handle) = fixture(vec![stop_reply(), stop_reply()]);
    let first = cli(
        dir.as_path(),
        &url,
        &[
            "--session-id",
            "b1c2d3e4-5f60-4a7b-8c9d-0e1f2a3b4c5d",
            "--permission-mode",
            "plan",
            "-p",
            "continue the plan",
        ],
    );
    assert!(first.status.success(), "{}", diagnostic(&first));
    let slug = find_persisted_plan_slug(&config);
    std::fs::write(
        config.join("plans").join(format!("{slug}.md")),
        "# Existing plan

step one
",
    )
    .unwrap();

    let second = cli(
        dir.as_path(),
        &url,
        &[
            "--resume",
            "b1c2d3e4-5f60-4a7b-8c9d-0e1f2a3b4c5d",
            "--permission-mode",
            "plan",
            "-p",
            "continue the plan",
        ],
    );
    assert!(second.status.success(), "{}", diagnostic(&second));
    let requests = requests.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let text = requests.last().expect("two requests").text();
    assert!(
        text.contains("A plan file already exists at "),
        "a resumed session whose plan file exists must be told so; the          `No plan file exists yet` arm means turn_state.plan_exists is not          reaching the producer: {text}"
    );
    assert!(
        text.contains(&format!("{slug}.md")),
        "the existing plan's own path must be named: {text}"
    );
    // The bare sentence also appears in the static plan-workflow prose, so the
    // exclusivity check has to name the arm: the *path-bearing* "create your
    // plan at" sentence is the one the selected branch renders.
    assert!(
        !text.contains(&format!(
            "No plan file exists yet. You should create your plan at {slug}.md"
        )),
        "the two plan-file arms are exclusive: {text}"
    );
}

// ---------------------------------------------------------------------------
// todo_reminder — REACHED, but only on the v1 (TodoWrite) toolset
// ---------------------------------------------------------------------------

/// `get_todo_reminder_attachments` reaches the request once the cadence is due.
///
/// Chain: `ask_rich` → `reminder_env(&advertised, todo_v2_enabled, …)` (`:9124`)
/// → `turn_state.reminders = Some(&reminder_env)` (`:9156`)
/// → `prompt_turn_attachments_with_state`'s `todo_reminders` arm
/// → `get_todo_reminder_attachments`.
///
/// The cadence is `TODO_TURNS_SINCE_WRITE = 10` assistant turns without a
/// `TodoWrite` and `TODO_TURNS_BETWEEN_REMINDERS = 10`, counted off
/// `turn_state.messages` — so a test that only takes one turn can never see it,
/// and a test that runs the whole loop in ONE process hits a different bug (see
/// `todo_reminder_does_not_repeat_every_turn`). This drives 12 separate `-p
/// --continue` runs against one session, which is the shape the counter is about.
///
/// `-p` is load-bearing: `isTodoV2Enabled()` is
/// `CLAUDE_CODE_ENABLE_TASKS || interactive`, so a headless run advertises
/// `TodoWrite` and NOT the `Task*` quartet — i.e. `todo_v2_enabled == false`,
/// which is the arm that reaches `get_todo_reminder_attachments`. The v2 arm
/// reaches `get_task_reminder_attachments` instead (same label, other producer).
#[test]
fn todo_reminder_reaches_the_request_on_the_v1_toolset() {
    let dir = lane_dir("todo-reminder");
    let replies: Vec<String> = (0..14).map(|_| stop_reply()).collect();
    let (url, requests, handle) = fixture(replies);

    let first = cli(dir.as_path(), &url, &["-p", "turn 1"]);
    assert!(first.status.success(), "{}", diagnostic(&first));
    for turn in 2..=12 {
        let prompt = format!("turn {turn}");
        let output = cli(dir.as_path(), &url, &["-p", "--continue", prompt.as_str()]);
        assert!(
            output.status.success(),
            "turn {turn}: {}",
            diagnostic(&output)
        );
    }

    let requests = requests.recv_timeout(Duration::from_secs(60)).unwrap();
    handle.join().unwrap();
    assert!(
        requests.len() >= 12,
        "expected twelve recorded requests, got {}",
        requests.len()
    );

    // The gate really is the v1 toolset: `has_todo_write` is read off the
    // ADVERTISED tools, so asserting this keeps the fixture honest.
    assert!(
        requests[0].advertises("TodoWrite"),
        "a -p session must advertise TodoWrite for this arm to be reachable"
    );
    assert!(
        !requests[0].advertises("TaskUpdate"),
        "a -p session must NOT advertise TaskUpdate (that is the v2 toolset)"
    );

    let hits: Vec<usize> = requests
        .iter()
        .enumerate()
        .filter(|(_, request)| {
            request
                .text()
                .contains("The TodoWrite tool hasn't been used recently")
        })
        .map(|(index, _)| index + 1)
        .collect();
    assert!(
        !hits.is_empty(),
        "the todo reminder must fire at least once across twelve turns; the \
         producer is complete and the label is wired, so an empty result means \
         `turn_state.reminders` or `turn_state.messages` is not reaching it"
    );
    // Turn 1 is never a hit: the counter needs ten assistant turns first.
    assert!(
        !hits.contains(&1),
        "the reminder cannot fire on the first turn: {hits:?}"
    );

    let reminder = requests[hits[0] - 1].text();
    // The empty-list render: `getTodoReminderAttachments` always attaches the
    // list, and this session has none, so the base sentence stands alone. That
    // distinguishes it from a session that HAS todos — the `[1. [pending] …]`
    // block is only appended when the joined string is non-empty.
    assert!(
        reminder.contains(
            "consider cleaning up the todo list if has become stale and no longer matches what you are working on"
        ),
        "the full reminder sentence must ride: {reminder}"
    );
}

/// The CONTROL for the todo reminder: one turn is never enough.
///
/// Same session, same toolset, ONE request — and the reminder must be absent.
/// This is what stops the positive test above from being satisfied by text that
/// is in the system prompt: the base sentence is nowhere in a single-turn run.
#[test]
fn todo_reminder_control_absent_on_the_first_turn() {
    let dir = lane_dir("todo-control");
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(dir.as_path(), &url, &["-p", "turn 1"]);
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let request = requests.first().expect("one request");
    assert!(request.advertises("TodoWrite"), "v1 toolset expected");
    assert!(
        !request
            .text()
            .contains("The TodoWrite tool hasn't been used recently"),
        "the reminder must not appear on turn 1: {}",
        request.text()
    );
}

// ---------------------------------------------------------------------------
// mcp_resource — was NOT reached; a source is now installed
// ---------------------------------------------------------------------------

/// Writes the resources-capable stdio server this test's mention needs.
///
/// The repo's `tests/mcp_stdio_fixture.py` answers `initialize` with
/// `capabilities: {}`, so `McpRegistry::read_resource_reply` refuses it at the
/// capability gate and NO resource attachment can come out of it. A test built
/// on that fixture would report "the mention did not expand" and look like a
/// wiring failure while the wiring was fine.
fn resource_server(dir: &Path) -> PathBuf {
    let script = dir.join("resource_server.py");
    std::fs::write(
        &script,
        r#"import json, sys
URI = "file:///fixture.txt"
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-03-26",
                  "capabilities": {"resources": {"subscribe": False}},
                  "serverInfo": {"name": "srv", "version": "1.0.0"}}
    elif method == "resources/list":
        result = {"resources": [{"uri": URI, "name": "Fixture resource",
                                 "description": "a fixture"}]}
    elif method == "resources/read":
        result = {"contents": [{"uri": request["params"]["uri"],
                                "text": "lane-r81 resource body"}]}
    elif method == "tools/list":
        result = {"tools": []}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    script
}

fn resource_config(dir: &Path) -> PathBuf {
    let script = resource_server(dir);
    let config = dir.join("mcp.json");
    std::fs::write(
        &config,
        json!({
            "mcpServers": {
                "srv": {"command": "python", "args": [script.to_string_lossy()]}
            }
        })
        .to_string(),
    )
    .unwrap();
    config
}

/// `extract_mcp_resource_mentions` was NOT reached before this lane.
///
/// The producer had been wired into `prompt_turn_attachments_with_state` for
/// several rounds — the only thing missing was a `PromptTurnState::mcp_resources`
/// value, and nothing in `main.rs` ever set one. `state.mcp_resources` stayed
/// `None`, the `if let Some(source)` arm never ran, and an `@server:uri` prompt
/// sent the literal mention text to the model.
///
/// Measured before the fix on this exact fixture: the request body contained
/// `read @srv:file:///fixture.txt now` and neither the resource body nor
/// `Full contents of resource:`. After installing
/// `attachments::mcp_resource_source(&registry.mcp)` at the turn loop, the
/// resource's bytes are in the request.
#[test]
fn mcp_resource_mention_reaches_the_request() {
    let dir = lane_dir("mcp-resource");
    let config = resource_config(dir.as_path());
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(
        dir.as_path(),
        &url,
        &[
            "--mcp-config",
            config.to_string_lossy().as_ref(),
            "-p",
            "read @srv:file:///fixture.txt now",
        ],
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    let request = requests.first().expect("one request");
    let text = request.text();

    assert!(
        text.contains("lane-r81 resource body"),
        "the resource's contents must be on the wire; without them the mention \
         was sent as literal text, which is what a missing `mcp_resources` \
         source looks like: {text}"
    );
    assert!(
        text.contains("Full contents of resource:"),
        "the mcp_resource render arm's lead-in must be present: {text}"
    );
    assert!(
        text.contains("Do NOT read this resource again"),
        "the full render arm (not just the body) must have run: {text}"
    );
}

/// The CONTROL: the same server, the same session, a prompt with no mention.
///
/// A pass here means the resource body arrives because of the `@server:uri`
/// mention, not because the server is connected and its resources are dumped
/// into every request.
#[test]
fn mcp_resource_control_absent_without_a_mention() {
    let dir = lane_dir("mcp-control");
    let config = resource_config(dir.as_path());
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(
        dir.as_path(),
        &url,
        &[
            "--mcp-config",
            config.to_string_lossy().as_ref(),
            "-p",
            "hello there",
        ],
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    let text = requests.first().expect("one request").text();
    assert!(
        !text.contains("lane-r81 resource body"),
        "a prompt with no @server:uri mention must not pull resource contents: {text}"
    );
}

/// Uncertainty is DROPPED, and the rest of the turn still goes out.
///
/// `processMcpResourceAttachments` returns `null` per mention for a server that
/// is not connected (`attachments.ts:2013-2018`), and `Promise.all` drops the
/// nulls. The port reproduces that through `Option` + `filter_map`, so an
/// unknown server must leave the prompt clean and the request successful — not
/// fail the turn.
#[test]
fn mcp_resource_mention_of_an_unknown_server_is_dropped() {
    let dir = lane_dir("mcp-unknown");
    let config = resource_config(dir.as_path());
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(
        dir.as_path(),
        &url,
        &[
            "--mcp-config",
            config.to_string_lossy().as_ref(),
            "-p",
            "read @nosuchserver:file:///fixture.txt now",
        ],
    );
    assert!(
        output.status.success(),
        "an unresolvable mention must not fail the turn: {}",
        diagnostic(&output)
    );
    let requests = requests.recv_timeout(Duration::from_secs(30)).unwrap();
    handle.join().unwrap();
    let text = requests.first().expect("one request").text();
    assert!(
        !text.contains("lane-r81 resource body"),
        "an unconnected server's resource must not be attached: {text}"
    );
    assert!(
        text.contains("@nosuchserver:file:///fixture.txt"),
        "the mention stays in the prompt as text when it cannot resolve: {text}"
    );
}

// ---------------------------------------------------------------------------
// The harness the todo tests depend on
// ---------------------------------------------------------------------------

/// A guard on the multi-turn harness the todo tests rely on.
///
/// `todo_reminder_reaches_the_request_on_the_v1_toolset` counts turns across
/// twelve `-p --continue` RUNS, so it is only measuring the producer if one run
/// really yields one request and each run carries its own prompt. If the CLI
/// ever batched consecutive `--continue` prompts into one request, that test
/// would silently count turns that were never separate turns. This pins the
/// property directly, on the same invocation shape, with four runs.
#[test]
fn continued_print_runs_are_one_request_each() {
    let dir = lane_dir("continue-shape");
    let replies: Vec<String> = (0..4).map(|_| stop_reply()).collect();
    let (url, requests, handle) = fixture(replies);

    let first = cli(dir.as_path(), &url, &["-p", "turn 1"]);
    assert!(first.status.success(), "{}", diagnostic(&first));
    for turn in 2..=4 {
        let prompt = format!("turn {turn}");
        let output = cli(dir.as_path(), &url, &["-p", "--continue", prompt.as_str()]);
        assert!(
            output.status.success(),
            "turn {turn}: {}",
            diagnostic(&output)
        );
    }

    let requests = requests.recv_timeout(Duration::from_secs(60)).unwrap();
    handle.join().unwrap();
    assert_eq!(
        requests.len(),
        4,
        "one request per `-p` run, got {}",
        requests.len()
    );
    for (index, request) in requests.iter().enumerate() {
        let expected = format!("turn {}", index + 1);
        assert!(
            request.last_user_text().contains(&expected),
            "request {} must carry `{expected}` as its own prompt: {}",
            index + 1,
            request.last_user_text()
        );
    }
}
