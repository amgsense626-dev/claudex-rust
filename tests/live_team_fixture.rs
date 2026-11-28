//! Public CLI -> live team binding -> child task and mailbox tools -> parent.
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Barrier, mpsc},
    thread,
    time::{Duration, Instant},
};

type Provider = (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>);

fn provider(replies: Vec<Value>) -> Provider {
    provider_with(
        replies
            .into_iter()
            .map(|reply| (reply, Duration::ZERO))
            .collect(),
        None,
    )
}

/// A provider whose replies can be delayed, and whose first reply can wait on a
/// barrier so two CLI processes issue their first tool call at the same moment.
fn provider_with(
    replies: Vec<(Value, Duration)>,
    first_reply_barrier: Option<Arc<Barrier>>,
) -> Provider {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for (index, (reply, delay)) in replies.into_iter().enumerate() {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut socket: TcpStream = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("provider accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut data = Vec::new();
            let mut buffer = [0; 4096];
            let end = loop {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                data.extend_from_slice(&buffer[..count]);
                if let Some(index) = data.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..end]).to_lowercase();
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
            let request: Value = serde_json::from_slice(&data[end..end + length]).unwrap();
            let (body, kind) = if request["stream"] == true {
                let mut events = vec![json!({"type":"message_start","message":{
                    "id":"live-team-fixture","role":"assistant","content":[],
                    "usage":{"input_tokens":1,"output_tokens":0}
                }})];
                for (index, block) in reply["content"].as_array().unwrap().iter().enumerate() {
                    let mut start = block.clone();
                    if block["type"] == "tool_use" {
                        start["input"] = json!({});
                    }
                    // The real SDK opens a text block with `text:""` and carries
                    // the reply in `text_delta`. Text on the START block is the
                    // shape legacy deliberately discards
                    // (`src/services/api/claude.ts:2157-2166`), so putting the
                    // whole reply there models a wire shape no provider sends.
                    // This branch is not reached by today's tests (they run
                    // non-streaming), which is exactly why it stayed wrong.
                    if block["type"] == "text" {
                        start["text"] = json!("");
                    }
                    events.push(
                        json!({"type":"content_block_start","index":index,"content_block":start}),
                    );
                    if block["type"] == "tool_use" {
                        events.push(json!({"type":"content_block_delta","index":index,"delta":{
                            "type":"input_json_delta","partial_json":block["input"].to_string()
                        }}));
                    }
                    if block["type"] == "text" {
                        events.push(json!({"type":"content_block_delta","index":index,"delta":{
                            "type":"text_delta","text":block["text"]
                        }}));
                    }
                    events.push(json!({"type":"content_block_stop","index":index}));
                }
                events.push(json!({"type":"message_delta","delta":{"stop_reason":reply["stop_reason"]},"usage":{"output_tokens":1}}));
                events.push(json!({"type":"message_stop"}));
                (
                    events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>(),
                    "text/event-stream",
                )
            } else {
                (reply.to_string(), "application/json")
            };
            requests.push(request);
            if index == 0
                && let Some(barrier) = &first_reply_barrier
            {
                // Both CLI processes have now sent their first request; answer
                // together so their first tool call runs at the same moment.
                barrier.wait();
            }
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"content":[{"type":"tool_use","id":id,"name":name,"input":input}],"stop_reason":"tool_use"})
}

fn done() -> Value {
    json!({"content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"})
}

