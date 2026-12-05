use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn fixture(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let thread = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0);
                data.extend_from_slice(&chunk[..size]);
                if let Some(end) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break end + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0);
                data.extend_from_slice(&chunk[..size]);
            }
            requests.push(serde_json::from_slice(&data[header_end..header_end + length]).unwrap());
            let kind = if reply.starts_with("data:") {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        tx.send(requests).unwrap();
    });
    (url, rx, thread)
}
fn cli(
    dir: &std::path::Path,
    url: &str,
    args: &[&str],
    stdin: Option<&str>,
) -> std::process::Output {
    cli_env(dir, url, args, stdin, &[])
}
/// `cli` plus extra environment. The default path deliberately inherits this
/// machine's environment (the pool is env-driven, so anything that reads it
/// must name the variables it depends on rather than hope).
fn cli_env(
    dir: &std::path::Path,
    url: &str,
    args: &[&str],
    stdin: Option<&str>,
    envs: &[(&str, &str)],
) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .envs(envs.iter().copied())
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
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}
/// A message's text, read from legacy's ARRAY-of-parts form.
///
/// `convertAnthropicRequestToOpenAI` pushes
/// `mapAnthropicUserBlocksToOpenAIContent`'s result, which is always an array even
/// for a single text block (`src/services/api/openaiCompat.ts:195-198`). Reading
/// `message["content"].as_str()` matched NOTHING once the port stopped collapsing a
/// single text block to a bare string, and every caller below then failed as
/// "the prompt is missing" rather than "the helper uses the wrong shape".
fn message_text(message: &Value) -> Option<String> {
    message["content"].as_array().map(|parts| {
        parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<String>()
    })
}

fn user_prompts(request: &Value) -> Vec<String> {
    // Legacy merges adjacent user turns (messages.ts:2187-2195), so the
    // system-reminder and the prompt are blocks of ONE message. Filter blocks,
    // not whole messages: a per-message filter would drop the merged turn.
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter_map(|block| block["text"].as_str())
        .filter(|text| !text.starts_with("<system-reminder>\n"))
        .map(str::to_owned)
        .collect()
}

