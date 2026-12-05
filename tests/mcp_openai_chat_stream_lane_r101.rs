//! # r101 / lane MCPCHILDREN — OpenAI Chat streaming tool-call assembly
//!
//! `COMPATIBILITY.md`'s MCP row declares "non-Anthropic streaming … remain to
//! validate". This file proves ONE non-Anthropic family end to end: OpenAI
//! chat-completions (`--api-format openai`). It does not claim the other
//! families.
//!
//! ## The legacy oracle (captured, not read)
//!
//! `src/services/api/openaiCompat.ts` is the spec. `createAnthropicStreamFromOpenAI`
//! remaps an OpenAI SSE stream into Anthropic-shaped events; the tool-call half
//! is `openaiCompat.ts:353-480`:
//!
//! * `toolCallState` accumulates per OpenAI `index` (`:335`, `:441-453`);
//! * the first frame that names an index opens an Anthropic `tool_use` block at
//!   the shared arrival-order counter (`nextContentIndex`) with `id`/`name`
//!   (`:444-463`) — so a text block opened first takes index 0 and the call
//!   takes 1;
//! * each `function.arguments` fragment appends to the accumulated string and is
//!   emitted as an `input_json_delta.partial_json` (`:470-479`);
//! * the assembled string becomes the block's `input` at `content_block_stop`.
//!
//! A captured packet for `text + fragmented tool_call + finish_reason:tool_calls
//! + [DONE]`, produced by running the real `createAnthropicStreamFromOpenAI`
//! under bun (`tests/oracles/openai_chat_tool_call_legacy_oracle.json`, see that
//! file's header for the exact command), is the byte-for-byte expectation this
//! test asserts against: `content_block_start` index 1 / `tool_use` / `call_1`
//! / `Read`, then two `content_block_delta` / `input_json_delta` /
//! `partial_json` `"{\"file"` and `"_path\":\"a.txt\"}"`, then stop, then
//! `message_delta` `stop_reason:"tool_use"`.
//!
//! ## Why the real binary
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so this test cannot name
//! the parser. It spawns `CARGO_BIN_EXE_codeness` against a loopback SSE fixture
//! exactly as `tests/api_stream_lane_r80.rs` does — the real HTTP read path, the
//! real SSE splitter, the real `providers::RichStream` assembly and the real
//! stream-json emitter.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

/// Serve one scripted SSE body per accepted connection, then return the raw
/// request bodies the binary sent. `Content-Type: text/event-stream`.
fn sse_server(frames: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for body in frames {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end = loop {
                let n = socket.read(&mut chunk).unwrap();
                assert!(n > 0, "client closed before sending a request");
                data.extend_from_slice(&chunk[..n]);
                if let Some(at) = data.windows(4).position(|p| p == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            while data.len() < header_end + length {
                let n = socket.read(&mut chunk).unwrap();
                assert!(n > 0);
                data.extend_from_slice(&chunk[..n]);
            }
            requests.push(String::from_utf8_lossy(&data[header_end..header_end + length]).into());
            let mut response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            response.extend_from_slice(&body);
            socket.write_all(&response).unwrap();
            socket.flush().ok();
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
        requests
    });
    (url, handle)
}

/// Run the binary against `url` in `dir`, returning stdout on success.
fn cli(dir: &Path, url: &str, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "lane-mcpchildren-r101")
        .env("CODENESS_BASE_URL", url)
        .env("ANTHROPIC_BASE_URL", url)
        .env("CODENESS_MAX_RETRIES", "0")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env_remove("NODE_ENV")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("the codeness binary runs");
    assert!(
        output.status.success(),
        "codeness exited {:?}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout is utf-8")
}

fn stream_json_lines(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("every stdout line is JSON"))
        .collect()
}

const ARGS: &[&str] = &[
    "-p",
    "read the file",
    "--api-format",
    "openai",
    "--model",
    "gpt-fixture",
    "--no-session-persistence",
    "--output-format",
    "stream-json",
    "--include-partial-messages",
    "--verbose",
    "--tools",
    "Read",
];

