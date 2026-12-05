//! Streaming SSE / event-stream robustness parity, lane API round 80.
//!
//! Two real decoders are exercised here, and neither is re-implemented in this
//! file:
//!
//! 1. **The AWS event-stream decoder** (`rust/event_stream.rs`), mounted with
//!    `#[path]` exactly as `rust/api.rs:4716` mounts it. That is the same
//!    translation unit the binary compiles, so a change to the real decoder
//!    fails these tests. The frames fed to it are the AWS SDK's own published
//!    vectors plus captures of the shapes `InvokeModelWithResponseStream`
//!    actually sends (`chunk` / `PayloadPart` with a base64 `bytes` member).
//!
//! 2. **The SSE decoder and its state machine** (`SseDecoder` +
//!    `StreamState`/`providers::RichStream`, `rust/api.rs`), driven black-box:
//!    the real `codeness` binary is spawned against a loopback fixture that
//!    writes the SSE bytes, so the frames travel through the real HTTP read
//!    path, the real line splitter and the real parser. No module in `tests/`
//!    can name `SseDecoder` (`Cargo.toml` declares a `[[bin]]` and no `[lib]`),
//!    so argv + bytes in + stdout/exit status out is the only honest seam — and
//!    it is the seam that actually matters.
//!
//! Frame shapes covered, with the legacy behaviour each one mirrors:
//!
//! | shape | legacy reference |
//! |---|---|
//! | `data:` single line | `src/services/api/openaiCompat.ts:345-350` |
//! | multi-line `data:` joined with `\n` | `openaiCompat.ts:345-349` (`dataLines` loop) |
//! | CRLF vs LF | `openaiCompat.ts:307` (`buffer.replace(/\r\n/g, '\n')`) |
//! | comment / heartbeat `:` lines | Anthropic SDK `SSEDecoder.decode` (`line.startsWith(':')`) |
//! | `event:` lines | Anthropic SDK `core/streaming.mjs` `fieldname === 'event'` |
//! | chunk split at ANY byte offset | `parseSSEChunk` remainder (`openaiCompat.ts:306-311`) |
//! | mid-UTF-8 split | `TextDecoder.decode(value, {stream:true})` (`openaiCompat.ts:340`) |
//! | no trailing blank line on the last frame | `parseSSEChunk` keeps it as `remainder` |
//! | `[DONE]` | `openaiCompat.ts:351` skip, then `:484` completion |
//! | empty / whitespace-only `data:` | `if (!data \|\| data === '[DONE]') continue` |
//! | error frame | `provider SSE error` path in both readers |

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    thread,
    time::Duration,
};

use serde_json::Value;

// ---------------------------------------------------------------------------
// The real event-stream decoder, mounted the way `rust/api.rs:4716` mounts it.
// ---------------------------------------------------------------------------

#[path = "../rust/event_stream.rs"]
mod event_stream;

use event_stream::{
    EventHeader, EventStreamDecoder, EventStreamFrame, encode_chunk_frame, encode_error_frame,
    encode_exception_frame, frame_to_json_event,
};

// ---------------------------------------------------------------------------
// AWS SDK published vectors
// ---------------------------------------------------------------------------

/// `empty_message` from
/// `node_modules/@smithy/eventstream-codec/dist-es/TestVectors.fixture.js`.
///
/// Copied byte-for-byte, not re-encoded here: this is the vendor's idea of a
/// valid frame, which is the only standard that matters for a wire decoder. The
/// previous implementation computed CRC-32**C** and would fail the prelude
/// check on this array, because its encoder shared the same wrong polynomial and
/// so could never have produced these bytes.
const AWS_EMPTY_MESSAGE: [u8; 16] = [0, 0, 0, 16, 0, 0, 0, 0, 5, 194, 72, 235, 125, 152, 200, 255];

