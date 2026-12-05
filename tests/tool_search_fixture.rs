//! Public CLI -> ToolSearch -> structured references -> MCP -> persisted resume.
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn provider(
    replies: Vec<Value>,
) -> (
    String,
    mpsc::Receiver<Vec<(String, Value)>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut socket: TcpStream = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("provider accept: {e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut data = Vec::new();
            let mut buffer = [0; 4096];
            let end = loop {
                let n = socket.read(&mut buffer).unwrap();
                assert!(n > 0);
                data.extend_from_slice(&buffer[..n]);
                if let Some(i) = data.windows(4).position(|b| b == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..end]).to_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while data.len() < end + length {
                let n = socket.read(&mut buffer).unwrap();
                assert!(n > 0);
                data.extend_from_slice(&buffer[..n]);
            }
            requests.push((
                headers,
                serde_json::from_slice::<Value>(&data[end..end + length]).unwrap(),
            ));
            // Only Anthropic replies have a content-block stream. The OpenAI
            // tool-search scenarios supply their own provider-native JSON replies.
            let (body, kind) = if requests.last().unwrap().1["stream"] == true
                && let Some(blocks) = reply["content"].as_array()
            {
                let mut events = vec![
                    json!({"type":"message_start","message":{"id":"fixture","role":"assistant","content":[],"usage":{"input_tokens":1,"output_tokens":0}}}),
                ];
                for (index, block) in blocks.iter().enumerate() {
                    let mut start = block.clone();
                    if block["type"] == "tool_use" {
                        start["input"] = json!({});
                    }
                    // The real SDK opens a text block with `text:""` and carries
                    // the reply in `text_delta`. Text sitting on the START block
                    // is the shape legacy deliberately discards
                    // (`src/services/api/claude.ts:2157-2166`), so a fixture that
                    // puts the whole reply there models a wire shape no provider
                    // sends and pins the port to the wrong behaviour.
                    if block["type"] == "text" {
                        start["text"] = json!("");
                    }
                    events.push(
                        json!({"type":"content_block_start","index":index,"content_block":start}),
                    );
                    if block["type"] == "tool_use" {
                        events.push(json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":block["input"].to_string()}}));
                    }
                    if block["type"] == "text" {
                        events.push(json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":block["text"]}}));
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
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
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
fn config(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("mcp.json");
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
    std::fs::write(
        &path,
        json!({"mcpServers":{"one":{"command":"python","args":[script,"normal","one"]}}})
            .to_string(),
    )
    .unwrap();
    path
}
fn cli(
    dir: &std::path::Path,
    url: &str,
    config: &std::path::Path,
    extra: &[&str],
    enabled: &str,
) -> std::process::Output {
    // No extra env: every test here except the task-sharing one runs in legacy's
    // headless default, where `isTodoV2Enabled()` is false and the pool carries
    // `TodoWrite` rather than the Task quartet. Adding the env globally would
    // move all of them and silently change the advertised sets they assert on.
    cli_mode(
        dir,
        url,
        config,
        &[],
        extra,
        enabled,
        "claude-sonnet-4-6",
        false,
    )
}
fn cli_mode(
    dir: &std::path::Path,
    url: &str,
    config: &std::path::Path,
    envs: &[(&str, &str)],
    extra: &[&str],
    enabled: &str,
    model: &str,
    kill_beta: bool,
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    for (key, value) in envs {
        command.env(key, value);
    }
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env("ENABLE_TOOL_SEARCH", enabled)
        .env(
            "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
            if kill_beta { "true" } else { "false" },
        )
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            model,
            "--mcp-config",
        ])
        .arg(config)
        .args(["--allowed-tools", "mcp__one__fixture_echo"])
        .args(extra)
        .output()
        .unwrap()
}
fn names(body: &Value) -> Vec<&str> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect()
}

#[test]
fn parent_agent_child_uses_its_cwd_without_changing_the_parent_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let child_dir = dir.path().join("child");
    std::fs::create_dir(&child_dir).unwrap();
    std::fs::write(dir.path().join("x"), "parent-workspace-marker").unwrap();
    std::fs::write(child_dir.join("x"), "child-workspace-marker").unwrap();
    let (url, rx, handle) = provider(vec![
        tool(
            "agent",
            "Agent",
            json!({
                "description": "inspect child workspace",
                "prompt": "read x",
                "subagent_type": "general-purpose",
                "cwd": child_dir
            }),
        ),
        tool("child-read", "Read", json!({"file_path": "x"})),
        json!({"content": [{"type": "text", "text": "child done"}], "stop_reason": "end_turn"}),
        tool("parent-read", "Read", json!({"file_path": "x"})),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &["-p", "--no-session-persistence", "go"],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 5);
    let child_messages = requests[2].1["messages"].to_string();
    assert!(child_messages.contains("child-workspace-marker"));
    assert!(!child_messages.contains("parent-workspace-marker"));
    let parent_messages = requests[4].1["messages"].to_string();
    assert!(parent_messages.contains("parent-workspace-marker"));
    assert!(!parent_messages.contains("child-workspace-marker"));
}

#[test]
fn child_shares_root_tasks_and_skill_identity_but_keeps_its_own_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let child_dir = dir.path().join("child");
    let skill_dir = dir.path().join(".codeness/skills/shared-identity");
    let child_skill_dir = child_dir.join(".codeness/skills/shared-identity");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::create_dir_all(&child_skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: shared-identity\ndescription: Identity fixture\nallowed-tools: Write\n---\nroot-project-skill session=${CLAUDE_SESSION_ID}\n",
    ).unwrap();
    std::fs::write(
        child_skill_dir.join("SKILL.md"),
        "---\nname: shared-identity\ndescription: Wrong project fixture\n---\nwrong-child-project-skill\n",
    ).unwrap();
    let (url, rx, handle) = provider(vec![
        tool(
            "create",
            "TaskCreate",
            json!({"subject": "root-task", "description": "shared task"}),
        ),
        tool(
            "agent",
            "Agent",
            json!({
                "description": "update parent task", "prompt": "use the task and skill",
                "subagent_type": "general-purpose", "cwd": child_dir
            }),
        ),
        tool("list", "TaskList", json!({})),
        tool("skill", "Skill", json!({"skill": "shared-identity"})),
        tool(
            "write",
            "Write",
            json!({"file_path": "skill-created.txt", "content": "skill grant worked"}),
        ),
        tool(
            "update",
            "TaskUpdate",
            json!({"taskId": "1", "status": "completed"}),
        ),
        json!({"content": [{"type": "text", "text": "child done"}], "stop_reason": "end_turn"}),
        tool("get", "TaskGet", json!({"taskId": "1"})),
        done(),
    ]);
    // This test needs the Task world on BOTH sides, and legacy can only give it
    // to it explicitly: `isTodoV2Enabled()` is false under `-p` unless
    // `CLAUDE_CODE_ENABLE_TASKS` is set (`src/utils/tasks.ts:133-139`, applied at
    // `src/tools.ts:218-220`), and the child builds its pool with the same gated
    // function (`src/tools/AgentTool/resumeAgent.ts:162-164` calls
    // `assembleToolPool`). Without the env the parent's `TaskCreate` is not even
    // advertised, so no task exists for the child to be reminded of. Before the
    // session-scoped gate landed this passed because Rust advertised the quartet
    // unconditionally -- i.e. it was asserting a configuration legacy cannot
    // produce. Setting the env restores the pool the assertions were written
    // against; no assertion is changed, weakened or skipped.
    let output = cli_mode(
        dir.path(),
        &url,
        &cfg,
        &[("CLAUDE_CODE_ENABLE_TASKS", "1")],
        &[
            // Prompt first: legacy declares the tool flags as variadic
            // `<tools...>` (`src/main.tsx:994`), so a trailing bare word is
            // parsed as a permission rule, not as the prompt.
            "-p",
            "go",
            "--session-id",
            "a8b9c0d1-a6b7-4fec-9ba8-192a3b4c5d6e",
            "--allowed-tools",
            "TaskCreate,TaskList,TaskGet,TaskUpdate,Skill",
        ],
        "true",
        "claude-sonnet-4-6",
        false,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 9);
    assert!(
        requests[3].1["messages"]
            .to_string()
            .contains("#1 [pending] root-task")
    );
    let skill_messages = requests[4].1["messages"].to_string();
    assert!(
        skill_messages.contains("root-project-skill session=a8b9c0d1-a6b7-4fec-9ba8-192a3b4c5d6e")
    );
    assert!(!skill_messages.contains("wrong-child-project-skill"));
    assert_eq!(
        std::fs::read_to_string(child_dir.join("skill-created.txt")).unwrap(),
        "skill grant worked"
    );
    assert!(!dir.path().join("skill-created.txt").exists());
    assert!(
        requests[8].1["messages"]
            .to_string()
            .contains("Status: completed")
    );
    let task: Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join("config/tasks/a8b9c0d1-a6b7-4fec-9ba8-192a3b4c5d6e/1.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(task["status"], "completed");
}

#[test]
fn planning_child_exits_with_an_agent_scoped_persistent_plan() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let plans = dir.path().join("config/plans");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(
        plans.join("b9c0d1e2-b7c8-4afd-8cb9-2a3b4c5d6e7f.md"),
        "parent plan must survive",
    )
    .unwrap();
    let agents = json!({
        "fixture-planner": {
            "description": "Plan fixture", "prompt": "Make a plan",
            "tools": ["ExitPlanMode"], "permissionMode": "plan"
        }
    })
    .to_string();
    let (url, rx, handle) = provider(vec![
        tool(
            "agent",
            "Agent",
            json!({
                "description": "plan child", "prompt": "write a plan", "subagent_type": "fixture-planner"
            }),
        ),
        tool(
            "exit",
            "ExitPlanMode",
            json!({"plan": "child-specific plan"}),
        ),
        json!({"content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn"}),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            // Prompt first (variadic `--allowed-tools <tools...>`,
            // `src/main.tsx:994`).
            "-p",
            "go",
            "--session-id",
            "b9c0d1e2-b7c8-4afd-8cb9-2a3b4c5d6e7f",
            "--agents",
            &agents,
            "--allowed-tools",
            "ExitPlanMode",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(names(&requests[1].1).contains(&"ExitPlanMode"));
    let child_result = requests[2].1["messages"].to_string();
    assert!(child_result.contains("There is nothing else needed from you now"));
    assert!(!child_result.contains("You are not in plan mode"));
    assert_eq!(
        std::fs::read_to_string(plans.join("b9c0d1e2-b7c8-4afd-8cb9-2a3b4c5d6e7f.md")).unwrap(),
        "parent plan must survive"
    );
    let child_plans: Vec<_> = std::fs::read_dir(plans)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains("-agent-")
        })
        .collect();
    assert_eq!(child_plans.len(), 1);
    assert_eq!(
        std::fs::read_to_string(&child_plans[0]).unwrap(),
        "child-specific plan"
    );
}

#[test]
fn custom_cli_agent_hooks_context_and_stop_payload_reach_real_child() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let hook_script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent_hook_fixture.py");
    let log = dir.path().join("hooks.jsonl");
    let hooks = dir.path().join("hooks.json");
    let command = json!({"command":"python","args":[hook_script,log],"timeout_ms":3000});
    std::fs::write(
        &hooks,
        json!({"SubagentStart":command,"SubagentStop":command}).to_string(),
    )
    .unwrap();
    let agents=json!({"fixture-reviewer":{"description":"Review fixture","prompt":"fixture custom system","tools":["Read"],"maxTurns":2}}).to_string();
    let (url, rx, handle) = provider(vec![
        tool(
            "a1",
            "Agent",
            json!({"description":"custom child","prompt":"child prompt","subagent_type":"fixture-reviewer"}),
        ),
        json!({"content":[{"type":"text","text":"custom child done"}],"stop_reason":"end_turn"}),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            "--session-id",
            "c0d1e2f3-c8d9-4b0e-9dc0-3b4c5d6e7f80",
            "--agents",
            &agents,
            "--hooks-config",
            hooks.to_str().unwrap(),
            "go",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    // `src/services/api/claude.ts:609` — the system prompt travels as a text
    // block carrying the cache marker, not as a bare string.
    // Block 0 is legacy's attribution header (`claude.ts:1364-1371`); the
    // caller's custom system prompt follows it.
    assert!(
        requests[1].1["system"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("x-anthropic-billing-header")
    );
    assert_eq!(requests[1].1["system"][1]["type"], "text");
    assert_eq!(requests[1].1["system"][1]["text"], "fixture custom system");
    assert_eq!(
        requests[1].1["system"][1]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(names(&requests[1].1), vec!["Read"]);
    assert!(
        requests[1].1["messages"]
            .to_string()
            .contains("fixture-start-context")
    );
    let events: Vec<Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["hook_event_name"], "SubagentStart");
    assert_eq!(events[1]["hook_event_name"], "SubagentStop");
    assert_eq!(events[0]["agent_type"], "fixture-reviewer");
    assert_eq!(
        events[0]["session_id"],
        "c0d1e2f3-c8d9-4b0e-9dc0-3b4c5d6e7f80"
    );
    assert!(!events[0]["transcript_path"].as_str().unwrap().is_empty());
    assert_eq!(events[1]["last_assistant_message"], "custom child done");
    assert!(std::path::Path::new(events[1]["agent_transcript_path"].as_str().unwrap()).is_file());
}

#[test]
fn agent_type_deny_rule_prevents_child_run_and_lifecycle_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "a1",
            "Agent",
            json!({"description":"blocked child","prompt":"go","subagent_type":"general-purpose"}),
        ),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            // Prompt first (variadic `--disallowed-tools <tools...>`,
            // `src/main.tsx:994`).
            "-p",
            "go",
            "--no-session-persistence",
            "--disallowed-tools",
            "Agent(general-purpose)",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].1["messages"]
            .to_string()
            .contains("denied by permission rule")
    );
}

/// A comma list in ONE `--disallowed-tools` argv element must deny every rule it
/// carries. Discriminating against the raw-vec bug: reading
/// `options.disallowed_tools` directly hands `split_permission_rule` the whole
/// string `Agent(general-purpose),Bash`, whose unescaped `)` is NOT the final
/// character, so it returns no content, the `filter_map` drops it, and the deny is
/// silently inert — the child runs anyway. `disallowed_tool_rules()` splits on the
/// comma outside parens first (`parseToolListFromCLI`,
/// `src/utils/permissions/permissionSetup.ts:813-870`), which is what legacy does.
///
/// WHERE it fails on the inert path, measured rather than assumed: the mock serves
/// exactly these two replies and then stops accepting, so an un-denied child needs a
/// third turn the fixture does not have. The raw-vec build therefore fails on the
/// `output.status.success()` check below ("provider connection failed", after ~204 s
/// of the client retrying) and NOT on the `requests.len()`/messages assertions.
/// That is still a discriminator — the extra turn is consumed only when the deny is
/// inert — but it is an indirect one, so do not read a red here as "the deny
/// message was missing". A spare third reply does NOT fix it: with the deny working
/// the child never runs, the third request never arrives, the accept deadline
/// expires and `handle.join().unwrap()` panics — which would make the test red on
/// BOTH sides. Two replies is the shape that passes only with the fix.
#[test]
fn agent_type_deny_in_a_comma_list_still_denies_the_child_run() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "a1",
            "Agent",
            json!({"description":"blocked child","prompt":"go","subagent_type":"general-purpose"}),
        ),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            // Prompt first (variadic `--disallowed-tools <tools...>`,
            // `src/main.tsx:994`); the deny list itself is ONE comma-separated
            // argv element, which is the shape under test.
            "-p",
            "go",
            "--no-session-persistence",
            "--disallowed-tools",
            "Agent(general-purpose),Bash",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].1["messages"]
            .to_string()
            .contains("denied by permission rule"),
        "a comma-list deny was dropped: {:?}",
        requests[1].1["messages"]
    );
}

