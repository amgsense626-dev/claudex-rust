//! CLI-level coverage for `--max-budget-usd`: the spend cap legacy enforces at
//! `src/QueryEngine.ts:971-1002`, ported to the turn loop in `main.rs`.
//!
//! The reporting half of this feature was already in the tree (`output.rs`
//! `FailureKind::MaxBudgetUsd` — subtype string, `-p` sentence, envelope string)
//! and so was the accumulator (`api::ProviderAccounting::total_cost_usd`). What
//! was missing was the flag and the check, so the arm existed and could never
//! fire. Every case here asserts one of the two things that were absent: that the
//! value is enforced, and that it is enforced **as that subtype**.
//!
//! ## Why the message text is asserted rather than an error enum
//!
//! `output.rs` derives the legacy `result.subtype` from the failure **string**
//! (`classify_text` matches `Exceeded USD budget`, output.rs:255). A run can
//! therefore fail for exactly the right reason and still report
//! `error_during_execution`. The json cases pin `subtype` and the text cases pin
//! the sentence, and both come from the same `bail!` — if the message drifts, the
//! subtype test goes red. That is the whole trap of this feature, so it is tested
//! from the binary rather than from the unit.
//!
//! ## Money
//!
//! The mock provider replies with explicit `usage`, and `--model fixture` is an
//! unknown model. Legacy prices an unknown model at the tier of the user's
//! DEFAULT MAIN-LOOP model — `modelCost.ts:158-163` returns
//! `MODEL_COSTS[getCanonicalName(getDefaultMainLoopModelSetting())] ??
//! DEFAULT_UNKNOWN_MODEL_COST` — and this fork's default is `claude-sonnet-4-6`,
//! so the tier is 3/15, NOT the 5/25 of `DEFAULT_UNKNOWN_MODEL_COST`.
//!
//! This file claimed $5.00/$25.00 until 2026-10-28, reading the second-level
//! fallback as the primary one. So 1_000_000 prompt tokens is exactly $3.00 and 1
//! prompt token is $0.000003 — the two figures every budget below is chosen
//! against. No arithmetic here is decorative: a pricing change makes the
//! under/over pairs flip loudly instead of quietly agreeing.
//!
//! ## Position
//!
//! `cap_is_enforced_before_the_tool_batch_is_dispatched` is the position proof:
//! the first turn asks for a Write and has ALREADY spent the cap when that batch
//! would run, so the file must not exist and the provider must have seen exactly
//! one request. Move the check after dispatch and both assertions fail.

use serde_json::Value;
use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

/// $3.00 at THIS build's unknown-model tier — prices one turn over any cap below 3.
///
/// It used to say "$5.00 at the unknown-model tier", from a doc comment that read
/// `DEFAULT_UNKNOWN_MODEL_COST` (5/25) as THE unknown-model price. Legacy does not
/// use it that way: `modelCost.ts:158-163` returns
/// `MODEL_COSTS[getCanonicalName(getDefaultMainLoopModelSetting())] ??
/// DEFAULT_UNKNOWN_MODEL_COST`, i.e. the tier of the user's DEFAULT MAIN-LOOP
/// model, and only falls back to 5/25 if that is itself missing. This fork's
/// default is `claude-sonnet-4-6`, so an unknown model prices at **3/15**.
///
/// Measured after fixing `output_tokens` (which had been accumulating from the
/// input field, doubling this figure): `total_cost_usd` is exactly 3.
const EXPENSIVE_USAGE: &str = r#"{"prompt_tokens":1000000,"completion_tokens":0}"#;
/// $0.000003 — under every cap this file uses except `1e-9`.
const CHEAP_USAGE: &str = r#"{"prompt_tokens":1,"completion_tokens":0}"#;