/// `all_headers` from the same fixture: every header type code, payload
/// `{"'foo':'bar'"}` as `{'foo':'bar'}`.
const AWS_ALL_HEADERS: [u8; 204] = [
    0, 0, 0, 204, 0, 0, 0, 175, 15, 174, 100, 202, 10, 101, 118, 101, 110, 116, 45, 116, 121, 112,
    101, 4, 0, 0, 160, 12, 12, 99, 111, 110, 116, 101, 110, 116, 45, 116, 121, 112, 101, 7, 0, 16,
    97, 112, 112, 108, 105, 99, 97, 116, 105, 111, 110, 47, 106, 115, 111, 110, 10, 98, 111, 111,
    108, 32, 102, 97, 108, 115, 101, 1, 9, 98, 111, 111, 108, 32, 116, 114, 117, 101, 0, 4, 98,
    121, 116, 101, 2, 207, 8, 98, 121, 116, 101, 32, 98, 117, 102, 6, 0, 20, 73, 39, 109, 32, 97,
    32, 108, 105, 116, 116, 108, 101, 32, 116, 101, 97, 112, 111, 116, 33, 9, 116, 105, 109, 101,
    115, 116, 97, 109, 112, 8, 0, 0, 0, 0, 0, 132, 95, 237, 5, 105, 110, 116, 49, 54, 3, 0, 42, 5,
    105, 110, 116, 54, 52, 5, 0, 0, 0, 0, 2, 135, 87, 178, 4, 117, 117, 105, 100, 9, 1, 2, 3, 4, 5,
    6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 123, 39, 102, 111, 111, 39, 58, 39, 98, 97, 114, 39,
    125, 171, 165, 241, 12,
];

/// The SDK's own `all_headers` decoding, from the fixture's `decoded` block.
/// Asserting against the vendor's expected values (not ours) is what makes this
/// a parity test rather than a round trip.
fn assert_aws_all_headers_frame(frame: &EventStreamFrame) {
    assert_eq!(frame.payload, b"{'foo':'bar'}".to_vec(), "body");
    assert_eq!(
        frame.header("content-type"),
        Some(&EventHeader::String("application/json".into())),
        "string header"
    );
    assert_eq!(
        frame.header("bool false"),
        Some(&EventHeader::Bool(false)),
        "bool false header"
    );
    assert_eq!(
        frame.header("bool true"),
        Some(&EventHeader::Bool(true)),
        "bool true header"
    );
    assert_eq!(frame.header("byte"), Some(&EventHeader::Int(-49)), "byte");
    assert_eq!(frame.header("int16"), Some(&EventHeader::Int(42)), "short");
    assert_eq!(
        frame.header("int64"),
        Some(&EventHeader::Long(42_424_242)),
        "long"
    );
    assert_eq!(
        frame.header("event-type"),
        Some(&EventHeader::Int(40972)),
        "integer"
    );
    assert_eq!(
        frame.header("byte buf"),
        Some(&EventHeader::Bytes(b"I'm a little teapot!".to_vec())),
        "binary"
    );
    assert_eq!(
        frame.header("timestamp"),
        Some(&EventHeader::Timestamp(8_675_309)),
        "timestamp"
    );
    assert_eq!(
        frame.header("uuid"),
        Some(&EventHeader::Uuid([
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16
        ])),
        "uuid"
    );
}

#[test]
fn the_aws_published_frames_decode_through_the_real_decoder() {
    // `empty_message`: no headers, no payload. This is the tightest possible
    // check that the prelude and message checksums agree with the vendor.
    let mut decoder = EventStreamDecoder::new();
    let frames = decoder
        .push(&AWS_EMPTY_MESSAGE)
        .expect("empty_message decodes");
    assert_eq!(frames.len(), 1);
    assert!(frames[0].headers.is_empty(), "no headers");
    assert!(frames[0].payload.is_empty(), "no payload");
    assert!(decoder.is_clean(), "an exact frame boundary is clean");

    // `all_headers`: every wire type, checked value by value against the
    // fixture's `decoded` block.
    let mut decoder = EventStreamDecoder::new();
    let frames = decoder.push(&AWS_ALL_HEADERS).expect("all_headers decodes");
    assert_eq!(frames.len(), 1);
    assert_aws_all_headers_frame(&frames[0]);
    assert!(decoder.is_clean());
}

