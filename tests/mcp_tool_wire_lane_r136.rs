//! # r136-mcpdepth — the per-tool MCPTool call and resource wire fixture
//!
//! The `MCPTool` row in `docs/rust-rewrite/FEATURE_INVENTORY.md` stayed
//! IN_PROGRESS because no test drove a real server's `tools/call`,
//! `resources/list` and `resources/read` replies through the production
//! `McpRegistry`. `tests/mcp_lane_r80.rs` pins config parsing and name
//! collisions only; the in-crate tests beside `McpRegistry` pin the mapping
//! directly. This file is the black-box half.
//!
//! It drives the REAL `claudex` binary against a REAL stdio MCP server
//! (`tests/mcp_stdio_fixture.py`, mode `tool_wire`) and a loopback mock of the
//! Anthropic API, then asserts BOTH sides of the contract:
//!
//! * the outbound JSON-RPC frames (`wire.jsonl`): `tools/call` carries the
//!   server's NATIVE tool name, never the public `mcp__server__tool` spelling,
//!   and the model's exact `arguments`; `resources/list` sends `{}` and
//!   `resources/read` sends `{uri}`;
//! * the inbound `tool_result` blocks the model receives: an MCP content array
//!   stays an array, an `isError` reply sets `is_error`, the family resource
//!   tools render the compact legacy JSON, and a binary resource is replaced by
//!   a saved path instead of base64.
//!
//! The fixture's `tools/list` advertises `fixture_echo`, `fixture_error` and
//! `fixture_crash`; the latter two are the two distinct error shapes a server
//! can return (a tool result with `isError: true` and a JSON-RPC error). The
//! registry's unknown-tool branch is covered in `rust/mcp.rs`: a public name it
//! never installed is rejected before the transport is touched, which no
//! model-driven turn can reach because the tool loop only dispatches names the
//! registry advertises.

use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const SERVER: &str = "fixture";
const ECHO: &str = "mcp__fixture__fixture_echo";
const ERROR: &str = "mcp__fixture__fixture_error";
const LIST: &str = "ListMcpResourcesTool";
const READ: &str = "ReadMcpResourceTool";

fn fixture_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py")
}

fn mcp_config(dir: &Path, wire: &Path) -> PathBuf {
    let config = dir.join("mcp.json");
    fs::write(
        &config,
        json!({"mcpServers": {SERVER: {
            "command": "python",
            "args": [
                fixture_script().to_string_lossy(),
                "tool_wire",
                SERVER,
                wire.to_string_lossy(),
            ],
        }}})
        .to_string(),
    )
    .expect("the mcp config is written");
    config
}

/// Serve `replies` in order and capture every request body. Shape copied from
/// `tests/mcp_content_normalization_fixture.rs`: Cargo builds each integration
/// file as its own binary, so the helper cannot be shared, and an ephemeral
/// port is mandatory with several lanes testing at once.
fn mock(replies: Vec<Value>) -> (String, Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let replies = Arc::new(replies);
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        let mut served = 0usize;
        let deadline = Instant::now() + Duration::from_secs(60);
        while served < replies.len() && Instant::now() < deadline {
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
            captured.push(serde_json::from_str::<Value>(&body_text).expect("body is JSON"));

            // `count_tokens` answers with a token count; it is never a model
            // turn, so it must not consume a canned reply.
            let is_count = head.lines().next().unwrap_or("").contains("count_tokens");
            let reply = if is_count {
                json!({"input_tokens": 0})
            } else {
                let reply = replies[served].clone();
                served += 1;
                reply
            };
            let text = serde_json::to_vec(&reply).expect("the reply serializes");
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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
    (address, receiver, handle)
}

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

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({
        "id": format!("msg_{id}"), "type": "message", "role": "assistant", "model": "tool-wire",
        "content": [{"type": "tool_use", "id": id, "name": name, "input": input}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 5, "output_tokens": 2}
    })
}

