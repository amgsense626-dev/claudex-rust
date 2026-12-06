//! Lane APISTREAM, round 80: the plain (`ApiClient::stream`) reader must agree
//! with the rich one on `[DONE]` and on empty `data:` frames.
//!
//! ## Why this file exists
//!
//! LANE-API fixed `[DONE]` and empty-frame handling in `rust/providers.rs`
//! (`RichStream`) and `rust/event_stream.rs`, but `rust/api.rs` carries a SECOND
//! state machine — `StreamState`, reached through `ApiClient::stream` /
//! `ApiClient::try_stream` — that kept the old behaviour. Two readers, two
//! answers for the same bytes, is the defect class this file pins shut.
//!
//! ## What is driven, and how
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so a `tests/` target
//! literally cannot name `StreamState`. Two seams are used, neither of which
//! re-implements the parser:
//!
//! 1. **In-crate unit tests in `rust/api.rs`** drive the real `StreamState`
//!    value directly, one frame at a time, for every protocol kind
//!    (`done_is_skipped_by_gemini_and_responses_but_load_bearing_for_chat`,
//!    `empty_and_whitespace_frames_are_skipped_on_compat_but_not_on_anthropic`).
//!    Those are the tests that can assert on `state.complete` / `state.text`.
//! 2. **This file** spawns the real `codeness` binary against a loopback fixture
//!    and asserts on the resulting transcript and exit status, which is the
//!    only honest end-to-end seam for a bin-only crate. It covers the case that
//!    motivated the fix — a compat stream whose terminator arrives after a
//!    complete answer — through the whole HTTP read path, the real
//!    `SseDecoder`, and the real `try_stream` loop.
//!
//! ## What this file proves, and what it does NOT prove (read this)
//!
//! **Reachability finding, re-derived rather than assumed.** LANE-API's handoff
//! said `ApiClient::stream` / `try_stream` "IS reachable from production". That
//! is **not true of the tree as it stands**, and the evidence is decisive:
//!
//! * `cargo check --bin codeness` emits
//!   `warning: struct 'StreamState' is never constructed` (rust/api.rs:4764) and
//!   `associated items 'new', 'emitted_any_content', and 'accept' are never used`.
//!   The only mentions of `stream`/`try_stream` in that dead-code group are the
//!   `multiple methods are never used` entry whose spans include `api.rs:2589`
//!   and `api.rs:2605` — the `pub fn stream` and `fn try_stream` themselves.
//! * Every `.stream(` call site in the whole `rust/` tree is inside
//!   `rust/api.rs`'s own `#[cfg(test)] mod tests`. There is none in `main.rs`,
//!   `tty.rs`, `subagent_runner.rs`, `tool_use_summary.rs` or anywhere else.
//! * The production turn loop calls `client.stream_rich(...)` /
//!   `client.send_rich(...)` (`rust/main.rs:9452`, `:9491`) and nothing else, so
//!   the shipped binary parses streams with `providers::RichStream` — the reader
//!   LANE-API already fixed — not with `StreamState`.
//!
//! So the `StreamState` `[DONE]` defect is **real but latent**: it is a genuine
//! bug in `pub` API surface (unit tests in `rust/api.rs` fail without the fix),
//! and it is unreachable from the binary today. Consequently, **the tests in
//! THIS file pass both before and after the fix** — they pin that the shipped
//! binary's behaviour on these frames is correct, which is worth having, but
//! they are not discriminators for the `StreamState` change. The tests that
//! actually discriminate it, and that fail on the unfixed code, are the in-crate
//! ones: `api::tests::done_is_skipped_by_gemini_and_responses_but_load_bearing_for_chat`
//! and `api::tests::empty_and_whitespace_frames_are_skipped_on_compat_but_not_on_anthropic`.
//!
//! ## Why a `tests/` file cannot drive `StreamState` directly
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so a `tests/` target cannot
//! `use codeness::api::...`. Mounting `rust/api.rs` with `#[path]` does not work
//! either: it resolves `crate::config`, `crate::compact`, `crate::auth`,
//! `crate::session`, `crate::tools`, `crate::instruction_context`,
//! `crate::tool_pairing`, `crate::diagnostics`, `crate::lifecycle` and
//! `crate::request_compact_summary`, none of which exist in a standalone test
//! crate. So the direct `StreamState` assertions live beside the module, and
//! this file keeps the end-to-end wire contract.
//!
//! ## Legacy citations
//!
//! | frame | legacy |
//! |---|---|
//! | `[DONE]` skipped by Gemini | `src/services/api/geminiCompat.ts:387` |
//! | `[DONE]` skipped by Responses | `src/services/api/openaiResponsesCompat.ts:377` |
//! | `[DONE]` is Chat's marker (needs `finish_reason` first) | `src/services/api/openaiCompat.ts:484` |
//! | empty / whitespace `data:` skipped | the same three `if (!data \|\| data === '[DONE]') continue` |
//! | Anthropic has no `[DONE]`, and an unnamed data frame is ignored | `node_modules/@anthropic-ai/sdk/core/streaming.mjs:40-60` |
//!
//! ## Containment (hard rule 7)
//!
//! Every fixture binds an ephemeral loopback port and every spawned process gets
//! `CODENESS_BASE_URL`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL` **and**
//! `GEMINI_BASE_URL` pointed at that port. Both names matter:
//! `applyPersistedCustomApiEndpointEnv` DELETES `ANTHROPIC_BASE_URL` before
//! provider resolution while `CODENESS_BASE_URL` survives
//! (`rust/config.rs:1989-1998`), and the compat kinds read their own variable
//! (`rust/config.rs:415-422`). Unsetting a base URL would NOT disable a
//! provider, so nothing here relies on an unset variable.

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