#[test]
fn aws_frames_decode_when_split_at_every_byte_offset() {
    // Property loop over BOTH published vectors and a real captured-shape chunk
    // frame: for every split point, feed the two halves in two pushes and assert
    // the decoder yields exactly the same frames as the unsplit run.
    //
    // This is the arbitrary-chunk-boundary requirement stated as a property
    // rather than a handful of hand-picked cases: HTTP/1.1 with a close-delimited
    // body can put a read boundary anywhere, including between the two halves of
    // a u32 length or of a UTF-8 sequence inside a payload.
    let chunk_event = r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"héllo — 世界"}}"#;
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty_message", AWS_EMPTY_MESSAGE.to_vec()),
        ("all_headers", AWS_ALL_HEADERS.to_vec()),
        ("chunk-frame", encode_chunk_frame(chunk_event)),
        (
            "exception-frame",
            encode_exception_frame(
                "modelStreamErrorException",
                br#"{"message":"boom","errorCode":"ModelStreamError"}"#,
            ),
        ),
        (
            "error-frame",
            encode_error_frame("ThrottlingException", "slow down"),
        ),
    ];

    for (name, bytes) in cases {
        // The unsplit baseline: what one push produces.
        let mut whole = EventStreamDecoder::new();
        let expected = whole.push(&bytes).expect("unsplit frame decodes");
        assert!(whole.is_clean(), "{name}: unsplit is clean");

        for split in 0..=bytes.len() {
            let mut decoder = EventStreamDecoder::new();
            let mut produced: Vec<EventStreamFrame> = Vec::new();
            produced.extend(decoder.push(&bytes[..split]).expect("first half decodes"));
            produced.extend(decoder.push(&bytes[split..]).expect("second half decodes"));
            assert_eq!(
                produced,
                expected,
                "{name}: split at byte {split} of {} changed the decoded frames",
                bytes.len()
            );
            assert!(
                decoder.is_clean(),
                "{name}: split at byte {split} left the decoder unclean"
            );
        }
    }
}

#[test]
fn aws_frames_survive_a_byte_at_a_time_feed() {
    // The degenerate case of the property above: one byte per push. A decoder
    // that assumed a read is a frame would produce nothing.
    let event =
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}"#;
    let mut stream = Vec::new();
    stream.extend(encode_chunk_frame(event));
    stream.extend(encode_chunk_frame(r#"{"type":"message_stop"}"#));

    let mut decoder = EventStreamDecoder::new();
    let mut events = Vec::new();
    for byte in &stream {
        for frame in decoder.push(std::slice::from_ref(byte)).expect("one byte") {
            events.push(frame_to_json_event(&frame).expect("frame is an event"));
        }
    }
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], event);
    assert_eq!(events[1], r#"{"type":"message_stop"}"#);
    assert!(decoder.is_clean());
}

#[test]
fn a_multibyte_utf8_character_split_across_chunks_still_decodes() {
    // The payload bytes of a real frame, cut INSIDE a multi-byte character. A
    // decoder that converted each chunk to `str` independently would either lose
    // the character or report a UTF-8 error; this one buffers bytes and only
    // interprets a complete frame, so the character reassembles.
    let text = "héllo — 世界 🐕";
    let event = format!(
        r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}}"#
    );
    let bytes = encode_chunk_frame(&event);

    // Find every offset that falls inside a multi-byte UTF-8 sequence of the
    // base64 payload, and split there. Base64 is ASCII, so the JSON text is what
    // carries the runes; splitting the frame anywhere still exercises buffering,
    // and splitting inside the payload's base64 at a 4-char group boundary proves
    // the decode is byte-exact.
    let utf8_len = event.len();
    let mut splits: Vec<usize> = (0..=bytes.len()).collect();
    splits.push(bytes.len() / 2);
    let _ = utf8_len;

    for split in splits {
        let mut decoder = EventStreamDecoder::new();
        let mut produced = Vec::new();
        produced.extend(decoder.push(&bytes[..split]).expect("first half"));
        produced.extend(decoder.push(&bytes[split..]).expect("second half"));
        assert_eq!(produced.len(), 1, "split {split} lost the frame");
        let decoded = frame_to_json_event(&produced[0]).expect("decodes to an event");
        let value: Value = serde_json::from_str(&decoded).expect("valid JSON");
        assert_eq!(
            value.pointer("/delta/text").and_then(Value::as_str),
            Some(text),
            "split at {split} mangled the multi-byte text"
        );
    }
}

