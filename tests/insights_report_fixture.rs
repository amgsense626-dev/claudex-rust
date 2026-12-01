//! Black-box coverage for the provider-backed `/insights` report.
//!
//! `rust/insights.rs::generate_with` runs the whole legacy pipeline
//! (`insights.ts:2814-3014`): one facet-extraction call per session without a
//! cached facet, the seven narrative sections in legacy order, the eighth
//! "At a Glance" call that quotes them, and finally an overwrite of
//! `<usage-data>/report.html` with the aggregate plus the model's text. The
//! command is not a `type: 'prompt'` turn anymore: `/insights` issues its own
//! calls and prints only the relayed `<message>`.
//!
//! This file drives the real `claudex` binary against a loopback mock provider
//! and pins both halves of that contract: the nine requests carry the facet
//! prompt and each narrative section's own prompt (in dispatch order), and the
//! HTML the run writes contains the stats, the facet charts and every
//! narrative body with "At a Glance" first.
//!
//! Same home layout as `tests/insights_fixture.rs`: `CLAUDEX_CONFIG_DIR` pins
//! the Rust config chain, `CLAUDE_CONFIG_DIR` pins the legacy `projects` tree
//! and the report directory, `HOME`/`USERPROFILE` pin the process home. Cargo
//! compiles each integration file as its own binary, so the mock provider
//! helper is repeated rather than shared.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SESSION_ONE: &str = "11111111-1111-4111-8111-111111111111";

/// The one facet record the mock returns for the extraction call. The labels
/// are picked so the rendered charts go through `insights_html`'s `LABEL_MAP`
/// (`implement_feature` → "Implement Feature", `buggy_code` → "Buggy Code", …)
/// instead of the generic underscore cleanup.
const FACET_JSON: &str = r#"{
  "underlying_goal": "ship the demo build with parser tests",
  "goal_categories": {"implement_feature": 2, "write_tests": 1},
  "outcome": "mostly_achieved",
  "user_satisfaction_counts": {"satisfied": 2},
  "claude_helpfulness": "very_helpful",
  "session_type": "single_task",
  "friction_counts": {"buggy_code": 1},
  "friction_detail": "The first write missed a line.",
  "primary_success": "good_debugging",
  "brief_summary": "You shipped the demo build with parser tests.",
  "user_instructions_to_claude": ["always run the fixture tests"]
}"#;

/// Narrative replies in dispatch order: the seven parallel sections
/// (`insights_narrative::PARALLEL_SECTIONS`) first, then "At a Glance"
/// (`insights.ts:1667-1795`). The bodies are intentionally distinguishable so
/// the HTML assertions can prove which reply landed in which section.
const SECTION_TEXTS: [&str; 7] = [
    "SECTION-01",
    "SECTION-02",
    "SECTION-03",
    "SECTION-04",
    "SECTION-05",
    "SECTION-06",
    "SECTION-07",
];

/// One identifying phrase per parallel-section prompt, in dispatch order:
/// project areas, interaction style, what works, friction, suggestions,
/// horizon, fun ending. The prompts do not spell the report titles in title
/// case (only "At a Glance" does), so each section is pinned by the phrase
/// that only its own prompt carries.
const SECTION_PROMPT_NEEDLES: [&str; 7] = [
    "identify project areas",
    "describe the user's interaction style",
    "what's working well for this user",
    "identify friction points for this user",
    "suggest improvements",
    "identify future opportunities",
    "find a memorable moment",
];

fn write_session(projects: &Path, project: &str, session_id: &str, contents: &str) {
    let directory = projects.join(project);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(format!("{session_id}.jsonl")), contents).unwrap();
}

fn entry(
    kind: &str,
    uuid: &str,
    session_id: &str,
    timestamp: &str,
    message: serde_json::Value,
) -> String {
    format!(
        "{{\"type\":\"{kind}\",\"uuid\":\"{uuid}\",\"sessionId\":\"{session_id}\",\"cwd\":\"C:/work/demo\",\"timestamp\":\"{timestamp}\",\"message\":{message}}}"
    )
}

