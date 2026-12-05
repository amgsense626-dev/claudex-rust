use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

type TestProvider = (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>);

fn server(replies: Vec<String>) -> TestProvider {
    server_with_status(replies.into_iter().map(|body| ("200 OK", body)).collect())
}

fn server_with_status(replies: Vec<(&'static str, String)>) -> TestProvider {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, reply) in replies {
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
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

fn cli(dir: &std::path::Path, url: &str, args: &[&str]) -> std::process::Output {
    cli_with_env(dir, url, args, &[])
}

/// Same as [`cli`], with extra environment variables. Used by tests that
/// exercise an env-var-driven contract (for example
/// `MAX_STRUCTURED_OUTPUT_RETRIES`).
fn cli_with_env(
    dir: &std::path::Path,
    url: &str,
    args: &[&str],
    env: &[(&str, &str)],
) -> std::process::Output {
    scrubbed_command(dir, url)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

/// A provider-request message's text, reading whichever shape that message uses.
///
/// BOTH occur: a system message's `content` is a string
/// (`src/services/api/openaiCompat.ts:186`) and so is an assistant message's joined
/// text (`:239`), while a USER message's is legacy's ARRAY of parts (`:195-198`,
/// always an array even for a single text block). Reading only `content.as_str()`
/// stopped matching user messages once the port stopped collapsing a single text
/// block to a bare string, and reading only the array form returns `None` for the
/// system message — so this accepts both, and a caller that wants to pin a shape
/// must assert it itself.
fn message_text(message: &Value) -> Option<String> {
    match message["content"].as_str() {
        Some(text) => Some(text.to_owned()),
        None => message["content"].as_array().map(|parts| {
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect()
        }),
    }
}

fn response(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}

/// A streaming (SSE) completion body. `server()` serves any reply that starts
/// with `data:` as `text/event-stream`, which is what a `-p
/// --output-format stream-json` run reads from the provider — a plain-JSON
/// `response()` there would never close the SSE stream and hang to timeout.
fn stream_response(text: &str) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]})
    )
}

/// Text mode (the `-p` default) has **no** result envelope on failure. Legacy
/// `src/cli/print.ts:935-956` switches on the terminal subtype and
/// `writeToStdout`s one of four fixed sentences, with no trailing newline
/// (`src/utils/process.ts:28` writes verbatim). The error object itself goes to
/// stderr and sets the nonzero exit code.
///
/// `--max-turns` had no CLI-level coverage at all before this test.
#[test]
fn text_mode_max_turns_writes_the_legacy_sentence_to_stdout_without_newline() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.txt"), "x").unwrap();
    // One provider turn that calls a tool, so the loop wants a second turn and
    // `--max-turns 1` trips at the top of it.
    let tool_turn = json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"g1","type":"function","function":{"name":"Glob","arguments":"{\"pattern\":\"*.txt\"}"}}]},"finish_reason":"tool_calls"}]}).to_string();
    let (url, _rx, handle) = server(vec![tool_turn]);
    let output = cli(
        dir.path(),
        &url,
        &["-p", "--no-session-persistence", "--max-turns", "1", "go"],
    );
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "Error: Reached max turns (1)"
    );
    // Legacy appends no newline here (only the `success` branch adds its own).
    assert!(
        !output.stdout.ends_with(b"\n"),
        "text failure sentence must not gain a trailing newline"
    );
    // The envelope shape must not leak into text mode.
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("\"type\":\"result\""),
        "text mode must not emit a result envelope"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Reached max turns"));
    handle.join().unwrap();
}

#[test]
fn explicit_file_inline_and_default_settings_share_the_same_native_session() {
    let dir = tempfile::tempdir().unwrap();
    let named_settings = dir.path().join("named settings.json");
    std::fs::write(&named_settings, "{}").unwrap();
    let id = "18948925-c29a-4b26-8fd5-effa13c536af";
    let (url, rx, handle) = server(vec![response("one"), response("two"), response("three")]);
    let saved = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{id}.json"));
    for (settings, mode, prompt) in [
        (
            Some(named_settings.to_str().unwrap()),
            "--session-id",
            "first",
        ),
        (Some("{}"), "--resume", "second"),
        (None, "--resume", "third"),
    ] {
        let mut cmd = scrubbed_command(dir.path(), &url);
        cmd.env("CODENESS_MIRROR_LEGACY_SESSION", "0");
        if let Some(value) = settings {
            cmd.args(["--settings", value]);
        }
        let output = cmd.args(["-p", mode, id, prompt]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let record: Value = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
        assert_eq!(record["id"], id);
    }
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    handle.join().unwrap();
    let assistants: Vec<_> = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "assistant")
        .filter_map(message_text)
        .collect();
    assert_eq!(assistants, ["one", "two"]);
    let show = isolated_command(dir.path())
        .args(["session", "show", id])
        .output()
        .unwrap();
    assert!(show.status.success() && String::from_utf8_lossy(&show.stdout).contains(id));
    assert_eq!(std::fs::read_to_string(named_settings).unwrap(), "{}");
}