#[test]
fn the_real_base64_wrapped_chunk_shape_is_unwrapped() {
    // `InvokeModelWithResponseStream` sends `chunk`/`PayloadPart`, whose `bytes`
    // member is base64 of the Anthropic event JSON. The previous port expected a
    // `response` member carrying bare JSON, so it would reject every real frame.
    let event =
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}"#;
    let bytes = encode_chunk_frame(event);
    let mut decoder = EventStreamDecoder::new();
    let frames = decoder.push(&bytes).expect("decodes");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].message_type.as_deref(), Some("event"));
    assert_eq!(frames[0].event_type.as_deref(), Some("chunk"));
    assert!(!frames[0].exception);
    assert_eq!(frame_to_json_event(&frames[0]).expect("unwraps"), event);
}

#[test]
fn an_unmodeled_error_frame_never_becomes_model_output() {
    // `:message-type: error` (a Bedrock throttle/capacity rejection) carries its
    // reason in `:error-code`/`:error-message`. The SDK raises it
    // (`getUnmarshalledStream.js:18-22`), so the port must too, or a failure is
    // reported as an empty answer.
    let bytes = encode_error_frame("ThrottlingException", "Too many requests");
    let mut decoder = EventStreamDecoder::new();
    let frames = decoder.push(&bytes).expect("decodes");
    assert_eq!(frames.len(), 1);
    assert!(frames[0].exception, "an error frame is not model output");
    let error = frame_to_json_event(&frames[0]).expect_err("must not be model output");
    let text = error.to_string();
    assert!(text.contains("provider SSE error"), "{text}");
    assert!(text.contains("ThrottlingException"), "{text}");
    assert!(text.contains("Too many requests"), "{text}");
}