// ---------------------------------------------------------------------------
// Loopback fixture
// ---------------------------------------------------------------------------

/// One canned HTTP reply.
struct Reply {
    body: Vec<u8>,
    content_type: &'static str,
}

impl Reply {
    fn sse(body: impl Into<Vec<u8>>) -> Self {
        Self {
            body: body.into(),
            content_type: "text/event-stream",
        }
    }
}

/// Serve exactly one reply and return the raw request (status line, headers and
/// body) so a test can prove the streaming path was the one taken. The whole
/// request is returned rather than just the body because Gemini carries the
/// streaming switch in the URL (`?alt=sse`), not in the body.
fn mock(reply: Reply) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds an ephemeral port");
    // A fixture that waits forever for a request turns a one-line child failure
    // into a job-level timeout (measured: the CI test step hit its 20-minute
    // ceiling). Fail the test instead, with the fact that no connection came.
    listener
        .set_nonblocking(true)
        .expect("the accept deadline needs a nonblocking listener");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        panic!(
                            "fixture: the codeness child never connected within 30s; \
                             it exited before issuing its request"
                        );
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture: accept failed: {error}"),
            }
        };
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
        let head = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
        let length: usize = head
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
            "HTTP/1.1 200 Mocked\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reply.content_type,
            reply.body.len()
        )
        .into_bytes();
        response.extend_from_slice(&reply.body);
        socket.write_all(&response).expect("writes the reply");
        socket.flush().ok();
        let _ = socket.shutdown(std::net::Shutdown::Both);

        String::from_utf8_lossy(&data).to_string()
    });
    (address, handle)
}

// ---------------------------------------------------------------------------
// Spawning the real binary
// ---------------------------------------------------------------------------

/// Provider selection for one run. `env_key` is the credential name that
/// provider actually reads, so the run cannot quietly fall through to a real
/// host with an inherited key.
struct Provider {
    /// Value for `--api-format`.
    format: &'static str,
    /// Value for `--provider`, when the wire family is not an `ApiFormat`.
    provider: Option<&'static str>,
    /// Model id the fixture's body shape implies.
    model: &'static str,
    /// Credential variable that provider consults.
    key_var: &'static str,
}

const ANTHROPIC: Provider = Provider {
    format: "anthropic",
    provider: None,
    model: "claude-opus-5",
    key_var: "ANTHROPIC_API_KEY",
};

const OPENAI_CHAT: Provider = Provider {
    format: "openai",
    provider: None,
    model: "gpt-fixture",
    key_var: "OPENAI_API_KEY",
};

const OPENAI_RESPONSES: Provider = Provider {
    format: "openai-responses",
    provider: None,
    model: "gpt-fixture",
    key_var: "OPENAI_API_KEY",
};

/// Gemini is not an `ApiFormat`, so it is selected through `--provider`
/// (`rust/config.rs:371-375`) and reads `GEMINI_BASE_URL`
/// (`rust/config.rs:415`).
const GEMINI: Provider = Provider {
    format: "anthropic",
    provider: Some("gemini"),
    model: "gemini-fixture",
    key_var: "GEMINI_API_KEY",
};

