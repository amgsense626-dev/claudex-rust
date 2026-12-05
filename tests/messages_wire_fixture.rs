//! Loopback wire evidence for the `normalizeMessagesForAPI` tail that
//! `messages::normalize_history_for_api` ports (`src/utils/messages.ts`).
//!
//! ## Why a resumed session
//!
//! `filterWhitespaceOnlyAssistantMessages` (`messages.ts:4874`) exists because a
//! cancelled stream can persist an assistant turn whose only content is
//! whitespace. The API rejects that turn on the NEXT request ("text content
//! blocks must contain non-whitespace text"), and because the history is also
//! persisted, one such turn makes the session permanently unsendable — the same
//! failure class `tool_pairing.rs` documents for unpaired tool blocks.
//!
//! The only way to reach it from the shipped binary is a resume: the first
//! process writes the blank assistant turn, the second process loads it and
//! sends it back. This fixture runs the real binary twice against a loopback
//! provider and asserts the serialized request of the second run, not a string
//! built in the test:
//!
//! 1. run 1 streams `" "` as the whole answer, which the real stream parser
//!    accepts (`turn.text()` is non-empty, so the run succeeds) and the session
//!    writer persists;
//! 2. run 2 resumes with a second prompt. The load-time resume transform
//!    (`conversationRecovery.ts:200-249`) removes the blank assistant and,
//!    because the filtered history ends on a user turn, inserts legacy's
//!    `No response requested.` sentinel. The captured request must therefore
//!    carry `first prompt`, the sentinel, then `second prompt` — with the
//!    request context folded into the first user turn by
//!    `normalizeMessagesForAPI`.
//!
//! Before the request-layer normalization existed, request 2 carried
//! `{"role":"assistant","content":" "}`. The whitespace-removal arm itself is
//! unit-tested in `rust/messages.rs`; this fixture pins the end-to-end resume
//! shape the shipped binary actually sends.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

/// Serve one reply per connection, in order, then hand back every parsed
/// request body. A reply starting with `data:` is served as `text/event-stream`.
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
                assert!(count > 0, "client closed before sending headers");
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
                assert!(count > 0, "client closed mid-body");
                data.extend_from_slice(&buffer[..count]);
            }
            requests.push(serde_json::from_slice(&data[end..end + length]).unwrap());
            let kind = if reply.starts_with("data:") {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

fn cli(dir: &std::path::Path, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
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

/// One streamed OpenAI Chat completion whose whole answer is `text`.
fn stream_response(text: &str) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]})
    )
}

/// All text parts of a provider-request message, whichever shape it uses.
fn message_texts(message: &Value) -> Vec<String> {
    match &message["content"] {
        Value::String(text) => vec![text.clone()],
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn text_of(message: &Value) -> String {
    message_texts(message).join("")
}

#[test]
fn a_resumed_whitespace_only_assistant_turn_is_not_sent_back() {
    let dir = tempfile::tempdir().unwrap();
    let (url, rx, handle) = server(vec![stream_response(" "), stream_response("done")]);

    // Run 1: the provider's whole answer is one space. It is accepted as a
    // non-empty answer and written to the session as an assistant turn.
    let first = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--session-id",
            "b7c8d9e0-b5c6-4a31-8c5d-6e7f8091a2b3",
            "--output-format",
            "stream-json",
            "--verbose",
            "--",
            "first prompt",
        ],
    );
    assert!(
        first.status.success(),
        "run 1 failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_lines: Vec<Value> = String::from_utf8(first.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // The port may omit an assistant event for a whitespace-only answer (the
    // envelope is `result: " "` only). When it does emit one, pin the shape;
    // either way the resume assertion below is what the fixture exists for.
    if let Some(blank_assistant) = first_lines.iter().find(|line| line["type"] == "assistant") {
        assert_eq!(
            blank_assistant["message"]["content"],
            json!([{"type": "text", "text": " "}]),
            "the provider's whitespace answer is the persisted shape this fixture targets"
        );
    }
    assert_eq!(
        first_lines.last().unwrap()["type"],
        "result",
        "run 1 ends with a real result envelope"
    );

    // Run 2: resume. The request is assembled from the persisted session.
    let second = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--resume",
            "b7c8d9e0-b5c6-4a31-8c5d-6e7f8091a2b3",
            "--output-format",
            "stream-json",
            "--verbose",
            "--",
            "second prompt",
        ],
    );
    assert!(
        second.status.success(),
        "run 2 failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );

    let requests = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    handle.join().unwrap();
    assert_eq!(requests.len(), 2, "one provider request per run");
    let body = &requests[1];
    let messages = body["messages"].as_array().expect("chat messages array");

    // The blank assistant turn must not reach the provider.
    let blank = messages
        .iter()
        .find(|message| message["role"] == "assistant" && text_of(message).trim().is_empty());
    assert!(
        blank.is_none(),
        "whitespace-only assistant reached the wire: {blank:?}"
    );

    // Legacy removes the blank turn at resume load and then, because the
    // filtered history ends on a user turn, inserts the synthetic
    // `No response requested.` assistant (`conversationRecovery.ts:200-249`).
    // The new prompt is appended after that sentinel, so the two prompts are
    // deliberately not adjacent and must not fold into one message.
    let assistants: Vec<&Value> = messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .collect();
    assert_eq!(assistants.len(), 1, "one synthetic resume sentinel");
    assert_eq!(
        text_of(assistants[0]),
        "No response requested.",
        "legacy's resume sentinel"
    );

    let first_idx = messages
        .iter()
        .position(|message| message["role"] == "user" && text_of(message).contains("first prompt"))
        .expect("first prompt survives resume");
    let second_idx = messages
        .iter()
        .position(|message| message["role"] == "user" && text_of(message).contains("second prompt"))
        .expect("second prompt is sent");
    let sentinel_idx = messages
        .iter()
        .position(|message| text_of(message) == "No response requested.")
        .expect("sentinel position");
    assert!(
        first_idx < sentinel_idx && sentinel_idx < second_idx,
        "prompt order: first={first_idx}, sentinel={sentinel_idx}, second={second_idx}"
    );
    assert_ne!(
        first_idx, second_idx,
        "the sentinel keeps the resumed prompts apart"
    );

    // The request context turn is folded into the first user turn by
    // `normalizeMessagesForAPI`'s adjacent-user merge; only the context may
    // precede the prompt (`messages.ts:2187-2195`).
    let first_texts = message_texts(&messages[first_idx]);
    // Legacy merges the adjacent request-context turn into this user turn and
    // appends its attachments after the prompt, so the prompt is not
    // necessarily last: it must appear exactly once and every sibling must be a
    // system-reminder.
    let prompt_count = first_texts
        .iter()
        .filter(|text| *text == "first prompt")
        .count();
    assert_eq!(
        prompt_count, 1,
        "the prompt appears once in the first user content: {first_texts:?}"
    );
    assert!(
        first_texts
            .iter()
            .all(|text| text == "first prompt" || text.starts_with("<system-reminder>")),
        "only system-reminders may accompany the prompt: {first_texts:?}"
    );
    assert!(
        messages[second_idx]["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|part| part["type"] == "text"),
        "the user message is the array-of-text shape legacy sends"
    );
    assert_eq!(
        body["stream"], true,
        "the fixture drives the streaming path"
    );
}