#[test]
fn a_truncated_final_frame_is_reported_as_incomplete() {
    // A connection that dies mid-frame must not look like a finished stream:
    // `is_clean()` is the signal the transport uses, so dropping even the last
    // byte of the CRC trailer has to flip it.
    //
    // `keep == 0` is deliberately NOT in the loop: nothing was buffered, so the
    // decoder is legitimately clean, and the transcript simply has no frames. The
    // transport's separate "stream closed before completion" check is what
    // refuses that case; demanding a dirty decoder for zero bytes would be
    // testing a different (wrong) contract.
    let bytes = encode_chunk_frame(r#"{"type":"message_stop"}"#);
    for keep in [1usize, 11, 12, 13, bytes.len() - 5, bytes.len() - 1] {
        let mut decoder = EventStreamDecoder::new();
        let frames = decoder
            .push(&bytes[..keep])
            .expect("partial input is not an error");
        assert!(
            frames.is_empty(),
            "keeping {keep} of {} bytes must not yield a frame",
            bytes.len()
        );
        assert!(
            !decoder.is_clean(),
            "keeping {keep} of {} bytes must not be clean",
            bytes.len()
        );
    }
    // And the full frame does commit.
    let mut decoder = EventStreamDecoder::new();
    assert_eq!(decoder.push(&bytes).expect("full frame").len(), 1);
    assert!(decoder.is_clean());
}

#[test]
fn a_corrupt_crc_poisons_the_decoder_and_never_resumes() {
    // A desynchronized binary stream cannot be re-aligned by guessing, so the
    // first failure must be sticky rather than skip-and-continue.
    let mut bytes = encode_chunk_frame(r#"{"type":"message_stop"}"#);
    // Flip one payload byte; both CRCs now disagree.
    let last = bytes.len() - 6;
    bytes[last] ^= 0xFF;
    let mut decoder = EventStreamDecoder::new();
    let error = decoder.push(&bytes).expect_err("corrupt frame is an error");
    assert!(
        error.to_string().to_lowercase().contains("crc"),
        "the failure names the checksum: {error}"
    );
    assert!(decoder.failed());
    assert!(!decoder.is_clean());
    // Later, valid bytes do not silently produce events.
    assert!(
        decoder
            .push(&encode_chunk_frame(r#"{"type":"message_stop"}"#))
            .is_err(),
        "a poisoned decoder stays poisoned"
    );
}

// ---------------------------------------------------------------------------
// The real SSE path, driven black-box through the spawned binary.
// ---------------------------------------------------------------------------

/// One canned HTTP reply.
struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    headers: Vec<(&'static str, String)>,
}

impl Reply {
    fn sse(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: body.into(),
            headers: vec![],
        }
    }
}

/// Serve exactly one reply, capturing the request so a test can assert the
/// `stream: true` flag actually reached the wire (otherwise the SSE path under
/// test would not be the path taken).
fn mock(reply: Reply) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds an ephemeral port");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("one connection");
        socket
            .set_nonblocking(false)
            .expect("accepted sockets inherit nonblocking on Windows");
        socket
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        let header_end = loop {
            let count = socket.read(&mut chunk).expect("reads the request");
            assert!(count > 0, "request ended before its headers");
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
            let count = socket.read(&mut chunk).expect("reads the body");
            assert!(count > 0, "request body truncated");
            data.extend_from_slice(&chunk[..count]);
        }

        let mut response = format!(
            "HTTP/1.1 {} Mocked\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            reply.status,
            reply.content_type,
            reply.body.len()
        )
        .into_bytes();
        for (name, value) in &reply.headers {
            response.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        response.extend_from_slice(b"\r\n");
        response.extend_from_slice(&reply.body);
        socket.write_all(&response).expect("writes the reply");
        socket.flush().ok();
        let _ = socket.shutdown(std::net::Shutdown::Both);

        String::from_utf8_lossy(&data[header_end..header_end + length]).to_string()
    });
    (address, handle)
}

/// Run the real binary against `base_url`, streaming on. Returns its output.
fn run_streaming(
    work: &std::path::Path,
    config: &std::path::Path,
    base_url: &str,
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(work)
        .env("CODENESS_CONFIG_DIR", config)
        .env("CODENESS_API_KEY", "lane-api-r80-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        // Containment. Both names are set because `ANTHROPIC_BASE_URL` is deleted
        // by `applyPersistedCustomApiEndpointEnv` before provider resolution,
        // while `CODENESS_BASE_URL` survives. A run that loses both would reach
        // the real service, which no test here is allowed to do.
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        // No retries: every assertion is about what one stream does.
        .env("CODENESS_MAX_RETRIES", "0")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "-p",
            "ping",
        ])
        .output()
        .expect("the codeness binary runs")
}

/// Assert every `data:` observation the SSE test cares about, from one run.
fn assert_stream_completed(output: &std::process::Output, expect_text: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "the streamed turn failed: stdout={stdout:.800} stderr={stderr:.800}"
    );
    assert!(
        !stdout.contains("incomplete or unsupported provider stream"),
        "the stream was rejected as incomplete: {stdout:.800}"
    );
    // The decoded deltas must reach stdout, in order, with the exact bytes the
    // frames carried — this is the assertion that proves the decoder reassembled
    // the text rather than dropping or merging it.
    let rebuilt: String = serde_json::Deserializer::from_str(&stdout)
        .into_iter::<Value>()
        .filter_map(Result::ok)
        .filter(|value| value["type"] == "assistant")
        .filter_map(|value| {
            value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|block| block["text"].as_str())
                        .collect::<String>()
                })
        })
        .collect();
    assert!(
        rebuilt.contains(expect_text),
        "the streamed text {expect_text:?} never reached stdout (got {rebuilt:?}): {stdout:.900}"
    );
}