#[test]
fn default_persistence_replays_tool_history_after_rich_text_rich_and_rewind() {
    let dir = tempfile::tempdir().unwrap();
    let id = "e4f5a6b7-8293-4d0e-9f2a-3b4c5d6e7f80";
    let saved = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{id}.json"));
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(dir.path().join("sample.txt"), "tool fixture").unwrap();
    std::fs::write(dir.path().join("later.txt"), "discarded file body").unwrap();
    let tool = |id: &str, path: &str| {
        let args = json!({"file_path":path}).to_string();
        json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"Read","arguments":args}}]},"finish_reason":"tool_calls"}]}).to_string()
    };
    let (url, rx, handle) = server(vec![
        tool("read-1", "sample.txt"),
        response("first"),
        response("plain"),
        tool("read-2", "later.txt"),
        response("rich again"),
        response("after rewind"),
    ]);
    let mut records = Vec::new();
    for (mode, flags, prompt) in [
        (
            "--session-id",
            &["--tools", "Read", "--"][..],
            "first prompt",
        ),
        ("--resume", &[][..], "second prompt"),
        ("--resume", &["--tools", "Read", "--"][..], "third prompt"),
        (
            "--resume",
            &["--rewind-to", "2", "--tools", "Read", "--"][..],
            "rewound prompt",
        ),
    ] {
        let output = scrubbed_command(dir.path(), &url)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &home)
            .env("LOCALAPPDATA", &home)
            .args(["-p", mode, id])
            .args(flags)
            .arg(prompt)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        records.push(serde_json::from_slice::<Value>(&std::fs::read(&saved).unwrap()).unwrap());
    }
    let requests = rx.recv_timeout(Duration::from_secs(8)).unwrap();
    handle.join().unwrap();

    let all = [
        "first prompt",
        "first",
        "second prompt",
        "plain",
        "third prompt",
        "rich again",
    ];
    let rewound = ["first prompt", "first", "rewound prompt", "after rewind"];
    let boundaries = [&all[..2], &all[..4], &all[..], &rewound[..]];
    for (stage, (record, expected)) in records.iter().zip(boundaries).enumerate() {
        let text: Vec<_> = record["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(text, expected, "stage {stage}: native rewind boundaries");
        let pairs: Vec<_> = record["rich_history"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().unwrap())
            .filter_map(|b| {
                ["ToolUse", "ToolResult"]
                    .into_iter()
                    .find_map(|k| b[k]["id"].as_str().map(|id| (k, id)))
            })
            .collect();
        let mut expected = vec![("ToolUse", "read-1"), ("ToolResult", "read-1")];
        if stage == 2 {
            expected.extend([("ToolUse", "read-2"), ("ToolResult", "read-2")]);
        }
        assert_eq!(pairs, expected, "stage {stage}: native tool history");
    }

    assert_eq!(requests.len(), 6);
    for (index, req) in requests.iter().enumerate() {
        let mut events = Vec::new();
        for row in req["messages"].as_array().unwrap() {
            match row["role"].as_str() {
                Some("assistant") => {
                    if let Some(calls) = row["tool_calls"].as_array() {
                        events.extend(calls.iter().map(|c| ("call", c["id"].as_str().unwrap())));
                    }
                }
                Some("tool") => events.push(("result", row["tool_call_id"].as_str().unwrap())),
                _ => {}
            }
        }
        let mut expected = Vec::new();
        if index > 0 {
            expected.extend([("call", "read-1"), ("result", "read-1")]);
        }
        if index == 4 {
            expected.extend([("call", "read-2"), ("result", "read-2")]);
        }
        assert_eq!(events, expected, "POST {index}: ordered tool history");
    }
    let rich = requests[3]["messages"].as_array().unwrap();
    assert!(
        rich.iter()
            .any(|m| message_text(m).as_deref() == Some("second prompt"))
    );
    assert!(
        rich.iter()
            .any(|m| message_text(m).as_deref() == Some("plain"))
    );
    let rewind = requests[5]["messages"].as_array().unwrap();
    assert!(rewind.iter().any(|m| m["tool_call_id"] == "read-1"
        && message_text(m).is_some_and(|text| text.contains("tool fixture"))));
    assert!(
        rewind
            .iter()
            .any(|m| message_text(m).as_deref() == Some("first"))
    );
    assert!(!rewind.iter().any(|m| matches!(
        message_text(m).as_deref(),
        Some("second prompt" | "plain" | "third prompt" | "rich again")
    )));
}

#[test]
fn effort_flag_reaches_openai_rich_request() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server(vec![response("effort response")]);
    let output = cli(
        dir.path(),
        &url,
        &["-p", "--effort", "high", "use high effort"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests[0]["enable_thinking"], true);
    assert_eq!(requests[0]["reasoning_effort"], "high");
}

#[test]
fn invalid_environment_thinking_budget_does_not_turn_thinking_on() {
    for (raw, flags, enabled, budget) in [
        ("not-a-number", vec![], false, None),
        ("not-a-number", vec!["--thinking", "adaptive"], true, None),
        ("", vec![], true, Some(2048)),
        ("3072tail", vec![], true, Some(3072)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (url, rx, handle) = server(vec![response("ok")]);
        let output = scrubbed_command(dir.path(), &url)
            .env("MAX_THINKING_TOKENS", raw)
            .args([
                "-p",
                "--no-session-persistence",
                "--max-thinking-tokens",
                "2048",
            ])
            .args(flags)
            .arg("test budget")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let bodies = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        handle.join().unwrap();
        assert_eq!(bodies[0]["enable_thinking"], enabled, "env={raw:?}");
        assert_eq!(
            bodies[0].get("thinking_budget").and_then(Value::as_u64),
            budget,
            "env={raw:?}"
        );
    }
}

#[test]
fn continue_is_scoped_to_current_directory() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server(vec![response("first")]);
    let first = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--session-id",
            "f5a6b7c8-93a4-4e1f-8a3b-4c5d6e7f8091",
            "first",
        ],
    );
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let foreign = scrubbed_command(dir.path(), &url)
        .current_dir(other.path())
        .args(["-p", "--continue", "next"])
        .output()
        .unwrap();
    assert!(!foreign.status.success());
    assert!(String::from_utf8_lossy(&foreign.stderr).contains("--continue found no session"));
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 1);
    handle.join().unwrap();
}