fn final_message() -> Value {
    json!({
        "id": "msg_done", "type": "message", "role": "assistant", "model": "tool-wire",
        "content": [{"type": "text", "text": "done"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 7, "output_tokens": 3}
    })
}

struct Homes {
    native: PathBuf,
    legacy: PathBuf,
    blobs: PathBuf,
}

fn cli(work: &Path, homes: &Homes, api: &str, mcp: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(work)
        .env("CLAUDE_CONFIG_DIR", &homes.legacy)
        .env("CLAUDEX_CONFIG_DIR", &homes.native)
        .env("CLAUDEX_API_KEY", "tool-wire-fixture-key")
        .env("CLAUDEX_MCP_OUTPUT_DIR", &homes.blobs)
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env("CLAUDEX_BASE_URL", api)
        .env("ANTHROPIC_BASE_URL", api)
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--no-session-persistence",
            "--mcp-config",
            mcp.to_str().unwrap(),
            "--strict-mcp-config",
            "-p",
            "exercise the mcp wire",
            "--tools",
            ECHO,
            ERROR,
            LIST,
            READ,
            "--allowed-tools",
            ECHO,
            ERROR,
            LIST,
            READ,
        ])
        .output()
        .expect("the claudex binary runs")
}

/// Every `tool_result` block in every captured request, keyed by tool-use id.
fn tool_results(bodies: &[Value]) -> BTreeMap<String, Value> {
    let mut results = BTreeMap::new();
    for body in bodies {
        let Some(messages) = body["messages"].as_array() else {
            continue;
        };
        for message in messages {
            let Some(blocks) = message["content"].as_array() else {
                continue;
            };
            for block in blocks {
                if block["type"] != "tool_result" {
                    continue;
                }
                if let Some(id) = block["tool_use_id"].as_str() {
                    results
                        .entry(id.to_owned())
                        .or_insert_with(|| block.clone());
                }
            }
        }
    }
    results
}

fn recorded_frames(wire: &Path) -> Vec<Value> {
    fs::read_to_string(wire)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("every recorded frame is JSON"))
        .collect()
}

