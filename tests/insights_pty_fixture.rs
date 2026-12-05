//! `/insights` end to end inside a REAL pseudo-console (ConPTY).
//!
//! `tests/insights_fixture.rs` pins the command against piped stdio: exit
//! status, request counts, cached facets and `report.html`. What it cannot
//! observe is the terminal class the shipped CLI actually runs in. This
//! fixture closes that gap for the whole chain — a real `codeness` child on a
//! ConPTY, a loopback OpenAI-shaped provider, one substantive legacy session, a
//! facet extraction, the eight narrative calls, the report write, and the
//! user-facing `<message>` relayed back through the console:
//!
//! 1. A legacy transcript with two human user turns five minutes apart is
//!    written under `<CLAUDE_CONFIG_DIR>/projects`. `load_sessions` reads the
//!    duration from those timestamps (`rust/insights.rs:973-1003`) and keeps
//!    the session because it has `>= 2` user messages and `>= 1` minute
//!    (`:294`), so no cached facet exists and the facet phase spends exactly
//!    one model call.
//! 2. The mock provider serves exactly nine replies in dispatch order: one
//!    valid facet JSON, the seven `PARALLEL_SECTIONS` bodies, then
//!    `at_a_glance` (`rust/insights_narrative.rs`). Nine replies is also the
//!    assertion: a surplus reply would leave the provider thread waiting, and a
//!    short run would leave the last reply unserved.
//! 3. `codeness --api-format openai --base-url <loopback> --model fixture -p
//!    /insights` runs under [`PtySession`], with a complete environment block
//!    rather than an overlay: every credential, provider-endpoint, proxy and
//!    config-home variable is REMOVED from the inherited environment and
//!    replaced with the fixture's own values. `CODENESS_CONFIG_DIR` and
//!    `CLAUDE_CONFIG_DIR` name the same scratch directory on purpose —
//!    `session::legacy_config_home()` follows the legacy variable, and pointing
//!    both at one tree lets the report-path assertion be written the way the
//!    plan states it (`<config>/usage-data/report.html`). Auto-memory is
//!    disabled (`CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`): it refuses to initialise
//!    when its directory lands inside the legacy home (`rust/prompt_memory.rs`
//!    `ensure_memory_directory`), which is this shared-tree layout, and it has
//!    nothing to do with the insights claim.
//! 4. Assertions: exit code 0; the console carries the exact
//!    `Your shareable insights report is ready:` line and a `file://…report.html`
//!    line; `<config>/usage-data/report.html` exists and contains
//!    `Claude Code Insights` plus every narrative body; the facet cache file
//!    for the session exists and carries the extraction's summary.
//!
//! ## Skip policy
//!
//! ConPTY is a Windows 10 1809+ facility and the colour ladder this tree pins
//! against treats build 14931 as the documented floor (`rust/tty/colour.rs`).
//! A host below that floor, a host where `ver` cannot be read, or a host where
//! a `cmd.exe` probe writes nothing through `CreatePseudoConsole` does not
//! exercise the claim this file makes, so the test prints the reason and
//! returns instead of asserting against a stream that was never relayed. That
//! is an explicit skip, not a green: the skip only fires on evidence that the
//! console is absent or too old, and it never masks a failure of the child
//! (the probe proves the relay works before the real run starts). Run with
//! `--nocapture` to see the reason.
//!
//! Only one `#[test]` lives here; the `#[path = "../rust/pty.rs"]` module below
//! also carries that module's unit tests into this binary, exactly as
//! `tests/tty_color_pty_fixture.rs` does, so `cargo test --test
//! insights_pty_fixture` reports those on top of this one.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "support/pty_lifecycle.rs"]
mod lifecycle;
#[path = "../rust/pty.rs"]
mod pty;

use pty::{PtySession, PtySize};

/// The one substantive session. The stem must be a legacy UUID: `discover`
/// keeps only `<uuid>.jsonl` (`rust/session_jsonl.rs:3655`).
const SESSION_ID: &str = "33333333-3333-4333-8333-333333333333";

