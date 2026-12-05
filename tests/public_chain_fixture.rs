use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn provider(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            let end = loop {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0, "request headers truncated");
                request.extend_from_slice(&chunk[..size]);
                if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    break end + 4;
                }
            };
            let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while request.len() < end + length {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0, "request body truncated");
                request.extend_from_slice(&chunk[..size]);
            }
            requests.push(serde_json::from_slice(&request[end..end + length]).unwrap());
            let content_type = if reply.starts_with("data:") {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        sender.send(requests).unwrap();
    });
    (url, receiver, handle)
}

fn cli(dir: &Path, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn call(name: &str, id: &str, reasoning: &str) -> String {
    json!({"choices":[{"message":{"content":null,"reasoning_content":reasoning,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":"{\"value\":\"hi\"}"}}]},"finish_reason":"tool_calls"}]}).to_string()
}
fn finish(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}
fn capture(rx: mpsc::Receiver<Vec<Value>>, handle: thread::JoinHandle<()>) -> Vec<Value> {
    let requests = rx.recv_timeout(Duration::from_secs(8)).unwrap();
    handle.join().unwrap();
    requests
}

#[test]
fn two_same_named_mcp_servers_and_builtin_are_isolated_in_cli_history() {
    let dir = tempfile::tempdir().unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
    let one_log = dir.path().join("one.log");
    let two_log = dir.path().join("two.log");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers":{
            "one":{"command":"python","args":[script,"normal","one",one_log]},
            "two":{"command":"python","args":[script,"normal","two",two_log]}
        }})
        .to_string(),
    )
    .unwrap();
    let (url, rx, handle) = provider(vec![
        call("mcp__one__fixture_echo", "c1", "reason"),
        call("mcp__two__fixture_echo", "c2", "more"),
        finish("done"),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &[
            // Prompt first: legacy declares `--tools`/`--allowed-tools` as
            // variadic `<tools...>` (`src/main.tsx:994`), so a trailing bare
            // word `ask` is parsed as a permission rule and rejected by
            // `permissions::validate_rule` instead of reaching the model.
            "-p",
            "ask",
            "--session-id",
            "f1a2b3c4-f9a0-4e75-8a91-a2b3c4d5e6f7",
            "--mcp-config",
            config.to_str().unwrap(),
            "--tools",
            "mcp__one__fixture_echo,mcp__two__fixture_echo,Read",
            "--allowed-tools",
            "mcp__one__fixture_echo,mcp__two__fixture_echo",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = capture(rx, handle);
    let advertised: Vec<_> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert!(advertised.contains(&"Read"));
    assert!(advertised.contains(&"mcp__one__fixture_echo"));
    assert!(advertised.contains(&"mcp__two__fixture_echo"));
    let reasons = |request: &Value| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "assistant")
            .filter_map(|message| message["reasoning_content"].as_str())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(reasons(&requests[1]), vec!["reason"]);
    assert_eq!(reasons(&requests[2]), vec!["reason", "more"]);
    let persisted: Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join("config/data/sessions/f1a2b3c4-f9a0-4e75-8a91-a2b3c4d5e6f7.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(persisted["metadata"]["rich_provider"], "openai");
    let rich = persisted["rich_history"].to_string();
    assert!(rich.contains("mcp__one__fixture_echo") && rich.contains("mcp__two__fixture_echo"));
    for (server, log) in [("one", one_log), ("two", two_log)] {
        let rows: Vec<Value> = std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            rows.iter()
                .any(|row| row["method"] == "notifications/initialized")
        );
        assert!(rows.iter().any(|row| row["method"] == "tools/list"));
        assert!(rows.iter().any(|row| row["method"] == "tools/call" && row["params"]["name"] == "fixture_echo"));
        assert!(
            rows.iter().any(|row| row["method"] == "shutdown"),
            "missing shutdown for {server}"
        );
    }
}

#[test]
fn rich_reasoning_survives_new_process_resume_and_stream_json() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.txt"), "sample").unwrap();
    let call = json!({"choices":[{"message":{"content":null,"reasoning_content":"reasoned","tool_calls":[{"id":"read-1","type":"function","function":{"name":"Read","arguments":"{\"file_path\":\"sample.txt\"}"}}]},"finish_reason":"tool_calls"}]}).to_string();
    let (url, rx, handle) = provider(vec![call, finish("first"), "data: {\"choices\":[{\"delta\":{\"content\":\"second\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()]);
    let first = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--session-id",
            "a2b3c4d5-a0b1-4f86-9ba2-b3c4d5e6f708",
            "--tools",
            "Read",
            "--output-format",
            "json",
            "ask",
        ],
    );
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let next = cli(
        dir.path(),
        &url,
        &[
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`).
            "--verbose",
            "--resume",
            "a2b3c4d5-a0b1-4f86-9ba2-b3c4d5e6f708",
            "--output-format",
            "stream-json",
            "follow",
        ],
    );
    assert!(
        next.status.success(),
        "{}",
        String::from_utf8_lossy(&next.stderr)
    );
    let requests = capture(rx, handle);
    let replay = requests[2]["messages"].as_array().unwrap();
    assert!(replay.iter().any(|msg| msg["role"] == "assistant"
        && msg["reasoning_content"] == "reasoned"
        && msg["tool_calls"][0]["id"] == "read-1"));
    assert!(
        replay
            .iter()
            .any(|msg| msg["role"] == "tool" && msg["tool_call_id"] == "read-1")
    );
    let lines: Vec<Value> = String::from_utf8(next.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["subtype"] == "success")
            .count(),
        1
    );
}

#[test]
fn provider_stream_error_is_primary_when_stdout_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let truncated =
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
    let (url, rx, handle) = provider(vec![truncated.to_owned()]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CODENESS_API_KEY", "fixture-key")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`).
            "--verbose",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "ask",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("incomplete provider stream"), "{stderr}");
    assert!(
        stderr.contains("stdout") || stderr.contains("pipe"),
        "{stderr}"
    );
    assert_eq!(capture(rx, handle).len(), 1);
}

