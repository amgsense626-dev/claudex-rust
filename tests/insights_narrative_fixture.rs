//! `/insights` narrative-loop fixture: loopback mock provider only.
//!
//! Scope and the wiring this file can honestly claim:
//!
//! | legacy step | Rust status | exercised here |
//! |---|---|---|
//! | facet extraction call (`FACET_EXTRACTION_PROMPT`, `insights.ts:430-456`, `:1001-1055`) | ported and called by `insights::generate` when no cache exists | one wire call asserted |
//! | narrative section calls (`insights.ts:1336-1495`, `:1612-1798`) | ported: seven sections run as a fan-out, then `at_a_glance` on its own | nine requests (one facet + eight sections) asserted, each prompt identified by the phrase only it carries |
//! | narrative reply -> `report.html` (`generateHtmlReport`, `insights.ts:1947-2654`, write at `:3010-3014`) | ported: each reply is parsed as JSON (`insights_narrative::parse_reply`) and rendered as legacy's own card (`insights_html`) | legacy card classes, the `nav-toc` anchors, At a Glance in its opening slot, and overwrite semantics asserted on disk |
//!
//! `/insights` dispatches `Action::Insights` (`rust/slash.rs`) and
//! `rust/insights.rs::generate` owns the model calls, so this fixture sees the
//! facet and narrative wire requests instead of one prompt turn. The sections
//! are requested concurrently (`insights::parallel_map`), so the mock answers
//! by prompt rather than by position: every reply is the JSON its own section
//! prompt asks for, which is what makes the rendered cards evidence for the
//! whole chain and not for the renderer alone.
//!
//! Every process is pinned to a temp tree (`CODENESS_CONFIG_DIR`,
//! `CLAUDE_CONFIG_DIR`, `HOME`, `USERPROFILE`) and talks only to
//! `127.0.0.1`; no real provider or credential is reachable from here.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SESSION_ONE: &str = "11111111-1111-4111-8111-111111111111";

/// The phrase only the facet prompt carries (`FACET_EXTRACTION_PROMPT`,
/// `insights.ts:430-456`).
const FACET_NEEDLE: &str = "extract structured facets";

// One distinctive string per narrative section. Each is carried only by that
// section's JSON reply, so a card containing it is proof that the reply was
// parsed into fields and rendered, not just echoed as text.

/// `project_areas.areas[].name` (`insights.ts:1983-2003`).
const AREA_NAME: &str = "Fixture area: narrative loop";
/// `interaction_style.key_pattern` (`insights.ts:2007-2013`).
const KEY_PATTERN: &str = "You pin the failing test before you ask for a fix.";
/// `what_works.impressive_workflows[].title` (`insights.ts:2020-2034`).
const BIG_WIN_TITLE: &str = "Failing test first";
/// `friction_analysis.categories[].category` (`insights.ts:2041-2059`).
const FRICTION_CATEGORY: &str = "Long transcripts";
/// `suggestions.claude_md_additions[].addition` (`insights.ts:2062-2164`).
const CLAUDE_MD_ADDITION: &str = "Always run the fixture test after touching /insights.";
/// `suggestions.features_to_try[].feature` (`insights.ts:2106-2131`).
const FEATURE_NAME: &str = "Task Agents";
/// `suggestions.usage_patterns[].title` (`insights.ts:2140-2162`).
const PATTERN_TITLE: &str = "Pin the failing test";
/// `on_the_horizon.opportunities[].title` (`insights.ts:2167-2188`).
const HORIZON_TITLE: &str = "Let a subagent own the loop";
/// `fun_ending.headline` (`insights.ts:2262-2269`).
const FUN_HEADLINE: &str = "You asked the build to fail more politely.";
/// `at_a_glance.whats_working` (`insights.ts:1968-1980`).
const GLANCE_WORKING: &str = "You iterate in small, verifiable steps.";

// ---------------------------------------------------------------------------
// Loopback OpenAI-format provider
// ---------------------------------------------------------------------------

fn stop_reply() -> String {
    json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}).to_string()
}

fn finish_reply(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}

fn accept_before(listener: &TcpListener, timeout: Duration) -> TcpStream {
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((socket, _)) => return socket,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("fixture accept: {error}"),
        }
    }
}

/// Reads one request, answers it with `reply_of`'s output, returns the request.
fn serve(socket: &mut TcpStream, reply_of: &dyn Fn(&Value) -> String) -> Value {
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
    let request: Value = serde_json::from_slice(&data[header_end..header_end + length]).unwrap();
    let reply = reply_of(&request);
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        reply.len(),
        reply
    )
    .unwrap();
    socket.flush().unwrap();
    request
}