/// Attach a `usage` fragment to a response body and render it.
///
/// Parsed and inserted as a real value rather than string-spliced: a splice on
/// the first `}` would land inside the `message` object and silently corrupt the
/// reply, which the child would report as a transport error instead of the cap.
fn with_usage(mut body: Value, usage: &str) -> String {
    let parsed: Value =
        serde_json::from_str(usage).expect("fixture usage fragment must be valid JSON");
    body["usage"] = parsed;
    body.to_string()
}

fn text_turn(text: &str, usage: &str) -> String {
    with_usage(
        json!({
            "choices": [{"message": {"content": text}, "finish_reason": "stop"}],
        }),
        usage,
    )
}

/// One assistant turn that asks for a `Write`, priced by `usage`.
///
/// The tool's `arguments` field is a JSON-encoded STRING (the OpenAI wire shape),
/// so it is built with `json!` rather than escaped by hand — a hand-escaped
/// literal here produced `invalid Chat tool arguments` at the transport and the
/// test measured a parse failure instead of the cap.
fn tool_turn(usage: &str) -> String {
    let arguments = json!({"file_path": "probe.txt", "content": "ran"}).to_string();
    with_usage(
        json!({
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "w1",
                        "type": "function",
                        "function": {"name": "Write", "arguments": arguments}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
        }),
        usage,
    )
}

/// An SSE completion body. A `-p --output-format stream-json` run reads the
/// provider as a STREAM (`ask_rich` branches on `registry.stream`, which follows
/// the output format), so a plain-JSON body there is an incomplete response: the
/// child retries, the exhausted listener refuses, and the cap is buried under
/// `error_during_execution`. Same shape as
/// `tests/integration_main.rs::stream_response`.
fn stream_text_turn(text: &str, usage: &str) -> String {
    let chunk = with_usage(
        json!({"choices": [{"delta": {"content": text, "role": "assistant"}, "finish_reason": "stop"}]}),
        usage,
    );
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

/// A loopback provider that serves `replies` in order and forwards each request
/// body to the caller as it arrives.
///
/// Two shapes matter here. Requests are sent through the channel IMMEDIATELY, not
/// collected and flushed at the end: a test that expects the run to be cut off
/// must be able to read the count while the server thread is still sitting on its
/// next `accept`. And the thread stops accepting once `replies` is exhausted (the
/// listener drops, so a surplus request is a refused connection rather than a
/// hang), which is what lets a test assert "no second request" by observing
/// channel closure instead of a timeout race.
fn server(replies: Vec<String>) -> (String, mpsc::Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for reply in replies {
            let Ok((mut socket, _)) = listener.accept() else {
                return;
            };
            let _ = socket.set_read_timeout(Some(Duration::from_secs(10)));
            let mut data: Vec<u8> = Vec::new();
            let mut buffer = [0u8; 8192];
            // Read until the headers are complete (to learn Content-Length) and
            // then until that many body bytes have arrived. Both halves must
            // accumulate into `data`: a loop that reads without extending never
            // satisfies its own exit condition, which here meant the child waited
            // on a response while the server spun until its socket timeout.
            let mut header_end: Option<usize> = None;
            let mut body_len: Option<usize> = None;
            loop {
                match socket.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        data.extend_from_slice(&buffer[..count]);
                        if header_end.is_none() {
                            if let Some(position) =
                                data.windows(4).position(|part| part == b"\r\n\r\n")
                            {
                                let offset = position + 4;
                                header_end = Some(offset);
                                let headers =
                                    String::from_utf8_lossy(&data[..offset]).to_ascii_lowercase();
                                body_len = headers
                                    .lines()
                                    .find_map(|line| line.strip_prefix("content-length: "))
                                    .and_then(|value| value.trim().parse::<usize>().ok());
                                if body_len.unwrap_or(0) == 0 {
                                    break;
                                }
                            }
                        }
                        if let (Some(offset), Some(length)) = (header_end, body_len) {
                            if data.len() >= offset + length {
                                break;
                            }
                        }
                    }
                }
            }
            let Some(offset) = header_end else { continue };
            let filled = data.len();
            if let Ok(body) = serde_json::from_slice::<Value>(&data[offset..filled]) {
                // Sent before the reply is written, so a caller can observe the
                // request even if the child dies on the response.
                if tx.send(body).is_err() {
                    return;
                }
            }
            let kind = if reply.starts_with("data:") {
                // Same rule `tests/integration_main.rs::server` uses: a `-p
                // --output-format stream-json` run asks the provider for a stream,
                // and an `application/json` body there is read as an incomplete
                // response, retried, and only then fails — which buries the cap
                // under `error_during_execution`.
                "text/event-stream"
            } else {
                "application/json"
            };
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = socket.flush();
        }
    });
    (url, rx)
}