fn cli(dir: &Path, url: &str, session: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("LOCALAPPDATA", dir.join("home"))
        .env("APPDATA", dir.join("home"))
        .env("CLAUDEX_API_KEY", "fixture")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS", "1")
        // This fixture drives `-p` AND calls the four Task tools, so it needs the
        // Task world: legacy gates them on `isTodoV2Enabled()`, which in headless
        // mode is false unless `CLAUDE_CODE_ENABLE_TASKS` is set
        // (`src/utils/tasks.ts:133-139`, applied at `src/tools.ts:218-220`).
        // Without it the CLI's own pool omits all four, so the calls below could
        // only ever test a configuration legacy cannot produce. No assertion
        // changed -- this only makes the setup reachable.
        .env("CLAUDE_CODE_ENABLE_TASKS", "1")
        .env("API_TIMEOUT_MS", "5000")
        .args(["--system-prompt", "Live team fixture system prompt"])
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            "claude-sonnet-4-6",
        ])
        .args([
            // Prompt before the variadic tool flags: legacy `--tools
            // <tools...>` consumes every following bare word as a tool name.
            "-p",
            "go",
            "--session-id",
            session,
            "--tools",
            "Agent,Read,TaskCreate,TaskGet,TaskList,TaskUpdate,SendMessage,TeamCreate,TeamDelete",
            "--allowed-tools",
            "Read,TaskCreate,TaskGet,TaskList,TaskUpdate,SendMessage,TeamCreate,TeamDelete",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "live team CLI timed out; stderr={}\nstdout={}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn result<'a>(request: &'a Value, id: &str) -> &'a str {
    let block = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .unwrap_or_else(|| panic!("missing result {id}: {request}"));
    assert_ne!(block["is_error"], true, "result {id}: {block}");
    block["content"].as_str().unwrap()
}

#[test]
fn parent_team_changes_reach_later_children_without_changing_root_or_cwd_identity() {
    let dir = tempfile::tempdir().unwrap();
    let child_dir = dir.path().join("child");
    std::fs::create_dir(&child_dir).unwrap();
    std::fs::write(dir.path().join("x"), "parent-workspace-marker").unwrap();
    std::fs::write(child_dir.join("x"), "child-workspace-marker").unwrap();
    let (url, rx, handle) = provider(vec![
        tool(
            "root-create",
            "TaskCreate",
            json!({"subject":"root-task-marker","description":"root task"}),
        ),
        tool(
            "team-create",
            "TeamCreate",
            json!({"team_name":"live-team"}),
        ),
        tool(
            "team-task",
            "TaskCreate",
            json!({"subject":"team-task-marker","description":"team task"}),
        ),
        tool(
            "first-child",
            "Agent",
            json!({"description":"use live team","prompt":"update and send","subagent_type":"general-purpose","cwd":child_dir}),
        ),
        tool("child-read", "Read", json!({"file_path":"x"})),
        tool("team-list", "TaskList", json!({})),
        tool(
            "team-update",
            "TaskUpdate",
            json!({"taskId":"1","status":"completed"}),
        ),
        tool(
            "team-send",
            "SendMessage",
            json!({"to":"team-lead","message":"child-team-message","summary":"child sends current team message"}),
        ),
        done(),
        tool("parent-get", "TaskGet", json!({"taskId":"1"})),
        tool(
            "team-mailbox",
            "Read",
            json!({"file_path":"config/teams/live-team/inboxes/team-lead.json"}),
        ),
        tool("parent-delete", "TeamDelete", json!({})),
        tool(
            "second-child",
            "Agent",
            json!({"description":"use root list again","prompt":"list and send","subagent_type":"general-purpose","cwd":child_dir}),
        ),
        tool("root-list", "TaskList", json!({})),
        tool(
            "root-send",
            "SendMessage",
            json!({"to":"audit","message":"child-root-message","summary":"child sends without deleted team"}),
        ),
        done(),
        tool(
            "root-mailbox",
            "Read",
            json!({"file_path":"config/teams/default/inboxes/audit.json"}),
        ),
        tool("parent-read", "Read", json!({"file_path":"x"})),
        tool("parent-root-list", "TaskList", json!({})),
        done(),
    ]);
    let output = cli(dir.path(), &url, "aa11bb22-cc33-4d44-8e55-ff6677889900");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 20);
    for request in &requests {
        let names: Vec<_> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        for name in ["TaskList", "TaskUpdate", "SendMessage", "TeamDelete"] {
            assert!(names.contains(&name), "missing {name}: {request}");
        }
    }
    let created: Value = serde_json::from_str(result(&requests[2], "team-create")).unwrap();
    assert_eq!(created["lead_agent_id"], "team-lead@live-team");
    let child_read = result(&requests[5], "child-read");
    assert!(child_read.contains("child-workspace-marker"));
    assert!(!child_read.contains("parent-workspace-marker"));
    let team_list = result(&requests[6], "team-list");
    assert!(team_list.contains("#1 [pending] team-task-marker"));
    assert!(!team_list.contains("root-task-marker"));
    assert_eq!(
        result(&requests[7], "team-update"),
        "Updated task #1 status"
    );
    let routing: Value = serde_json::from_str(result(&requests[8], "team-send")).unwrap();
    assert_eq!(routing["success"], true);
    assert_eq!(routing["routing"]["sender"], "team-lead");
    assert!(result(&requests[10], "parent-get").contains("Status: completed"));
    let team_mailbox = result(&requests[11], "team-mailbox");
    assert!(team_mailbox.contains("child-team-message"));
    assert!(team_mailbox.contains("team-lead"));
    let deleted: Value = serde_json::from_str(result(&requests[12], "parent-delete")).unwrap();
    assert_eq!(deleted["success"], true);
    let root_list = result(&requests[14], "root-list");
    assert!(root_list.contains("#1 [pending] root-task-marker"));
    assert!(!root_list.contains("team-task-marker"));
    let root_routing: Value = serde_json::from_str(result(&requests[15], "root-send")).unwrap();
    assert_eq!(root_routing["routing"]["sender"], "team-lead");
    assert!(result(&requests[17], "root-mailbox").contains("child-root-message"));
    let parent_read = result(&requests[18], "parent-read");
    assert!(parent_read.contains("parent-workspace-marker"));
    assert!(!parent_read.contains("child-workspace-marker"));
    assert!(result(&requests[19], "parent-root-list").contains("#1 [pending] root-task-marker"));
    assert!(!dir.path().join("config/teams/live-team").exists());
    assert!(!dir.path().join("config/tasks/live-team").exists());
    assert!(
        dir.path()
            .join("config/tasks/aa11bb22-cc33-4d44-8e55-ff6677889900/1.json")
            .is_file()
    );
    let inbox: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("config/teams/default/inboxes/audit.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox[0]["from"], "team-lead");
    assert_eq!(inbox[0]["text"], "child-root-message");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
}

#[test]
fn synchronous_child_deletion_immediately_restores_parents_root_task_binding() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = provider(vec![
        tool(
            "root-create",
            "TaskCreate",
            json!({"subject":"root-task-marker","description":"root task"}),
        ),
        tool(
            "team-create",
            "TeamCreate",
            json!({"team_name":"child-deleted-team"}),
        ),
        tool(
            "team-task",
            "TaskCreate",
            json!({"subject":"team-task-marker","description":"team task"}),
        ),
        tool(
            "child",
            "Agent",
            json!({"description":"delete live team","prompt":"delete and list","subagent_type":"general-purpose"}),
        ),
        tool("child-delete", "TeamDelete", json!({})),
        tool("child-root-list", "TaskList", json!({})),
        done(),
        tool("parent-root-list", "TaskList", json!({})),
        tool(
            "parent-root-create",
            "TaskCreate",
            json!({"subject":"root-after-child-delete","description":"second root task"}),
        ),
        tool("parent-final-list", "TaskList", json!({})),
        done(),
    ]);
    let output = cli(dir.path(), &url, "bb22cc33-dd44-4e55-9f66-001122334455");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 11);
    let deleted: Value = serde_json::from_str(result(&requests[5], "child-delete")).unwrap();
    assert_eq!(deleted["success"], true);
    for (index, id) in [(6, "child-root-list"), (8, "parent-root-list")] {
        let list = result(&requests[index], id);
        assert!(list.contains("#1 [pending] root-task-marker"));
        assert!(!list.contains("team-task-marker"));
    }
    assert!(result(&requests[9], "parent-root-create").contains("#2"));
    let list = result(&requests[10], "parent-final-list");
    assert!(list.contains("#1 [pending] root-task-marker"));
    assert!(list.contains("#2 [pending] root-after-child-delete"));
    assert!(!dir.path().join("config/teams/child-deleted-team").exists());
    assert!(!dir.path().join("config/tasks/child-deleted-team").exists());
    assert!(
        dir.path()
            .join("config/tasks/bb22cc33-dd44-4e55-9f66-001122334455/2.json")
            .is_file()
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
}