/// Answers the scripted number of requests and records every one of them.
///
/// The narrative sections are requested concurrently, so replies are chosen by
/// prompt content ([`reply_for`]), never by arrival order. After the script is
/// exhausted the listener keeps accepting for `idle`, so a stray extra call is
/// recorded rather than silently missing; extras get a plain stop so the child
/// can exit instead of hanging the test.
fn provider(idle: Duration) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let script = script();
        let mut requests = Vec::new();
        for _ in 0..script.len() {
            let mut socket = accept_before(&listener, Duration::from_secs(12));
            requests.push(serve(&mut socket, &|request| reply_for(request, &script)));
        }
        let deadline = Instant::now() + idle;
        loop {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    requests.push(serve(&mut socket, &|_| stop_reply()));
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("fixture drain: {error}"),
            }
        }
        sender.send(requests).unwrap();
    });
    (address, receiver, handle)
}

fn collect(requests: mpsc::Receiver<Vec<Value>>, handle: thread::JoinHandle<()>) -> Vec<Value> {
    let received = requests
        .recv_timeout(Duration::from_secs(15))
        .expect("the command never reached the provider");
    handle.join().unwrap();
    received
}

/// The reply for one request: the scripted JSON whose prompt phrase appears in
/// it. A prompt outside the script gets a plain stop, which the caller's
/// per-prompt assertions then report instead of the run hanging.
fn reply_for(request: &Value, script: &[(&'static str, String)]) -> String {
    let prompt = prompt_text(request);
    match script.iter().find(|(needle, _)| prompt.contains(needle)) {
        Some((_, reply)) => finish_reply(reply),
        None => stop_reply(),
    }
}

// ---------------------------------------------------------------------------
// Isolated process + fixture project tree
// ---------------------------------------------------------------------------

fn entry(kind: &str, uuid: &str, timestamp: &str, message: Value) -> String {
    format!(
        "{{\"type\":\"{kind}\",\"uuid\":\"{uuid}\",\"sessionId\":\"{SESSION_ONE}\",\"cwd\":\"C:/work/demo\",\"timestamp\":\"{timestamp}\",\"message\":{message}}}"
    )
}

/// One substantive session: two human messages a few minutes apart, with an
/// assistant turn so the aggregate has a tool and a line count. Legacy's
/// `isSubstantiveSession` needs `>= 2` user messages and `>= 1` minute
/// (`insights.ts:2919-2925`).
fn fixture() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .prefix("codeness insights narrative ")
        .tempdir()
        .unwrap();
    let projects = root.path().join("legacy").join("projects").join("demo");
    fs::create_dir_all(&projects).unwrap();
    let session = [
        entry(
            "user",
            "u1",
            "2026-11-01T10:00:00.000Z",
            json!({"content": "Generate the insights narrative"}),
        ),
        entry(
            "assistant",
            "a1",
            "2026-11-01T10:00:10.000Z",
            json!({
                "usage": {"input_tokens": 40, "output_tokens": 10},
                "content": [{"type": "tool_use", "id": "t1", "name": "Write", "input": {"file_path": "src/lib.rs", "content": "one\ntwo"}}]
            }),
        ),
        entry(
            "user",
            "u2",
            "2026-11-01T10:03:00.000Z",
            json!({"content": "thanks, now the fun ending"}),
        ),
    ]
    .join("\n");
    fs::write(projects.join(format!("{SESSION_ONE}.jsonl")), session).unwrap();
    root
}

fn run(root: &Path, url: &str, extra: &[&str]) -> Output {
    fs::create_dir_all(root.join("home")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(root)
        .env("CODENESS_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
            "-p",
            "/insights",
        ])
        .args(extra);
    command.output().unwrap()
}

fn report_html(root: &Path) -> PathBuf {
    root.join("legacy").join("usage-data").join("report.html")
}

/// All message text the model receives, joined. The `/insights` prompt is the
/// user turn; a system prompt cannot satisfy these needles on its own.
fn prompt_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter_map(|message| match message.get("content")? {
            Value::String(text) => Some(text.clone()),
            Value::Array(blocks) => Some(
                blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Wire contract: one facet call, then one JSON reply per narrative section
// ---------------------------------------------------------------------------

/// The needle, then the JSON object, for each of the nine calls: legacy's
/// facet extraction, its seven parallel sections (`insights.ts:1336-1495`) and
/// `at_a_glance`, whose prompt quotes the sections generated before it
/// (`:1612-1798`, `:1781-1787`).
///
/// Each JSON object is the schema its own section prompt asks for
/// (`PARALLEL_SECTIONS` in `rust/insights_narrative.rs`), so the rendered page
/// exercises parsing and card rendering rather than the text fallback. The
/// facet object must satisfy `isValidSessionFacets` (`insights.ts:3184-3198`).
fn script() -> Vec<(&'static str, String)> {
    [
        (
            FACET_NEEDLE,
            json!({
                "underlying_goal": "Generate the insights narrative",
                "goal_categories": {"build": 1},
                "outcome": "fully_achieved",
                "user_satisfaction_counts": {"satisfied": 1},
                "claude_helpfulness": "very_helpful",
                "session_type": "single_task",
                "friction_counts": {},
                "friction_detail": "",
                "primary_success": "correct_code_edits",
                "brief_summary": "You generated the narrative report."
            }),
        ),
        (
            "identify project areas",
            json!({
                "areas": [{
                    "name": AREA_NAME,
                    "session_count": 1,
                    "description": "You drove one fixture session end to end."
                }]
            }),
        ),
        (
            "describe the user's interaction style",
            json!({
                "narrative": "You ask for one verifiable step at a time and re-run the test \
                              before moving on.",
                "key_pattern": KEY_PATTERN
            }),
        ),
        (
            "identify what's working well",
            json!({
                "intro": "A short loop that keeps the failure visible.",
                "impressive_workflows": [{
                    "title": BIG_WIN_TITLE,
                    "description": "You wrote the failing test before asking for the fix."
                }]
            }),
        ),
        (
            "identify friction points",
            json!({
                "intro": "Most friction came from transcript length.",
                "categories": [{
                    "category": FRICTION_CATEGORY,
                    "description": "Long transcripts hide the one failing test.",
                    "examples": ["The failing case was 200 lines back", "The summary dropped the error"]
                }]
            }),
        ),
        (
            "suggest improvements",
            json!({
                "claude_md_additions": [{
                    "addition": CLAUDE_MD_ADDITION,
                    "why": "You asked for it twice in one session.",
                    "prompt_scaffold": "Add under ## Testing"
                }],
                "features_to_try": [{
                    "feature": FEATURE_NAME,
                    "one_liner": "Claude spawns focused sub-agents for parallel work.",
                    "why_for_you": "You keep splitting exploration from the fix.",
                    "example_code": "use an agent to explore the failing test"
                }],
                "usage_patterns": [{
                    "title": PATTERN_TITLE,
                    "suggestion": "Reproduce before you repair.",
                    "detail": "Run the failing test first, then let Claude edit.",
                    "copyable_prompt": "Run the failing test, then fix it."
                }]
            }),
        ),
        (
            "identify future opportunities",
            json!({
                "intro": "Autonomous loops get more useful as models improve.",
                "opportunities": [{
                    "title": HORIZON_TITLE,
                    "whats_possible": "A subagent can babysit the failing-test loop overnight.",
                    "how_to_try": "Ask for an agent that re-runs the suite after each edit.",
                    "copyable_prompt": "Keep fixing until the suite is green."
                }]
            }),
        ),
        (
            "find a memorable moment",
            json!({
                "headline": FUN_HEADLINE,
                "detail": "During the 2026-11-01 demo session."
            }),
        ),
        (
            "\"At a Glance\" summary",
            json!({
                "whats_working": GLANCE_WORKING,
                "whats_hindering": "Long transcripts hide the one failing test.",
                "quick_wins": "Try /insights with a pinned date range.",
                "ambitious_workflows": "Let a subagent own the failing-test loop."
            }),
        ),
    ]
    .into_iter()
    .map(|(needle, reply)| (needle, reply.to_string()))
    .collect()
}

#[test]
fn insights_request_carries_the_legacy_narrative_sections_after_one_facet_call() {
    let home = fixture();
    let root = home.path();
    let (url, requests, handle) = provider(Duration::from_millis(400));
    let output = run(root, &url, &[]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let received = collect(requests, handle);

    // One facet extraction for the uncached session, then the seven narrative
    // sections plus `at_a_glance` (`insights.ts:2946-2971`, `:1667-1795`).
    assert_eq!(
        received.len(),
        9,
        "expected one facet call and eight narrative calls, saw {}",
        received.len()
    );
    let prompts = received.iter().map(prompt_text).collect::<Vec<_>>();

    let facet_prompts = prompts
        .iter()
        .filter(|prompt| prompt.contains(FACET_NEEDLE))
        .collect::<Vec<_>>();
    assert_eq!(facet_prompts.len(), 1, "{prompts:#?}");
    assert!(
        facet_prompts[0].contains("Generate the insights narrative"),
        "the facet prompt must carry the transcript: {}",
        facet_prompts[0]
    );

    // Each section prompt is identified by the phrase only it carries; the
    // sections are requested concurrently, so arrival order says nothing.
    let expected = [
        "identify project areas",
        "describe the user's interaction style",
        "identify what's working well",
        "identify friction points",
        "suggest improvements",
        "identify future opportunities",
        "find a memorable moment",
        "\"At a Glance\" summary",
    ];
    for section in expected {
        let count = prompts
            .iter()
            .filter(|prompt| prompt.contains(section))
            .count();
        assert_eq!(count, 1, "expected one {section} prompt: {prompts:#?}");
    }

    // At a Glance is issued after the fan-out and quotes its output
    // (`insights.ts:1787`), so its prompt carries a phrase only those replies
    // contain.
    let glance = prompts
        .iter()
        .find(|prompt| prompt.contains("\"At a Glance\" summary"))
        .expect("At a Glance prompt");
    for quoted in [AREA_NAME, BIG_WIN_TITLE, FRICTION_CATEGORY] {
        assert!(
            glance.contains(quoted),
            "At a Glance must quote {quoted}: {glance}"
        );
    }

    // The per-section JSON replies reach the page as parsed cards, and the
    // aggregate keeps its stats and facet charts.
    let html = fs::read_to_string(report_html(root)).expect("report.html was not written");
    for marker in [
        AREA_NAME,
        KEY_PATTERN,
        BIG_WIN_TITLE,
        FRICTION_CATEGORY,
        FEATURE_NAME,
        PATTERN_TITLE,
        HORIZON_TITLE,
        FUN_HEADLINE,
        GLANCE_WORKING,
    ] {
        assert!(html.contains(marker), "missing {marker}: {html}");
    }
    assert!(html.contains("Claude Code Insights"), "{html}");
    assert!(html.contains("build"), "{html}");
}

/// The new direct path writes the full report itself, so an earlier
/// `report.html` (legacy's `writeFile` overwrites at `insights.ts:3010-3014`)
/// must be replaced instead of skipped like the provider-free fallback.
#[test]
fn insights_narrative_overwrites_an_existing_aggregate_report() {
    let home = fixture();
    let root = home.path();
    let html = report_html(root);
    fs::create_dir_all(html.parent().unwrap()).unwrap();
    fs::write(&html, "<html><title>STALE-AGGREGATE</title></html>").unwrap();

    let (url, requests, handle) = provider(Duration::from_millis(400));
    let output = run(root, &url, &[]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = collect(requests, handle);

    let written = fs::read_to_string(&html).expect("report.html was not written");
    assert!(!written.contains("STALE-AGGREGATE"), "{written}");
    assert!(written.contains(FUN_HEADLINE), "{written}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Your shareable insights report is ready:"),
        "stdout={stdout}"
    );
    assert!(
        stdout.contains("Want to dig into any section or try one of the suggestions?"),
        "stdout={stdout}"
    );
}

// ---------------------------------------------------------------------------
// Narrative JSON -> HTML: legacy's card contract
// ---------------------------------------------------------------------------

/// Legacy parses each section's JSON reply and renders its fields into card
/// markup (`generateHtmlReport`, `insights.ts:1947-2654`) before writing
/// `report.html` (`:3010-3014`). This fixture feeds one JSON object per section
/// and pins the class names that markup uses — `generateHtmlReport`'s own
/// (`:2265`, `:2286`, `:1983-2269`), not strings this fixture invented — plus
/// the `nav-toc` anchors (`:2499-2507`) and At a Glance's opening slot
/// (`:2497`).
#[test]
fn insights_parses_narrative_json_into_report_html() {
    let home = fixture();
    let root = home.path();
    let (url, requests, handle) = provider(Duration::from_millis(400));
    let output = run(root, &url, &[]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(collect(requests, handle).len(), 9);

    let html = fs::read_to_string(report_html(root)).expect("report.html was not written");

    // At a Glance: the highlighted box, one `.glance-section` per paragraph.
    assert!(
        html.contains("<div class=\"at-a-glance\" id=\"section-at-a-glance\">"),
        "{html}"
    );
    assert_eq!(
        html.matches("class=\"glance-section\"").count(),
        4,
        "{html}"
    );
    for glance in [
        GLANCE_WORKING,
        "Long transcripts hide the one failing test.",
        "Try /insights with a pinned date range.",
        "Let a subagent own the failing-test loop.",
    ] {
        assert!(html.contains(glance), "missing {glance}: {html}");
    }

    // Project Areas.
    assert!(html.contains("<div class=\"project-areas\">"), "{html}");
    assert!(
        html.contains(&format!("<span class=\"area-name\">{AREA_NAME}</span>")),
        "{html}"
    );
    assert!(
        html.contains("<span class=\"area-count\">~1 sessions</span>"),
        "{html}"
    );

    // Interaction Style: the narrative card plus the key-pattern strip.
    assert!(
        html.contains(&format!(
            "<div class=\"key-insight\"><strong>Key pattern:</strong> {KEY_PATTERN}</div>"
        )),
        "{html}"
    );

    // Impressive Things You Did: one green `.big-win` card.
    assert!(html.contains("<div class=\"big-wins\">"), "{html}");
    assert!(
        html.contains(&format!(
            "<div class=\"big-win\">\n<div class=\"big-win-title\">{BIG_WIN_TITLE}</div>"
        )),
        "{html}"
    );

    // Where Things Go Wrong: one red `.friction-category` with its examples.
    assert!(
        html.contains(&format!(
            "<div class=\"friction-category\">\n<div class=\"friction-title\">{FRICTION_CATEGORY}</div>"
        )),
        "{html}"
    );
    assert!(html.contains("<ul class=\"friction-examples\">"), "{html}");

    // Suggestions: the CLAUDE.md checkbox, the `.feature-card` list and the
    // `.pattern-card` list, each under its own anchor.
    assert!(html.contains("id=\"section-features\""), "{html}");
    assert!(html.contains(CLAUDE_MD_ADDITION), "{html}");
    assert!(
        html.contains(&format!(
            "<div class=\"feature-card\">\n<div class=\"feature-title\">{FEATURE_NAME}</div>"
        )),
        "{html}"
    );
    assert!(html.contains("id=\"section-patterns\""), "{html}");
    assert!(
        html.contains(&format!(
            "<div class=\"pattern-card\">\n<div class=\"pattern-title\">{PATTERN_TITLE}</div>"
        )),
        "{html}"
    );

    // On the Horizon: one purple `.horizon-card`.
    assert!(
        html.contains(&format!(
            "<div class=\"horizon-card\">\n<div class=\"horizon-title\">{HORIZON_TITLE}</div>"
        )),
        "{html}"
    );

    // Fun Ending: the closing banner carries its own id and no `<h2>`.
    assert!(
        html.contains("<div class=\"fun-ending\" id=\"section-fun-ending\">"),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "<div class=\"fun-headline\">\"{FUN_HEADLINE}\"</div>"
        )),
        "{html}"
    );
    assert!(
        html.contains("<div class=\"fun-detail\">During the 2026-11-01 demo session.</div>"),
        "{html}"
    );
    assert!(!html.contains("<h2 id=\"section-fun-ending\">"), "{html}");

    // nav-toc: every link points at an id the page actually emits.
    assert!(html.contains("<nav class=\"nav-toc\">"), "{html}");
    for anchor in [
        "section-work",
        "section-usage",
        "section-wins",
        "section-friction",
        "section-features",
        "section-patterns",
        "section-horizon",
    ] {
        assert!(
            html.contains(&format!("<a href=\"#{anchor}\">")),
            "missing nav link {anchor}: {html}"
        );
        assert!(
            html.contains(&format!("id=\"{anchor}\"")),
            "missing nav target {anchor}: {html}"
        );
    }

    // At a Glance is the opening section: above the stats row, the table of
    // contents and the first narrative heading.
    let glance = html
        .find("id=\"section-at-a-glance\"")
        .expect("At a Glance box");
    for later in [
        "<div class=\"stats-row\">",
        "<nav class=\"nav-toc\">",
        "id=\"section-work\"",
        "id=\"section-usage\"",
        "id=\"section-wins\"",
        "id=\"section-friction\"",
        "id=\"section-features\"",
        "id=\"section-horizon\"",
        "id=\"section-fun-ending\"",
    ] {
        assert!(
            glance < html.find(later).expect(later),
            "At a Glance must precede {later}: {html}"
        );
    }
}