fn cli(dir: &std::path::Path, url: &str, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(dir)
        // Hermetic: no user settings, no CLAUDE.md discovery, and no inherited
        // provider/env state. NODE_ENV is removed because the port suppresses
        // meta context under `test`, which changes the -p wire shape.
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDEX_API_KEY", "fixture")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDEX_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.output().expect("the claudex binary runs")
}

fn stdout_string(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_string(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn last_envelope(output: &Output) -> Value {
    let text = stdout_string(output);
    let line = text
        .lines()
        .rev()
        .find(|line| line.contains("\"type\":\"result\"") || line.contains("\"type\": \"result\""))
        .unwrap_or_else(|| panic!("no result envelope on stdout: {text:?}"));
    serde_json::from_str(line).unwrap_or_else(|error| panic!("envelope not JSON: {error}\n{line}"))
}

/// (a) Under budget → the run completes normally. Without this case the cap could
/// satisfy every other test by simply always firing.
#[test]
fn under_budget_completes_with_a_success_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _rx) = server(vec![text_turn("within budget", EXPENSIVE_USAGE)]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--max-budget-usd",
            "100",
            "go",
        ],
    );
    assert!(
        output.status.success(),
        "under budget must succeed: stdout={:?} stderr={:?}",
        stdout_string(&output),
        stderr_string(&output)
    );
    assert_eq!(stdout_string(&output), "within budget\n");

    // The json twin needs its OWN provider: the listener above has served its only
    // reply, so reusing the URL would measure a transport failure.
    let (json_url, _json_rx) = server(vec![text_turn("within budget", EXPENSIVE_USAGE)]);
    let json_run = cli(
        dir.path(),
        &json_url,
        &[
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--max-budget-usd",
            "100",
            "go",
        ],
    );
    let envelope = last_envelope(&json_run);
    assert_eq!(envelope["subtype"], "success", "{envelope}");
    assert_eq!(envelope["is_error"], false);
}

/// (b) Over budget, text mode (`-p` default): legacy's exact sentence, no trailing
/// newline, nonzero exit. `src/cli/print.ts:950` prints
/// `Error: Exceeded USD budget (${options.maxBudgetUsd})`.
#[test]
fn over_budget_text_mode_prints_the_legacy_sentence_verbatim() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _rx) = server(vec![text_turn("should not be shown", EXPENSIVE_USAGE)]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--max-budget-usd",
            "0.01",
            "go",
        ],
    );
    assert!(
        !output.status.success(),
        "over budget must exit nonzero: stdout={:?} stderr={:?}",
        stdout_string(&output),
        stderr_string(&output)
    );
    assert_eq!(
        stdout_string(&output),
        "Error: Exceeded USD budget (0.01)",
        "the -p sentence must match print.ts:950 exactly"
    );
    assert!(
        !output.stdout.ends_with(b"\n"),
        "legacy's failure sentences carry no trailing newline (only `success` adds one)"
    );
    // The answer itself must not leak: the cap replaces it, as legacy's subtype
    // switch does.
    assert!(
        !stdout_string(&output).contains("should not be shown"),
        "text mode must not print the answer alongside the cap sentence"
    );
    assert!(
        stderr_string(&output).contains("Exceeded USD budget"),
        "stderr lost the budget failure"
    );
}