fn response(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}
fn call(name: &str, id: &str, input: Value) -> String {
    json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":input.to_string()}}]},"finish_reason":"tool_calls"}]}).to_string()
}
fn received(rx: mpsc::Receiver<Vec<Value>>, handle: thread::JoinHandle<()>) -> Vec<Value> {
    let result = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    result
}
#[test]
fn permission_flags_activate_builtin_and_deny_overrides_allow() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.txt"), "visible").unwrap();
    let (url, rx, handle) = fixture(vec![
        call("Read", "one", json!({"file_path":"sample.txt"})),
        response("ok"),
    ]);
    let out = cli(
        dir.path(),
        &url,
        // Prompts precede the variadic tool flags: legacy declares
        // `--allowedTools <tools...>` (`src/main.tsx:994`), so commander
        // consumes every following bare word as a tool name.
        &["-p", "read", "--allowed-tools", "Read"],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = received(rx, handle);
    // `--allowed-tools` is a grant, not a filter (legacy `alwaysAllowRules`):
    // the full built-in set is still advertised, in the partition-sorted order
    // `assembleToolPool` uses. Assert the ordering property itself rather than
    // naming a specific first tool -- the alphabetically-first built-in changes
    // whenever a tool is added, and pinning it made this test break on the
    // unrelated addition of `Agent`. The grant's real effect (Read needs no
    // prompt) is proven by the executed call below.
    let advertised: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert!(
        advertised.windows(2).all(|pair| pair[0] <= pair[1]),
        "built-ins must be advertised in sorted order: {advertised:?}"
    );
    assert!(advertised.contains(&"Read"), "{advertised:?}");
    assert!(advertised.contains(&"Write"), "{advertised:?}");
    assert!(
        requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("visible")
    );
    let (url, rx, handle) = fixture(vec![
        call("Read", "two", json!({"file_path":"sample.txt"})),
        response("ok"),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "read",
            "--allowed-tools",
            "Read",
            "--disallowed-tools",
            "Read",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = received(rx, handle);
    assert!(
        requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("denied")
    );
}
#[test]
fn add_dir_exposes_an_extra_workspace_root_to_tools() {
    let dir = tempfile::tempdir().unwrap();
    let extra = tempfile::tempdir().unwrap();
    let extra_file = extra.path().join("external.txt");
    std::fs::write(&extra_file, "extra workspace content").unwrap();
    let (url, rx, handle) = fixture(vec![
        call(
            "Read",
            "extra",
            json!({"file_path": extra_file.to_string_lossy()}),
        ),
        response("ok"),
    ]);
    let extra_path = extra.path().to_str().unwrap();
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "read",
            "--add-dir",
            extra_path,
            "--allowed-tools",
            "Read",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = received(rx, handle);
    assert!(
        requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("extra workspace content")
    );
}
#[test]
fn process_hooks_modify_input_report_success_and_failure_events() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("actual.txt"), "hook modified").unwrap();
    let hook = dir.path().join("hook.json");
    let script = dir.path().join("modify.cjs");
    // `.cjs`, not `.js`. The body is CommonJS (`require`), and node decides the
    // module system from the nearest `package.json`: when this fixture's temp
    // directory happens to sit inside a tree whose `package.json` says
    // `"type": "module"`, a `.js` file is loaded as ESM and `require` throws
    // `ReferenceError: require is not defined in ES module scope`. Measured: with
    // the real `%TEMP%` unavailable on this host the fixture lands under the
    // checkout, whose `package.json` is `"type": "module"`, so a `.js` script
    // failed at load, the hook answered with a non-blocking diagnostic, and the
    // assertion on the rewritten input failed — a fixture bug that read exactly
    // like a hook-wiring defect. `.cjs` pins the module system regardless of
    // where the temp directory ends up.
    std::fs::write(
        &script,
        "const fs = require('fs');\nconst v = JSON.parse(fs.readFileSync(0, 'utf8'));\nprocess.stderr.write('hook-progress-stderr');\nsetTimeout(() => { console.log(JSON.stringify(v.event === 'PreToolUse' ? {decision:'modify', payload:{file_path:'actual.txt'}} : {decision:'allow'})); }, 1200);\n",
    )
    .unwrap();
    let entry = json!({"command":"node", "args":[script]});
    std::fs::write(
        &hook,
        json!({"PreToolUse":entry,"PostToolUse":entry,"PostToolUseFailure":entry}).to_string(),
    )
    .unwrap();
    let stream = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"hook-call\",\"type\":\"function\",\"function\":{\"name\":\"Read\",\"arguments\":\"{\\\"file_path\\\":\\\"missing.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
    let finish = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, rx, handle) = fixture(vec![stream.into(), finish.into()]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy exits 1 with
            // "When using --print, --output-format=stream-json requires --verbose".
            "--verbose",
            "--tools",
            "Read",
            "--hooks-config",
            hook.to_str().unwrap(),
            "--output-format",
            "stream-json",
            "--include-hook-events",
            "ask",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["subtype"] == "hook_started")
            .count(),
        2
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["subtype"] == "hook_response")
            .count(),
        2
    );
    // `src/cli/print.ts:655-669`: key order is part of the wire bytes because
    // `serde_json` runs with `preserve_order`.
    let response = lines
        .iter()
        .find(|line| line["subtype"] == "hook_response")
        .expect("a hook_response frame");
    let keys = response
        .as_object()
        .expect("object frame")
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "type",
            "subtype",
            "hook_id",
            "hook_name",
            "hook_event",
            "output",
            "stdout",
            "stderr",
            "exit_code",
            "outcome",
            "uuid",
            "session_id"
        ],
        "{response}"
    );
    assert_eq!(response["exit_code"], 0, "{response}");
    // The decision-document path drains the reader threads for a bounded grace
    // before returning, so `stdout` carries the document itself rather than an
    // empty string (`hookEvents.ts:153-177` reports `result.stdout`).
    assert!(
        response["stdout"]
            .as_str()
            .unwrap_or_default()
            .contains("\"decision\""),
        "{response}"
    );
    // The hook writes stderr immediately and delays its decision by 1.2s, so
    // the 1s poll must have emitted at least one live frame.
    let progress = lines
        .iter()
        .find(|line| line["subtype"] == "hook_progress")
        .unwrap_or_else(|| panic!("no hook_progress frame: {lines:?}"));
    let progress_keys = progress
        .as_object()
        .expect("object frame")
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert_eq!(
        progress_keys,
        [
            "type",
            "subtype",
            "hook_id",
            "hook_name",
            "hook_event",
            "stdout",
            "stderr",
            "output",
            "uuid",
            "session_id"
        ],
        "{progress}"
    );
    assert!(
        progress["stderr"]
            .as_str()
            .unwrap_or_default()
            .contains("hook-progress-stderr"),
        "{progress}"
    );
    assert_eq!(progress["output"], progress["stderr"], "{progress}");
    // Legacy spells the event with `HookEvent`'s own name, not Rust's `Debug`.
    assert_eq!(response["hook_event"], "PreToolUse", "{response}");
    assert_eq!(lines.last().unwrap()["subtype"], "success");
    let requests = received(rx, handle);
    assert!(
        requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("hook modified")
    );
}
#[test]
fn skill_allowed_tools_grants_without_capping_the_tool_set() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(".claude/skills/audit");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\nname: audit\nallowed-tools: Read\n---\nReview $ARGUMENTS",
    )
    .unwrap();
    let (url, rx, handle) = fixture(vec![response("done")]);
    let out = cli(dir.path(), &url, &["-p", "/audit sample.txt"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = received(rx, handle);
    assert_eq!(
        user_prompts(&first[0]),
        vec!["Review sample.txt".to_owned()]
    );
    // Legacy treats a skill's `allowed-tools` as a grant, not a cap
    // (`alwaysAllowRules.command`): every enabled tool stays advertised, so
    // Write and Edit -- which the skill did not list -- must still appear.
    let advertised: Vec<&str> = first[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert!(advertised.contains(&"Read"), "{advertised:?}");
    assert!(advertised.contains(&"Write"), "{advertised:?}");
    assert!(advertised.contains(&"Glob"), "{advertised:?}");
    std::fs::write(dir.path().join("sample.txt"), "skill target").unwrap();
    // A granted tool (Read) executes without a prompt.
    let (url, rx, handle) = fixture(vec![
        call("Read", "scoped", json!({"file_path":"sample.txt"})),
        response("done"),
    ]);
    let out = cli(dir.path(), &url, &["-p", "/audit sample.txt"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let messages = received(rx, handle);
    assert!(
        messages[1]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("skill target")
    );
    // A tool the skill did NOT grant (Glob) still executes when its baseline
    // permits it. This is the property the old cap violated by denying anything
    // outside `allowed-tools`.
    let (url, rx, handle) = fixture(vec![
        call("Glob", "scan", json!({"pattern":"*.txt"})),
        response("done"),
    ]);
    let out = cli(dir.path(), &url, &["-p", "/audit sample.txt"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let messages = received(rx, handle);
    let glob_result = messages[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        glob_result.contains("sample.txt"),
        "non-granted read tool must not be denied by the skill grant: {glob_result}"
    );
    assert!(
        !glob_result.contains("denied"),
        "non-granted read tool must not be denied by the skill grant: {glob_result}"
    );
}
/// A skill invoked through the `Skill` tool must carry the same grant semantics
/// as a `/skill-name` slash command: legacy `SkillTool.ts:775-806` `contextModifier`
/// unions `allowed-tools` into `alwaysAllowRules.command`, so calls later in the
/// same agent loop inherit the grant.
///
/// `--permission-mode dontAsk` denies anything that would prompt, which makes
/// Write (a write-kind tool) a clean probe: it is denied unless the skill's
/// grant reached it. `--allowed-tools Skill` grants only the Skill tool itself,
/// never Write, so Write can only succeed via propagation.
#[test]
fn skill_tool_grants_propagate_to_later_calls_in_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(".claude/skills/audit");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\nname: audit\nallowed-tools: Write\n---\nReview $ARGUMENTS",
    )
    .unwrap();
    let (url, rx, handle) = fixture(vec![
        call("Skill", "s1", json!({"skill": "audit"})),
        call(
            "Write",
            "w1",
            json!({"file_path": "granted.txt", "content": "via skill grant"}),
        ),
        response("done"),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "go",
            "--no-session-persistence",
            "--permission-mode",
            "dontAsk",
            "--allowed-tools",
            "Skill",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = received(rx, handle);
    let write_result = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == "w1")
        .and_then(|message| message["content"].as_str())
        .expect("the Write call must have its own tool result");
    assert!(
        !write_result.contains("denied"),
        "the skill's Write grant must propagate to the later call: {write_result}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("granted.txt")).unwrap(),
        "via skill grant"
    );
}

/// Control for the test above: with no `allowed-tools` in the skill, the same
/// Write call is denied under `dontAsk`, proving the grant is what allowed it.
#[test]
fn skill_without_grants_leaves_later_writes_denied_in_dont_ask_mode() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(".claude/skills/plain");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\nname: plain\n---\nJust a prompt $ARGUMENTS",
    )
    .unwrap();
    let (url, rx, handle) = fixture(vec![
        call("Skill", "s1", json!({"skill": "plain"})),
        call(
            "Write",
            "w1",
            json!({"file_path": "denied.txt", "content": "should not exist"}),
        ),
        response("done"),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "go",
            "--no-session-persistence",
            "--permission-mode",
            "dontAsk",
            "--allowed-tools",
            "Skill",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = received(rx, handle);
    let feed = requests[2]["messages"].to_string();
    assert!(feed.contains("denied"), "{feed}");
    assert!(
        !dir.path().join("denied.txt").exists(),
        "an ungranted write must not execute in dontAsk mode"
    );
}

#[test]
fn plugin_dir_prompt_command_is_executed_through_rust_main_chain() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("plugins");
    let plugin = plugins.join("reviewer");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("commands")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"reviewer","commands":"./commands"}"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("commands/check.md"),
        "---\ndescription: Review a target\n---\nReview $ARGUMENTS",
    )
    .unwrap();
    let (url, rx, handle) = fixture(vec![response("plugin done")]);
    let plugin_path = plugins.to_str().unwrap();
    let out = cli(
        dir.path(),
        &url,
        &[
            "--plugin-dir",
            plugin_path,
            "-p",
            "/reviewer:check src/main.rs",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = received(rx, handle);
    assert_eq!(
        user_prompts(&requests[0]),
        vec!["Review src/main.rs".to_owned()]
    );
}

/// A plugin's MCP servers are advertised with legacy's truncated `prompt()`
/// (`client.ts:1784-1789`, cap `:214-218`), not the raw `description()`.
///
/// This is the plugin loop's own call site in `main.rs::ToolRegistry::discover`
/// (`plugins::load_plugin_mcp_servers` -> `definitions.push`). It is a distinct
/// site from the `--mcp-config` loop (pinned by
/// `tools_mcp_preset_fixture::mcp_config_server_advertises_truncated_tool_description`)
/// and from startup discovery (pinned by
/// `mcp::tests::startup_servers_advertise_truncated_tool_descriptions`); only
/// this one reads a plugin directory.
///
/// DISCRIMINATES: reverting the call site to `tool.description` makes the
/// observed description the fixture's raw 5749 chars, which fails the first
/// assertion. The value is read out of the provider request body, so it pins
/// what was advertised rather than what any helper returns.
#[test]
fn plugin_mcp_server_advertises_truncated_tool_description() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("plugins");
    let plugin = plugins.join("longdocs");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({"name":"longdocs","version":"1.0.0"}).to_string(),
    )
    .unwrap();
    // `plugins::load_plugin_mcp_servers` reads `<root>/.mcp.json` even when the
    // manifest declares no `mcpServers` of its own (`plugins.rs:910-916`). The
    // server is qualified to `plugin:longdocs:long` (`:927`), whose public tool
    // name normalizes the colons to underscores.
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/mcp_long_description_fixture.py");
    std::fs::write(
        plugin.join(".mcp.json"),
        json!({"mcpServers":{"long":{"command":"python","args":[script.to_string_lossy()]}}})
            .to_string(),
    )
    .unwrap();
    let (url, rx, handle) = fixture(vec![response("plugin done")]);
    let out = cli_env(
        dir.path(),
        &url,
        &["-p", "--plugin-dir", plugins.to_str().unwrap(), "hello"],
        None,
        // Standard mode: with `ENABLE_TOOL_SEARCH` on, the plugin's tool is
        // deferred out of the advertised array and there is nothing here to
        // read. Both variables are named rather than inherited, because either
        // one decides whether this test can observe anything at all.
        &[
            ("ENABLE_TOOL_SEARCH", "false"),
            ("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "true"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = received(rx, handle);
    let advertised = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "mcp__plugin_longdocs_long__fixture_echo")
        .unwrap_or_else(|| {
            panic!(
                "the plugin's MCP tool must be advertised, got {}",
                requests[0]["tools"]
            )
        });
    let description = advertised["function"]["description"].as_str().unwrap();
    assert_eq!(
        description.chars().count(),
        2048 + 13,
        "the raw description reached the plugin tool list ({} chars)",
        description.chars().count()
    );
    assert!(description.starts_with("OpenAPI endpoint docs"));
    assert!(description.ends_with("\u{2026} [truncated]"));
}
#[test]
fn stream_input_keepalive_user_blocks_and_invalid_input() {
    let dir = tempfile::tempdir().unwrap();
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, rx, handle) = fixture(vec![sse.into()]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ],
        Some(
            "{\"type\":\"ping\"}\n{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n",
        ),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["type"] == "assistant")
            .count(),
        1
    );
    assert_eq!(lines.last().unwrap()["result"], "ok");
    assert_eq!(
        user_prompts(&received(rx, handle)[0]),
        vec!["hello".to_owned()]
    );
    let out = cli(
        dir.path(),
        "http://127.0.0.1:1",
        &[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ],
        Some("{bad}\n"),
    );
    assert!(!out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["subtype"], "error_during_execution");
}
#[test]
fn background_start_ps_and_logs_complete_with_local_provider() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = fixture(vec![response("background result")]);
    let start = cli(dir.path(), &url, &["--background", "-p", "hello"], None);
    assert!(
        start.status.success(),
        "{}",
        String::from_utf8_lossy(&start.stderr)
    );
    let launched: Value = serde_json::from_slice(&start.stdout).unwrap();
    let id = launched["id"].as_str().unwrap();
    let mut final_record = Value::Null;
    for _ in 0..60 {
        let ps = Command::new(env!("CARGO_BIN_EXE_codeness"))
            .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
            .arg("ps")
            .output()
            .unwrap();
        assert!(
            ps.status.success(),
            "{}",
            String::from_utf8_lossy(&ps.stderr)
        );
        final_record =
            serde_json::from_slice(ps.stdout.split(|byte| *byte == b'\n').next().unwrap()).unwrap();
        if matches!(final_record["state"].as_str(), Some("exited" | "failed")) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(final_record["id"], id);
    assert_eq!(final_record["state"], "exited", "{final_record}");
    let _ = received(rx, handle);
    assert_eq!(final_record["state"], "exited", "{final_record}");
    assert_eq!(final_record["exit_code"], 0);
    let logs = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .args(["logs", id])
        .output()
        .unwrap();
    assert!(logs.status.success());
    assert!(String::from_utf8_lossy(&logs.stdout).contains("background result"));
}

#[test]
fn worktree_flag_creates_isolated_session_project_before_provider_call() {
    let dir = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "codeness@example.invalid"]);
    run_git(&["config", "user.name", "CodeNess"]);
    std::fs::write(dir.path().join("README"), "fixture").unwrap();
    run_git(&["add", "README"]);
    run_git(&["commit", "-m", "initial"]);

    let (url, rx, handle) = fixture(vec![response("worktree result")]);
    let out = cli(
        dir.path(),
        &url,
        &["-p", "--worktree", "topic", "hello"],
        None,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.path().join(".claude/worktrees/topic/README").is_file());
    let requests = received(rx, handle);
    assert_eq!(user_prompts(&requests[0]), vec!["hello".to_owned()]);
    assert!(
        requests[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "system"
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("Current branch: worktree-topic"))
            })
    );

    let sessions = dir.path().join("config/data/sessions");
    let session_file = std::fs::read_dir(sessions)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
        .unwrap();
    let session: Value = serde_json::from_slice(&std::fs::read(session_file).unwrap()).unwrap();
    assert_eq!(session["metadata"]["worktree"], "topic");
    assert!(
        session["metadata"]["cwd"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with("/.claude/worktrees/topic")
    );
}

#[test]
fn unavailable_services_fail_and_background_argument_boundary_is_explicit() {
    let dir = tempfile::tempdir().unwrap();
    for (args, prefix) in [
        // `--chrome` now reaches the startup hook; with no credential in this
        // fixture it fails at the provider gate with the CLI's `codeness:`
        // prefix, the same as the other unavailable paths. (It used to fail
        // earlier, at validation, with legacy's `Error: ` prefix.)
        (vec!["--chrome"], "codeness:"),
        (vec!["--remote"], "codeness:"),
        (vec!["--worktree"], "codeness:"),
        (vec!["attach", "x"], "codeness:"),
        (vec!["--bg"], "codeness:"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_codeness"))
            .current_dir(dir.path())
            .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.starts_with(prefix),
            "expected prefix {prefix:?}, got: {stderr}"
        );
    }

    // Bare `daemon` is no longer an unavailable service: it runs the
    // foreground supervisor over the registered probe worker and exits 0.
    let out = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .args(["daemon"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("daemon stopped: pid") && stdout.contains("workers 1"),
        "{stdout}"
    );
}