#[test]
fn child_cannot_invoke_tool_outside_resolved_parent_pool() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "a1",
            "Agent",
            json!({"description":"read-only child","prompt":"inspect","subagent_type":"general-purpose"}),
        ),
        tool(
            "w1",
            "Write",
            json!({"file_path":"outside.txt","content":"must not write"}),
        ),
        json!({"content":[{"type":"text","text":"child stopped"}],"stop_reason":"end_turn"}),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            "--no-session-persistence",
            "--tools",
            "Agent,Read,mcp__one__fixture_echo",
            "--",
            "go",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert!(!names(&requests[1].1).contains(&"Write"));
    assert!(!dir.path().join("outside.txt").exists());
    assert!(requests[2].1["messages"].to_string().contains("denied"));
}

#[test]
fn parent_agent_child_searches_its_own_mcp_connection_and_returns_result() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let log = dir.path().join("mcp.log");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
    data["mcpServers"]["one"]["args"]
        .as_array_mut()
        .unwrap()
        .push(json!(log));
    std::fs::write(&cfg, data.to_string()).unwrap();
    let (url, rx, handle) = provider(vec![
        tool(
            "a1",
            "Agent",
            json!({"description":"query child MCP","prompt":"Search and echo using MCP","subagent_type":"general-purpose"}),
        ),
        tool(
            "s1",
            "ToolSearch",
            json!({"query":"select:mcp__one__fixture_echo"}),
        ),
        tool(
            "m1",
            "mcp__one__fixture_echo",
            json!({"value":"child-payload"}),
        ),
        json!({"content":[{"type":"text","text":"child report"}],"stop_reason":"end_turn"}),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            "--session-id",
            "d1e2f3a4-d9e0-4c1f-8ed1-4c5d6e7f8091",
            "go",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert!(names(&requests[1].1).contains(&"ToolSearch"));
    assert!(!names(&requests[1].1).contains(&"Agent"));
    assert!(!names(&requests[1].1).contains(&"mcp__one__fixture_echo"));
    assert!(names(&requests[2].1).contains(&"mcp__one__fixture_echo"));
    assert!(
        requests[2].1["messages"]
            .to_string()
            .contains("tool_reference")
    );
    assert!(
        requests[3].1["messages"]
            .to_string()
            .contains("one:child-payload")
    );
    assert!(
        requests[4].1["messages"]
            .to_string()
            .contains("child report")
    );
    // Parent and child each initialize exactly one independent stdio session.
    let rows: Vec<Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        rows.iter().filter(|v| v["method"] == "initialize").count(),
        2
    );
    assert!(rows.iter().filter(|v| v["method"] == "shutdown").count() >= 2);
    let projects = dir.path().join("config/data/projects");
    let mut found = false;
    for project in std::fs::read_dir(projects).unwrap() {
        for file in std::fs::read_dir(project.unwrap().path()).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jsonl")
                && std::fs::read_to_string(path)
                    .unwrap()
                    .contains("tool_reference")
            {
                found = true;
            }
        }
    }
    assert!(found, "child transcript must contain structured references");
}