/// (c) Over budget, json mode: the point of the lane. `subtype` must be
/// `error_max_budget_usd`, which happens ONLY because the `bail!` text is what
/// `classify_text` recognises — a drifted message keeps the failure and silently
/// loses the subtype.
#[test]
fn over_budget_json_mode_reports_error_max_budget_usd() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _rx) = server(vec![text_turn("nope", EXPENSIVE_USAGE)]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--max-budget-usd",
            "0.01",
            "go",
        ],
    );
    assert!(!output.status.success(), "a failed run exits nonzero");
    let envelope = last_envelope(&output);
    assert_eq!(
        envelope["subtype"], "error_max_budget_usd",
        "subtype came back as {} — the bail text no longer matches classify_text \
         (output.rs:255), so error_max_budget_usd is unreachable again",
        envelope["subtype"]
    );
    assert_eq!(envelope["is_error"], true);
    // `QueryEngine.ts:999`: a SECOND string family, from the -p sentence.
    assert_eq!(envelope["errors"][0], "Reached maximum budget ($0.01)");
    // The envelope prices the run from the real accumulator, so the cap is
    // auditable against it: $3.00 spent against a $0.01 ceiling.
    let spent = envelope["total_cost_usd"]
        .as_f64()
        .expect("total_cost_usd must be a number");
    assert!(
        (spent - 3.0).abs() < 1e-9,
        "total_cost_usd should be the fixture's $3.00, got {spent}"
    );
    // Same source, second consumer: the cap compares against
    // `ProviderAccounting::total_cost_usd()` (api.rs:480), and the envelope's
    // `usage`/`modelUsage` come from that accumulator too — so asserting them
    // here proves the number that fired the check is the number legacy reports,
    // not a private tally of my own.
    assert_eq!(
        envelope["usage"]["input_tokens"].as_u64(),
        Some(1_000_000),
        "usage did not come from the priced turn: {}",
        envelope["usage"]
    );
    assert_eq!(
        envelope["modelUsage"]["fixture"]["inputTokens"].as_u64(),
        Some(1_000_000),
        "modelUsage did not come from the priced turn: {}",
        envelope["modelUsage"]
    );
}

/// Stream-json keeps the assistant message and ends on the cap envelope, because
/// legacy's check runs at the tail of an iteration whose message was already
/// yielded (`QueryEngine.ts:971` sits after the `switch` that emits it).
#[test]
fn over_budget_stream_json_emits_the_answer_then_the_cap_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _rx) = server(vec![stream_text_turn("visible answer", EXPENSIVE_USAGE)]);
    // `--verbose` is required, not optional: legacy's print path rejects
    // `-p --output-format=stream-json` without it
    // (`src/cli/print.ts:787-793`, ported at `validation.rs:168-183`).
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--verbose",
            "--output-format",
            "stream-json",
            "--max-budget-usd",
            "0.01",
            "go",
        ],
    );
    assert!(
        !output.status.success(),
        "a capped stream must not exit 0; stderr={}",
        stderr_string(&output)
    );
    let text = stdout_string(&output);
    assert!(
        text.contains("visible answer"),
        "the assistant message precedes the cap on the stream: {text}"
    );
    assert!(
        text.contains("error_max_budget_usd"),
        "stream-json must terminate with the cap subtype: {text}"
    );
    assert!(
        !text.contains("\"subtype\":\"success\"") && !text.contains("\"subtype\": \"success\""),
        "a capped run must not also report a success subtype: {text}"
    );
}

