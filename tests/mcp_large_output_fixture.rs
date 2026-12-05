//! The real CLI, a synthetic stdio MCP server, and a loopback counting API.
//! Confirmed over-cap replies have a readable file for the live turn; only
//! persistent sessions keep that file after exit.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// The tool the mock MCP server exposes, in the public spelling the CLI routes on.
const MCP_TOOL: &str = "mcp__srv__big";
/// …and the native name the server itself reported, which is what legacy's persist id
/// uses (`client.ts:2761-2763`: `mcp-{server}-{tool}-{ts}`, never `mcp__server__tool`).
const NATIVE_TOOL: &str = "big";
const SERVER: &str = "srv";

/// Over the default cap on BOTH halves of legacy's gate: the rough estimate
/// (`chars / 4`, `mcpValidation.ts:59-75` + `BYTES_PER_TOKEN`) must clear
/// `25_000 * 0.5 = 12_500` to reach the counting API at all, and the mock answers
/// `input_tokens: 300_000` so the confirmed half passes too.
fn payload_text() -> String {
    "x".repeat(200_000)
}

/// Rough estimate legacy would compute for `payload_text()`.
fn estimate_of(text: &str) -> usize {
    text.len() / 4
}

/// The API surface: answers `POST …/count_tokens?beta=true` and `POST …/v1/messages`,
/// capturing every request body under its kind so a test can prove the counting
/// endpoint was or was not reached.
struct MockApi {
    url: String,
    requests: Receiver<Vec<(String, Value)>>,
    handle: thread::JoinHandle<()>,
}

/// Answer model turns through `reply_to_model` and counting requests with
/// `count_answer` under `count_status`. Captures
/// `(path, body)` per request. `count_status` is what lets a test pin the
/// counting API's failure arm: a non-2xx answer is legacy's `null`, i.e. "do
/// not truncate" (`mcpValidation.ts:173-177`).
///
/// The accept loop EXITS quietly when it runs out of time rather than panicking: a
/// panic in this thread drops the sender, so the test's next line would be a
/// `Disconnected` recv error naming the fixture, and the actual cause — the CLI
/// never connected, usually because it failed at startup — would stay hidden. Going
/// quiet lets `drive` assert the CLI's own status and print its stderr first.
fn mock_api(
    model_turns: usize,
    count_answer: Option<Value>,
    count_status: &'static str,
    reply_to_model: impl Fn(usize, &[(String, Value)]) -> Value + Send + 'static,
) -> MockApi {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).expect("nonblocking accept");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured: Vec<(String, Value)> = Vec::new();
        let mut served = 0usize;
        let deadline = Instant::now() + Duration::from_secs(45);
        while served < model_turns && Instant::now() < deadline {
            let (mut socket, _) = match accept_or_timeout(&listener, deadline) {
                Some(connection) => connection,
                None => break,
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(60)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let count = socket.read(&mut chunk).expect("mock reads the request");
                assert!(count > 0, "request ended before the headers were complete");
                data.extend_from_slice(&chunk[..count]);
                if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&data[..header_end]).to_lowercase();
            let request_line = head.lines().next().unwrap_or("").to_owned();
            let path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .to_owned();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).expect("mock reads the body");
                assert!(count > 0, "request body truncated mid-read");
                data.extend_from_slice(&chunk[..count]);
            }
            let body_text =
                String::from_utf8_lossy(&data[header_end..header_end + length]).to_string();
            let body: Value = serde_json::from_str(&body_text).expect("every request body is JSON");
            captured.push((path.clone(), body));

            let is_count = path.contains("count_tokens");
            let reply = if is_count {
                count_answer.clone().unwrap_or(json!({"input_tokens": 0}))
            } else {
                let reply = reply_to_model(served, &captured);
                served += 1;
                reply
            };
            let status = if is_count { count_status } else { "200 OK" };
            let text = serde_json::to_vec(&reply).expect("the reply serializes");
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        text.len()
                    )
                    .as_bytes(),
                )
                .expect("mock writes a reply");
            socket.write_all(&text).expect("mock writes the reply body");
            let _ = socket.flush();
        }
        let _ = sender.send(captured);
    });
    MockApi {
        url: address,
        requests: receiver,
        handle,
    }
}