/// Run the real binary against `base_url`, streaming on.
fn run_streaming(
    work: &std::path::Path,
    config: &std::path::Path,
    provider: &Provider,
    base_url: &str,
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(work)
        .env("CODENESS_CONFIG_DIR", config)
        // The provider's own credential name, plus the Rust-native one.
        .env(provider.key_var, "lane-apistream-r80-key")
        .env("CODENESS_API_KEY", "lane-apistream-r80-key")
        .env("DISABLE_PROMPT_CACHING", "0")
        .env_remove("NODE_ENV")
        // Containment: EVERY base-URL name any provider in this file reads is
        // pinned, and `CODENESS_BASE_URL` (which survives the delete trio) too.
        .env("CODENESS_BASE_URL", base_url)
        .env("ANTHROPIC_BASE_URL", base_url)
        .env("OPENAI_BASE_URL", base_url)
        .env("GEMINI_BASE_URL", base_url)
        // One attempt: every assertion is about what a single stream does, so a
        // retry would only blur which attempt produced the transcript.
        .env("CODENESS_MAX_RETRIES", "0")
        .env_remove("CLAUDE_CODE_MAX_RETRIES")
        .args([
            "--api-format",
            provider.format,
            "--model",
            provider.model,
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
        ]);
    if let Some(provider_name) = provider.provider {
        command.args(["--provider", provider_name]);
    }
    command.args(["-p", "ping"]);
    // `output()` would close stdin too, but spelling it out keeps this harness
    // independent of that default. The deadline below is what matters: a wedged
    // child must fail with its transcript, never hold the whole CI test step.
    command.stdin(Stdio::null());
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the codeness binary runs");
    let stdout = child.stdout.take().expect("captured stdout");
    let stderr = child.stderr.take().expect("captured stderr");
    let stdout = thread::spawn(move || read_all(stdout));
    let stderr = thread::spawn(move || read_all(stderr));
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = match child.try_wait().expect("waits for the codeness child") {
            Some(status) => status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let stdout = stdout.join().expect("joins the stdout reader");
                let stderr = stderr.join().expect("joins the stderr reader");
                panic!(
                    "the codeness child did not exit within 60s\n--- stdout ---\n{}\n--- stderr ---\n{}",
                    String::from_utf8_lossy(&stdout),
                    String::from_utf8_lossy(&stderr),
                );
            }
            None => {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
        };
        let stdout = stdout.join().expect("joins the stdout reader");
        let stderr = stderr.join().expect("joins the stderr reader");
        return Output {
            status,
            stdout,
            stderr,
        };
    }
}

fn read_all(mut reader: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = reader.read_to_end(&mut bytes);
    bytes
}

/// The assistant text the run actually reported, reassembled from the
/// `stream-json` transcript. An empty string means no text block was emitted.
fn assistant_text(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::Deserializer::from_str(&stdout)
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
        .collect()
}

fn combined(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// ---------------------------------------------------------------------------
// The bug this lane exists for
// ---------------------------------------------------------------------------

/// A Gemini compat stream that completes and THEN sends the OpenAI terminator
/// must still return its answer.
///
/// This is the exact shape that `StreamState::accept` used to reject, because it
/// tested `self.complete` before the `[DONE]` skip, so the trailing terminator
/// hit the "event after stream completion" guard and failed a turn whose answer
/// had already arrived. Legacy skips it unconditionally at
/// `geminiCompat.ts:387` (`if (!data || data === '[DONE]') continue`), which runs
/// after the candidate's `finishReason` has already been consumed.
///
/// **Honest scope:** measured, this test passes on BOTH the fixed and the
/// unfixed tree, because the shipped binary parses via `providers::RichStream`
/// and never constructs `StreamState` (see this file's header). It pins the
/// wire-level contract; the discriminating assertion for the `StreamState`
/// change is the in-crate unit test of the same name in `rust/api.rs`.
#[test]
fn a_gemini_compat_stream_survives_the_openai_terminator_after_completion() {
    let body = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"pong\"}]}}]}\n\n",
        // The provider's own completion, which is what sets `complete`.
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"\"}]},\"finishReason\":\"STOP\"}]}\n\n",
        // The trailing terminator a proxying gateway appends.
        "data: [DONE]\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &GEMINI, &url);
    let request = server.join().unwrap();

    // Gemini puts the streaming switch in the URL, not the body: the adapter's
    // endpoint is `…:streamGenerateContent?alt=sse` (`rust/providers.rs`), and
    // `rust/api.rs:7680` pins the same shape. Asserting `"stream":true` in the
    // body would be checking the wrong wire.
    assert!(
        request.contains(":streamGenerateContent?alt=sse"),
        "the request was not a Gemini streaming request, so this is not the stream path: {request:.500}"
    );
    let text = combined(&output);
    assert!(
        output.status.success(),
        "a complete Gemini answer plus a trailing [DONE] failed the turn: {text:.900}"
    );
    assert_eq!(assistant_text(&output), "pong");
    // The specific guard that used to fire.
    assert!(
        !text.contains("event after stream completion"),
        "the [DONE]-after-completion guard still rejects the terminator: {text:.900}"
    );
}

/// The same shape on the Responses wire, where `response.completed` is the
/// provider's own marker and `[DONE]` is the gateway's
/// (`openaiResponsesCompat.ts:377`).
#[test]
fn a_responses_compat_stream_survives_the_openai_terminator_after_completion() {
    let body = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"pong\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &OPENAI_RESPONSES, &url);
    let request = server.join().unwrap();

    assert!(
        request.contains("\"stream\":true"),
        "not a streaming request: {request:.400}"
    );
    let text = combined(&output);
    assert!(
        output.status.success(),
        "a complete Responses answer plus a trailing [DONE] failed the turn: {text:.900}"
    );
    assert_eq!(assistant_text(&output), "pong");
    assert!(
        !text.contains("event after stream completion"),
        "the [DONE]-after-completion guard still rejects the terminator: {text:.900}"
    );
}

/// Chat is where `[DONE]` IS the completion marker (`openaiCompat.ts:484`), so
/// it must still work normally — proving the fix did not make the terminator
/// meaningless everywhere.
#[test]
fn a_chat_stream_still_completes_on_its_terminator() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &OPENAI_CHAT, &url);
    let _ = server.join().unwrap();
    assert!(
        output.status.success(),
        "a well-formed Chat stream failed: {:.900}",
        combined(&output)
    );
    assert_eq!(assistant_text(&output), "pong");
}