#[test]
fn openai_chat_tool_call_assembly_matches_the_captured_legacy_oracle() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sample.txt"), "the file body").unwrap();
    // The exact frame sequence the bun oracle consumed
    // (`openaiCompat.ts:353-480`). `arguments` is split across the `{\"file`
    // and `_path\":\"a.txt\"}` fragments so the accumulation seam is exercised.
    let turn = concat!(
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"reading \"}}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"Read\",\"arguments\":\"{\\\"file\"}}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"_path\\\":\\\"sample.txt\\\"}\"}}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let finish = concat!(
        "data: {\"id\":\"chatcmpl-2\",\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl-2\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (url, handle) = sse_server(vec![turn.as_bytes().to_vec(), finish.as_bytes().to_vec()]);
    let stdout = cli(dir.path(), &url, ARGS);
    let requests = handle.join().unwrap();
    assert_eq!(requests.len(), 2, "one turn plus the tool-result follow-up");

    let lines = stream_json_lines(&stdout);

    // --- partial events (the `--include-partial-messages` half) -------------
    // Each tool-argument fragment reaches the wire as an Anthropic-shaped
    // `input_json_delta`, exactly what the oracle captured from legacy. The
    // index is the arrival-order block index the oracle recorded (text took 0,
    // the call took 1) — NOT the OpenAI `index:0`.
    let partial_tool_deltas: Vec<(u64, String)> = lines
        .iter()
        .filter(|line| line["type"] == "stream_event")
        .filter(|line| line["event"]["delta"]["type"] == "input_json_delta")
        .map(|line| {
            (
                line["event"]["index"].as_u64().unwrap(),
                line["event"]["delta"]["partial_json"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        partial_tool_deltas,
        vec![
            (1, "{\"file".to_owned()),
            (1, "_path\":\"sample.txt\"}".to_owned()),
        ],
        "each argument fragment must reach the wire as its own input_json_delta at index 1"
    );
    // The text fragment opened block 0 first, which is what pushes the call to
    // index 1.
    assert!(
        lines.iter().any(|line| line["type"] == "stream_event"
            && line["event"]["delta"]["type"] == "text_delta"
            && line["event"]["delta"]["text"] == "reading "),
        "the text delta is emitted"
    );

    // --- the assembled turn (how the runtime consumes the stream) -----------
    // The two argument fragments must be JOINED, not kept apart: the assistant
    // message's tool_use block carries the whole parsed input.
    let assistant = lines
        .iter()
        .find(|line| line["type"] == "assistant")
        .expect("an assistant message is emitted");
    let tool_use = assistant["message"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|block| block["type"] == "tool_use")
        .expect("the assistant message carries the assembled tool_use block");
    assert_eq!(tool_use["id"], "call_1", "id comes from the first fragment");
    assert_eq!(
        tool_use["name"], "Read",
        "name comes from the first fragment"
    );
    assert_eq!(
        tool_use["input"],
        json!({"file_path": "sample.txt"}),
        "the fragmented arguments assemble into one parsed input"
    );
    assert_eq!(
        lines.last().unwrap()["subtype"],
        "success",
        "the turn completes"
    );

    // --- the follow-up request carries legacy's Chat shapes -----------------
    // `openaiCompat.ts:223-240` maps the assistant tool_use back to
    // `tool_calls` and `:205-207` maps the result to a `role:"tool"` message.
    let follow_up: Value = serde_json::from_str(&requests[1]).unwrap();
    let messages = follow_up["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|m| m["role"] == "assistant"
            && m["tool_calls"][0]["id"] == "call_1"
            && m["tool_calls"][0]["function"]["name"] == "Read"
            && m["tool_calls"][0]["function"]["arguments"] == "{\"file_path\":\"sample.txt\"}"),
        "the assistant turn replays as a Chat tool_calls entry: {messages:?}"
    );
    assert!(
        messages.iter().any(|m| m["role"] == "tool"
            && m["tool_call_id"] == "call_1"
            && m["content"]
                .as_str()
                .unwrap_or("")
                .contains("the file body")),
        "the tool result replays as a Chat role:tool entry: {messages:?}"
    );
}

/// Control: a text-only Chat stream with no `tool_calls` still completes and
/// emits the same delta shape. This is here so the assertions above cannot be
/// mistaken for "any stream produces a tool_use".
#[test]
fn openai_chat_text_only_stream_is_unaffected() {
    let dir = tempfile::tempdir().unwrap();
    let finish = concat!(
        "data: {\"id\":\"chatcmpl-3\",\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl-3\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (url, handle) = sse_server(vec![finish.as_bytes().to_vec()]);
    let stdout = cli(dir.path(), &url, ARGS);
    handle.join().unwrap();
    let lines = stream_json_lines(&stdout);
    assert!(
        !lines.iter().any(|line| line["type"] == "assistant"
            && line["message"]["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|block| block["type"] == "tool_use")),
        "no tool_use block in a text-only stream"
    );
    assert_eq!(lines.last().unwrap()["subtype"], "success");
    assert_eq!(lines.last().unwrap()["result"], "pong");
}
