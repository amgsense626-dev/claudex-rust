//! # r83-mcpresources — the MCP resource-contents BLOB path, driven end to end
//!
//! `rust/mcp.rs`'s unit tests pin `normalize_resource_contents` and
//! `transform_result_content` directly. This file pins the same behaviour through
//! the REAL `claudex` binary: a stdio MCP server over a loopback transport, a
//! loopback mock of the Anthropic HTTP surface, and assertions on the
//! `tool_result` block that actually reaches the wire.
//!
//! It exists because the unit tests and the binary disagreeing is the failure
//! mode that matters. The divergence this lane fixed (below) was reproducible
//! only by reading what the tool RESULT said, and a host that routes resources
//! differently — `child_mcp.rs` is a second entry point — would keep passing a
//! unit test while the binary was wrong.
//!
//! ## What legacy does, measured rather than assumed
//!
//! `ReadMcpResourceTool.call` (`src/tools/ReadMcpResourceTool/ReadMcpResourceTool.ts:106-139`)
//! maps each `contents` entry through, in order:
//!
//! 1. `'text' in c` -> `{uri, mimeType, text}`, untouched (an empty string counts;
//!    `in` is a key test, not a truthiness test).
//! 2. no `blob`, or `typeof blob !== 'string'` -> `{uri, mimeType}`.
//! 3. otherwise `Buffer.from(c.blob, 'base64')`, then `persistBinaryContent`,
//!    then either `{uri, mimeType, text: "Binary content could not be saved to
//!    disk: <err>"}` or `{uri, mimeType, blobSavedTo, text: getBinaryBlobSavedMessage(...)}`.
//!
//! Both expectations below are captures from the running legacy tool
//! (`.tmp-vim-probe/mcp-resource-oracle.ts`, run under Bun 1.4.0 against the
//! retained TS):
//!
//! * `'AAE'` (UNPADDED) writes 2 bytes and reports "2 bytes"; `Buffer.from` is
//!   padding-tolerant. A strict base64 decoder rejects it.
//! * `'%%%%'` (no alphabet characters) decodes to ZERO bytes and is still
//!   WRITTEN and reported as "0 bytes". Legacy's only failure branch here is the
//!   write itself, so a decode failure must never produce the
//!   "could not be saved to disk" sentence.
//!
//! The binary is driven the way `mcp_content_normalization_fixture.rs` and
//! `mcp_large_output_fixture.rs` drive it: `NODE_ENV` removed
//! (`rust/context.rs` suppresses meta context under it), the API base contained
//! under both names, and `CLAUDEX_MCP_OUTPUT_DIR` pointed inside the fixture so
//! nothing touches a real home.

use std::{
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

const SERVER: &str = "ressrv";
const TOOL: &str = "ReadMcpResourceTool";

/// One resource entry of the MCP `contents` array, as raw JSON.
enum Entry {
    Text(&'static str, &'static str),
    Blob(&'static str, &'static str),
}

/// The corpus. Every blob is one legacy capture; see the module header.
fn entries() -> Vec<(&'static str, Entry)> {
    vec![
        ("file://pad", Entry::Blob("application/pdf", "AAEC")),
        ("file://unpadded", Entry::Blob("application/pdf", "AAE")),
        ("file://junk", Entry::Blob("application/pdf", "AA!EC")),
        ("file://notbase64", Entry::Blob("application/pdf", "%%%%")),
        ("file://text", Entry::Text("text/plain", "body")),
        ("file://nomime", Entry::Blob("", "AAEC")),
    ]
}

fn contents_json() -> Value {
    Value::Array(
        entries()
            .into_iter()
            .map(|(uri, entry)| match entry {
                Entry::Text(mime, text) => json!({"uri": uri, "mimeType": mime, "text": text}),
                Entry::Blob(mime, blob) => json!({"uri": uri, "mimeType": mime, "blob": blob}),
            })
            .collect(),
    )
}

/// The stdio MCP server: one resource-capable server whose `resources/read`
/// answers the corpus above.
fn write_server(dir: &Path) -> PathBuf {
    let script = dir.join("mcp_resource_server.py");
    let body = format!(
        r##"# MCP stdio server: advertises resources, answers one fixed contents array.
import json, sys

CONTENTS = {contents}

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    result = {{}}
    if method == "initialize":
        result = {{"protocolVersion": "2025-03-26", "capabilities": {{"resources": {{}}}}}}
    elif method == "tools/list":
        result = {{"tools": []}}
    elif method == "resources/list":
        result = {{"resources": [{{"uri": "file://pad", "name": "pad"}}]}}
    elif method == "resources/read":
        result = {{"contents": CONTENTS}}
    elif method == "shutdown":
        result = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": request["id"], "result": result}}) + "\n")
    sys.stdout.flush()
    if method == "shutdown":
        break
"##,
        contents = contents_json()
    );
    fs::write(&script, body).expect("the python server is written");
    script
}

fn mcp_config(dir: &Path) -> PathBuf {
    let config = dir.join("mcp.json");
    fs::write(
        &config,
        json!({"mcpServers": {SERVER: {"command": "python", "args": [write_server(dir)]}}})
            .to_string(),
    )
    .expect("the mcp config is written");
    config
}

/// The API surface: two canned model turns, capturing every request body.
struct MockApi {
    url: String,
    requests: Receiver<Vec<Value>>,
    handle: thread::JoinHandle<()>,
}

fn mock_api() -> MockApi {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).expect("nonblocking accept");
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let replies = Arc::new(vec![
        json!({
            "id": "msg_res_1", "type": "message", "role": "assistant", "model": "res",
            "content": [{
                "type": "tool_use", "id": "tu-res", "name": TOOL,
                "input": {"server": SERVER, "uri": "file://pad"}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 5, "output_tokens": 2}
        }),
        json!({
            "id": "msg_res_2", "type": "message", "role": "assistant", "model": "res",
            "content": [{"type": "text", "text": "done"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 7, "output_tokens": 3}
        }),
    ]);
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

            // `count_tokens` answers with a token count; it is never the reply the
            // model sees, so it does not consume one of the canned turns.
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
    MockApi {
        url,
        requests: receiver,
        handle,
    }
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
        .env("CLAUDEX_API_KEY", "res-fixture-key")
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
            "read the resource",
            "--tools",
            TOOL,
            "--allowed-tools",
            TOOL,
        ])
        .output()
        .expect("the claudex binary runs")
}