/// Legacy interpolates the parsed **Number** into the template, so `1e-9` prints
/// `1e-9` where Rust's `{}` prints `0.000000001`. This is the budget value where
/// the two formatters disagree, which makes it an inference-free assertion on the
/// rendered string that `chrome::js_number_to_string` produced.
#[test]
fn budget_amount_renders_as_a_js_number_not_rust_display() {
    let dir = tempfile::tempdir().unwrap();
    // One prompt token is $0.000003, which is >= 1e-9, so the cap trips.
    let (url, _rx) = server(vec![text_turn("x", CHEAP_USAGE)]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--max-budget-usd",
            "1e-9",
            "go",
        ],
    );
    assert_eq!(
        stdout_string(&output),
        "Error: Exceeded USD budget (1e-9)",
        "JS String(1e-9) is \"1e-9\"; Rust's {{}} would say 0.000000001"
    );
}

/// Legacy's operator is `>=`, so spending EXACTLY the budget caps the run —
/// `getTotalCost() >= maxBudgetUsd` (`QueryEngine.ts:972`), not `>`. The fixture
/// price makes this reachable without floating-point luck: 1M prompt tokens at
/// this build's unknown-model tier is exactly $3.00
/// (`1_000_000/1_000_000*3.0`), and `--max-budget-usd 3` parses to exactly `3.0`,
/// so this argv is the equality case itself. Change the port to `>` and this test goes red while every other
/// test here stays green — which is the only reason to believe the operator was
/// read rather than guessed.
#[test]
fn spending_exactly_the_budget_caps_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _rx) = server(vec![text_turn("must be capped", EXPENSIVE_USAGE)]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--max-budget-usd",
            "3",
            "go",
        ],
    );
    assert!(
        !output.status.success(),
        "spent == budget must cap the run (legacy uses >=); stderr={}",
        stderr_string(&output)
    );
    assert_eq!(
        stdout_string(&output),
        "Error: Exceeded USD budget (3)",
        "the amount must print as JS String(3.0) = \"3\""
    );
}

/// Position proof. The first turn's usage alone exceeds the cap AND asks for a
/// Write. Legacy's consumer checks cost at the END of the iteration in which the
/// assistant message arrived — before `query.ts` dispatches the batch — so the
/// file must not be written and no second request may be made.
#[test]
fn cap_is_enforced_before_the_tool_batch_is_dispatched() {
    let dir = tempfile::tempdir().unwrap();
    // Two replies, and `--permission-mode acceptEdits` so the Write BELOW WOULD
    // ACTUALLY RUN if it were dispatched. With one reply, or with the default
    // headless policy (which auto-rejects a Write), both positions end the run
    // with the same bytes on the same stdout and the test passes under a
    // mutation that deletes the check — which is exactly what it did when first
    // written. The file's existence is the only signal that separates "capped
    // before dispatch" from "capped one turn late".
    let (url, rx) = server(vec![
        tool_turn(EXPENSIVE_USAGE),
        text_turn("second turn that must never be asked for", CHEAP_USAGE),
    ]);
    let output = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "--no-session-persistence",
            "--permission-mode",
            "acceptEdits",
            "--max-budget-usd",
            "0.01",
            "go",
        ],
    );
    assert!(
        !output.status.success(),
        "a run that reached its budget must not complete successfully; \
         stdout={:?} stderr={:?}",
        stdout_string(&output),
        stderr_string(&output)
    );
    assert_eq!(
        stdout_string(&output),
        "Error: Exceeded USD budget (0.01)",
        "the capped run must report the cap, not a transport error or an answer; \
         stderr={}",
        stderr_string(&output)
    );
    let first = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the first request must reach the provider");
    assert_eq!(first["model"], "fixture", "{first}");
    // PRIMARY position signal: the batch was never executed.
    assert!(
        !dir.path().join("probe.txt").exists(),
        "the Write the model asked for must NOT have run once the budget was spent; \
         its file appearing is the direct proof the check moved after dispatch"
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(750)).is_err(),
        "the cap must cut the run off after the turn that spent it; a second request \
         means the tool batch was dispatched and billed anyway"
    );
}

