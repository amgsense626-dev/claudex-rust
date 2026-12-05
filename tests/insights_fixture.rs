//! Black-box coverage for `/insights` against the real `codeness` binary.
//!
//! `/insights` generates its own report (`rust/slash.rs` `Action::Insights` →
//! `rust/insights.rs::generate`): one facet-extraction call per substantive
//! session without a cached facet file, seven parallel narrative calls plus
//! `at_a_glance`, then an overwrite of `<usage-data>/report.html` and a
//! `file://` line on stdout. These tests drive a local mock provider and assert
//! on both sides: how many requests each phase issues and what each of them
//! carries, and what the command prints and writes.
//!
//! Order is deliberately not asserted. Legacy runs the facet phase 50 wide
//! (`insights.ts:2952-2970`) and the narrative sections all at once
//! (`:1668-1672`), and `rust/insights.rs` reproduces both with a worker pool,
//! so which request reaches the mock first is a thread race. The one ordering
//! fact left is that `at_a_glance` is dispatched after the seven sections,
//! because its prompt quotes them.
//!
//! Every run gets a tempdir home: `CODENESS_CONFIG_DIR` pins the Rust config
//! chain, `CLAUDE_CONFIG_DIR` pins the legacy `projects` tree, and
//! `HOME`/`USERPROFILE` pin the process home. A decoy session under
//! `HOME/.doge/projects` proves the command reads the explicit legacy home
//! rather than the operator's real one.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SESSION_ONE: &str = "11111111-1111-4111-8111-111111111111";
const SESSION_TWO: &str = "22222222-2222-4222-8222-222222222222";
const DECOY_SESSION: &str = "44444444-4444-4444-8444-444444444444";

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