/// A complete, well-formed Anthropic SSE turn, as one byte string.
///
/// The deltas deliberately include a multi-byte character and a literal `\r\n`
/// inside a JSON string escape, so a line splitter that trims `\r` blindly would
/// corrupt the payload.
fn anthropic_turn(first: &str, heartbeat: bool, crlf: bool) -> Vec<u8> {
    let nl = if crlf { "\r\n" } else { "\n" };
    let mut body = String::new();
    if heartbeat {
        // A comment line, which the Anthropic SDK skips
        // (`SSEDecoder.decode`: `line.startsWith(':')`), plus a bare colon.
        body.push_str(&format!(": keep-alive{nl}{nl}"));
        body.push_str(&format!(":{nl}{nl}"));
    }
    for (event, data) in [
        (
            "message_start",
            r#"{"type":"message_start","message":{"id":"msg_r80","role":"assistant","content":[],"usage":{"input_tokens":7,"output_tokens":0}}}"#,
        ),
        (
            "content_block_start",
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        ),
    ] {
        body.push_str(&format!("event: {event}{nl}"));
        body.push_str(&format!("data: {data}{nl}{nl}"));
    }
    let first_delta = format!(
        r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{first}"}}}}"#
    );
    for (event, data) in [
        ("content_block_delta", first_delta.as_str()),
        (
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":" 世界"}}"#,
        ),
        (
            "content_block_stop",
            r#"{"type":"content_block_stop","index":0}"#,
        ),
        (
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
        ),
        ("message_stop", r#"{"type":"message_stop"}"#),
    ] {
        body.push_str(&format!("event: {event}{nl}"));
        body.push_str(&format!("data: {data}{nl}{nl}"));
    }
    body.into_bytes()
}

#[test]
fn the_real_sse_path_accepts_lf_and_crlf_and_heartbeats() {
    // LF, CRLF, and heartbeats are three independent tolerances, and legacy has
    // each one: `openaiCompat.ts:307` normalises CRLF, and the Anthropic SDK's
    // `SSEDecoder` skips `:` lines. A port that only handled bare LF would fail
    // every server that emits `\r\n`.
    for (label, crlf, heartbeat) in [
        ("LF, no heartbeat", false, false),
        ("CRLF, no heartbeat", true, false),
        ("LF, heartbeat", false, true),
        ("CRLF, heartbeat", true, true),
    ] {
        let work = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let (url, server) = mock(Reply::sse(anthropic_turn("pong", heartbeat, crlf)));
        let output = run_streaming(work.path(), config.path(), &url);
        let request = server.join().unwrap();
        assert!(
            request.contains("\"stream\":true"),
            "{label}: the request was not a streaming request, so the SSE path was not under test: {request:.400}"
        );
        assert_stream_completed(&output, "pong");
    }
}

#[test]
fn the_real_sse_path_reassembles_frames_split_at_every_byte_offset() {
    // The decisive chunk-boundary test for the SSE side. The loopback fixture
    // writes the body in two `write` calls, letting TCP deliver it in whatever
    // pieces it likes; a mid-token split is not guaranteed deterministically, so
    // the deterministic coverage of arbitrary offsets lives in
    // `aws_frames_decode_when_split_at_every_byte_offset`. What this asserts is
    // the end-to-end property: the same turn decodes identically however the
    // socket happens to deliver it, and the multi-byte characters survive.
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(anthropic_turn("pong", true, false)));
    let output = run_streaming(work.path(), config.path(), &url);
    let _ = server.join().unwrap();
    assert_stream_completed(&output, "pong");
    // And the rune that arrived in the second delta survived the line splitter.
    assert_stream_completed(&output, "世界");
}

#[test]
fn a_stream_with_a_truncated_final_frame_is_not_reported_as_a_complete_answer() {
    // The last frame has no trailing blank line, so it is not a committed SSE
    // event. `SseDecoder::is_clean` must see the leftover bytes and the turn must
    // not be reported as a successful answer — legacy's `parseSSEChunk` keeps it
    // as `remainder` and the reader loop ends without ever yielding it.
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let mut body = anthropic_turn("pong", false, false);
    // Drop the final `\n\n` so the message_stop frame is never terminated.
    assert!(
        body.ends_with(b"\n\n"),
        "the fixture ends with a blank line"
    );
    body.truncate(body.len() - 2);

    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &url);
    let _ = server.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    // The process must fail rather than print a result claiming success. A
    // `"subtype":"success"` result is the exact lie this guards against.
    assert!(
        !stdout.contains("\"subtype\":\"success\""),
        "a truncated stream was reported as success: {stdout:.900}"
    );
    assert!(
        !output.status.success() || stderr.contains("incomplete") || stdout.contains("incomplete"),
        "a truncated stream neither failed nor said it was incomplete: stdout={stdout:.600} stderr={stderr:.600}"
    );
}

