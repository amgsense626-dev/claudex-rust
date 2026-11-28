use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn server(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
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
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDEX_API_KEY", "fixture")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().unwrap()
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
fn default_persistence_replays_tool_history_after_rich_text_rich_and_rewind() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.txt"), "tool fixture").unwrap();
    let tool = json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"read-1","type":"function","function":{"name":"Read","arguments":"{\"file_path\":\"sample.txt\"}"}}]},"finish_reason":"tool_calls"}]}).to_string();
    let (url, rx, handle) = server(vec![
        tool,
        response("first"),
        response("plain"),
        response("rich again"),
        response("after rewind"),
    ]);
    for args in [
        vec![
            "-p",
            "--session-id",
            "e4f5a6b7-8293-4d0e-9f2a-3b4c5d6e7f80",
            "--tools",
            "Read",
            "--",
            "first prompt",
        ],
        vec![
            "-p",
            "--resume",
            "e4f5a6b7-8293-4d0e-9f2a-3b4c5d6e7f80",
            "second prompt",
        ],
        vec![
            "-p",
            "--resume",
            "e4f5a6b7-8293-4d0e-9f2a-3b4c5d6e7f80",
            "--tools",
            "Read",
            "--",
            "third prompt",
        ],
        vec![
            "-p",
            "--resume",
            "e4f5a6b7-8293-4d0e-9f2a-3b4c5d6e7f80",
            "--rewind-to",
            "2",
            "--tools",
            "Read",
            "--",
            "rewound prompt",
        ],
    ] {
        let output = cli(dir.path(), &url, &args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let requests = rx.recv_timeout(Duration::from_secs(8)).unwrap();
    handle.join().unwrap();
    let rich = requests[3]["messages"].as_array().unwrap();
    assert!(
        rich.iter()
            .any(|m| message_text(m).as_deref() == Some("second prompt"))
    );
    assert!(
        rich.iter()
            .any(|m| message_text(m).as_deref() == Some("plain"))
    );
    let rewind = requests[4]["messages"].as_array().unwrap();
    assert!(rewind.iter().any(|m| m["tool_call_id"] == "read-1"));
    assert!(!rewind.iter().any(|m| matches!(
        message_text(m).as_deref(),
        Some("plain") | Some("third prompt")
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
    assert!(requests[0].get("reasoning_effort").is_none());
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
    let foreign = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(other.path())
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDEX_API_KEY", "fixture")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "-p",
            "--continue",
            "next",
        ])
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir.path())
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDEX_API_KEY", "fixture")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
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
    // system/init is now the first stream message of a stream-json query
    // (QueryEngine.ts:540, ported): assert its presence and the two keys a
    // consumer gates on, then the rest of the turn unchanged.
    assert_eq!(
        lines
            .iter()
            .map(|v| v["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["system", "user", "stream_event", "assistant", "result"]
    );
    assert_eq!(lines[0]["subtype"], "init");
    assert!(!lines[0]["session_id"].as_str().unwrap().is_empty());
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
    assert_eq!(lines[3]["message"]["content"][0]["text"], "hey");
    assert_eq!(lines[4]["result"], "hey");
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let messages = requests[0]["messages"].as_array().unwrap();
    // Legacy merges adjacent user turns (messages.ts:2187-2195), so the
    // system-reminder and the prompt are blocks of ONE message. Inspect blocks,
    // not whole messages: a per-message filter would drop the merged turn.
    let user_blocks: Vec<&Value> = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .collect();
    let prompts: Vec<String> = user_blocks
        .iter()
        .filter_map(|block| block["text"].as_str())
        .filter(|text| !text.starts_with("<system-reminder>\n"))
        .map(str::to_owned)
        .collect();
    assert_eq!(prompts, vec!["hi".to_owned()]);
    assert_eq!(
        user_blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .filter(|text| text.starts_with("<system-reminder>\n"))
            .count(),
        1
    );
    handle.join().unwrap();
}

/// Build the child with a DETERMINISTIC credential environment: the
/// system/init apiKeySource is computed from the process env (auth.ts:227-351
/// port), so a fixture cannot inherit the harness shell's NODE_ENV /
/// ANTHROPIC_* / DOGE_API_KEY / CI — each would flip the branch the init
/// envelope reports. env_remove mirrors the auth:: test scrub discipline at
/// the process boundary.
fn cli_scrubbed(dir: &std::path::Path, url: &str, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        // Redirect the LEGACY home (~/.doge) into an EMPTY temp dir as well:
        // the provenance read walks it for the custom-api store + managed
        // primaryApiKey (auth.ts:257/1084), and this host has a real ~/.doge.
        // An empty store is what makes "none" deterministic AND keeps provider
        // resolution on the loopback mock (no Doge provider to hijack base_url).
        // It is a DIFFERENT directory from CLAUDEX_CONFIG_DIR on purpose: when
        // the two homes coincide, the native auto-memory path is by definition
        // "inside the read-only legacy home", and `ensure_memory_directory`
        // (prompt_memory.rs:536-561) correctly refuses to create it — which made
        // every fixture here die at startup. Emptiness, not coincidence, is what
        // the provenance assertions need.
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy"))
        .env("CLAUDEX_API_KEY", "fixture")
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
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args);
    command.output().unwrap()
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
    assert_eq!(init["betas"], json!([]));
    // uuid and session_id must both be minted and non-empty even without
    // persistence (legacy getSessionId is process-level, state.ts:331).
    assert!(!init["uuid"].as_str().unwrap().is_empty());
    assert!(!init["session_id"].as_str().unwrap().is_empty());
    // claude_code_version is the bare package version, not the "(Claudex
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
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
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
    assert_eq!(events[2]["parent_tool_use_id"], "call-stream");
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
    let (url, rx, handle) = server(vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".into(),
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
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    handle.join().unwrap();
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

#[test]
fn structured_tool_errors_use_live_legacy_dependency_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let reply = json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"dep-1","type":"function","function":{"name":"StructuredOutput","arguments":"{\"a\":1}"}}]},"finish_reason":"tool_calls"}]}).to_string();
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
            r#"{"type":"object","dependencies":{"a":["b"]}}"#,
            "go",
        ],
    );
    assert!(!output.status.success());
    let terminal: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(terminal["is_error"], true);
    assert!(String::from_utf8_lossy(&output.stderr).contains(
        "Output does not match required schema: root: must have property b when property a is present"
    ), "{}", String::from_utf8_lossy(&output.stderr));
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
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
    handle.join().unwrap();
}

/// Legacy `QueryEngine` bounds structured-output retries by
/// `MAX_STRUCTURED_OUTPUT_RETRIES` (default 5) so a model that never emits
/// schema-valid output terminates instead of looping forever.
///
/// This drives the final-text path (the provider answers with prose that is not
/// schema-valid JSON), which retries the model in both streaming and
/// non-streaming modes. Before the ceiling existed this loop never terminated
/// unless the caller also passed `--max-turns`.
#[test]
fn structured_output_retries_stop_at_the_legacy_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    // The provider always answers with prose, never schema-valid JSON, so only
    // the retry ceiling can end the run. Exactly `MAX_STRUCTURED_OUTPUT_RETRIES`
    // replies are served: a third request would find no listener, which the
    // assertions below would surface.
    let (url, rx, handle) = server(vec![response("not json at all"); 2]);
    let output = cli_with_env(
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
        &[("MAX_STRUCTURED_OUTPUT_RETRIES", "2")],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Failed to provide valid structured output after maximum retries"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Exactly the ceiling's worth of provider turns happened: the run must not
    // keep asking the model forever.
    let requests = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(requests.len(), 2, "retry ceiling must bound provider turns");
    handle.join().unwrap();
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