/// Serves one canned OpenAI-format completion per request, in order, and
/// records every request body. Same shape as `tests/insights_fixture.rs`.
fn provider() -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        // One reply per request, chosen from the prompt: the eleven calls now
        // run concurrently, so a positional reply list would attach a section
        // body to the wrong prompt.
        for _ in 0..9 {
            let deadline = Instant::now() + Duration::from_secs(12);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request ended before headers");
                data.extend_from_slice(&chunk[..count]);
                if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request body truncated");
                data.extend_from_slice(&chunk[..count]);
            }
            let request: Value =
                serde_json::from_slice(&data[header_end..header_end + length]).unwrap();
            let prompt = prompt_text(&request);
            let reply = if let Some(index) = SECTION_PROMPT_NEEDLES
                .iter()
                .position(|needle| prompt.contains(needle))
            {
                completion(SECTION_TEXTS[index])
            } else if prompt.contains("At a Glance") {
                completion("AT-A-GLANCE-TEXT")
            } else {
                completion(FACET_JSON)
            };
            requests.push(request);
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .unwrap();
            socket.flush().unwrap();
        }
        sender.send(requests).unwrap();
    });
    (address, receiver, handle)
}

/// One OpenAI chat completion carrying `text` as the assistant message.
fn completion(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}

/// The nine replies `generate_with` asks for, in dispatch order: facets, the
/// seven parallel sections, then At a Glance. The count is exact on purpose:
/// the mock serves one reply per request and panics after its accept deadline,
/// so a missing or extra call fails loudly instead of hanging.
/// One substantive legacy session (three human messages, five minutes long)
/// under the configured legacy home. `isSubstantiveSession`
/// (`insights.ts:2919-2925`) needs two user messages and a minute, and the
/// single session keeps the facet call at exactly one.
fn fixture() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .prefix("claudex insights report ")
        .tempdir()
        .unwrap();
    let projects = root.path().join("legacy").join("projects");

    let session = [
        entry(
            "user",
            "u1",
            SESSION_ONE,
            "2026-11-01T10:00:00.000Z",
            serde_json::json!({"content": "Summarize the build"}),
        ),
        entry(
            "assistant",
            "a1",
            SESSION_ONE,
            "2026-11-01T10:00:10.000Z",
            serde_json::json!({
                "usage": {"input_tokens": 40, "output_tokens": 10},
                "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "git commit -m init"}}]
            }),
        ),
        entry(
            "user",
            "u2",
            SESSION_ONE,
            "2026-11-01T10:03:00.000Z",
            serde_json::json!({"content": "now add the parser"}),
        ),
        entry(
            "assistant",
            "a2",
            SESSION_ONE,
            "2026-11-01T10:03:10.000Z",
            serde_json::json!({
                "content": [{"type": "tool_use", "id": "t2", "name": "Write", "input": {"file_path": "src/parser.rs", "content": "one\ntwo"}}]
            }),
        ),
        entry(
            "user",
            "u3",
            SESSION_ONE,
            "2026-11-01T10:05:00.000Z",
            serde_json::json!({"content": "thanks"}),
        ),
    ]
    .join("\n");
    write_session(&projects, "demo", SESSION_ONE, &session);

    root
}