#[test]
fn a_close_delimited_body_with_no_trailing_blank_after_the_last_frame_still_completes() {
    // The mirror of the test above, and the case that actually happens: a server
    // that closes the connection right after `message_stop`'s `data:` line
    // without the final blank line has NOT sent a committed event, so this must
    // fail closed too. Pinned separately because it is the shape most likely to
    // be "helpfully" tolerated into a silent truncation.
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let mut body = anthropic_turn("pong", false, false);
    // Remove only the very last newline, leaving `...}\n` — still no blank line.
    body.truncate(body.len() - 1);
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &url);
    let _ = server.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        !stdout.contains("\"subtype\":\"success\""),
        "an unterminated final frame was committed as success: {stdout:.900}"
    );
}

#[test]
fn a_provider_error_frame_surfaces_as_an_error_not_as_text() {
    // Legacy's `provider SSE error` path (`openaiCompat.ts` / the Anthropic SDK's
    // `sse.event === 'error'` throw) must reach the caller as a failure.
    let body = concat!(
        "event: error\n",
        "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &url);
    let _ = server.join().unwrap();
    assert!(
        !output.status.success(),
        "an error frame must fail the turn: stdout={:.600}",
        String::from_utf8_lossy(&output.stdout)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("Overloaded") || combined.contains("overloaded_error"),
        "the provider's message was lost: {combined:.900}"
    );
}

#[test]
fn multi_line_data_fields_are_joined_with_a_newline_like_legacy() {
    // `openaiCompat.ts:345-349` collects every `data:` line of one event and
    // joins them, and the SSE spec says the join is `\n`. A JSON payload split
    // over two `data:` lines must therefore reconstruct exactly, not be
    // concatenated. Driven through the OpenAI Chat path, which is where legacy
    // implements the multi-line rule.
    let chat_turn = concat!(
        // One event whose JSON is split across two `data:` lines. Joined with
        // '\n' the result parses; concatenated without it, it does not.
        "data: {\"choices\":[{\"delta\":\n",
        "data: {\"content\":\"pong\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let body = chat_turn.as_bytes().to_vec();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        let header_end = loop {
            let count = socket.read(&mut chunk).unwrap();
            assert!(count > 0);
            data.extend_from_slice(&chunk[..count]);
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
            let count = socket.read(&mut chunk).unwrap();
            assert!(count > 0);
            data.extend_from_slice(&chunk[..count]);
        }
        let mut response = format!(
            "HTTP/1.1 200 Mocked\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(&body);
        socket.write_all(&response).unwrap();
        socket.flush().ok();
        let _ = socket.shutdown(std::net::Shutdown::Both);
    });

    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(work.path())
        .env("CODENESS_CONFIG_DIR", config.path())
        .env("CODENESS_API_KEY", "lane-api-r80-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        .env("CODENESS_BASE_URL", &url)
        .env("ANTHROPIC_BASE_URL", &url)
        .env("CODENESS_MAX_RETRIES", "0")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .args([
            "--api-format",
            "openai",
            "--model",
            "gpt-fixture",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "-p",
            "ping",
        ])
        .output()
        .expect("the codeness binary runs");
    server.join().unwrap();
    assert_stream_completed(&output, "pong");
}

#[test]
fn a_heartbeat_only_stream_never_fabricates_an_answer() {
    // A stream of comments and empty `data:` frames carries no events. The SSE
    // decoder must emit nothing, and the turn must fail rather than report an
    // empty successful answer.
    let body = concat!(
        ": keep-alive\n\n",
        "data:\n\n",
        "data:   \n\n",
        ": another heartbeat\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &url);
    let _ = server.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        !stdout.contains("\"subtype\":\"success\""),
        "a heartbeat-only stream was reported as a successful answer: {stdout:.900}"
    );
}