/// Serves one canned OpenAI-format completion and records the request body.
/// Same shape as `tests/attachment_prompt_fixture.rs`; Cargo compiles each
/// integration file as its own binary, so the helper is repeated per file.
fn provider(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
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
            requests.push(serde_json::from_slice(&data[header_end..header_end + length]).unwrap());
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

/// Two substantive sessions in the configured legacy home, plus one decoy in
/// the process home that must never be counted.
fn fixture() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .prefix("codeness insights ")
        .tempdir()
        .unwrap();
    let legacy_home = root.path().join("legacy");
    let projects = legacy_home.join("projects");

    let session_one = [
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
            serde_json::json!({"content": "now add tests"}),
        ),
        entry(
            "assistant",
            "a2",
            SESSION_ONE,
            "2026-11-01T10:03:10.000Z",
            serde_json::json!({
                "content": [{"type": "tool_use", "id": "t2", "name": "Write", "input": {"file_path": "tests/a.rs", "content": "one\ntwo"}}]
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
    write_session(&projects, "demo", SESSION_ONE, &session_one);

    let session_two = [
        entry(
            "user",
            "v1",
            SESSION_TWO,
            "2026-11-02T09:00:00.000Z",
            serde_json::json!({"content": "Fix the parser"}),
        ),
        entry(
            "assistant",
            "v2",
            SESSION_TWO,
            "2026-11-02T09:00:05.000Z",
            serde_json::json!({
                "content": [{"type": "tool_use", "id": "t3", "name": "Edit", "input": {"file_path": "src/parser.rs", "old_string": "a\nb", "new_string": "a\nc"}}]
            }),
        ),
        entry(
            "user",
            "v3",
            SESSION_TWO,
            "2026-11-02T09:02:00.000Z",
            serde_json::json!({"content": "looks good"}),
        ),
    ]
    .join("\n");
    write_session(&projects, "demo", SESSION_TWO, &session_two);

    let decoy_projects = root.path().join("home").join(".doge").join("projects");
    let decoy = [
        entry(
            "user",
            "d1",
            DECOY_SESSION,
            "2026-11-03T10:00:00.000Z",
            serde_json::json!({"content": "DECOY-REAL-HOME-SESSION"}),
        ),
        entry(
            "user",
            "d2",
            DECOY_SESSION,
            "2026-11-03T10:01:00.000Z",
            serde_json::json!({"content": "DECOY-SECOND-MESSAGE"}),
        ),
    ]
    .join("\n");
    write_session(&decoy_projects, "decoy", DECOY_SESSION, &decoy);

    root
}

fn run(root: &Path, url: &str, args: &[&str]) -> Output {
    run_with_env(root, url, args, &[])
}

fn run_with_env(root: &Path, url: &str, args: &[&str], envs: &[(&str, &str)]) -> Output {
    fs::create_dir_all(root.join("home")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(root)
        .env("CODENESS_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("CODENESS_API_KEY", "fixture-key")
        // `rust/context.rs` suppresses injected meta-context under NODE_ENV=test
        // and `rust/api.rs` gates experimental betas on
        // CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS; pin both so an inherited
        // harness value cannot change the request shape read below.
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
        .args(args);
    for (key, value) in envs {
        command.env(*key, *value);
    }
    command.output().unwrap()
}

fn fixture_root(home: &tempfile::TempDir) -> PathBuf {
    home.path().to_path_buf()
}

/// Every string the model receives, joined. The `/insights` prompt is the user
/// turn; the system prompt rides along and cannot satisfy these needles alone.
fn prompt_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter_map(message_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// OpenAI chat content is a string; block content is joined by its `text`.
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

/// The eight narrative replies the mock serves once the facet phase is done,
/// one per accepted connection: the seven `PARALLEL_SECTIONS` calls and
/// `at_a_glance` last (`rust/insights_narrative.rs`). Each body is a distinct
/// needle so the report can be searched for every one of them, whichever
/// section the connection race attached it to.
const NARRATIVE_BODIES: [&str; 8] = [
    "PROJECT-AREAS-BODY you shipped the demo.",
    "INTERACTION-STYLE-BODY you iterate quickly.",
    "WHAT-WORKS-BODY a clean build every time.",
    "FRICTION-BODY the parser fought back.",
    "SUGGESTIONS-BODY try worktrees.",
    "ON-THE-HORIZON-BODY parallel agents.",
    "FUN-ENDING-BODY the tests went green at midnight.",
    "AT-A-GLANCE-BODY you build and test in tight loops.",
];

fn reply(content: &str) -> String {
    json!({"choices":[{"message":{"content": content},"finish_reason":"stop"}]}).to_string()
}

fn narrative_replies() -> Vec<String> {
    NARRATIVE_BODIES.iter().map(|body| reply(body)).collect()
}

/// One facet record in the shape `saveFacets` writes to
/// `<usage-data>/facets/<session_id>.json`. `session_id` is required: the cached
/// read deserializes straight into the typed facet record, so a file without it
/// is a cache miss and the session is extracted again.
fn facet_json(session_id: &str, goal: &str, summary: &str, category: &str) -> Value {
    let mut goal_categories = serde_json::Map::new();
    goal_categories.insert(category.to_owned(), json!(1));
    let mut satisfaction = serde_json::Map::new();
    satisfaction.insert("satisfied".to_owned(), json!(2));
    let mut friction = serde_json::Map::new();
    friction.insert("tool_failure".to_owned(), json!(1));
    json!({
        "session_id": session_id,
        "underlying_goal": goal,
        "goal_categories": goal_categories,
        "outcome": "fully_achieved",
        "user_satisfaction_counts": satisfaction,
        "claude_helpfulness": "very_helpful",
        "session_type": "multi_task",
        "friction_counts": friction,
        "friction_detail": "",
        "primary_success": "correct_code_edits",
        "brief_summary": summary,
        "user_instructions_to_claude": ["always run the fixture tests"],
    })
}

/// Two facet replies and then the eight narrative ones. Which session receives
/// which facet reply is up to the worker race — the parser stamps the
/// *requesting* session id — so the cache is asserted by content, not position.
fn generation_replies() -> Vec<String> {
    let mut replies = vec![
        reply(
            &facet_json(
                SESSION_TWO,
                "fix the parser",
                "You fixed the parser.",
                "fix_bug",
            )
            .to_string(),
        ),
        reply(
            &facet_json(
                SESSION_ONE,
                "ship the demo",
                "You shipped the demo.",
                "build",
            )
            .to_string(),
        ),
    ];
    replies.extend(narrative_replies());
    replies
}

fn report_path(root: &Path) -> PathBuf {
    root.join("legacy").join("usage-data").join("report.html")
}

/// The `GeneratedReport::user_message` block `main.rs` prints (`rust/insights.rs`).
fn assert_user_message(stdout: &str, html: &Path) {
    assert!(
        stdout.contains(&format!(
            "Your shareable insights report is ready:\nfile://{}",
            html.display()
        )),
        "stdout={stdout}"
    );
    assert!(
        stdout.contains("Want to dig into any section or try one of the suggestions?"),
        "stdout={stdout}"
    );
}

/// The full provider-backed run: two uncached sessions make one facet call each,
/// the eight narrative calls run against the aggregate, both successful facet
/// replies are cached, and the report is written where stdout points.
#[test]
fn insights_generates_facets_narratives_and_the_report() {
    let home = fixture();
    let root = fixture_root(&home);
    let (url, requests, handle) = provider(generation_replies());
    let output = run(&root, &url, &["-p", "/insights"]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let received = requests
        .recv_timeout(Duration::from_secs(30))
        .expect("the command never reached the provider");
    handle.join().unwrap();

    // Two facet extractions and eight narrative calls. Both phases are
    // concurrent (`insights.ts:2952-2970`, `:1668-1672`), so partition by
    // content instead of by position.
    assert_eq!(received.len(), 10, "requests={received:?}");
    let mut facet_prompts = 0;
    let mut narrative_prompts = 0;
    let mut extracted = std::collections::BTreeSet::new();
    for request in &received {
        let prompt = prompt_text(request);
        if prompt.contains("extract structured facets") {
            facet_prompts += 1;
            assert!(
                prompt.contains("RESPOND WITH ONLY A VALID JSON OBJECT"),
                "{prompt}"
            );
            for session in [SESSION_ONE, SESSION_TWO] {
                if prompt.contains(&format!("Session: {}", &session[..8])) {
                    extracted.insert(session);
                }
            }
        } else {
            narrative_prompts += 1;
        }
    }
    assert_eq!(facet_prompts, 2, "requests={received:?}");
    assert_eq!(narrative_prompts, 8, "requests={received:?}");
    assert_eq!(
        extracted.len(),
        2,
        "each uncached session is extracted once: {extracted:?}"
    );

    // Each successful extraction is cached under `usage-data/facets`.
    let facets = root.join("legacy").join("usage-data").join("facets");
    let mut cached = String::new();
    for session in [SESSION_ONE, SESSION_TWO] {
        let path = facets.join(format!("{session}.json"));
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("missing facet cache {}: {error}", path.display()));
        assert!(text.contains("\"brief_summary\""), "{text}");
        cached.push_str(&text);
    }
    assert!(cached.contains("You shipped the demo."), "{cached}");
    assert!(cached.contains("You fixed the parser."), "{cached}");

    // The report is overwritten with the narrative bodies, not the DECOY
    // session that lives in the process home.
    let html = report_path(&root);
    let written = fs::read_to_string(&html).expect("report.html was not written");
    assert!(written.contains("Claude Code Insights"), "{written}");
    for body in NARRATIVE_BODIES {
        assert!(
            written.contains(body),
            "report is missing {body:?}: {written}"
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_user_message(&stdout, &html);
    assert!(!stdout.contains("DECOY"), "{stdout}");
    assert!(!written.contains("DECOY"), "{written}");
}

/// Warm facet cache: neither session needs an extraction call, so the run costs
/// exactly the eight narrative requests, and the cache files are read-only.
#[test]
fn insights_reuses_cached_facets_without_extracting() {
    let home = fixture();
    let root = fixture_root(&home);
    let facets = root.join("legacy").join("usage-data").join("facets");
    fs::create_dir_all(&facets).unwrap();
    for value in [
        facet_json(
            SESSION_ONE,
            "ship the demo",
            "You shipped the demo.",
            "build",
        ),
        facet_json(
            SESSION_TWO,
            "fix the parser",
            "You fixed the parser.",
            "fix_bug",
        ),
    ] {
        let session = value["session_id"].as_str().unwrap().to_owned();
        fs::write(facets.join(format!("{session}.json")), value.to_string()).unwrap();
    }
    let read_caches = || {
        [SESSION_ONE, SESSION_TWO]
            .map(|session| fs::read_to_string(facets.join(format!("{session}.json"))).unwrap())
    };
    let before = read_caches();

    let (url, requests, handle) = provider(narrative_replies());
    let output = run(&root, &url, &["-p", "/insights"]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let received = requests
        .recv_timeout(Duration::from_secs(30))
        .expect("the command never reached the provider");
    handle.join().unwrap();

    // Both sessions were warm, so the facet phase issues no request at all.
    assert_eq!(received.len(), 8, "requests={received:?}");
    let prompts = received.iter().map(prompt_text).collect::<Vec<_>>();
    // `RESPOND WITH ONLY A VALID JSON OBJECT` is not a discriminator: every
    // narrative template carries it too. The cached summaries are: they prove
    // the cache was consumed instead of re-extracted.
    for prompt in &prompts {
        assert!(!prompt.contains("extract structured facets"), "{prompt}");
        assert!(prompt.contains("You shipped the demo."), "{prompt}");
        assert!(prompt.contains("You fixed the parser."), "{prompt}");
    }
    // Seven sections plus `at_a_glance`, each prompt exactly once, in any
    // accept order.
    for needle in [
        "identify project areas",
        "describe the user's interaction style",
        "identify what's working well",
        "identify friction points",
        "suggest improvements",
        "identify future opportunities",
        "find a memorable moment",
        "\"At a Glance\" summary",
    ] {
        assert_eq!(
            prompts
                .iter()
                .filter(|prompt| prompt.contains(needle))
                .count(),
            1,
            "missing {needle}: {prompts:?}"
        );
    }

    assert_eq!(
        read_caches(),
        before,
        "the facet cache must be read, never rewritten"
    );

    let html = report_path(&root);
    let written = fs::read_to_string(&html).expect("report.html was not written");
    for body in NARRATIVE_BODIES {
        assert!(
            written.contains(body),
            "report is missing {body:?}: {written}"
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_user_message(&stdout, &html);
    assert!(!stdout.contains("DECOY"), "{stdout}");
}

/// An empty home has no substantive sessions, so the facet phase is silent, but
/// the eight narrative calls still run and the report is still written.
#[test]
fn insights_with_an_empty_home_still_generates_the_report() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let (url, requests, handle) = provider(narrative_replies());
    let output = run(root, &url, &["-p", "/insights"]);
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let received = requests
        .recv_timeout(Duration::from_secs(30))
        .expect("the command never reached the provider");
    handle.join().unwrap();

    assert_eq!(received.len(), 8, "requests={received:?}");
    for request in &received {
        assert!(
            !prompt_text(request).contains("extract structured facets"),
            "an empty home must not spend a facet extraction call"
        );
    }

    let html = report_path(root);
    let written = fs::read_to_string(&html).expect("report.html was not written");
    assert!(written.contains("Claude Code Insights"), "{written}");
    for body in NARRATIVE_BODIES {
        assert!(
            written.contains(body),
            "report is missing {body:?}: {written}"
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_user_message(&stdout, &html);
    assert!(
        !stdout.contains("No substantive sessions found"),
        "{stdout}"
    );
}

/// A regular file where `usage-data` belongs makes the legacy report directory
/// unusable; the run still writes the report, under `<temp>/codeness-usage-data`,
/// and stdout points there. The blocked path stays untouched.
#[test]
fn insights_falls_back_to_a_writable_report_dir_when_usage_data_is_blocked() {
    let home = fixture();
    let root = fixture_root(&home);
    let blocked = root.join("legacy").join("usage-data");
    fs::write(&blocked, "not a directory").unwrap();
    // Pin the process temp dir so the fallback tree is observable.
    let temp = root.join("tmp");
    fs::create_dir_all(&temp).unwrap();
    let temp_value = temp.to_string_lossy().into_owned();
    let temp_ref: &str = &temp_value;

    let (url, requests, handle) = provider(generation_replies());
    let output = run_with_env(
        &root,
        &url,
        &["-p", "/insights"],
        &[("TMP", temp_ref), ("TEMP", temp_ref), ("TMPDIR", temp_ref)],
    );
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let received = requests
        .recv_timeout(Duration::from_secs(30))
        .expect("the command never reached the provider");
    handle.join().unwrap();
    assert_eq!(received.len(), 10, "requests={received:?}");

    let fallback = temp.join("codeness-usage-data");
    let html = fallback.join("report.html");
    let written = fs::read_to_string(&html).expect("the fallback report.html was not written");
    assert!(written.contains("Claude Code Insights"), "{written}");
    for body in NARRATIVE_BODIES {
        assert!(
            written.contains(body),
            "report is missing {body:?}: {written}"
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_user_message(&stdout, &html);
    assert!(stdout.contains("codeness-usage-data"), "{stdout}");
    // The blocked path is left alone instead of removed or overwritten.
    assert!(blocked.is_file(), "the blocked path was replaced");
    assert_eq!(fs::read_to_string(&blocked).unwrap(), "not a directory");
}