/// (d) Both argv orders behave identically — the same argParser consumes the
/// value either way. The greedy-variadic question is settled (r55 M3-VERDICT);
/// this only pins that this flag reaches it from both sides.
#[test]
fn both_argv_orders_enforce_the_cap_identically() {
    let dir = tempfile::tempdir().unwrap();
    for order in [
        vec!["--max-budget-usd", "0.01", "-p"],
        vec!["-p", "--max-budget-usd", "0.01"],
    ] {
        let (url, _rx) = server(vec![text_turn("nope", EXPENSIVE_USAGE)]);
        let mut args = order.clone();
        args.extend(["--no-session-persistence", "go"]);
        let output = cli(dir.path(), &url, &args);
        assert_eq!(
            stdout_string(&output),
            "Error: Exceeded USD budget (0.01)",
            "argv order {order:?} changed the outcome; stderr={}",
            stderr_string(&output)
        );
        assert!(!output.status.success(), "argv order {order:?} exited 0");
    }
}

/// (c, continued) Invalid values: legacy's argParser throws at the PARSE layer
/// with its own clause, in both orders, writing nothing to stdout. Measured under
/// bun in `.lane/probe/legacy-budget-parse.out` (rc=1 for `0`, `-1`, `abc`).
#[test]
fn invalid_budget_values_fail_in_the_parser_with_legacy_clause() {
    let dir = tempfile::tempdir().unwrap();
    for raw in ["0", "-1", "abc"] {
        for argv in [
            vec!["--max-budget-usd", raw, "-p"],
            vec!["-p", "--max-budget-usd", raw],
        ] {
            // No reply is ever served: a parse rejection must not reach the wire,
            // and a child that did connect gets a refused connection.
            let (url, _rx) = server(vec![]);
            let mut args = argv.clone();
            args.push("go");
            let output = cli(dir.path(), &url, &args);
            assert_eq!(
                output.status.code(),
                Some(1),
                "`--max-budget-usd {raw}` must exit 1 in order {argv:?}"
            );
            assert!(
                output.stdout.is_empty(),
                "a rejected flag must print nothing on stdout, got {:?}",
                stdout_string(&output)
            );
            let stderr = stderr_string(&output);
            assert!(
                stderr.contains("--max-budget-usd must be a positive number greater than 0"),
                "`--max-budget-usd {raw}` lost legacy's clause in order {argv:?}: {stderr}"
            );
            assert!(
                !stderr.contains("error: unexpected argument"),
                "`--max-budget-usd {raw}` is still an unknown flag: {stderr}"
            );
        }
    }
}

/// The flag is advertised, which is what makes it a flag rather than a private
/// field. Legacy's commander help lists it with its own description
/// (`src/main.tsx:982`), and the real legacy CLI was measured to print
/// `--max-budget-usd <amount>   Maximum dollar amount to spend on API calls
/// (only works with --print)` at `--help` line 35.
///
/// `-h` is the spelling that carries it verbatim here. `--help` in this port
/// renders clap's LONG help, which prints each flag's rustdoc instead of its
/// `help =` text — a pre-existing, repo-wide shape (verified on
/// `--dangerously-skip-permissions`, whose long help also shows its source
/// comment). So this asserts the presence of the flag on both spellings and the
/// legacy text on the one spelling that is legacy-shaped.
#[test]
fn help_advertises_the_budget_flag_with_legacy_description() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _rx) = server(vec![]);
    for spelling in ["-h", "--help"] {
        let text = stdout_string(&cli(dir.path(), &url, &[spelling]));
        assert!(
            text.contains("--max-budget-usd <amount>"),
            "`{spelling}` lost the flag entirely"
        );
    }
    let short = stdout_string(&cli(dir.path(), &url, &["-h"]));
    assert!(
        short.contains("Maximum dollar amount to spend on API calls (only works with --print)"),
        "-h must carry legacy's description verbatim: {short}"
    );
}