/// The facet summary, searchable in both the cache file and the report.
const FACET_SUMMARY: &str = "You wired the insights PTY fixture end to end.";

/// The eight narrative replies `/insights` consumes after the facet phase, in
/// dispatch order: seven `PARALLEL_SECTIONS` bodies, then `at_a_glance`
/// (`rust/insights_narrative.rs`). Each body is a distinct needle, so the
/// report can be searched for every one of them.
const NARRATIVE_BODIES: [&str; 8] = [
    "PTY-PROJECT-AREAS-BODY you shipped the demo.",
    "PTY-INTERACTION-STYLE-BODY you iterate quickly.",
    "PTY-WHAT-WORKS-BODY a clean build every time.",
    "PTY-FRICTION-BODY the parser fought back.",
    "PTY-SUGGESTIONS-BODY try worktrees.",
    "PTY-ON-THE-HORIZON-BODY parallel agents.",
    "PTY-FUN-ENDING-BODY the tests went green at midnight.",
    "PTY-AT-A-GLANCE-BODY you build and test in tight loops.",
];

/// Variables the child must not inherit: any credential, provider endpoint,
/// proxy, config home or harness knob that could redirect this run away from
/// the loopback mock or into the operator's real home. Every key pushed by
/// [`isolated_env`] is also filtered here so `CreateProcessW` never sees the
/// same name twice (it resolves duplicates ambiguously).
const REMOVED_KEYS: &[&str] = &[
    "CODENESS_CONFIG_DIR",
    "CLAUDE_CONFIG_DIR",
    "HOME",
    "USERPROFILE",
    "CODENESS_API_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CODENESS_BASE_URL",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "GEMINI_API_KEY",
    "GEMINI_BASE_URL",
    "DOGE_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "USER_TYPE",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_MAX_RETRIES",
    "CODENESS_MAX_RETRIES",
    "API_TIMEOUT_MS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "NODE_ENV",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
    "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
];

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codeness"))
}

/// Scratch under the crate's own `target/`, the convention the other PTY
/// fixtures use (this host denies `tempfile::tempdir()` under `%TEMP%`).
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-insights-pty")
        .join(tag);
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// MSVCRT command-line quoting, so one argv element survives `CreateProcessW`.
fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else if ch == '"' {
            out.push_str(&"\\".repeat(slashes * 2 + 1));
            out.push('"');
            slashes = 0;
        } else {
            out.push_str(&"\\".repeat(slashes));
            out.push(ch);
            slashes = 0;
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

fn command_line(args: &[&str]) -> String {
    args.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The child's complete environment: the parent's minus [`REMOVED_KEYS`], plus
/// the isolated home/config tree and the fixture's provider settings.
fn isolated_env(
    config: &Path,
    home: &Path,
    base_url: &str,
    extra: &[(&str, &str)],
) -> Option<Vec<u16>> {
    let mut pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| !REMOVED_KEYS.contains(&key.as_str()))
        .collect();
    let config = config.to_string_lossy().into_owned();
    let home = home.to_string_lossy().into_owned();
    for (key, value) in [
        ("CODENESS_CONFIG_DIR", config.clone()),
        ("CLAUDE_CONFIG_DIR", config),
        ("HOME", home.clone()),
        ("USERPROFILE", home),
        ("CODENESS_API_KEY", "fixture-key".to_string()),
        ("CODENESS_MAX_RETRIES", "0".to_string()),
        ("API_TIMEOUT_MS", "30000".to_string()),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
        // `prompt_memory::ensure_memory_directory` refuses to run when the
        // auto-memory directory would sit inside the legacy home, which is
        // exactly the layout below (one tree for both config variables). The
        // memory store is irrelevant to `/insights`, so disable it rather than
        // split the config home and lose the report path the plan names.
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1".to_string()),
        ("NO_PROXY", "127.0.0.1,localhost".to_string()),
        ("CODENESS_BASE_URL", base_url.to_string()),
    ] {
        pairs.push((key.to_string(), value));
    }
    for (name, value) in extra {
        pairs.retain(|(existing, _)| existing != name);
        pairs.push(((*name).to_owned(), (*value).to_owned()));
    }
    pty::build_env_block(&pairs)
}

/// Escaped rendering, so a failure message carries the bytes verbatim.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &byte in bytes {
        match byte {
            0x1b => out.push_str("\\x1b"),
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out
}

fn sample(bytes: &[u8]) -> String {
    let escaped = escape(bytes);
    let chars: Vec<char> = escaped.chars().collect();
    if chars.len() <= 600 {
        return escaped;
    }
    let head: String = chars[..300].iter().collect();
    let tail: String = chars[chars.len() - 300..].iter().collect();
    format!("{head} … {tail}")
}

/// The console stream with its control sequences removed and CRLF folded, so
/// text assertions survive ConPTY's own cursor/OSC traffic.
fn plain_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            // CSI: `ESC [` … final byte in `@`..=`~`.
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: `ESC ]` … BEL or ST.
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out.replace("\r\n", "\n").replace('\r', "\n")
}