/// The child host advertises the same model-facing description the parent does:
/// legacy's truncated `prompt()` (`client.ts:1784-1789`, cap `:214-218`), not
/// the raw `description()`.
///
/// This is `child_mcp.rs::ChildMcp::connect`'s own call site, reached end to end
/// here through the `Agent` tool -> `subagent_runner` ->
/// `ChildMcp::connect` -> the child's provider request. It is a distinct site
/// from the parent's `--mcp-config` loop (pinned by
/// `tools_mcp_preset_fixture::mcp_config_server_advertises_truncated_tool_description`)
/// because the child opens its own stdio session and builds its own definition
/// list.
///
/// DISCRIMINATES: reverting that call site to `tool.description` makes the
/// child's advertised description the fixture's raw 5749 chars, which fails the
/// length assertion. Search is switched OFF so the child advertises the schema
/// inline; with `ENABLE_TOOL_SEARCH` on the tool is deferred and its definition
/// never appears in the request at all.
#[test]
fn child_agent_advertises_truncated_mcp_tool_description() {
    let dir = tempfile::tempdir().unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/mcp_long_description_fixture.py");
    let config_path = dir.path().join("mcp.json");
    std::fs::write(
        &config_path,
        json!({"mcpServers":{"one":{"command":"python","args":[script]}}}).to_string(),
    )
    .unwrap();
    let (url, rx, handle) = provider(vec![
        tool(
            "a1",
            "Agent",
            json!({"description":"echo through child MCP","prompt":"Echo via MCP","subagent_type":"general-purpose"}),
        ),
        tool(
            "m1",
            "mcp__one__fixture_echo",
            json!({"value":"child-payload"}),
        ),
        json!({"content":[{"type":"text","text":"child report"}],"stop_reason":"end_turn"}),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &config_path,
        &[
            "-p",
            "--session-id",
            "e2f3a4b5-e0f1-4d20-9fe2-5d6e7f8091a2",
            "go",
        ],
        "false",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    // Build the belief that `requests[1]` is the child host rather than a
    // second parent turn: the child's pool drops `Agent`, and only the child
    // opens the second stdio session this call runs.
    assert!(
        !names(&requests[1].1).contains(&"Agent"),
        "requests[1] must be the child host's request, got {}",
        names(&requests[1].1).join(",")
    );
    let advertised = requests[1].1["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "mcp__one__fixture_echo")
        .unwrap_or_else(|| {
            panic!(
                "the child host must advertise the MCP tool, got {}",
                requests[1].1["tools"]
            )
        });
    let description = advertised["description"].as_str().unwrap();
    assert_eq!(
        description.chars().count(),
        2048 + 13,
        "the raw description reached the child host's tool list ({} chars)",
        description.chars().count()
    );
    assert!(description.starts_with("OpenAPI endpoint docs"));
    assert!(description.ends_with("\u{2026} [truncated]"));
    // The child's next turn carries the result of the call it made to that
    // advertised tool, so the definition above belongs to a live connection the
    // child opened itself rather than a registration that was never exercised.
    // (`mcp_long_description_fixture.py` answers `tools/call` with an empty
    // result, so the payload cannot be identified by content.)
    assert!(
        requests[2].1["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |message| message["content"].as_array().is_some_and(|parts| parts
                    .iter()
                    .any(|part| part["type"] == "tool_result" && part["tool_use_id"] == "m1"))
            ),
        "{}",
        requests[2].1["messages"]
    );
}

#[test]
fn openai_compat_search_call_and_resume_follow_legacy_reference_encoding() {
    for format in ["openai", "openai-responses"] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let call = |id: &str, name: &str, input: Value| {
            if format == "openai" {
                json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":input.to_string()}}]},"finish_reason":"tool_calls"}]})
            } else {
                json!({"status":"completed","output":[{"type":"function_call","call_id":id,"name":name,"arguments":input.to_string()}]})
            }
        };
        let finish = if format == "openai" {
            json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]})
        } else {
            json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}]})
        };
        let (url, rx, handle) = provider(vec![
            call(
                "s1",
                "ToolSearch",
                json!({"query":"select:mcp__one__fixture_echo"}),
            ),
            call("m1", "mcp__one__fixture_echo", json!({"value":"payload"})),
            finish.clone(),
            finish,
        ]);
        for extra in [
            vec![
                "-p",
                "--session-id",
                "f3a4b5c6-f1a2-4e31-8af3-6e7f8091a2b3",
                "go",
            ],
            vec![
                "-p",
                "--resume",
                "f3a4b5c6-f1a2-4e31-8af3-6e7f8091a2b3",
                "again",
            ],
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
                .current_dir(dir.path())
                .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
                .env("CODENESS_API_KEY", "fixture")
                .env("ENABLE_TOOL_SEARCH", "true")
                .env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "false")
                .args([
                    "--api-format",
                    format,
                    "--base-url",
                    &url,
                    "--model",
                    "fixture",
                    "--mcp-config",
                ])
                .arg(&cfg)
                .args(["--allowed-tools", "mcp__one__fixture_echo"])
                .args(extra)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{format}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        handle.join().unwrap();
        let tool_names = |body: &Value| {
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| {
                    if format == "openai" {
                        tool["function"]["name"].as_str().unwrap().to_owned()
                    } else {
                        tool["name"].as_str().unwrap().to_owned()
                    }
                })
                .collect::<Vec<_>>()
        };
        assert!(tool_names(&requests[0].1).contains(&"ToolSearch".to_owned()));
        assert!(!tool_names(&requests[0].1).contains(&"mcp__one__fixture_echo".to_owned()));
        if format == "openai" {
            for (_, body) in &requests {
                let messages = body["messages"].as_array().unwrap();
                assert_eq!(messages[0]["role"], "system");
                assert!(
                    messages[0]["content"]
                        .as_str()
                        .unwrap()
                        .contains("CodeNess")
                );
                assert_eq!(messages[1]["role"], "user");
                assert!(
                    messages[1]["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .starts_with("<available-deferred-tools>")
                );
                assert!(messages[1].to_string().contains("mcp__one__fixture_echo"));
            }
        }
        for index in [1, 2, 3] {
            let body = &requests[index].1;
            assert!(tool_names(body).contains(&"mcp__one__fixture_echo".to_owned()));
            assert!(!body.to_string().contains("defer_loading"));
            assert!(!requests[index].0.contains("anthropic-beta"));
            let result = |id: &str| {
                let value = if format == "openai" {
                    body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
                        .and_then(|m| m["content"].as_str())
                } else {
                    body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|m| m["type"] == "function_call_output" && m["call_id"] == id)
                        .and_then(|m| m["output"].as_str())
                };
                value.unwrap_or_else(|| panic!("{format} request {index} lost tool result {id}"))
            };
            assert_eq!(
                result("s1"),
                r#"[{"type":"tool_reference","tool_name":"mcp__one__fixture_echo"}]"#
            );
            if index >= 2 {
                assert_eq!(result("m1"), r#"[{"type":"text","text":"one:payload"}]"#);
            }
        }
        let persisted = std::fs::read_to_string(
            dir.path()
                .join("config/data/sessions/f3a4b5c6-f1a2-4e31-8af3-6e7f8091a2b3.json"),
        )
        .unwrap();
        assert!(persisted.contains("ToolReferences"));
    }
}