/// Two processes deduplicate the same team name and remove the same tree at
/// the same moment. Legacy's `cleanupTeamDirectories` is `rm -rf` inside
/// try/catch, so both `TeamDelete` calls report success; a loser must not turn
/// the rained-on removal into a tool error.
#[test]
fn concurrent_team_create_and_delete_share_one_store_without_tool_errors() {
    let dir = tempfile::tempdir().unwrap();
    // Both processes answer their first request together, so their TeamCreate
    // calls run at the same instant and both observe the name as available.
    let barrier = Arc::new(Barrier::new(2));
    let (url_a, rx_a, handle_a) = provider_with(
        vec![
            (
                tool("a-create", "TeamCreate", json!({"team_name":"race-team"})),
                Duration::ZERO,
            ),
            (
                tool("a-delete", "TeamDelete", json!({})),
                Duration::from_millis(1200),
            ),
            (done(), Duration::ZERO),
        ],
        Some(barrier.clone()),
    );
    let (url_b, rx_b, handle_b) = provider_with(
        vec![
            (
                tool("b-create", "TeamCreate", json!({"team_name":"race-team"})),
                Duration::from_millis(10),
            ),
            (
                tool("b-delete", "TeamDelete", json!({})),
                Duration::from_millis(1250),
            ),
            (done(), Duration::ZERO),
        ],
        Some(barrier),
    );
    let root = dir.path().to_path_buf();
    let thread_a = {
        let root = root.clone();
        std::thread::spawn(move || cli(&root, &url_a, "cc33dd44-ee55-4f66-8a77-112233445566"))
    };
    let thread_b = {
        let root = root.clone();
        std::thread::spawn(move || cli(&root, &url_b, "dd44ee55-ff66-4a77-9b88-223344556677"))
    };
    let output_a = thread_a.join().unwrap();
    let output_b = thread_b.join().unwrap();
    for (label, output) in [("a", &output_a), ("b", &output_b)] {
        assert!(
            output.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "done",
            "{label}"
        );
    }
    let requests_a = rx_a.recv_timeout(Duration::from_secs(30)).unwrap();
    let requests_b = rx_b.recv_timeout(Duration::from_secs(30)).unwrap();
    handle_a.join().unwrap();
    handle_b.join().unwrap();
    assert_eq!(requests_a.len(), 3);
    assert_eq!(requests_b.len(), 3);
    let mut created_names = Vec::new();
    for (label, requests, create_id, delete_id) in [
        ("a", &requests_a, "a-create", "a-delete"),
        ("b", &requests_b, "b-create", "b-delete"),
    ] {
        // `result` already asserts the tool result is not an error; request 1
        // carries the `TeamCreate` result, request 2 the `TeamDelete` result.
        let created: Value = serde_json::from_str(result(&requests[1], create_id)).unwrap();
        let lead = created["lead_agent_id"].as_str().unwrap();
        assert!(lead.starts_with("team-lead@"), "{label}: {lead}");
        created_names.push(created["team_name"].as_str().unwrap().to_owned());
        let deleted: Value = serde_json::from_str(result(&requests[2], delete_id)).unwrap();
        assert_eq!(deleted["success"], true, "{label}: {deleted}");
    }
    // Every name either process created (the requested one or a collision
    // slug) was removed by that process. The per-session root task directories
    // (`live-team-race-a`/`-b`) are the processes' own lists and stay.
    let teams = root.join("config").join("teams");
    let left: Vec<_> = std::fs::read_dir(&teams)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(left.is_empty(), "team directories left behind: {left:?}");
    let tasks = root.join("config").join("tasks");
    let task_list_id = |name: &str| -> String {
        name.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect()
    };
    for name in &created_names {
        let id = task_list_id(name);
        assert!(
            !tasks.join(&id).exists(),
            "task directory for {name} left behind"
        );
    }
}