/// An Anthropic stream must NOT be completed by a stray `[DONE]`: its protocol
/// has no such marker, and only `message_stop` completes it
/// (`@anthropic-ai/sdk/core/streaming.mjs:40-60`). A stream that sends text and
/// `[DONE]` but never `message_stop` is truncated and must fail.
#[test]
fn an_anthropic_stream_is_not_completed_by_a_stray_terminator() {
    let body = concat!(
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &ANTHROPIC, &url);
    let _ = server.join().unwrap();
    let text = combined(&output);
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("\"subtype\":\"success\""),
        "[DONE] was treated as an Anthropic completion marker: {text:.900}"
    );
    assert!(
        !output.status.success() || text.contains("incomplete"),
        "a truncated Anthropic stream neither failed nor reported incompleteness: {text:.900}"
    );
}

// ---------------------------------------------------------------------------
// Empty / whitespace-only data frames
// ---------------------------------------------------------------------------

/// A compat stream padded with empty `data:` frames still returns its answer.
///
/// `openaiCompat.ts:351` and the other two compat readers skip these with
/// `if (!data || ...) continue`. Critically, the real [`SseDecoder`] PRODUCES
/// such a frame — a lone `data:` line makes the data buffer non-empty, so the
/// blank-line terminator flushes `""` — which is what puts this on the
/// production path rather than in a hypothetical one.
#[test]
fn empty_data_frames_do_not_break_a_compat_stream() {
    // Chat exercises the compat arm that has a real completion marker, and the
    // empty frames are interleaved on both sides of it.
    let body = concat!(
        "data:\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n",
        "data:   \n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data:\n\n",
        "data: [DONE]\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &OPENAI_CHAT, &url);
    let _ = server.join().unwrap();
    let text = combined(&output);
    assert!(
        output.status.success(),
        "an empty data frame failed a complete Chat stream: {text:.900}"
    );
    assert_eq!(assistant_text(&output), "pong");
    assert!(
        !text.contains("invalid provider SSE JSON"),
        "an empty frame reached serde_json: {text:.900}"
    );
}

/// A stream of ONLY heartbeats and empty frames never fabricates an answer.
/// The skip must not be implemented as "treat an empty frame as completion".
#[test]
fn an_empty_frame_alone_never_completes_a_stream() {
    let body = concat!(
        ": keep-alive\n\n",
        "data:\n\n",
        "data:   \n\n",
        ": another heartbeat\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &OPENAI_CHAT, &url);
    let _ = server.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        !stdout.contains("\"subtype\":\"success\""),
        "a heartbeat-only stream was reported as a successful answer: {stdout:.900}"
    );
}

/// A malformed JSON frame still fails, on the compat wires too: the skip is
/// about frames that carry no bytes, not about waiving validation. Chat is used
/// because a failure there has a visible exit status even after text arrived.
#[test]
fn a_malformed_frame_still_fails_a_compat_stream() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n",
        "data: {not json\n\n",
    );
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (url, server) = mock(Reply::sse(body));
    let output = run_streaming(work.path(), config.path(), &OPENAI_CHAT, &url);
    let _ = server.join().unwrap();
    let text = combined(&output);
    assert!(
        !output.status.success() || text.contains("invalid provider SSE JSON"),
        "malformed JSON was accepted: {text:.900}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("\"subtype\":\"success\""),
        "a malformed frame still produced a success result: {text:.900}"
    );
}