#[test]
fn gemini_vertex_bedrock_search_preserve_protocol_specific_reference_shapes() {
    for kind in ["gemini", "vertex", "bedrock"] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let call = |id: &str, name: &str, input: Value| {
            if kind == "gemini" {
                json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":name,"args":input}}]},"finishReason":"STOP"}]})
            } else {
                tool(id, name, input)
            }
        };
        let finish = if kind == "gemini" {
            json!({"candidates":[{"content":{"parts":[{"text":"done"}]},"finishReason":"STOP"}]})
        } else {
            done()
        };
        let (url, rx, handle) = provider(vec![
            call(
                "s1",
                "ToolSearch",
                json!({"query":"select:mcp__one__fixture_echo"}),
            ),
            call("m1", "mcp__one__fixture_echo", json!({"value":"payload"})),
            finish.clone(),
            finish,
        ]);
        for extra in [
            vec![
                "-p",
                "--session-id",
                "a4b5c6d7-a2b3-4f42-9ba4-7f8091a2b3c4",
                "go",
            ],
            vec![
                "-p",
                "--resume",
                "a4b5c6d7-a2b3-4f42-9ba4-7f8091a2b3c4",
                "again",
            ],
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
                .current_dir(dir.path())
                .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
                .env("CODENESS_API_KEY", "fixture")
                .env("CODENESS_BEDROCK_BEARER_TOKEN", "fixture")
                .env("CODENESS_VERTEX_ACCESS_TOKEN", "fixture")
                .env("ANTHROPIC_VERTEX_PROJECT_ID", "fixture-project")
                .env("CLOUD_ML_REGION", "us-central1")
                .env("AWS_REGION", "us-east-1")
                .env("ENABLE_TOOL_SEARCH", "true")
                .env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "false")
                .args([
                    "--provider",
                    kind,
                    "--base-url",
                    &url,
                    "--model",
                    "fixture",
                    "--mcp-config",
                ])
                .arg(&cfg)
                .args(["--allowed-tools", "mcp__one__fixture_echo"])
                .args(extra)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{kind}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        handle.join().unwrap();
        if kind == "gemini" {
            let definitions = &requests[0].1["tools"][0]["functionDeclarations"];
            assert!(
                definitions
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == "ToolSearch")
            );
            assert!(
                !definitions
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == "mcp__one__fixture_echo")
            );
            for index in [1, 2, 3] {
                let result = requests[index].1["contents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|message| message["parts"].as_array().unwrap())
                    .find(|part| part["functionResponse"]["name"] == "ToolSearch")
                    .unwrap_or_else(|| panic!("request {index}: {}", requests[index].1));
                assert_eq!(
                    result["functionResponse"]["response"]["content"][0]["type"],
                    "tool_reference"
                );
                assert_eq!(
                    result["functionResponse"]["response"]["content"][0]["tool_name"],
                    "mcp__one__fixture_echo"
                );
                assert!(!requests[index].1.to_string().contains("defer_loading"));
            }
        } else {
            assert!(!names(&requests[0].1).contains(&"mcp__one__fixture_echo"));
            for index in [1, 2, 3] {
                let selected = requests[index].1["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|tool| tool["name"] == "mcp__one__fixture_echo")
                    .unwrap();
                assert_eq!(selected["defer_loading"], true);
                assert!(
                    requests[index].1["messages"]
                        .to_string()
                        .contains("tool_reference")
                );
            }
            if kind == "bedrock" {
                assert_eq!(
                    requests[0].1["anthropic_beta"],
                    json!(["tool-search-tool-2025-10-19"])
                );
                assert!(!requests[0].0.contains("anthropic-beta"));
            } else {
                assert!(requests[0].0.contains("tool-search-tool-2025-10-19"));
            }
        }
    }
}

