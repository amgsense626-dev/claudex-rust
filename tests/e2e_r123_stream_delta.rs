//! E2E r123 target 2 — a streamed `tool_use` whose `input_json_delta` is split
//! across SSE chunks, driven through the real binary.
//!
//! The non-streaming arm is a different decoder (`rust/api.rs`'s JSON body parse
//! vs the SSE state machine), so a green `e2e_r123_tool_roundtrip` says nothing
//! about this one. What is asserted:
//!
//! * the argument JSON is assembled from N `partial_json` fragments — the
//!   `content_block_start` carries `input: {}`, so a decoder that ignores the
//!   deltas would execute a Bash call with no `command` at all;
//! * the assembled call genuinely runs (its stdout is in request 2's
//!   `tool_result`), not merely parses;
//! * the fragments are also cut at the TRANSPORT layer, a few bytes at a time,
//!   including inside a multi-byte UTF-8 sequence. Legacy's readers reassemble
//!   through `TextDecoder.decode(value, {stream: true})`
//!   (`src/services/api/openaiCompat.ts:340`) and an SSE remainder buffer
//!   (`:306-311`), so a byte-split body must survive.
//!
//! Shape copied from `tests/api_stream_lane_r80.rs` (`Reply::sse`, ephemeral
//! loopback bind, blocking flip after `accept`) and
//! `tests/e2e_loop_lane_r83.rs:134-180` (the `content_block_*` event order).

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Loopback SSE endpoint, written a few bytes at a time
// ---------------------------------------------------------------------------

struct Reply {
    content_type: &'static str,
    body: String,
}

struct Captured {
    body: Value,
}