/// Three components parsed from `cmd /c ver`, which prints
/// `Microsoft Windows [Version 10.0.26200.8246]` (the bracket wording is
/// localised, the dotted triple is not).
fn windows_build() -> Option<u32> {
    let output = Command::new("cmd.exe")
        .args(["/D", "/S", "/C", "ver"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    for token in text.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        let parts: Vec<&str> = token.split('.').filter(|part| !part.is_empty()).collect();
        if parts.len() < 3 {
            continue;
        }
        let (Ok(major), Ok(build)) = (parts[0].parse::<u32>(), parts[2].parse::<u32>()) else {
            continue;
        };
        if major >= 10 {
            return Some(build);
        }
    }
    None
}

/// `None` when a pseudo-console child can relay output on this host; otherwise
/// the reason to skip. The probe is the real gate: the build number alone only
/// says the API should exist.
fn conpty_unavailable_reason(cwd: &Path) -> Option<String> {
    match windows_build() {
        None => return Some("could not read the Windows build from `cmd /c ver`".to_string()),
        Some(build) if build < 14_931 => {
            return Some(format!(
                "Windows build {build} is below the documented ConPTY floor 14931"
            ));
        }
        Some(_) => {}
    }
    let command = command_line(&["cmd.exe", "/D", "/S", "/C", "echo insights-pty-probe"]);
    let mut session = match PtySession::spawn(&command, cwd, PtySize::new(80, 24).expect("80x24")) {
        Ok(session) => session,
        Err(error) => {
            return Some(format!(
                "CreatePseudoConsole child failed to spawn: {error}"
            ));
        }
    };
    let outcome = session.read_until_exit(Duration::from_secs(30));
    session.terminate();
    match outcome {
        Err(error) => Some(format!("the pseudo-console probe never exited: {error}")),
        Ok((bytes, code)) if code != 0 => Some(format!("the pseudo-console probe exited {code}")),
        Ok((bytes, _)) if !plain_text(&bytes).contains("insights-pty-probe") => Some(format!(
            "the pseudo-console probe relayed no marker ({} bytes)",
            bytes.len()
        )),
        Ok(_) => None,
    }
}

/// Serves one canned OpenAI-format completion per accepted connection and
/// records every request body. Same shape as `tests/insights_fixture.rs`;
/// Cargo compiles each integration file as its own binary, so the helper is
/// repeated per file.
fn provider(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(20);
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
                .set_read_timeout(Some(Duration::from_secs(10)))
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

fn entry(kind: &str, uuid: &str, timestamp: &str, message: serde_json::Value) -> String {
    format!(
        "{{\"type\":\"{kind}\",\"uuid\":\"{uuid}\",\"sessionId\":\"{SESSION_ID}\",\"cwd\":\"C:/work/insights-pty\",\"timestamp\":\"{timestamp}\",\"message\":{message}}}"
    )
}

/// One substantive legacy session: two human turns five minutes apart, with the
/// assistant/tool traffic in between that a real transcript carries.
fn write_session(projects: &Path) {
    let contents = [
        entry(
            "user",
            "p1",
            "2026-11-01T10:00:00.000Z",
            json!({"content": "Wire the insights PTY fixture"}),
        ),
        entry(
            "assistant",
            "p2",
            "2026-11-01T10:00:10.000Z",
            json!({
                "usage": {"input_tokens": 40, "output_tokens": 10},
                "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "git commit -m fixture"}}]
            }),
        ),
        entry(
            "user",
            "p3",
            "2026-11-01T10:05:00.000Z",
            json!({"content": "Run the full fixture suite"}),
        ),
        entry(
            "assistant",
            "p4",
            "2026-11-01T10:05:10.000Z",
            json!({
                "content": [{"type": "tool_use", "id": "t2", "name": "Write", "input": {"file_path": "tests/insights_pty_fixture.rs", "content": "one\ntwo"}}]
            }),
        ),
    ]
    .join("\n");
    let directory = projects.join("demo");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(format!("{SESSION_ID}.jsonl")), contents).unwrap();
}

/// One facet record in the shape `saveFacets` writes. `session_id` is required:
/// the cached read deserializes straight into the typed record, so a file
/// without it is a cache miss.
fn facet_json() -> Value {
    let mut goal_categories = serde_json::Map::new();
    goal_categories.insert("build".to_owned(), json!(1));
    let mut satisfaction = serde_json::Map::new();
    satisfaction.insert("satisfied".to_owned(), json!(2));
    let mut friction = serde_json::Map::new();
    friction.insert("tool_failure".to_owned(), json!(1));
    json!({
        "session_id": SESSION_ID,
        "underlying_goal": "wire the insights pty fixture",
        "goal_categories": goal_categories,
        "outcome": "fully_achieved",
        "user_satisfaction_counts": satisfaction,
        "claude_helpfulness": "very_helpful",
        "session_type": "multi_task",
        "friction_counts": friction,
        "friction_detail": "",
        "primary_success": "correct_code_edits",
        "brief_summary": FACET_SUMMARY,
        "user_instructions_to_claude": ["always run the fixture tests"],
    })
}

fn reply(content: &str) -> String {
    json!({"choices":[{"message":{"content": content},"finish_reason":"stop"}]}).to_string()
}

/// Exactly nine replies: the one facet extraction, then the seven narrative
/// sections, then `at_a_glance`.
fn generation_replies() -> Vec<String> {
    let mut replies = vec![reply(&facet_json().to_string())];
    replies.extend(NARRATIVE_BODIES.iter().map(|body| reply(body)));
    replies
}

/// Every string the model receives, joined. The `/insights` prompt is the user
/// turn; the system prompt rides along and cannot satisfy these needles alone.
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

#[test]
fn insights_generates_the_report_through_a_real_conpty() {
    let cwd = scratch("cwd");
    let config = scratch("config");
    let home = scratch("home");

    if let Some(reason) = conpty_unavailable_reason(&cwd) {
        eprintln!("SKIP insights_pty_fixture: {reason}");
        return;
    }

    write_session(&config.join("projects"));

    let (url, requests, handle) = provider(generation_replies());
    let env_block = isolated_env(&config, &home, &url, &[]);
    let binary = binary();
    let binary_arg = binary.to_string_lossy();
    let command = command_line(&[
        binary_arg.as_ref(),
        "--api-format",
        "openai",
        "--base-url",
        &url,
        "--model",
        "fixture",
        "-p",
        "/insights",
    ]);
    let mut session = PtySession::spawn_with_env(
        &command,
        &cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block.as_deref(),
    )
    .expect("a pseudo-console child must spawn");

    let (mut bytes, code) = session
        .read_until_exit(Duration::from_secs(120))
        .expect("`/insights` must exit inside the timeout");
    // ConPTY can publish the final console flush a few milliseconds after the
    // process exit, so the peek-gated drain inside `read_until_exit` may see an
    // empty pipe and return early. Give the console one short settle window and
    // drain again; the child is already gone, so this cannot hide a hang.
    thread::sleep(Duration::from_millis(200));
    let mut extra = [0u8; 8192];
    while session.output_available().unwrap_or(0) > 0 {
        match session.read_output(&mut extra) {
            Ok(0) | Err(_) => break,
            Ok(n) => bytes.extend_from_slice(&extra[..n]),
        }
    }
    session.terminate();

    // The exit code comes first: a child that died before the provider was
    // reached must report its relayed output, not the mock's accept timeout.
    assert_eq!(
        code,
        0,
        "`/insights` must exit 0 through a console; relayed={}",
        sample(&bytes)
    );

    let received = requests
        .recv_timeout(Duration::from_secs(45))
        .unwrap_or_else(|error| {
            panic!(
                "the PTY child never reached the provider ({error}); relayed={}",
                sample(&bytes)
            )
        });
    handle.join().expect("the mock provider served every reply");

    // The provider saw the exact nine calls the plan promises: one extraction
    // for the uncached session, seven sections, `at_a_glance` last.
    assert_eq!(received.len(), 9, "requests={received:?}");
    let facet_prompt = prompt_text(&received[0]);
    assert!(
        facet_prompt.contains("extract structured facets"),
        "{facet_prompt}"
    );
    for request in &received[1..] {
        assert!(
            !prompt_text(request).contains("extract structured facets"),
            "a facet prompt arrived after the extraction phase"
        );
    }
    let first_narrative = prompt_text(&received[1]);
    assert!(
        first_narrative.contains(FACET_SUMMARY),
        "the extraction must feed the narrative prompts: {first_narrative}"
    );
    let last_prompt = prompt_text(&received[8]);
    assert!(
        last_prompt.contains("At a Glance"),
        "`at_a_glance` must be the last call: {last_prompt}"
    );

    // The user-facing `<message>` block: the heading and a file:// line naming
    // report.html. ConPTY wraps at 120 columns and inserts its own cursor
    // sequences, so the two are asserted as fragments and on one plain line
    // rather than as one contiguous raw byte run.
    let painted = plain_text(&bytes);
    assert!(
        painted.contains("Your shareable insights report is ready:"),
        "the report heading never reached the console; relayed={}",
        sample(&bytes)
    );
    let url_line = painted
        .lines()
        .find(|line| line.contains("file://") && line.contains("report.html"))
        .unwrap_or_else(|| {
            panic!(
                "no `file://…report.html` line was painted; relayed={}",
                sample(&bytes)
            )
        });
    assert!(
        url_line.contains("usage-data"),
        "the painted URL must point into usage-data: {url_line:?}"
    );
    assert!(
        !painted.contains("No substantive sessions found"),
        "the fixture session must be substantive; relayed={}",
        sample(&bytes)
    );

    // The artifact on disk: the full narrative report, not the provider-free
    // aggregate fallback (which carries no narrative bodies).
    let usage_data = config.join("usage-data");
    let html = usage_data.join("report.html");
    let written = fs::read_to_string(&html)
        .unwrap_or_else(|error| panic!("missing {}: {error}", html.display()));
    assert!(written.contains("Claude Code Insights"), "{written}");
    for body in NARRATIVE_BODIES {
        assert!(
            written.contains(body),
            "report is missing {body:?}: {written}"
        );
    }

    // The facet cache is what a second run would reuse; its presence proves the
    // extraction reply was validated and saved rather than dropped.
    let facet_cache = usage_data.join("facets").join(format!("{SESSION_ID}.json"));
    let cached = fs::read_to_string(&facet_cache)
        .unwrap_or_else(|error| panic!("missing {}: {error}", facet_cache.display()));
    assert!(cached.contains("\"brief_summary\""), "{cached}");
    assert!(cached.contains(FACET_SUMMARY), "{cached}");
}