#[test]
fn stream_json_emits_reference_blocks_as_arrays() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "s1",
            "ToolSearch",
            json!({"query":"select:mcp__one__fixture_echo"}),
        ),
        done(),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`).
            "--verbose",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "go",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let user = rows
        .iter()
        .find(|row| row["type"] == "user" && row["message"]["content"][0]["tool_use_id"] == "s1")
        .unwrap();
    assert_eq!(
        user["message"]["content"][0]["content"][0]["type"], "tool_reference",
        "event: {user}"
    );
    assert_eq!(user["message"]["content"][0]["tool_use_id"], "s1");
    assert_eq!(rows.last().unwrap()["is_error"], false);
    rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
}

#[test]
fn compact_command_carries_discovery_into_next_process() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "s1",
            "ToolSearch",
            json!({"query":"select:mcp__one__fixture_echo"}),
        ),
        done(),
        done(),
        done(),
        done(),
    ]);
    for extra in [
        vec![
            "-p",
            "--session-id",
            "b5c6d7e8-b3c4-4a53-8cb5-8091a2b3c4d5",
            "first",
        ],
        vec![
            "-p",
            "--resume",
            "b5c6d7e8-b3c4-4a53-8cb5-8091a2b3c4d5",
            "second",
        ],
        vec![
            "-p",
            "--resume",
            "b5c6d7e8-b3c4-4a53-8cb5-8091a2b3c4d5",
            "/compact",
        ],
        vec![
            "-p",
            "--resume",
            "b5c6d7e8-b3c4-4a53-8cb5-8091a2b3c4d5",
            "third",
        ],
    ] {
        let output = cli(dir.path(), &url, &cfg, &extra, "true");
        assert!(
            output.status.success(),
            "{extra:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert!(names(&requests[4].1).contains(&"mcp__one__fixture_echo"));
    let stored: Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join("config/data/sessions/b5c6d7e8-b3c4-4a53-8cb5-8091a2b3c4d5.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        stored["transcript"]
            .to_string()
            .contains("preCompactDiscoveredTools")
    );
    assert!(
        stored["transcript"]
            .to_string()
            .contains("mcp__one__fixture_echo")
    );
}

#[test]
fn search_reference_mcp_call_and_new_process_resume() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "s1",
            "ToolSearch",
            json!({"query":"select:mcp__one__fixture_echo"}),
        ),
        tool("m1", "mcp__one__fixture_echo", json!({"value":"payload"})),
        done(),
        done(),
    ]);
    let first = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            "--session-id",
            "c6d7e8f9-c4d5-4b64-9dc6-91a2b3c4d5e6",
            "go",
        ],
        "true",
    );
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let second = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            "--resume",
            "c6d7e8f9-c4d5-4b64-9dc6-91a2b3c4d5e6",
            "again",
        ],
        "true",
    );
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert!(names(&requests[0].1).contains(&"ToolSearch"));
    assert!(!names(&requests[0].1).contains(&"mcp__one__fixture_echo"));
    assert!(requests[0].0.contains("advanced-tool-use-2025-11-20"));
    let catalog = requests[0].1["messages"][0]["content"][0]["text"]
        .as_str()
        .and_then(|s| s.strip_prefix("<available-deferred-tools>\n"))
        .and_then(|s| s.strip_suffix("\n</available-deferred-tools>"))
        .expect("the first Anthropic message must advertise the deferred tool catalog");
    let deferred: Vec<_> = catalog.lines().collect();
    assert!(deferred.contains(&"mcp__one__fixture_echo"));
    assert!(deferred.contains(&"WebFetch"));
    assert!(deferred.windows(2).all(|pair| pair[0] < pair[1]));
    let inline = names(&requests[0].1);
    assert!(deferred.iter().all(|name| !inline.contains(name)));
    for index in [1, 2, 3] {
        let body = &requests[index].1;
        let selected = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "mcp__one__fixture_echo")
            .unwrap();
        assert_eq!(selected["defer_loading"], true);
        assert!(body["messages"].to_string().contains("tool_reference"));
    }
    assert!(
        requests[2].1["messages"]
            .to_string()
            .contains("one:payload")
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join("config/data/sessions/c6d7e8f9-c4d5-4b64-9dc6-91a2b3c4d5e6.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        stored["rich_history"]
            .to_string()
            .contains("ToolReferences")
    );
}

#[test]
fn denied_tool_is_not_searchable_or_advertised() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "s1",
            "ToolSearch",
            json!({"query":"select:mcp__one__fixture_echo"}),
        ),
        done(),
    ]);
    // Keep a second real MCP server in the pool; fixture servers do not
    // advertise resource capability, so resource family tools are absent.
    let mut data: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
    data["mcpServers"]["two"] = data["mcpServers"]["one"].clone();
    std::fs::write(&cfg, data.to_string()).unwrap();
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            // Prompt first (variadic `--disallowed-tools <tools...>`,
            // `src/main.tsx:994`).
            "-p",
            "go",
            "--no-session-persistence",
            "--disallowed-tools",
            "mcp__one__fixture_echo",
        ],
        "true",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert!(!names(&requests[1].1).contains(&"mcp__one__fixture_echo"));
    assert!(
        requests[1].1["messages"]
            .to_string()
            .contains("No matching deferred tools found")
    );
    assert!(
        !requests[0].1["messages"]
            .to_string()
            .contains("mcp__one__fixture_echo")
    );
}

#[test]
fn always_load_and_proxy_default_leave_schema_inline() {
    for (mode, setting) in [("always_load", "true"), ("normal", "")] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let mut data: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
        data["mcpServers"]["one"]["args"][1] = json!(mode);
        std::fs::write(&cfg, data.to_string()).unwrap();
        let (url, rx, handle) = provider(vec![done()]);
        let output = cli(
            dir.path(),
            &url,
            &cfg,
            &["-p", "--no-session-persistence", "go"],
            setting,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        handle.join().unwrap();
        let tool = requests[0].1["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "mcp__one__fixture_echo")
            .unwrap();
        assert!(tool.get("defer_loading").is_none());
        if setting.is_empty() {
            assert!(!names(&requests[0].1).contains(&"ToolSearch"));
        }
    }
}

#[test]
fn resume_with_search_disabled_strips_beta_blocks_without_losing_tool_ids() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![
        tool(
            "s1",
            "ToolSearch",
            json!({"query":"select:mcp__one__fixture_echo"}),
        ),
        done(),
        done(),
    ]);
    let first = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            "--session-id",
            "d7e8f9a0-d5e6-4c75-8ed7-a2b3c4d5e6f7",
            "go",
        ],
        "true",
    );
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let second = cli(
        dir.path(),
        &url,
        &cfg,
        &[
            "-p",
            "--resume",
            "d7e8f9a0-d5e6-4c75-8ed7-a2b3c4d5e6f7",
            "again",
        ],
        "false",
    );
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let body = &requests[2].1;
    assert!(!names(body).contains(&"ToolSearch"));
    assert!(names(body).contains(&"mcp__one__fixture_echo"));
    assert!(!body["messages"].to_string().contains("tool_reference"));
    assert!(
        body["messages"]
            .to_string()
            .contains("[Tool references removed - tool search not enabled]")
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join("config/data/sessions/d7e8f9a0-d5e6-4c75-8ed7-a2b3c4d5e6f7.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        stored["rich_history"]
            .to_string()
            .contains("ToolReferences")
    );
}

#[test]
fn model_kill_switch_and_auto_threshold_gates_match_request_surface() {
    for (model, setting, kill_beta, expected) in [
        ("claude-haiku-4-5", "true", false, false),
        ("claude-sonnet-4-6", "true", true, false),
        ("claude-sonnet-4-6", "auto", false, false),
        ("claude-sonnet-4-6[100]", "auto:1", false, true),
        ("claude-sonnet-4-6", "auto:100", false, false),
        ("claude-sonnet-4-6", "auto:0", false, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let (url, rx, handle) = provider(vec![done()]);
        let output = cli_mode(
            dir.path(),
            &url,
            &cfg,
            &[],
            &["-p", "--no-session-persistence", "go"],
            setting,
            model,
            kill_beta,
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        handle.join().unwrap();
        assert_eq!(
            names(&requests[0].1).contains(&"ToolSearch"),
            expected,
            "{model} {setting} {kill_beta}"
        );
        assert_eq!(
            names(&requests[0].1).contains(&"mcp__one__fixture_echo"),
            !expected
        );
        assert_eq!(
            requests[0].0.contains("advanced-tool-use-2025-11-20"),
            expected
        );
    }
}

#[test]
fn disabled_search_keeps_mcp_schemas_inline_without_beta() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let (url, rx, handle) = provider(vec![done()]);
    let output = cli(
        dir.path(),
        &url,
        &cfg,
        &["-p", "--no-session-persistence", "go"],
        "false",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let req = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    assert!(!names(&req[0].1).contains(&"ToolSearch"));
    assert!(names(&req[0].1).contains(&"mcp__one__fixture_echo"));
    assert!(!req[0].0.contains("advanced-tool-use"));
    assert!(!req[0].1.to_string().contains("defer_loading"));
}