#[test]
fn stream_input_envelope_emits_ordered_assistant_and_terminal_result() {
    let dir = tempfile::tempdir().unwrap();
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hey\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, rx, handle) = server(vec![sse.to_owned()]);
    let mut child = scrubbed_command(dir.path(), &url)
        .args([
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--replay-user-messages",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let kinds: Vec<_> = lines
        .iter()
        .map(|frame| {
            if frame["type"] == "stream_event" {
                frame["event"]["type"].as_str().unwrap()
            } else {
                frame["type"].as_str().unwrap()
            }
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "system",
            "user",
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "assistant",
            "message_stop",
            "result",
        ]
    );
    assert_eq!(lines[0]["subtype"], "init");
    assert!(!lines[0]["session_id"].as_str().unwrap().is_empty());
    let mut frame_ids = std::collections::HashSet::new();
    for frame in &lines {
        assert_eq!(
            frame["session_id"], lines[0]["session_id"],
            "{}",
            frame["type"]
        );
        let uuid = frame["uuid"].as_str().unwrap();
        assert_eq!(uuid.len(), 36);
        assert!(frame_ids.insert(uuid), "duplicate frame ID: {uuid}");
    }
    // The advertised pool is environment-sensitive (feature gates, -p
    // filtering), so pin its shape, not its count: an array holding the
    // always-on built-ins this run can never lose.
    let init_tools = lines[0]["tools"].as_array().unwrap();
    assert!(!init_tools.is_empty(), "init advertises the tool pool");
    for name in ["Read", "Write", "Edit"] {
        assert!(
            init_tools.iter().any(|t| t.as_str() == Some(name)),
            "init tools missing {name}: {init_tools:?}"
        );
    }
    assert_eq!(lines[1]["message"]["content"][0]["text"], "hi");
    assert_eq!(lines[4]["event"]["delta"]["text"], "hey");
    assert_eq!(lines[7]["message"]["content"][0]["text"], "hey");
    assert_eq!(lines[9]["result"], "hey");
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let messages = requests[0]["messages"].as_array().unwrap();
    let users: Vec<_> = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .collect();
    assert_eq!(
        users.len(),
        1,
        "reminders belong to the submitted user turn"
    );
    let blocks = users[0]["content"].as_array().unwrap();
    let (prompt, reminders) = blocks.split_last().unwrap();
    assert_eq!(prompt["text"], "hi");
    let reminders: Vec<_> = reminders
        .iter()
        .map(|block| {
            assert_eq!(block["type"], "text");
            block["text"]
                .as_str()
                .unwrap()
                .strip_prefix("<system-reminder>\n")
                .unwrap()
                .trim_end()
                .strip_suffix("</system-reminder>")
                .unwrap()
        })
        .collect();
    assert_eq!(reminders.len(), 2, "{reminders:?}");
    for label in [
        "skills are available for use with the Skill tool",
        "# currentDate",
    ] {
        let occurrences = reminders
            .iter()
            .map(|text| text.matches(label).count())
            .sum::<usize>();
        assert_eq!(occurrences, 1, "{label}: {reminders:?}");
    }
    handle.join().unwrap();
}

/// Build the child with a DETERMINISTIC credential environment: the
/// system/init apiKeySource is computed from the process env (auth.ts:227-351
/// port), so a fixture cannot inherit the harness shell's NODE_ENV /
/// ANTHROPIC_* / DOGE_API_KEY / CI — each would flip the branch the init
/// envelope reports. env_remove mirrors the auth:: test scrub discipline at
/// the process boundary.
fn cli_scrubbed(dir: &std::path::Path, url: &str, args: &[&str]) -> std::process::Output {
    scrubbed_command(dir, url).args(args).output().unwrap()
}

fn scrubbed_command(dir: &std::path::Path, url: &str) -> Command {
    let mut command = isolated_command(dir);
    command.args([
        "--api-format",
        "openai",
        "--base-url",
        url,
        "--model",
        "fixture",
    ]);
    command
}

fn isolated_command(dir: &std::path::Path) -> Command {
    let home = dir.join("user-profile");
    let local = home.join("AppData/Local");
    let roaming = home.join("AppData/Roaming");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::create_dir_all(&roaming).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("LOCALAPPDATA", local)
        .env("APPDATA", roaming)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        // Redirect the LEGACY home (~/.doge) into an EMPTY temp dir as well:
        // the provenance read walks it for the custom-api store + managed
        // primaryApiKey (auth.ts:257/1084), and this host has a real ~/.doge.
        // An empty store is what makes "none" deterministic AND keeps provider
        // resolution on the loopback mock (no Doge provider to hijack base_url).
        // It is a DIFFERENT directory from CODENESS_CONFIG_DIR on purpose: when
        // the two homes coincide, the native auto-memory path is by definition
        // "inside the read-only legacy home", and `ensure_memory_directory`
        // (prompt_memory.rs:536-561) correctly refuses to create it — which made
        // every fixture here die at startup. Emptiness, not coincidence, is what
        // the provenance assertions need.
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy"))
        .env("CODENESS_API_KEY", "fixture")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        // The init envelope computes apiKeySource from the process env
        // (auth.ts:227-351 port); NODE_ENV/CI inherited from a harness shell
        // would take the CI/test branch (auth.ts:269-301) — which THROWS
        // without a DOGE_API_KEY/OAuth token — so scrub them for a
        // deterministic outcome. DOGE_API_KEY is deliberately NOT set: it
        // would flip provider resolution to the Doge store and replace the
        // loopback base_url (the transport these fixtures speak over).
        // With none of the DOGE/OAuth/helper/managed signals present, every
        // branch of the port falls through to "none" — the value the
        // assertions pin. The non-"none" branches are pinned unit-level in
        // auth.rs against bun provenance probes; a DOGE_API_KEY-valued
        // wire test would need a provider config that keeps the mock.
        .env_remove("NODE_ENV")
        .env_remove("CI")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("DOGE_API_KEY")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR")
        .env_remove("CLAUDE_CODE_SIMPLE")
        .env_remove("CLAUDE_CODE_EFFORT_LEVEL")
        .env_remove("MAX_THINKING_TOKENS")
        .env_remove("ANTHROPIC_MODEL")
        .env_remove("CODENESS_MODEL")
        .env_remove("CODENESS_MODEL_FAST")
        .env_remove("CODENESS_MODEL_BALANCE")
        .env_remove("CODENESS_MODEL_QUALITY")
        .env_remove("CODENESS_LEGACY_MODEL_MIGRATION")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env("NO_PROXY", "127.0.0.1,localhost");
    command
}

#[test]
fn main_agent_model_and_effort_reach_the_active_provider() {
    let dir = tempfile::tempdir().unwrap();
    let native = dir.path().join("config");
    std::fs::create_dir(&native).unwrap();
    let mapped = json!({"fast":{"providerId":"lab","model":"Lab/Fast.v2"}});
    for (selection, tier_map, flags, expected, level) in [
        (
            json!({"modelTier":"fast"}),
            mapped.clone(),
            vec![],
            "Lab/Fast.v2",
            "medium",
        ),
        (
            json!({"model":"Lab/Fast.v2"}),
            mapped.clone(),
            vec!["--effort", "low"],
            "Lab/Fast.v2",
            "low",
        ),
        (
            json!({"model_tier":"fast"}),
            mapped.clone(),
            vec!["--effort", "low"],
            "Lab/Fast.v2",
            "low",
        ),
        (
            json!({"model":"Lab/sonnet-Custom"}),
            mapped.clone(),
            vec![],
            "Lab/sonnet-Custom",
            "medium",
        ),
        (
            json!({"modelTier":"fast"}),
            json!({}),
            vec![],
            "Lab/Parent.v1",
            "medium",
        ),
        (
            json!({"modelTier":"fast"}),
            mapped.clone(),
            vec!["--model", "Lab/Explicit"],
            "Lab/Explicit",
            "medium",
        ),
    ] {
        let (url, rx, handle) = server(vec![response("agent reply")]);
        let profile = json!({"current_provider_id":"lab","providers":[{
            "id":"lab","name":"Fixture","model":"Lab/Parent.v1","base_url":url,"api_format":"openai","api_key_env":"LAB_TEST_KEY"
        }]});
        std::fs::write(native.join("config.json"), profile.to_string()).unwrap();
        let settings = json!({"modelSelection":tier_map,"effortLevel":"high"}).to_string();
        std::fs::write(native.join("settings.json"), &settings).unwrap();
        let mut definition =
            json!({"description":"fixture","prompt":"Answer the question.","effort":"medium"});
        definition
            .as_object_mut()
            .unwrap()
            .extend(selection.as_object().unwrap().clone());
        let agents = json!({"specialist":definition}).to_string();
        let output = isolated_command(dir.path())
            .env("LAB_TEST_KEY", "fixture")
            .args([
                "-p",
                "--no-session-persistence",
                "--agent",
                "specialist",
                "--agents",
                &agents,
            ])
            .args(flags)
            .arg("test prompt")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        handle.join().unwrap();
        assert_eq!(requests[0]["model"], expected);
        assert_eq!(requests[0]["reasoning_effort"], level);
        assert_eq!(
            std::fs::read_to_string(native.join("settings.json")).unwrap(),
            settings
        );
    }
}

#[test]
fn an_openai_request_does_not_preconnect_to_an_unselected_messages_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let stale = TcpListener::bind("127.0.0.1:0").unwrap();
    stale.set_nonblocking(true).unwrap();
    let stale_url = format!("http://{}", stale.local_addr().unwrap());
    let config = dir.path().join("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"env":{"ANTHROPIC_BASE_URL":stale_url}}).to_string(),
    )
    .unwrap();
    let (active_url, requests, active) = server(vec![response("selected endpoint")]);
    let mut command = scrubbed_command(dir.path(), &active_url);
    for key in [
        "CODENESS_HTTPS_PROXY",
        "CODENESS_HTTP_PROXY",
        "CODENESS_PROXY",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_CLIENT_CERT",
        "CLAUDE_CODE_CLIENT_KEY",
        "ANTHROPIC_UNIX_SOCKET",
    ] {
        command.env_remove(key);
    }
    let output = command
        .env("ANTHROPIC_BASE_URL", &stale_url)
        .args(["-p", "--no-session-persistence", "test"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "selected endpoint"
    );
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(5)).unwrap().len(),
        1
    );
    active.join().unwrap();
    assert!(matches!(stale.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
}

#[test]
fn anthropic_compatible_agents_use_capabilities_and_reject_retired_family_names() {
    let dir = tempfile::tempdir().unwrap();
    let native = dir.path().join("config");
    std::fs::create_dir(&native).unwrap();
    // Capability selectors work and inherit the provider model when no tier
    // mapping is configured; retired family names are refused instead of
    // silently becoming deployment IDs.
    let selections = [
        (json!({"modelTier":"quality"}), "Lab/Parent.v1"),
        (json!({"modelTier":"balance"}), "Lab/Parent.v1"),
        (json!({"modelTier":"fast"}), "Lab/Parent.v1"),
        (json!({"model":"Lab/sonnet-Custom"}), "Lab/sonnet-Custom"),
    ];
    let reply = json!({"id":"fixture","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":2,"output_tokens":1}}).to_string();
    let (url, rx, server) = server(vec![reply; selections.len()]);
    let profile = json!({"current_provider_id":"custom","providers":[{
        "id":"custom","name":"Private Messages gateway","model":"Lab/Parent.v1","base_url":url,"api_format":"anthropic","api_key_env":"LAB_TEST_KEY"
    }]});
    std::fs::write(native.join("config.json"), profile.to_string()).unwrap();
    for (selection, _) in &selections {
        let mut def = json!({"description":"fixture","prompt":"p"});
        def.as_object_mut()
            .unwrap()
            .extend(selection.as_object().unwrap().clone());
        let output = isolated_command(dir.path())
            .env("LAB_TEST_KEY", "fixture")
            .env_remove("ANTHROPIC_DEFAULT_OPUS_MODEL")
            .env_remove("ANTHROPIC_DEFAULT_SONNET_MODEL")
            .env_remove("ANTHROPIC_DEFAULT_HAIKU_MODEL")
            .args([
                "-p",
                "--no-session-persistence",
                "--agent",
                "specialist",
                "--agents",
                &json!({"specialist":def}).to_string(),
                "test prompt",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    server.join().unwrap();
    assert_eq!(requests.len(), selections.len());
    for (body, (_, model)) in requests.iter().zip(selections) {
        assert_eq!(body["model"], model);
    }
    for retired in ["sonnet", "opus", "haiku", "fable"] {
        let definition = json!({"description":"fixture","prompt":"p","model":retired});
        let output = isolated_command(dir.path())
            .env("LAB_TEST_KEY", "fixture")
            .args([
                "-p",
                "--no-session-persistence",
                "--agent",
                "specialist",
                "--agents",
                &json!({"specialist":definition}).to_string(),
                "test prompt",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{retired} must be refused");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("retired model-family"), "{retired}: {error}");
    }
}

#[test]
fn resumed_main_agent_uses_the_new_tier_mapping_and_previous_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let native = dir.path().join("config");
    std::fs::create_dir(&native).unwrap();
    let (url, rx, server) = server(vec![
        response("first agent reply"),
        response("resumed reply"),
    ]);
    let profile = json!({"current_provider_id":"lab","providers":[{
        "id":"lab","name":"Fixture","model":"Lab/Parent.v1","base_url":url,"api_format":"openai","api_key_env":"LAB_TEST_KEY"
    }]});
    std::fs::write(native.join("config.json"), profile.to_string()).unwrap();
    let id = "096f1f34-9e45-4bbf-8cb4-a5e36d471b97";
    let agents = r#"{"reviewer":{"description":"fixture","prompt":"Answer briefly.","modelTier":"quality","effort":"low"}}"#;
    for (model, flags, prompt) in [
        (
            "Lab/Yesterday",
            vec!["--session-id", id, "--agent", "reviewer"],
            "first question",
        ),
        ("Lab/Today", vec!["--resume", id], "second question"),
    ] {
        std::fs::write(
            native.join("settings.json"),
            json!({"modelSelection":{"quality":model}}).to_string(),
        )
        .unwrap();
        let output = isolated_command(dir.path())
            .env("LAB_TEST_KEY", "fixture")
            .args(["-p", "--agents", agents])
            .args(flags)
            .arg(prompt)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let bodies = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    server.join().unwrap();
    assert_eq!(bodies[0]["model"], "Lab/Yesterday");
    assert_eq!(bodies[1]["model"], "Lab/Today");
    assert_eq!(bodies[1]["reasoning_effort"], "low");
    assert!(bodies[1]["messages"].as_array().unwrap().iter().any(
        |m| m["role"] == "assistant" && message_text(m).as_deref() == Some("first agent reply")
    ));
}

#[test]
fn main_agent_model_selection_cannot_escape_the_active_profile_or_allowlist() {
    let dir = tempfile::tempdir().unwrap();
    let native = dir.path().join("config");
    std::fs::create_dir(&native).unwrap();
    let base = "http://127.0.0.1:1";
    let profile = json!({"current_provider_id":"lab","providers":[{
        "id":"lab","name":"Fixture","model":"Lab/Parent.v1","base_url":base,"api_format":"openai","api_key_env":"LAB_TEST_KEY"
    }]});
    std::fs::write(native.join("config.json"), profile.to_string()).unwrap();
    for (settings, reason) in [
        (
            json!({"modelSelection":{"fast":{"providerId":"other","model":"Other/Fast"}}}),
            "provider",
        ),
        (
            json!({"availableModels":["Lab/Parent.v1"],"modelSelection":{"fast":"Lab/Restricted"}}),
            "not allowed",
        ),
    ] {
        std::fs::write(native.join("settings.json"), settings.to_string()).unwrap();
        let output = isolated_command(dir.path())
            .env("LAB_TEST_KEY", "fixture")
            .env("CODENESS_MAX_RETRIES", "0")
            .args([
                "-p",
                "--no-session-persistence",
                "--agent",
                "specialist",
                "--agents",
                r#"{"specialist":{"description":"fixture","prompt":"p","modelTier":"fast"}}"#,
                "test prompt",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("Agent") && error.contains(reason), "{error}");
    }
}

#[test]
fn nonpersistent_local_command_frames_share_one_session_id() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli_scrubbed(
        dir.path(),
        "http://127.0.0.1:1",
        &[
            "-p",
            "--no-session-persistence",
            "--verbose",
            "--output-format",
            "stream-json",
            "/cost",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let frames: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        frames
            .iter()
            .map(|f| f["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["system", "assistant", "result"]
    );
    let id = frames[0]["session_id"].as_str().unwrap();
    assert!(!id.is_empty());
    assert!(frames.iter().all(|f| f["session_id"].as_str() == Some(id)));
    let ids: std::collections::HashSet<_> =
        frames.iter().map(|f| f["uuid"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), frames.len());
}

#[test]
fn parent_hooks_receive_the_same_session_id_as_the_sdk_without_requiring_a_transcript() {
    let recorder =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hook_notification_fixture.py");
    let names = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Stop",
        "SessionEnd",
    ];
    for (explicit_off, zero_days) in [(false, false), (true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let receipts = root.join("hook-receipts.jsonl");
        let entry = json!({"command":"python", "args":[recorder, receipts]});
        let hooks: serde_json::Map<_, _> = names
            .iter()
            .map(|&name| (name.to_owned(), entry.clone()))
            .collect();
        let path = root.join("hooks.json");
        std::fs::write(&path, Value::Object(hooks).to_string()).unwrap();
        std::fs::write(root.join("fixture.txt"), "local data").unwrap();
        if zero_days {
            std::fs::create_dir(root.join("config")).unwrap();
            std::fs::write(
                root.join("config/settings.json"),
                r#"{"cleanupPeriodDays":0}"#,
            )
            .unwrap();
        }
        let read = json!({"index":0,"id":"local-read","type":"function",
            "function":{"name":"Read","arguments":r#"{"file_path":"fixture.txt"}"#}});
        let call =
            json!({"choices":[{"delta":{"tool_calls":[read]},"finish_reason":"tool_calls"}]});
        let (url, requests, server) = server(vec![
            format!("data: {call}\n\ndata: [DONE]\n\n"),
            stream_response("done"),
        ]);
        let mut cmd = scrubbed_command(root, &url);
        if explicit_off {
            cmd.arg("--no-session-persistence");
        }
        let output = cmd
            .arg("--hooks-config")
            .arg(&path)
            .args(["-p", "--verbose", "--output-format", "stream-json"])
            .args([
                "--tools",
                "Read",
                "--allowed-tools",
                "Read",
                "--",
                "read file",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            requests.recv_timeout(Duration::from_secs(5)).unwrap().len(),
            2
        );
        server.join().unwrap();
        let parse_lines = |text: &str| -> Vec<Value> {
            text.lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        let frames = parse_lines(&String::from_utf8(output.stdout).unwrap());
        let id = frames[0]["session_id"].as_str().unwrap();
        assert!(!id.is_empty());
        assert_eq!(frames.last().unwrap()["result"], "done");
        assert!(frames.iter().all(|frame| frame["session_id"] == id));
        let events = parse_lines(&std::fs::read_to_string(receipts).unwrap());
        let observed: Vec<_> = events
            .iter()
            .map(|e| e["hook_event_name"].as_str().unwrap())
            .collect();
        assert_eq!(observed, names);
        for event in events {
            assert_eq!(
                event["session_id"], id,
                "{}: {event}",
                event["hook_event_name"]
            );
        }
        let record = root.join("config/data/sessions").join(format!("{id}.json"));
        assert_eq!(record.is_file(), !explicit_off && !zero_days);
    }
}

#[test]
fn persistence_policy_controls_session_files_but_not_the_provider_reply() {
    for (days, explicit_off, keep) in [
        (None, false, true),
        (None, true, false),
        (Some(0), false, false),
        (Some(2), false, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("config");
        std::fs::create_dir(&native).unwrap();
        if let Some(days) = days {
            std::fs::write(
                native.join("settings.json"),
                json!({"cleanupPeriodDays": days}).to_string(),
            )
            .unwrap();
        }
        let (url, rx, server) = server(vec![response("complete reply")]);
        let mut command = scrubbed_command(dir.path(), &url);
        command.env("CODENESS_MIRROR_LEGACY_SESSION", "1").arg("-p");
        if explicit_off {
            command.arg("--no-session-persistence");
        }
        let output = command.arg("transcript retention probe").output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            "complete reply"
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 1);
        server.join().unwrap();
        for (folder, extension) in [
            (native.join("data/sessions"), "json"),
            (dir.path().join("legacy/projects"), "jsonl"),
        ] {
            let files = walkdir::WalkDir::new(&folder)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|ext| ext == extension))
                .count();
            assert_eq!(
                files,
                usize::from(keep),
                "{folder:?}: days={days:?}, explicit_off={explicit_off}"
            );
        }
        assert!(
            !native.join("command_history.db").exists(),
            "a print-only session has no local command history"
        );
        if days == Some(0) {
            let refused = cli_scrubbed(
                dir.path(),
                "http://127.0.0.1:1",
                &["-p", "--continue", "resume"],
            );
            assert!(!refused.status.success());
            assert!(
                String::from_utf8_lossy(&refused.stderr)
                    .contains("--continue requires session persistence")
            );
        }
    }
}

/// Black-box pin for the system/init emission: the envelope is the FIRST
// stream message of a stream-json query (QueryEngine.ts:540), its required
// keys are all minted even without a persistence store, and the credential
// provenance reaches the wire as the RUNTIME source string (see
// cli_scrubbed for why this fixture deterministically yields "none").
#[test]
fn init_envelope_leads_stream_with_runtime_api_key_source() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server(vec![stream_response("ok")]);
    let output = cli_scrubbed(
        dir.path(),
        &url,
        &[
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy writes
            // "Error: When using --print, --output-format=stream-json requires
            // --verbose" and exits 1, so a fixture omitting it now fails
            // validation before reaching the stream it means to exercise.
            "--verbose",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "hi",
        ],
    );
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
    assert_eq!(init["apiKeySource"], "none");
    assert_eq!(init["model"], "fixture");
    assert_eq!(init["output_style"], "default");
    assert_eq!(init["permissionMode"], "default");
    assert_eq!(init["fast_mode_state"], "off");
    assert!(init.get("betas").is_none(), "no SDK beta was requested");
    // uuid and session_id must both be minted and non-empty even without
    // persistence (legacy getSessionId is process-level, state.ts:331).
    assert!(!init["uuid"].as_str().unwrap().is_empty());
    assert!(!init["session_id"].as_str().unwrap().is_empty());
    // claude_code_version is the bare package version, not the "(CodeNess
    // Legacy)" --version label: systemInit.ts:74 emits MACRO.VERSION, which is
    // `pkg.legacyVersion ?? pkg.version` (bootstrapMacro.ts:14) = `0.1.0-legacy`.
    // Read from package.json, not restated: the crate has no lib target to link,
    // and the old `env!("CARGO_PKG_VERSION")` here was the BARE Cargo version —
    // it agreed with the Rust producer only because that producer carried the
    // same wrong value. Both now come from the one legacyVersion field.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("package.json");
    let pkg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(manifest).unwrap()).unwrap();
    let expected_version = pkg
        .get("legacyVersion")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| pkg["version"].as_str().unwrap());
    assert_eq!(init["claude_code_version"], expected_version);
    let _requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    handle.join().unwrap();
}

/// Same envelope under `--bare`: the bare short-circuit (auth.ts:236-249)
/// reads DOGE_API_KEY then a flag-settings apiKeyHelper WITHOUT touching any
/// credential store, and with neither present it falls to "none" — proving
/// bare mode consults no store at all (CLAUDE_CONFIG_DIR is pointed at a
/// store-bearing path here, and the bare branch never looks at it). The init
/// line still leads the stream and its identity keys are minted without a
/// persistence store.
#[test]
fn bare_init_envelope_still_leads_with_minted_session_identity() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server(vec![stream_response("ok")]);
    let output = cli_scrubbed(
        dir.path(),
        &url,
        &[
            "-p",
            // Same requirement as the other stream-json fixtures below.
            "--verbose",
            "--bare",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "hi",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "system");
    assert_eq!(lines[0]["subtype"], "init");
    assert_eq!(lines[0]["apiKeySource"], "none");
    assert!(!lines[0]["session_id"].as_str().unwrap().is_empty());
    assert!(!lines[0]["uuid"].as_str().unwrap().is_empty());
    // The turn still completes after the init line.
    assert_eq!(lines.last().unwrap()["result"], "ok");
    let _requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    handle.join().unwrap();
}

#[test]
fn mcp_initialize_notification_precedes_discovery_and_schema_reaches_provider() {
    let dir = tempfile::tempdir().unwrap();
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
    let config = dir.path().join("mcp.json");
    std::fs::write(&config, json!({"mcpServers":{"fixture":{"command":"python","args":[script,"require_initialized"]}}}).to_string()).unwrap();
    let output = isolated_command(dir.path())
        .args(["mcp", "list", config.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (url, rx, handle) = server(vec![response("mcp ready")]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--mcp-config",
            config.to_str().unwrap(),
            "--tools",
            "mcp__fixture__fixture_echo",
            "--",
            "inspect",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        requests[0]["tools"][0]["function"]["name"],
        "mcp__fixture__fixture_echo"
    );
    assert_eq!(
        requests[0]["tools"][0]["function"]["parameters"]["required"][0],
        "value"
    );
    handle.join().unwrap();
}

#[test]
fn stream_tool_turn_emits_assistant_then_result_then_next_assistant_and_final() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("fixture.txt"), "local payload").unwrap();
    let call = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-stream\",\"type\":\"function\",\"function\":{\"name\":\"Read\",\"arguments\":\"{\\\"file_path\\\":\\\"fixture.txt\\\"}\"}}]},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
    let final_reply = "data: {\"choices\":[{\"delta\":{\"content\":\"finished\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, rx, handle) = server(vec![call.into(), final_reply.into()]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy writes
            // "Error: When using --print, --output-format=stream-json requires
            // --verbose" and exits 1, so a fixture omitting it now fails
            // validation before reaching the stream it means to exercise.
            "--verbose",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--tools",
            "Read",
            "--",
            "hello",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // system/init leads the stream (QueryEngine.ts:540). `--tools Read`
    // narrows by preset denial (permissionSetup.ts:902-909) against
    // `getToolsForDefaultPreset()`, which is
    // `getAllBaseTools().filter(isEnabled)` (`src/tools.ts:179-183`). Measured
    // on this host 2026-11-09 with `bun -e 'getToolsForDefaultPreset()'`
    // (clean env): 22 names, and `ToolSearch` IS one of them
    // (`ToolSearchTool.isEnabled()` = `isToolSearchEnabledOptimistic()`,
    // `ToolSearchTool.ts:305-307`; registry spread `src/tools.ts:247-249`).
    // So `--tools Read` denies it like any other unnamed preset member and the
    // advertised pool is exactly `Read`. The previous expectation of
    // `["Read", "ToolSearch"]` assumed the tool sits OUTSIDE the preset, which
    // the oracle disproves.
    assert_eq!(
        events
            .iter()
            .map(|v| v["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["system", "assistant", "user", "assistant", "result"]
    );
    assert_eq!(events[0]["subtype"], "init");
    assert_eq!(events[0]["tools"], serde_json::json!(["Read"]));
    assert_eq!(events[1]["message"]["content"][0]["id"], "call-stream");
    assert_eq!(
        events[2]["message"]["content"][0]["tool_use_id"],
        "call-stream"
    );
    assert_eq!(events[2].get("parent_tool_use_id"), Some(&Value::Null));
    assert!(
        events[2]["message"]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("local payload")
    );
    assert_eq!(events[4]["result"], "finished");
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 2);
    handle.join().unwrap();
}

#[test]
fn truncated_stream_emits_only_one_terminal_error_and_no_success() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server_with_status(vec![
        (
            "200 OK",
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".into(),
        ),
        (
            "400 Bad Request",
            json!({"error":{"message":"recovery was rejected"}}).to_string(),
        ),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`); without it legacy writes
            // "Error: When using --print, --output-format=stream-json requires
            // --verbose" and exits 1, so a fixture omitting it now fails
            // validation before reaching the stream it means to exercise.
            "--verbose",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "go",
        ],
    );
    assert!(!output.status.success());
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines.iter().filter(|line| line["type"] == "result").count(),
        1
    );
    assert_eq!(lines.last().unwrap()["is_error"], true);
    assert!(lines.iter().all(|line| line["type"] != "assistant"));
    assert!(
        lines
            .iter()
            .any(|line| line["event"]["delta"]["text"] == "partial")
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["stream"], true);
    assert_ne!(requests[1]["stream"], true);
}

#[test]
fn invalid_structured_tool_never_emits_success() {
    let dir = tempfile::tempdir().unwrap();
    let reply = json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"bad-schema","type":"function","function":{"name":"StructuredOutput","arguments":"{\"count\":\"wrong\"}"}}]},"finish_reason":"tool_calls"}]}).to_string();
    // Legacy's retry counter has no output-format gate (`src/cli/QueryEngine.ts:1004-1048`):
    // every attempt re-feeds an `is_error` tool_result, so a fixture that always
    // answers with the same invalid document needs one reply per attempt.
    let (url, rx, handle) = server(vec![reply; 5]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--json-schema",
            r#"{"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}"#,
            "count",
        ],
    );
    assert!(!output.status.success());
    let terminal: Value = serde_json::from_slice(&output.stdout).unwrap();
    // Legacy's own subtype for an exhausted structured-output budget
    // (`src/cli/QueryEngine.ts:1042-1048`, `:1004-1048`).
    assert_eq!(terminal["subtype"], "error_max_structured_output_retries");
    assert_eq!(terminal["is_error"], true);
    // The legacy sentence names the attempt budget (`QueryEngine.ts:1042-1044`).
    let errors = terminal["errors"].as_array().expect("errors array");
    assert!(
        errors[0]
            .as_str()
            .unwrap_or_default()
            .contains("after 5 attempts"),
        "{terminal}"
    );
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    handle.join().unwrap();
}

fn structured_tool_reply(id: &str, input: Value, stream: bool) -> String {
    let mut call = json!({"id":id,"type":"function","function":{"name":"StructuredOutput","arguments":input.to_string()}});
    if stream {
        call["index"] = json!(0);
        let delta =
            json!({"choices":[{"delta":{"tool_calls":[call]},"finish_reason":"tool_calls"}]});
        format!("data: {delta}\n\ndata: [DONE]\n\n")
    } else {
        json!({"choices":[{"message":{"content":null,"tool_calls":[call]},"finish_reason":"tool_calls"}]}).to_string()
    }
}

#[test]
fn structured_tool_errors_use_live_legacy_dependency_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let valid = json!({"a":1,"b":2});
    let (url, rx, handle) = server(vec![
        structured_tool_reply("dep-1", json!({"a":1}), false),
        structured_tool_reply("dep-2", valid.clone(), false),
    ]);
    let output = cli_with_env(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--json-schema",
            r#"{"type":"object","dependencies":{"a":["b"]}}"#,
            "go",
        ],
        &[
            ("MAX_STRUCTURED_OUTPUT_RETRIES", "2"),
            ("CLAUDE_CODE_MAX_RETRIES", "0"),
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let terminal: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(terminal["type"], "result");
    assert_eq!(terminal["subtype"], "success");
    assert_eq!(terminal["is_error"], false);
    assert_eq!(terminal["num_turns"], 2);
    assert_eq!(terminal["structured_output"], valid);
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 2);
    let tool = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "StructuredOutput")
        .unwrap();
    assert!(
        tool["function"]["description"]
            .as_str()
            .unwrap()
            .contains("exactly once")
    );
    assert_eq!(
        tool["function"]["parameters"]["dependencies"],
        json!({"a":["b"]})
    );
    let messages = requests[1]["messages"].as_array().unwrap();
    let feedback = messages.last().unwrap();
    assert_eq!(feedback["role"], "tool");
    assert_eq!(feedback["tool_call_id"], "dep-1");
    assert!(feedback["content"].as_str().unwrap().contains(
        "Output does not match required schema: root: must have property b when property a is present"
    ), "{feedback}");
    handle.join().unwrap();
}

#[test]
fn structured_output_retries_stop_at_the_legacy_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server(vec![
        structured_tool_reply("bad-1", json!({"count":"wrong"}), true),
        structured_tool_reply("bad-2", json!({"count":"still wrong"}), true),
    ]);
    let output = cli_with_env(
        dir.path(),
        &url,
        &[
            "-p",
            "--verbose",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--json-schema",
            r#"{"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}"#,
            "count",
        ],
        &[
            ("MAX_STRUCTURED_OUTPUT_RETRIES", "2"),
            ("CLAUDE_CODE_MAX_RETRIES", "0"),
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.iter().filter(|e| e["type"] == "result").count(), 1);
    let terminal = events.last().unwrap();
    assert_eq!(terminal["type"], "result");
    assert_eq!(terminal["subtype"], "error_max_structured_output_retries");
    assert_eq!(terminal["is_error"], true);
    assert_eq!(terminal["num_turns"], 2);
    assert_eq!(
        terminal["errors"],
        json!(["Failed to provide valid structured output after 2 attempts"])
    );
    assert!(terminal.get("structured_output").is_none());
    let feedback: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "user")
        .map(|e| &e["message"]["content"][0])
        .collect();
    assert_eq!(feedback.len(), 2);
    for (block, id) in feedback.into_iter().zip(["bad-1", "bad-2"]) {
        assert_eq!(block["type"], "tool_result");
        assert_eq!(block["tool_use_id"], id);
        assert_eq!(block["is_error"], true);
    }
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 2);
    handle.join().unwrap();
}

#[test]
fn invalid_structured_final_text_is_neither_retried_nor_committed() {
    let dir = tempfile::tempdir().unwrap();
    let id = "6103bc8a-6643-40da-8109-478825fc64fe";
    let saved = dir
        .path()
        .join("config/data/sessions")
        .join(format!("{id}.json"));
    let env = [
        ("MAX_STRUCTURED_OUTPUT_RETRIES", "2"),
        ("CLAUDE_CODE_MAX_RETRIES", "0"),
        ("CODENESS_MIRROR_LEGACY_SESSION", "0"),
    ];
    let (url, rx, handle) = server(vec![response("previous valid answer")]);
    let first = cli_with_env(dir.path(), &url, &["-p", "--session-id", id, "first"], &env);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 1);
    handle.join().unwrap();
    let read_session = || serde_json::from_slice::<Value>(&std::fs::read(&saved).unwrap()).unwrap();
    let before = read_session();
    assert_eq!(
        before["messages"].as_array().unwrap().last().unwrap()["content"],
        "previous valid answer"
    );
    for (answer, diagnostic) in [
        ("not json at all", "not valid JSON"),
        (r#"{"count":"wrong"}"#, "/count: must be integer"),
    ] {
        let (url, rx, handle) = server(vec![response(answer)]);
        let output = cli_with_env(
            dir.path(),
            &url,
            &[
                "-p",
                "--resume",
                id,
                "--output-format",
                "json",
                "--json-schema",
                r#"{"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}"#,
                "count",
            ],
            &env,
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let terminal: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(terminal["type"], "result");
        assert_eq!(terminal["subtype"], "error_during_execution");
        assert_eq!(terminal["is_error"], true);
        assert!(terminal.get("structured_output").is_none());
        assert!(
            terminal["errors"][0].as_str().unwrap().contains(diagnostic),
            "{terminal}"
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 1);
        handle.join().unwrap();
        let after = read_session();
        assert_eq!(after["messages"], before["messages"]);
        assert_eq!(after["rich_history"], before["rich_history"]);
    }
}

#[test]
fn schema_tool_result_is_final_and_is_not_dispatched() {
    let dir = tempfile::tempdir().unwrap();
    let reply = json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"structured-1","type":"function","function":{"name":"StructuredOutput","arguments":"{\"count\":2}"}}]},"finish_reason":"tool_calls"}]}).to_string();
    let (url, rx, handle) = server(vec![reply]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--json-schema",
            r#"{"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}"#,
            "count",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["structured_output"]["count"], 2);
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 1);
    // Legacy appends the synthetic output tool *after* the normal tool
    // filtering (`tools = [...tools, syntheticOutputResult.tool]` in
    // src/main.tsx, with the comment "Add SyntheticOutputTool to the tools
    // array AFTER getTools() filtering"), so it is advertised last, and the
    // built-in tools are still advertised alongside it.
    let advertised: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(advertised.last().copied(), Some("StructuredOutput"));
    assert!(advertised.contains(&"Read"));
    handle.join().unwrap();
}

#[test]
fn print_mode_compact_summarizes_and_persists_the_active_session() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server(vec![
        response("old answer"),
        response("recent answer"),
        response("Keep the repository migration goals and the recent request."),
    ]);

    for args in [
        vec![
            "-p",
            "--session-id",
            "a6b7c8d9-a4b5-4f20-9b4c-5d6e7f8091a2",
            "old question",
        ],
        vec![
            "-p",
            "--resume",
            "a6b7c8d9-a4b5-4f20-9b4c-5d6e7f8091a2",
            "recent question",
        ],
    ] {
        let output = cli(dir.path(), &url, &args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let compacted = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--resume",
            "a6b7c8d9-a4b5-4f20-9b4c-5d6e7f8091a2",
            "/compact preserve the important decisions",
        ],
    );
    assert!(
        compacted.status.success(),
        "{}",
        String::from_utf8_lossy(&compacted.stderr)
    );
    let stdout = String::from_utf8_lossy(&compacted.stdout);
    assert!(stdout.contains("Compacted conversation: summarized 2 messages"));

    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(requests.len(), 3);
    assert!(
        message_text(&requests[2]["messages"][1])
            .unwrap()
            .contains("preserve the important decisions")
    );

    let session: Value = serde_json::from_str(
        &std::fs::read_to_string(
            dir.path()
                .join("config/data/sessions/a6b7c8d9-a4b5-4f20-9b4c-5d6e7f8091a2.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let messages = session["messages"].as_array().unwrap();
    let joined = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // `/compact` now records the legacy boundary: the summarized prefix is
    // replaced by `getCompactUserSummaryMessage`, not a bare marker.
    assert!(
        joined.contains(
            "This session is being continued from a previous conversation that ran out of context."
        ),
        "{joined}"
    );
    assert!(
        joined.contains("Keep the repository migration goals and the recent request."),
        "{joined}"
    );
    assert!(joined.contains("read the full transcript at:"), "{joined}");
    assert!(
        !joined.contains("[Conversation summary]"),
        "the legacy continuation message replaced the old marker: {joined}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message["content"] == "recent question")
    );
    assert!(
        !messages
            .iter()
            .any(|message| message["content"] == "old question"
                || message["content"] == "old answer")
    );
    // The boundary and the compact-summary entry are persisted in the transcript
    // log so a resumed session can tell where the compaction happened.
    let transcript = serde_json::to_string(&session["transcript"]).unwrap();
    assert!(transcript.contains("compact_boundary"), "{transcript}");
    assert!(
        transcript.contains("\"trigger\":\"manual\""),
        "{transcript}"
    );
    assert!(transcript.contains("\"preTokens\""), "{transcript}");
    handle.join().unwrap();
}