fn result_content_text(block: &Value) -> String {
    match &block["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|entry| entry["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// One run, six model turns: the per-tool call in both success and `isError`
/// form, plus both family resource tools over text and blob resources.
#[test]
fn mcp_tool_and_resource_wire_round_trip_through_the_binary() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&target).expect("target dir");
    let dir = tempfile::Builder::new()
        .prefix("r136-tool-wire-")
        .tempdir_in(&target)
        .expect("fixture tempdir");
    let wire = dir.path().join("wire.jsonl");
    let homes = Homes {
        native: dir.path().join("claudex-home"),
        legacy: dir.path().join("legacy-home"),
        blobs: dir.path().join("blobs"),
    };
    for path in [&homes.native, &homes.legacy] {
        fs::create_dir_all(path).expect("fixture home");
    }
    let work = dir.path().join("work");
    fs::create_dir_all(&work).expect("fixture work dir");

    let replies = vec![
        tool_use("tu-echo", ECHO, json!({"value": "hello"})),
        tool_use("tu-error", ERROR, json!({})),
        tool_use("tu-list", LIST, json!({"server": SERVER})),
        tool_use(
            "tu-text",
            READ,
            json!({"server": SERVER, "uri": "file:///fixture-text.txt"}),
        ),
        tool_use(
            "tu-blob",
            READ,
            json!({"server": SERVER, "uri": "file:///fixture-blob.bin"}),
        ),
        final_message(),
    ];
    let api = mock(replies);
    let config = mcp_config(dir.path(), &wire);
    let output = cli(&work, &homes, &api.0, &config);
    assert!(
        output.status.success(),
        "cli failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let bodies = api
        .1
        .recv_timeout(Duration::from_secs(45))
        .expect("the mock served every model turn");
    api.2.join().unwrap();

    let results = tool_results(&bodies);

    // --- tools/call: success maps the reply's content array -----------------
    let echo = &results["tu-echo"];
    let content = echo["content"]
        .as_array()
        .unwrap_or_else(|| panic!("an MCP content array stays an array: {echo}"));
    assert_eq!(content.len(), 1, "{content:?}");
    let echoed: Value = serde_json::from_str(
        content[0]["text"]
            .as_str()
            .expect("the fixture echoes JSON"),
    )
    .expect("the echo is JSON");
    assert_eq!(echoed["name"], "fixture_echo");
    assert_eq!(echoed["arguments"], json!({"value": "hello"}));
    assert_eq!(
        echo.get("is_error"),
        None,
        "a success carries no flag: {echo}"
    );

    // --- tools/call: `isError` is a failed tool result, not an RPC error ----
    let failed = &results["tu-error"];
    assert_eq!(failed["is_error"], json!(true), "{failed}");
    assert_eq!(
        result_content_text(failed),
        "fixture tool failed: boom",
        "{failed}"
    );

    // --- ListMcpResourcesTool: compact legacy JSON --------------------------
    let listed_text = results["tu-list"]["content"]
        .as_str()
        .unwrap_or_else(|| panic!("the family tool renders JSON text: {}", results["tu-list"]));
    let listed: Value = serde_json::from_str(listed_text).expect("compact resource JSON");
    let resources = listed.as_array().expect("a resource array");
    assert_eq!(resources.len(), 3, "{listed:#?}");
    assert_eq!(resources[0]["uri"], "file:///fixture-text.txt");
    assert_eq!(resources[0]["server"], SERVER);
    assert_eq!(resources[2]["name"], "Fixture third");

    // --- ReadMcpResourceTool: text and blob --------------------------------
    let text_text = results["tu-text"]["content"]
        .as_str()
        .unwrap_or_else(|| panic!("the family tool renders JSON text: {}", results["tu-text"]));
    let text: Value = serde_json::from_str(text_text).expect("compact contents JSON");
    assert_eq!(text["contents"][0]["uri"], "file:///fixture-text.txt");
    assert_eq!(text["contents"][0]["mimeType"], "text/plain");
    assert_eq!(text["contents"][0]["text"], "fixture text body");
    assert_eq!(text["contents"][0].get("blobSavedTo"), None);

    let blob_text = results["tu-blob"]["content"]
        .as_str()
        .unwrap_or_else(|| panic!("the family tool renders JSON text: {}", results["tu-blob"]));
    let blob: Value = serde_json::from_str(blob_text).expect("compact contents JSON");
    let saved = blob["contents"][0]["blobSavedTo"]
        .as_str()
        .unwrap_or_else(|| panic!("the blob is persisted: {blob:#?}"));
    assert_eq!(
        fs::read(saved).expect("the saved blob is readable"),
        vec![0u8, 0xff, b'B', b'L', b'O', b'B']
    );
    let message = blob["contents"][0]["text"].as_str().unwrap_or_default();
    assert!(
        message.starts_with(
            "[Resource from fixture at file:///fixture-blob.bin] Binary content \
             (application/octet-stream, 6 bytes) saved to "
        ),
        "{message}"
    );

    // --- the outbound JSON-RPC wire ----------------------------------------
    let frames = recorded_frames(&wire);
    let calls: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame["method"] == "tools/call")
        .collect();
    assert_eq!(calls.len(), 2, "{frames:#?}");
    assert_eq!(
        calls[0]["params"],
        json!({"name": "fixture_echo", "arguments": {"value": "hello"}}),
        "the server is addressed by NATIVE name with the model's arguments"
    );
    assert_eq!(
        calls[1]["params"],
        json!({"name": "fixture_error", "arguments": {}})
    );

    let lists: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame["method"] == "resources/list")
        .collect();
    assert_eq!(lists.len(), 1, "{frames:#?}");
    assert_eq!(lists[0]["params"], json!({}));

    let reads: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame["method"] == "resources/read")
        .collect();
    let uris: Vec<&str> = reads
        .iter()
        .map(|frame| frame["params"]["uri"].as_str().expect("uri"))
        .collect();
    assert_eq!(
        uris,
        vec!["file:///fixture-text.txt", "file:///fixture-blob.bin"]
    );

    // No public `mcp__server__tool` spelling may reach the server.
    let wire_text = serde_json::to_string(&frames).expect("frames serialize");
    assert!(
        !wire_text.contains("mcp__fixture__"),
        "the public name crossed the MCP wire: {wire_text}"
    );
}