fn mock(
    replies: Vec<Reply>,
) -> (
    String,
    mpsc::Receiver<Vec<Captured>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut socket = loop {
                match listener.accept() {
                    Ok((connection, _)) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            let body_text = read_request(&mut socket);
            captured.push(Captured {
                body: serde_json::from_str(&body_text).unwrap_or_else(|error| {
                    panic!("the CLI sent a body that is not JSON ({error}): {body_text:.300}")
                }),
            });
            write_in_chunks(&mut socket, reply.content_type, &reply.body, 7);
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

/// Read one request body (headers consumed, `Content-Length` honoured).
///
/// The blocking flip is mandatory: on Windows an accepted socket inherits the
/// listener's non-blocking mode, so a `read` straight after `accept` returns
/// os error 10035 instead of blocking.
fn read_request(socket: &mut std::net::TcpStream) -> String {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).expect("mock reads the request");
        assert!(count > 0, "request ended before headers were complete");
        data.extend_from_slice(&chunk[..count]);
        if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&data[..header_end]).to_string();
    let length: usize = head
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    while data.len() < header_end + length {
        let count = socket.read(&mut chunk).expect("mock reads the body");
        assert!(count > 0, "request body truncated mid-read");
        data.extend_from_slice(&chunk[..count]);
    }
    String::from_utf8_lossy(&data[header_end..header_end + length]).to_string()
}

/// Write one response, cutting the PAYLOAD into `size`-byte writes with a pause
/// between them, so the payload crosses the socket in pieces that ignore both
/// the SSE frame boundaries and the UTF-8 character boundaries.
fn write_in_chunks(socket: &mut std::net::TcpStream, content_type: &str, body: &str, size: usize) {
    let payload = body.as_bytes();
    write!(
        socket,
        "HTTP/1.1 200 Mocked\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    )
    .unwrap();
    socket.flush().unwrap();
    for piece in payload.chunks(size) {
        socket.write_all(piece).unwrap();
        socket.flush().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

fn take(receiver: mpsc::Receiver<Vec<Captured>>) -> Vec<Captured> {
    receiver
        .recv_timeout(Duration::from_secs(120))
        .expect("the mock never received a request from the CLI")
}

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("e2e-r123")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

fn cli(work: &Path, config: &Path, base_url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(work)
        .env("CODENESS_CONFIG_DIR", config)
        .env("CODENESS_API_KEY", "r123-e2e-fixture-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

fn sse(event: &str, payload: &Value) -> String {
    format!("event: {event}\ndata: {payload}\n\n")
}

/// A turn that opens one `tool_use` block, emits `fragments` as consecutive
/// `input_json_delta`s, then closes the block and stops for tool use.
fn streamed_tool_turn(id: &str, name: &str, fragments: &[&str]) -> String {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        &json!({"type":"message_start","message":{
            "id":"msg_r123_stream","type":"message","role":"assistant","model":"r123-model",
            "content":[],"stop_reason":null,"usage":{"input_tokens":7,"output_tokens":0}}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        &json!({"type":"content_block_start","index":0,
            "content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
    ));
    for fragment in fragments {
        body.push_str(&sse(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":0,
                "delta":{"type":"input_json_delta","partial_json":fragment}}),
        ));
    }
    body.push_str(&sse(
        "content_block_stop",
        &json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        &json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
            "usage":{"output_tokens":7}}),
    ));
    body.push_str(&sse("message_stop", &json!({"type":"message_stop"})));
    body
}

/// A plain-text turn, used for the reply that follows the tool result.
fn streamed_text_turn(text: &str) -> String {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        &json!({"type":"message_start","message":{
            "id":"msg_r123_stream_2","type":"message","role":"assistant","model":"r123-model",
            "content":[],"stop_reason":null,"usage":{"input_tokens":9,"output_tokens":0}}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        &json!({"type":"content_block_start","index":0,
            "content_block":{"type":"text","text":""}}),
    ));
    body.push_str(&sse(
        "content_block_delta",
        &json!({"type":"content_block_delta","index":0,
            "delta":{"type":"text_delta","text":text}}),
    ));
    body.push_str(&sse(
        "content_block_stop",
        &json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
            "usage":{"output_tokens":4}}),
    ));
    body.push_str(&sse("message_stop", &json!({"type":"message_stop"})));
    body
}

/// Every JSON line the stream-json writer emitted, parsed.
fn ndjson(text: &str) -> Vec<Value> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line.trim())
                .unwrap_or_else(|error| panic!("stdout line was not JSON ({error}): {line:.400}"))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

#[test]
fn a_split_input_json_delta_assembles_into_a_tool_call_that_actually_runs() {
    let work = scratch("stream-delta/work");
    let config = scratch("stream-delta/config");
    // Non-ASCII on purpose: the transport chunks are cut every 7 bytes, so at
    // least one cut lands inside a multi-byte character whichever way the
    // fragments are ordered below.
    let marker = "r123-stream-世界-ok";
    let arguments = json!({"command": format!("echo {marker}"), "description": "r123 stream"});
    let whole = arguments.to_string();
    // Cut on CHAR boundaries: each `partial_json` is a JSON string, so a
    // fragment cannot be an invalid UTF-8 byte run. The intra-character split is
    // the transport's job — `write_in_chunks` cuts every 7 bytes regardless of
    // encoding — so this fixture exercises both layers without conflating them.
    let char_ends: Vec<usize> = whole
        .char_indices()
        .map(|(index, character)| index + character.len_utf8())
        .collect();
    let mut fragments: Vec<&str> = Vec::new();
    let mut start = 0usize;
    for cut in [char_ends[6], char_ends[23], char_ends[41]] {
        assert!(
            cut > start && cut < whole.len(),
            "cut {cut} outside 0..{}",
            whole.len()
        );
        fragments.push(&whole[start..cut]);
        start = cut;
    }
    fragments.push(&whole[start..]);
    assert!(
        fragments.len() >= 3,
        "the fixture must really split the JSON: {fragments:?}"
    );
    for fragment in &fragments {
        assert!(
            serde_json::from_str::<Value>(fragment).is_err(),
            "a fragment that parses on its own proves nothing about assembly: {fragment:?}"
        );
    }
    assert_eq!(
        fragments.concat(),
        whole,
        "the fragments must reconstruct the argument JSON exactly"
    );

    let (url, rx, handle) = mock(vec![
        Reply {
            content_type: "text/event-stream",
            body: streamed_tool_turn("toolu_r123_stream_1", "Bash", &fragments),
        },
        Reply {
            content_type: "text/event-stream",
            body: streamed_text_turn("streamed turn finished"),
        },
    ]);

    let output = cli(
        &work,
        &config,
        &url,
        &["-p", "run it", "--tools", "Bash", "--allowed-tools", "Bash"],
    );
    let requests = take(rx);
    handle.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "the streamed turn failed: stdout={stdout:.800} stderr={stderr:.800}"
    );
    assert_eq!(requests.len(), 2, "the streamed tool loop is two requests");
    assert_eq!(
        requests[0].body.get("stream"),
        Some(&json!(true)),
        "the SSE path is only exercised if the request asked to stream"
    );
    assert_eq!(
        requests[1].body.get("stream"),
        Some(&json!(true)),
        "the follow-up request streams too"
    );

    // --- the deltas were assembled, not dropped --------------------------
    let lines = ndjson(&stdout);
    let assembled = lines
        .iter()
        .filter(|line| line["type"] == "assistant")
        .flat_map(|line| {
            line["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find(|block| block["type"] == "tool_use")
        .unwrap_or_else(|| panic!("no tool_use reached stdout: {stdout:.1200}"));
    assert_eq!(assembled["id"], "toolu_r123_stream_1");
    assert_eq!(assembled["name"], "Bash");
    assert_eq!(
        assembled["input"], arguments,
        "the fragments must assemble into the exact argument object; the start block carried input {{}}"
    );

    // --- and the assembled call really ran -------------------------------
    let second = &requests[1].body;
    let result = second["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("second body has no messages: {second}"))
        .iter()
        .flat_map(|message| {
            message["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |block| {
                    (
                        message["role"].as_str().unwrap_or_default().to_owned(),
                        block,
                    )
                })
        })
        .find(|(_, block)| block["type"] == "tool_result")
        .unwrap_or_else(|| panic!("the streamed tool_use produced no tool_result: {second}"));
    assert_eq!(result.0, "user", "a tool_result travels in a user message");
    assert_eq!(result.1["tool_use_id"], "toolu_r123_stream_1");
    let content = result.1["content"]
        .as_str()
        .unwrap_or_else(|| panic!("a Bash result is text: {}", result.1));
    assert!(
        content.contains(marker),
        "the command assembled from split deltas must have run; result was {content:?}"
    );
    assert_ne!(
        result.1["is_error"],
        json!(true),
        "a successful streamed command is not an error result: {}",
        result.1
    );

    // --- the loop ended on the model's final text ------------------------
    let final_text: String = lines
        .iter()
        .filter(|line| line["type"] == "assistant")
        .flat_map(|line| {
            line["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|block| block["text"].as_str().map(str::to_owned))
        .collect();
    assert!(
        final_text.contains("streamed turn finished"),
        "the second turn's text never reached stdout: {final_text:?}"
    );
    let terminal = lines
        .iter()
        .find(|line| line["type"] == "result")
        .unwrap_or_else(|| panic!("no result envelope: {stdout:.1200}"));
    assert_eq!(terminal["subtype"], "success");
    assert_eq!(terminal["is_error"], false);
}