#[test]
fn stream_json_starts_with_legacy_system_init_and_key_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = provider(vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n\
         data: [DONE]\n\n"
            .into(),
    ]);
    // The key reaches the process environment through `settings.env` instead of the
    // inherited shell, because startup DELETES an inherited `DOGE_API_KEY`
    // (`src/utils/managedEnv.ts:207-209`, `config::reset_persisted_provider_env`)
    // and applies the trusted sources only after that — measured against real
    // legacy under bun (`.tmp-r51-lane12/probe-bare.ts`), where the same shell key
    // comes back `{key:null}`. Provenance is unaffected: the resolver still reports
    // `apiKeySource: "DOGE_API_KEY"` for a key that arrives in the environment.
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/settings.json"),
        serde_json::json!({"env": {"DOGE_API_KEY": "fixture-doge-key"}}).to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env_remove("CODENESS_API_KEY")
        // A key that arrives via `settings.env` is stripped when the host owns
        // provider routing (`src/utils/managedEnv.ts:46-60`), which an inherited
        // developer/CI shell may well set. Remove it so the fixture means what it
        // says regardless of who launched cargo.
        .env_remove("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "-p",
            // `--verbose` is REQUIRED by `--print --output-format=stream-json`
            // (`src/cli/print.ts:787-793`).
            "--verbose",
            "--bare",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "ask",
        ])
        .output()
        .unwrap();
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
    assert!(
        !lines.is_empty(),
        "stream-json must emit at least one frame"
    );
    assert_eq!(lines[0]["type"], "system");
    assert_eq!(lines[0]["subtype"], "init");
    assert_eq!(lines[0]["apiKeySource"], "DOGE_API_KEY");
    assert_eq!(capture(rx, handle).len(), 1);
}