fn run(root: &Path, url: &str, args: &[&str]) -> Output {
    fs::create_dir_all(root.join("home")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(root)
        .env("CLAUDEX_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("CLAUDEX_API_KEY", "fixture-key")
        // Same two pins as `tests/insights_fixture.rs`: an inherited harness
        // value must not change the request shape asserted below.
        .env_remove("NODE_ENV")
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
        .output()
        .unwrap()
}

/// Every string the provider receives as chat content, joined.
fn prompt_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter_map(message_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn message_text(message: &Value) -> Option<String> {
    match message.get("content")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => Some(
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

fn assert_order(haystack: &str, needles: &[&str]) {
    let mut cursor = 0;
    for needle in needles {
        let offset = haystack[cursor..]
            .find(needle)
            .unwrap_or_else(|| panic!("missing or out of order: {needle:?}\n{haystack}"));
        cursor += offset + needle.len();
    }
}

#[test]
fn insights_generates_the_full_report_from_facets_and_narrative_calls() {
    let home = fixture();
    let root = home.path();
    let (url, requests, handle) = provider();
    let output = run(root, &url, &["-p", "/insights"]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let received = requests
        .recv_timeout(Duration::from_secs(20))
        .expect("the command never reached the provider");
    handle.join().unwrap();
    // 1 facet extraction + 7 parallel sections + At a Glance.
    assert_eq!(
        received.len(),
        9,
        "unexpected model-call count: {} requests",
        received.len()
    );

    // One request is the facet extraction: the legacy prompt
    // (`insights.ts:430-456`), the formatted transcript and the JSON schema.
    // Calls run concurrently, so find it by prompt rather than by position.
    let facets = received
        .iter()
        .map(prompt_text)
        .find(|prompt| prompt.contains("extract structured facets"))
        .expect("the facet request was not sent");
    assert!(
        facets.contains("Analyze this Claude Code session and extract structured facets."),
        "prompt={facets}"
    );
    assert!(
        facets.contains("RESPOND WITH ONLY A VALID JSON OBJECT"),
        "prompt={facets}"
    );
    assert!(facets.contains("Session: 11111111"), "prompt={facets}");
    assert!(facets.contains("[User]: Summarize the build"), "{facets}");
    assert!(facets.contains("[Tool: Bash]"), "{facets}");
    assert!(!facets.contains("\n\nDATA:\n"), "{facets}");

    // Requests 1..=7 are the parallel narrative sections. They are dispatched
    // concurrently since the twelfth wave, so their arrival order is not a
    // contract: assert each section arrived exactly once, in any order.
    let parallel = received
        .iter()
        .map(prompt_text)
        .filter(|prompt| {
            !prompt.contains("extract structured facets") && !prompt.contains("At a Glance")
        })
        .collect::<Vec<_>>();
    assert_eq!(parallel.len(), 7, "parallel section count: {parallel:#?}");
    for needle in SECTION_PROMPT_NEEDLES {
        let matches = parallel
            .iter()
            .filter(|prompt| prompt.contains(needle))
            .count();
        assert_eq!(matches, 1, "section {needle:?} arrived {matches} times");
    }
    for (index, prompt) in parallel.iter().enumerate() {
        // `ask` appends `DATA:` to every parallel section (`insights.ts:1579`).
        assert!(prompt.contains("\n\nDATA:\n"), "request {index}: {prompt}");
        assert!(prompt.contains("\"sessions\": 1"), "{prompt}");
        assert!(prompt.contains("\"messages\": 3"), "{prompt}");
        // The facet record reaches the prompts the same way legacy's
        // `dataContext` does (`insights.ts:1617-1665`).
        assert!(
            prompt.contains(
                "- You shipped the demo build with parser tests. (mostly_achieved, very_helpful)"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains("- The first write missed a line."),
            "{prompt}"
        );
        assert!(
            prompt.contains("- always run the fixture tests"),
            "{prompt}"
        );
    }

    // Request 8 is At a Glance: the legacy template (`insights.ts:1738-1779`)
    // with no appended context, quoting the seven sections generated before it.
    let glance = received
        .iter()
        .map(prompt_text)
        .find(|prompt| prompt.contains("At a Glance"))
        .expect("the At a Glance request was not sent");
    for needle in [
        "At a Glance",
        "## Project Areas",
        "## Big Wins",
        "## Friction Categories",
        "## Features to Try",
        "## Usage Patterns to Adopt",
        "## On the Horizon",
        "What's working",
        "What's hindering you",
        "Quick wins to try",
        "Ambitious workflows for better models",
    ] {
        assert!(glance.contains(needle), "missing {needle:?}: {glance}");
    }
    // The template quotes six of the seven sections (`insights.ts:1683-1735`);
    // interaction style and the fun ending are not part of it.
    for text in [
        "SECTION-01",
        "SECTION-03",
        "SECTION-04",
        "SECTION-05",
        "SECTION-06",
    ] {
        assert!(
            glance.contains(text),
            "At a Glance must quote {text:?}: {glance}"
        );
    }
    assert!(!glance.contains("\n\nDATA:\n"), "{glance}");

    // The facet extraction was cached where the next run looks for it
    // (`insights.ts:963-974`).
    let facet_cache = root
        .join("legacy")
        .join("usage-data")
        .join("facets")
        .join(format!("{SESSION_ONE}.json"));
    let cached = fs::read_to_string(&facet_cache).expect("the facet cache was not written");
    assert!(cached.contains("\"implement_feature\""), "{cached}");

    // `/insights` overwrites `<usage-data>/report.html` (`insights.ts:3010`).
    let html_path = root.join("legacy").join("usage-data").join("report.html");
    assert!(html_path.is_file(), "report.html was not written");
    let html = fs::read_to_string(&html_path).unwrap();

    // Legacy's page shell and stats (`insights.ts:2494-2516`).
    assert!(
        html.contains("<title>Claude Code Insights</title>"),
        "{html}"
    );
    assert!(html.contains("<h1>Claude Code Insights</h1>"), "{html}");
    assert!(
        html.contains("3 messages across 1 sessions | 2026-11-01 to 2026-11-01"),
        "{html}"
    );
    for stat in [
        "<div class=\"stat-value\">3</div><div class=\"stat-label\">Messages</div>",
        "<div class=\"stat-value\">+2/-0</div><div class=\"stat-label\">Lines</div>",
        "<div class=\"stat-value\">1</div><div class=\"stat-label\">Files</div>",
        "<div class=\"stat-value\">1</div><div class=\"stat-label\">Days</div>",
        "<div class=\"stat-value\">3</div><div class=\"stat-label\">Msgs/Day</div>",
    ] {
        assert!(html.contains(stat), "missing stat {stat:?}: {html}");
    }
    assert!(
        html.contains(">Sessions analyzed</td><td class=\"num\">1</td>"),
        "{html}"
    );
    assert!(
        html.contains(">Duration</td><td class=\"num\">0.1h</td>"),
        "{html}"
    );
    assert!(
        html.contains(">Tokens</td><td class=\"num\">40 input / 10 output</td>"),
        "{html}"
    );
    assert!(html.contains(">median 170.0s / avg 140.0s<"), "{html}");

    // Aggregate tables.
    assert!(html.contains(">C:/work/demo<"), "{html}");
    assert!(html.contains(">Bash<"), "{html}");
    assert!(html.contains(">Write<"), "{html}");
    assert!(html.contains(">Rust<"), "{html}");
    assert!(html.contains("<code>11111111</code>"), "{html}");

    // Facet charts: the goal category the extraction returned is rendered with
    // legacy's label, and every other facet bucket follows.
    for facet in [
        ">Implement Feature<",
        ">Write Tests<",
        ">Single Task<",
        ">Good Debugging<",
        ">Mostly Achieved<",
        ">Buggy Code<",
        ">Satisfied<",
    ] {
        assert!(html.contains(facet), "missing facet {facet:?}: {html}");
    }
    assert_order(
        &html,
        &[
            "id=\"section-goals\"",
            "id=\"section-session-types\"",
            "id=\"section-success\"",
            "id=\"section-outcomes\"",
            "id=\"section-facet-friction\"",
            "id=\"section-satisfaction\"",
        ],
    );

    // Every narrative body lands in the page verbatim
    // (`insights_html::markdown_to_html` wraps each paragraph in `<p>`), and
    // At a Glance comes before the first parallel section, legacy's order.
    for text in SECTION_TEXTS {
        assert!(html.contains(text), "missing narrative {text:?}: {html}");
    }
    assert!(html.contains("AT-A-GLANCE-TEXT"), "{html}");
    assert!(html.contains("id=\"section-at-a-glance\""), "{html}");
    assert_order(&html, &["AT-A-GLANCE-TEXT", "SECTION-01"]);
    assert_order(
        &html,
        &[
            "SECTION-01",
            "SECTION-02",
            "SECTION-03",
            "SECTION-04",
            "SECTION-05",
            "SECTION-06",
            "SECTION-07",
        ],
    );
    // The narrative area follows the aggregate tables, as in legacy's page.
    assert_order(
        &html,
        &["class=\"stats-row\"", "id=\"section-goals\"", "SECTION-01"],
    );

    // The terminal only receives the relayed `<message>`, never the report.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Your shareable insights report is ready:"),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("file://{}", html_path.display())),
        "{stdout}"
    );
    assert!(
        stdout.contains("Want to dig into any section or try one of the suggestions?"),
        "{stdout}"
    );
    assert!(!stdout.contains("SECTION-01"), "{stdout}");
    assert!(!stdout.contains("Claude Code Insights"), "{stdout}");
}