/// Run one resource-read turn and return the `tool_result` block the model saw.
fn run(dir: &Path) -> Value {
    let homes = Homes {
        native: dir.join("claudex-home"),
        legacy: dir.join("legacy-home"),
        blobs: dir.join("blobs"),
    };
    for path in [&homes.native, &homes.legacy] {
        fs::create_dir_all(path).expect("fixture home");
    }
    let work = dir.join("work");
    fs::create_dir_all(&work).expect("fixture work dir");
    let api = mock_api();
    let config = mcp_config(dir);
    let output = cli(&work, &homes, &api.url, &config);
    assert!(
        output.status.success(),
        "cli failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let requests = api
        .requests
        .recv_timeout(Duration::from_secs(45))
        .expect("the mock served both model turns");
    api.handle.join().unwrap();

    for body in &requests {
        let Some(messages) = body["messages"].as_array() else {
            continue;
        };
        for message in messages {
            let Some(blocks) = message["content"].as_array() else {
                continue;
            };
            for block in blocks {
                if block["type"] == "tool_result" && block["tool_use_id"] == "tu-res" {
                    return block.clone();
                }
            }
        }
    }
    panic!("no tool_result for tu-res reached the mock");
}

/// The resource corpus, flattened to the strings the tool result carries.
fn result_text(block: &Value) -> String {
    match &block["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|entry| entry["text"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

fn parsed_contents(text: &str) -> Vec<Value> {
    let start = text.find('{').unwrap_or_else(|| panic!("no JSON: {text}"));
    let value: Value = serde_json::from_str(&text[start..])
        .unwrap_or_else(|error| panic!("tool result is not JSON ({error}): {text}"));
    value["contents"]
        .as_array()
        .unwrap_or_else(|| panic!("no contents array: {text}"))
        .clone()
}

/// A single `ReadMcpResourceTool` call whose `contents` corpus exercises the
/// decode rules the binary must follow.
///
/// DISCRIMINATES: before this lane every non-padded, junk-character or
/// empty-decoding payload produced `text: "Binary content could not be saved to
/// disk: <decoder error>"` with NO `blobSavedTo`, i.e. no file written at all.
/// Legacy writes the file in all of those cases.
#[test]
fn resource_blobs_are_written_the_way_legacy_decodes_them() {
    let dir = tempfile::Builder::new()
        .prefix("r83-res-bb-")
        .tempdir_in(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))
        .expect("fixture tempdir");
    let text = result_text(&run(dir.path()));
    let contents = parsed_contents(&text);
    assert_eq!(contents.len(), 6, "{contents:#?}");

    // The expected byte count of each blob, from the legacy capture.
    let expected: [(&str, Option<usize>); 6] = [
        ("file://pad", Some(3)),
        ("file://unpadded", Some(2)),
        ("file://junk", Some(3)),
        ("file://notbase64", Some(0)),
        ("file://text", None),
        ("file://nomime", Some(3)),
    ];
    for (entry, (uri, bytes)) in contents.iter().zip(expected) {
        assert_eq!(entry["uri"], uri);
        let message = entry["text"].as_str().unwrap_or_default();
        assert!(
            !message.contains("could not"),
            "{uri}: legacy has no decode-failure branch here, got {message:?}"
        );
        match bytes {
            None => {
                // The text entry keeps its exact body and no path.
                assert_eq!(message, "body", "{uri}");
                assert!(entry.get("blobSavedTo").is_none(), "{uri}: {entry:#?}");
            }
            Some(count) => {
                let saved = entry["blobSavedTo"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{uri} must be persisted: {entry:#?}"));
                // The file exists AND holds exactly the bytes Node's decoder yields.
                let on_disk = fs::read(saved).unwrap_or_else(|error| {
                    panic!("{uri}: {saved} unreadable ({error}); contents {contents:#?}")
                });
                assert_eq!(on_disk.len(), count, "{uri}: {saved}");
                assert!(
                    message.contains(&format!("{count} bytes) saved to ")),
                    "{uri}: {message:?}"
                );
                // An EMPTY mimeType renders as "unknown type" (JS falsiness).
                let mime = entry["mimeType"].as_str().unwrap_or("");
                let rendered = if mime.is_empty() {
                    "unknown type"
                } else {
                    mime
                };
                assert!(
                    message.contains(&format!("Binary content ({rendered}, ")),
                    "{uri}: {message:?}"
                );
            }
        }
    }

    // The two payloads a strict decoder used to reject outright are on disk with
    // their real bytes: unpadded "\0\1" and the empty decoding of "%%%%".
    let by_uri = |uri: &str| {
        contents
            .iter()
            .find(|entry| entry["uri"] == uri)
            .unwrap_or_else(|| panic!("{uri} missing"))
            .clone()
    };
    assert_eq!(
        fs::read(by_uri("file://unpadded")["blobSavedTo"].as_str().unwrap()).unwrap(),
        vec![0u8, 1]
    );
    assert!(
        fs::read(by_uri("file://notbase64")["blobSavedTo"].as_str().unwrap())
            .unwrap()
            .is_empty()
    );
}