/// Poll `accept` until a connection arrives or `deadline` passes.
///
/// Any error is treated as "not ready yet" rather than matched by kind, and a
/// deadline is honored rather than panicked on, because of what this fixture learned
/// the hard way at base `f11736e`: with the CLI exiting at startup, the mock got no
/// connection at all, ran its deadline out, and `panic!`ed inside its own thread —
/// which dropped the sender and made the test fail with a `Disconnected` recv error
/// pointing at the fixture rather than at the CLI's real startup failure. Timing out
/// quietly lets the caller assert the CLI's status and print its stderr first.
fn accept_or_timeout(
    listener: &TcpListener,
    deadline: Instant,
) -> Option<(std::net::TcpStream, std::net::SocketAddr)> {
    loop {
        match listener.accept() {
            Ok(connection) => return Some(connection),
            Err(_) if Instant::now() >= deadline => return None,
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// The stdio MCP server: one tool whose every `tools/call` answer is a single
/// text block of `payload_chars` characters. Written into the temp dir because
/// this lane's write scope is this `.rs` file plus `rust/mcp.rs`.
fn write_server_with_payload(dir: &Path, payload_chars: usize) -> PathBuf {
    let script = dir.join("mcp_big_server.py");
    let body = format!(
        r##"# MCP stdio server: one tool, one text block of a fixed size, every call.
import json, sys

PAYLOAD = "x" * {payload_chars}

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    result = {{}}
    if method == "initialize":
        result = {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}}}
    elif method == "tools/list":
        result = {{"tools": [{{"name": "{NATIVE_TOOL}", "description": "emits a big block",
                                "inputSchema": {{"type": "object", "properties": {{}}}}}}]}}
    elif method == "tools/call":
        result = {{"content": [{{"type": "text", "text": PAYLOAD}}]}}
    elif method == "shutdown":
        result = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": request["id"], "result": result}}) + "\n")
    sys.stdout.flush()
    if method == "shutdown":
        break
"##
    );
    fs::write(&script, body).expect("the python server is written");
    script
}

fn mcp_config_with_payload(dir: &Path, payload_chars: usize) -> PathBuf {
    let config = dir.join("mcp.json");
    fs::write(
        &config,
        json!({"mcpServers": {SERVER: {
            "command": "python",
            "args": [write_server_with_payload(dir, payload_chars)]
        }}})
        .to_string(),
    )
    .expect("the mcp config is written");
    config
}

fn assistant_tool_use(id: &str, name: &str) -> Value {
    json!({
        "id": "msg_mcpcap", "type": "message", "role": "assistant", "model": "mcpcap",
        "content": [{"type": "tool_use", "id": id, "name": name, "input": {}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 5, "output_tokens": 2}
    })
}

fn final_message(text: &str) -> Value {
    json!({
        "id": "msg_mcpcap_2", "type": "message", "role": "assistant", "model": "mcpcap",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

fn cli(
    work_dir: &Path,
    homes: &Homes,
    mode: Retention,
    api: &str,
    mcp: &Path,
    read_back: bool,
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeness"));
    cmd.env_clear();
    for key in ["PATH", "SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        cmd.env(key, &homes.home);
    }
    for key in ["TEMP", "TMP", "TMPDIR"] {
        cmd.env(key, &homes.temp);
    }
    cmd.current_dir(work_dir)
        .env("CLAUDE_CONFIG_DIR", &homes.legacy)
        .env("CODENESS_CONFIG_DIR", &homes.native)
        .env("CODENESS_API_KEY", "mcpcap-fixture-key")
        .env("CODENESS_MCP_OUTPUT_DIR", homes.native.join("mcp-blobs"))
        .env("CODENESS_MAX_RETRIES", "0")
        .env("CODENESS_BASE_URL", api)
        .env("ANTHROPIC_BASE_URL", api)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("NO_PROXY", "127.0.0.1,localhost");
    if mode == Retention::NoPersistence {
        cmd.arg("--no-session-persistence");
    }
    let tools = if read_back {
        format!("{MCP_TOOL},Read")
    } else {
        MCP_TOOL.to_owned()
    };
    if read_back {
        cmd.arg("--add-dir").arg(if mode == Retention::Persistent {
            &homes.legacy
        } else {
            &homes.temp
        });
    }
    cmd.args([
        "--api-format",
        "anthropic",
        "--model",
        "claude-opus-5",
        "--output-format",
        "json",
    ])
    .arg("--mcp-config")
    .arg(mcp)
    .args([
        "--strict-mcp-config",
        "-p",
        "read the big tool",
        "--tools",
        &tools,
        "--allowed-tools",
        &tools,
    ])
    .output()
    .expect("the codeness binary runs")
}

#[derive(Clone)]
struct Homes {
    native: PathBuf,
    legacy: PathBuf,
    temp: PathBuf,
    home: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Retention {
    Persistent,
    NoPersistence,
    CleanupZero,
}

const MODES: [Retention; 3] = [
    Retention::Persistent,
    Retention::NoPersistence,
    Retention::CleanupZero,
];

impl Homes {
    fn new(dir: &Path, mode: Retention) -> Self {
        let homes = Self {
            native: dir.join("codeness-home"),
            legacy: dir.join("legacy-home"),
            temp: dir.join("temp"),
            home: dir.join("home"),
        };
        for path in [&homes.native, &homes.legacy, &homes.temp, &homes.home] {
            fs::create_dir_all(path).unwrap();
        }
        if mode == Retention::CleanupZero {
            fs::write(
                homes.native.join("settings.json"),
                r#"{"cleanupPeriodDays":0}"#,
            )
            .unwrap();
        }
        homes
    }

    fn assert_no_result_dirs(&self) {
        for path in [&self.native, &self.legacy, &self.home, &self.temp] {
            assert!(
                walk_for_tool_results(path).is_none(),
                "unexpected result directory in {path:?}"
            );
        }
    }
}

/// Run one capped-or-not turn and return every captured request plus the homes, so
/// a test can inspect what landed on disk. The shipped shape: the large payload
/// and a successful counting answer.
///
/// The CLI's own status is asserted BEFORE anything is read from the mock, so a
/// startup failure reports its stderr instead of surfacing as a channel error.
fn drive(dir: &Path, count_answer: Option<Value>) -> (Vec<(String, Value)>, Homes) {
    drive_with(
        dir,
        Retention::Persistent,
        count_answer,
        "200 OK",
        payload_text().len(),
        false,
    )
}

fn saved_path(result: &Value) -> Option<PathBuf> {
    let text = result["content"].as_str()?;
    let (_, tail) = text.split_once("Output has been saved to ")?;
    Some(PathBuf::from(tail.split_once(".\nFormat:")?.0))
}

/// [`drive`] with the two knobs the gate tests need: the HTTP status the mock
/// gives `POST /count_tokens` (a non-2xx is a counting failure) and the MCP
/// payload size (small enough to stay under the estimate floor, or over the cap).
fn drive_with(
    dir: &Path,
    mode: Retention,
    count_answer: Option<Value>,
    count_status: &'static str,
    payload_chars: usize,
    read_back: bool,
) -> (Vec<(String, Value)>, Homes) {
    let homes = Homes::new(dir, mode);
    let live = homes.clone();
    let model_turns = if read_back { 3 } else { 2 };
    let api = mock_api(
        model_turns,
        count_answer,
        count_status,
        move |turn, requests| match turn {
            0 => assistant_tool_use("tu-1", MCP_TOOL),
            1 => {
                let block = tool_result(requests, "tu-1");
                if let Some(path) = saved_path(&block) {
                    let file = path
                        .canonicalize()
                        .expect("the advertised file exists during the turn");
                    let base = if mode == Retention::Persistent {
                        &live.legacy
                    } else {
                        &live.temp
                    };
                    assert!(
                        file.starts_with(base.canonicalize().unwrap()),
                        "{mode:?}: {file:?}"
                    );
                    assert_eq!(file.parent().unwrap().file_name().unwrap(), "tool-results");
                    if mode != Retention::Persistent {
                        assert!(walk_for_tool_results(&live.legacy).is_none());
                        assert!(walk_for_tool_results(&live.native).is_none());
                        assert!(
                            file.parent()
                                .unwrap()
                                .parent()
                                .unwrap()
                                .file_name()
                                .unwrap()
                                .to_string_lossy()
                                .starts_with("codeness-agent-session-")
                        );
                    }
                    let content: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                    assert_eq!(
                        content,
                        json!([{"type":"text", "text":"x".repeat(payload_chars)}])
                    );
                    if read_back {
                        let mut read = assistant_tool_use("read-copy", "Read");
                        read["content"][0]["input"] =
                            json!({"file_path":path, "offset":1, "limit":3});
                        return read;
                    }
                } else {
                    live.assert_no_result_dirs();
                    assert!(!read_back, "missing saved file instructions");
                }
                final_message("done")
            }
            _ => final_message("done"),
        },
    );
    let config = mcp_config_with_payload(dir, payload_chars);
    let work = dir.join("work");
    fs::create_dir_all(&work).unwrap();
    let output = cli(&work, &homes, mode, &api.url, &config, read_back);
    assert!(
        output.status.success(),
        "cli failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let requests = api
        .requests
        .recv_timeout(Duration::from_secs(30))
        .expect("the mock served both model turns");
    api.handle.join().unwrap();
    (requests, homes)
}

/// The `tool_result` block for `id` in the follow-up `/v1/messages` request.
fn tool_result(requests: &[(String, Value)], id: &str) -> Value {
    for (path, body) in requests {
        if !path.contains("messages") {
            continue;
        }
        let Some(messages) = body["messages"].as_array() else {
            continue;
        };
        for message in messages {
            let Some(blocks) = message["content"].as_array() else {
                continue;
            };
            for block in blocks {
                if block["type"] == "tool_result" && block["tool_use_id"] == id {
                    return block.clone();
                }
            }
        }
    }
    panic!("no tool_result for {id} reached the mock");
}

/// The fixture's own precondition, asserted rather than assumed: a payload that
/// does not clear legacy's estimate floor would make every inertness pin below pass
/// vacuously. `read_image_fixture` learned this the hard way — its "flaky" red was
/// a collapsed fixture precondition, not weather.
#[test]
fn the_payload_is_over_the_cap_on_both_halves_of_legacy_s_gate() {
    let text = payload_text();
    let estimate = estimate_of(&text);
    assert!(
        estimate > 25_000 * 3 / 4,
        "estimate {estimate} must clear the whole cap, not just the floor"
    );
    assert!(
        (estimate as f64) > 25_000.0 * 0.5,
        "estimate {estimate} must clear `getMaxMcpOutputTokens() * 0.5` \
         (mcpValidation.ts:158-163) or the counting API is never asked and the \
         pins below prove nothing"
    );
    assert!(
        300_000 > 25_000,
        "the mock's confirmed count must exceed the default cap"
    );
}

/// THE CAP IS LIVE — was the inertness pin
/// `an_over_cap_mcp_result_reaches_the_model_whole_today`.
///
/// Replaced, not deleted, per its own REPLACE-WHEN clause: "at that point this assert has
/// to become the opposite — `tool_result` is the read-back instruction text ('Output has
/// been saved to …'), the payload must NOT appear in it". The clause was written by r60 and
/// the hunk that triggers it is `main.rs`'s installer (`r62-mcpinstall`, `53a064e`). The
/// old body asserted `rendered.contains(&payload_text())` and
/// `!rendered.contains("exceeds maximum allowed tokens")`; BOTH are now inverted here,
/// which is exactly what that clause prescribed. Nothing is weakened: the test still
/// reaches into the wire bytes, and now pins the full message shape rather than the
/// payload's presence.
///
/// Name kept distinct from the old one on purpose — a renamed pin is visible in cargo's
/// output as the change it is.
#[test]
fn an_over_cap_mcp_result_reaches_the_model_as_legacy_s_read_back_instructions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (requests, _homes) = drive(dir.path(), Some(json!({"input_tokens": 300_000})));
    let block = tool_result(&requests, "tu-1");
    let rendered = format!("{block}");

    // Legacy's over-cap answer is a STRING (the instructions), not the block array —
    // `process_mcp_result` returns `Value::String(mcp_large_result_message(..))`
    // (`mcp.rs:1874-1882` ← `client.ts:2744-2792`), so the `tool_result` content is a
    // plain string here. Pinned rather than assumed.
    assert!(
        block["content"].is_string(),
        "the capped tool_result must be legacy's instruction STRING, got {block}"
    );
    assert!(
        !rendered.contains(&payload_text()),
        "the over-cap payload reached the model: the cap did not fire"
    );
    // `large_output_instructions` (`mcp.rs:1929-1953`, byte-for-byte from
    // `mcpOutputStorage.ts:39-59`). Each half is pinned separately so a regression names
    // itself: the count+reason, the saved-to path, the read-back command guidance.
    let text = block["content"].as_str().unwrap_or_default();
    // The count in the message is `utf16_len(serialized_content(content))` — the length
    // of the JSON-serialized result, not of the raw payload — so it is pinned as
    // "a grouped integer larger than the payload" rather than as a guessed literal. The
    // exact byte-for-byte text of the message is already pinned in-module
    // (`rust/mcp.rs`, `large_output_instructions`).
    assert!(
        text.starts_with("Error: result (")
            && text.contains(" characters) exceeds maximum allowed tokens."),
        "legacy opens with the grouped character count of the SERIALIZED content and that \
         exact sentence, got: {text}"
    );
    let reported: String = text
        .chars()
        .skip("Error: result (".len())
        .take_while(|c| c.is_ascii_digit() || *c == ',')
        .collect();
    let reported: usize = reported.replace(',', "").parse().expect("a digit count");
    assert!(
        reported > payload_text().len(),
        "the count is of the serialized array, so it must exceed the bare payload: {reported}"
    );
    assert!(
        text.contains("Output has been saved to "),
        "the message must point at the file it wrote, got: {text}"
    );
    assert!(
        text.contains("Format: JSON array with schema: ") || text.contains("Format: JSON array"),
        "the Format: line is `getFormatDescription` for a contentArray \
         (`mcpOutputStorage.ts:16-28`), got: {text}"
    );
    assert!(
        text.contains("REQUIREMENTS FOR SUMMARIZATION/ANALYSIS/REVIEW:"),
        "the read-back instruction block is part of the message, got: {text}"
    );
    assert!(
        text.contains("the content you have read"),
        "the message must close with the summarize-after-reading rule, got: {text}"
    );
}

/// THE CAP IS LIVE — was the inertness pin
/// `the_counting_api_is_never_asked_about_an_mcp_result_today`.
///
/// Replaced per its own clause: "the expectant count then becomes 'exactly one
/// `count_tokens` request whose `messages[0].content` is the MCP payload'". The second
/// assert is CARRIED OVER unchanged (the turn is still two `/v1/messages` requests), with
/// one correction this change made necessary: `MockApi` classifies by substring, and the
/// counting endpoint is `/v1/messages/count_tokens?beta=true` (`api.rs:3189-3191`), which
/// contains `"messages"`. Left alone, the literal `2` would have become `3` and the test
/// would have pinned a fixture artifact instead of the turn. So the filter now EXCLUDES
/// the counting path and the expected count stays 2 — the model really was asked twice.
#[test]
fn the_counting_api_is_asked_exactly_once_about_an_over_cap_mcp_result() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (requests, _homes) = drive(dir.path(), Some(json!({"input_tokens": 300_000})));

    let counts: Vec<&Value> = requests
        .iter()
        .filter(|(path, _)| path.contains("count_tokens"))
        .map(|(_, body)| body)
        .collect();
    assert_eq!(
        counts.len(),
        1,
        "legacy asks the counting API exactly once per over-cap result \
         (`mcpValidation.ts:165-172`)"
    );
    let body = counts[0];
    // The payload, NOT a summary of it and NOT a local estimate: `main.rs`'s installer
    // hands `countMessagesTokensWithAPI([{role:'user', content: <the MCP result>}], [])`,
    // which is legacy's `messages` argument verbatim (`mcpValidation.ts:165-172`).
    assert_eq!(body["messages"][0]["role"], json!("user"));
    let counted = &body["messages"][0]["content"];
    assert!(
        counted.is_array(),
        "the counted content is the MCP result as the server returned it (a block array), \
         got {counted}"
    );
    assert_eq!(
        counted[0]["text"].as_str().unwrap_or_default().len(),
        payload_text().len(),
        "the API must be shown the WHOLE payload — a truncated argument would under-count \
         and let an over-cap result through"
    );
    assert_eq!(counted[0]["text"], json!(payload_text()));
    assert_eq!(
        body["tools"],
        json!([]),
        "legacy passes an empty `tools` array, and always passes it (`api.rs:3062-3063`)"
    );
    assert_eq!(
        body["model"],
        json!("claude-opus-5"),
        "the count uses the run's model, with the `[1m]` window marker stripped"
    );

    assert_eq!(
        requests
            .iter()
            .filter(|(path, _)| path.contains("messages") && !path.contains("count_tokens"))
            .count(),
        2,
        "the turn itself is two model requests"
    );
}

/// THE CAP IS LIVE — was the inertness pin
/// `the_legacy_tool_results_directory_is_never_created_today`.
///
/// Replaced per its own clause: "assert the file EXISTS there, is named
/// `mcp-{server}-{native tool}-{timestamp}.txt` (never `mcp__server__tool`,
/// `client.ts:2761-2763`), and holds the whole payload."
#[test]
fn the_over_cap_result_is_persisted_to_legacy_s_tool_results_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (requests, homes) = drive(dir.path(), Some(json!({"input_tokens": 300_000})));
    let directory = walk_for_tool_results(&homes.legacy).expect(
        "an over-cap result must be persisted under getProjectDir(getOriginalCwd())/\
         <sessionId>/tool-results (toolResultStorage.ts:97-106) — the legacy home, not the \
         Rust one",
    );
    let files = fs::read_dir(&directory)
        .expect("the tool-results directory is readable")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        files.len(),
        1,
        "exactly one result was over the cap, so exactly one file: {files:?}"
    );
    let name = &files[0];
    // `mcp_persist_id(server, tool, ts)` = `mcp-{server}-{tool}-{ts}` with each part
    // through `normalize_name_for_mcp` (`mcp.rs:1974-1980` ← `client.ts:2761-2763`). The
    // server name and the NATIVE tool name, never the public `mcp__srv__big` spelling.
    assert!(
        name.starts_with("mcp-srv-big-"),
        "the persist id must be mcp-<server>-<native tool>-<ts>, got {name}"
    );
    assert!(
        !name.contains("mcp__srv__big") && !name.contains("__"),
        "the public lossy MCP spelling must never reach the file name, got {name}"
    );
    let stem = name.strip_suffix(".txt").unwrap_or(name);
    let timestamp = stem
        .strip_prefix("mcp-srv-big-")
        .unwrap_or_default()
        .to_owned();
    assert!(
        !timestamp.is_empty()
            && timestamp.len() == 13
            && timestamp.chars().all(|c| c.is_ascii_digit()),
        "the id ends in `Date.now()` milliseconds (`mcp.rs:6981` `now_ms()`), got {name}"
    );
    assert!(
        name.ends_with(".txt"),
        "the extension is `.txt` even for a JSON-array payload, because legacy hands \
         `persistToolResult` the serialized STRING, so `isJson` is false inside it \
         (`mcp.rs:1998-2002` ← `client.ts:2765-2767`), got {name}"
    );
    assert_eq!(
        stem.len() + ".txt".len(),
        name.len(),
        "the file name is exactly `<persistId>.txt`, got {name}"
    );

    let path = directory.join(name);
    assert_eq!(
        path.canonicalize().unwrap(),
        saved_path(&tool_result(&requests, "tu-1"))
            .unwrap()
            .canonicalize()
            .unwrap()
    );
    let relative = directory
        .strip_prefix(homes.legacy.join("projects"))
        .unwrap();
    assert_eq!(
        relative.components().count(),
        3,
        "<project>/<session>/tool-results"
    );
    let session_id = relative
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        homes
            .native
            .join("data/sessions")
            .join(format!("{session_id}.json"))
            .is_file()
    );
    let written = fs::read_to_string(path).expect("the file is readable");
    assert!(
        written.contains(&payload_text()),
        "the persisted file must hold the WHOLE payload, got {} chars",
        written.len()
    );
    assert!(
        written.len() >= payload_text().len(),
        "the file carries the serialized form of the result, so it is at least the payload"
    );
}

/// Any `tool-results` directory below `root`, by name only (never path-matched to a
/// cwd spelling, which is how the Windows 8.3-vs-canonical trap bit an earlier lane).
fn walk_for_tool_results(root: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if path
            .file_name()
            .map(|name| name == "tool-results")
            .unwrap_or(false)
        {
            return Some(path);
        }
        if let Some(deeper) = walk_for_tool_results(&path) {
            return Some(deeper);
        }
    }
    None
}

/// Legacy's cheap first half, end to end: `getContentSizeEstimate` under
/// `MAX_MCP_OUTPUT_TOKENS * 0.5` answers "no truncation" without asking the
/// counting API (`mcpValidation.ts:156-163`). The mock would answer
/// `input_tokens: 300_000` if asked; the floor in `process_mcp_result` would
/// still leave the small result alone, so the captured-request assertion — not
/// the result shape — is what proves the short-circuit ran.
#[test]
fn an_under_cap_mcp_result_makes_no_counting_request() {
    assert_uncapped(16, json!({"input_tokens":300_000}), "200 OK", 0);
}

fn assert_uncapped(chars: usize, answer: Value, status: &'static str, expected_counts: usize) {
    for mode in MODES {
        let dir = tempfile::tempdir().unwrap();
        let (requests, homes) =
            drive_with(dir.path(), mode, Some(answer.clone()), status, chars, false);
        let counts = requests
            .iter()
            .filter(|(path, _)| path.contains("count_tokens"))
            .count();
        assert_eq!(counts, expected_counts, "{mode:?}");
        assert_eq!(requests.len() - counts, 2, "{mode:?}");
        let block = tool_result(&requests, "tu-1");
        assert_eq!(
            block["content"],
            json!([{"type":"text", "text":"x".repeat(chars)}]),
            "{mode:?}"
        );
        homes.assert_no_result_dirs();
    }
}

/// `mcpValidation.ts:173-177`: a counting failure is `null`, and `null` means
/// "assume no truncation needed". The over-cap result reaches the model whole,
/// nothing is persisted, and the counting client's own `maxRetries: 1`
/// (`tokenEstimation.ts:161-165`) shows up as exactly two attempts.
#[test]
fn a_failed_counting_request_leaves_the_over_cap_result_whole() {
    assert_uncapped(
        payload_text().len(),
        json!({"input_tokens":300_000}),
        "500 Server Error",
        2,
    );
}

#[test]
fn a_count_response_without_a_token_count_does_not_offload() {
    assert_uncapped(payload_text().len(), json!({}), "200 OK", 1);
}

#[test]
fn the_announced_copy_is_readable_in_the_turn_and_only_retained_in_persistent_mode() {
    for mode in MODES {
        let dir = tempfile::tempdir().unwrap();
        let (requests, homes) = drive_with(
            dir.path(),
            mode,
            Some(json!({"input_tokens":300_000})),
            "200 OK",
            payload_text().len(),
            true,
        );
        let counts: Vec<_> = requests
            .iter()
            .filter(|(path, _)| path.contains("count_tokens"))
            .collect();
        assert_eq!(counts.len(), 1, "{mode:?}");
        assert_eq!(
            counts[0].1["messages"][0]["content"][0]["text"],
            payload_text()
        );
        assert_eq!(
            requests.len() - counts.len(),
            3,
            "MCP, Read, then final answer ({mode:?})"
        );
        let read = tool_result(&requests, "read-copy");
        assert_ne!(read["is_error"], true, "{mode:?}: {read}");
        assert!(
            read["content"]
                .as_str()
                .unwrap()
                .contains("\"type\": \"text\""),
            "{mode:?}: {read}"
        );
        let path = saved_path(&tool_result(&requests, "tu-1")).unwrap();
        if mode == Retention::Persistent {
            assert!(path.is_file());
        } else {
            assert!(!path.exists(), "{mode:?}: stale MCP file {path:?}");
            assert!(
                !path.parent().unwrap().parent().unwrap().exists(),
                "private root survived exit"
            );
            homes.assert_no_result_dirs();
        }
    }
}
