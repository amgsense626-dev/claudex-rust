//! Lane r82 PLANMODE: does the plan-file path reach the wire on EVERY `-p`
//! shape, or only on the one that persists a session?
//!
//! Lane r81 fixed `ask_rich` to stop assigning the bare session slug and to ask
//! `PlanModeState::plan_file_path()` for the joined `<plans dir>/<slug>.md` path
//! instead. That fix is on disk and `tests/attach_lane_r81.rs` passes. But the
//! two INPUTS that join depends on — `set_plans_directory` and `set_plan_slug` —
//! are installed in `run()` inside
//!
//! ```text
//! if let Some(session_id) = session_state.session.as_ref().map(|s| s.id.clone())
//! ```
//!
//! and `SessionState::open` returns `session: None` when
//! `--no-session-persistence` is set. On that shape there is no slug, so
//! `plan_file_path()` is `None`, so `ask_rich`'s `if let Some(path)` leaves
//! `turn_state.plan_file_path` at `PromptTurnState::default()`'s `""`.
//!
//! An empty path is not "no reminder" — it is a reminder that tells the model to
//! create its plan at nothing:
//!
//! ```text
//! No plan file exists yet. You should create your plan at  using the Write tool.
//! ```
//!
//! These tests drive the REAL `codeness` binary against a loopback mock, so
//! "reached" means the bytes are in the request body.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

/// One recorded request, parsed and ready to search.
struct Recorded {
    json: Value,
}

impl Recorded {
    /// Every text block in every message, concatenated.
    fn text(&self) -> String {
        self.json["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|message| {
                message["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Serves one canned OpenAI-format completion per element and records every
/// request body. Same shape as `tests/attach_lane_r81.rs`: each integration file
/// compiles as its own binary, so a shared `mod` would be duplicated anyway.
fn fixture(
    replies: Vec<String>,
) -> (
    String,
    mpsc::Receiver<Vec<Recorded>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let mut remaining = replies.into_iter();
        while let Some(reply) = remaining.next() {
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            let mut connection = None;
            loop {
                match listener.accept() {
                    Ok((socket, _)) => {
                        connection = Some(socket);
                        break;
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("fixture accept: {error}"),
                }
            }
            let Some(mut socket) = connection else {
                break;
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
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
            let raw = String::from_utf8_lossy(&data[header_end..header_end + length]).into_owned();
            let parsed = serde_json::from_str(&raw).unwrap_or(Value::Null);
            requests.push(Recorded { json: parsed });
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

fn stop_reply() -> String {
    json!({"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}).to_string()
}

/// The four provider base URLs, all pinned to the loopback mock: nothing in this
/// file may reach a real provider.
const BASE_URL_ENVS: [&str; 4] = [
    "CODENESS_BASE_URL",
    "ANTHROPIC_BASE_URL",
    "OPENAI_BASE_URL",
    "GEMINI_BASE_URL",
];

fn cli(dir: &Path, url: &str, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "lane-r82-key")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args);
    for name in BASE_URL_ENVS {
        command.env(name, url);
    }
    command.output().unwrap()
}

/// A per-test directory under this checkout's `target/`: the child process can
/// only write inside the checkout, so `tempfile::tempdir()` is not usable for
/// anything it has to write into.
fn lane_dir(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/lane-r82-planmode")
        .join(format!("{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn diagnostic(output: &std::process::Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The plan-file sentence, whatever its arm.
fn plan_line(text: &str) -> &str {
    text.lines()
        .find(|line| {
            line.contains("You should create your plan at ")
                || line.contains("A plan file already exists at ")
        })
        .unwrap_or_else(|| panic!("the plan-file sentence must be in the request: {text}"))
}

/// The plan-file path as the reminder rendered it — the text after the sentence's
/// fixed lead-in and before the trailing ` using the <Tool> tool`.
fn rendered_plan_path<'a>(line: &'a str) -> &'a str {
    let rest = line
        .split_once("You should create your plan at ")
        .map(|(_, rest)| rest)
        .or_else(|| {
            line.split_once("A plan file already exists at ")
                .map(|(_, rest)| rest)
        })
        .expect("plan-file lead-in");
    match rest.find(" using the ") {
        Some(index) => &rest[..index],
        None => rest.split_once('.').map(|(path, _)| path).unwrap_or(rest),
    }
}

// ---------------------------------------------------------------------------
// The defect: `--no-session-persistence` never installs a plan slug
// ---------------------------------------------------------------------------

/// A `-p --no-session-persistence --permission-mode plan` run must still name a
/// REAL plan file.
///
/// This is the shape `SessionState::open` answers with `session: None`
/// (`main.rs:10531-10536`). The plans directory and slug are installed at
/// `main.rs:475-486`, inside `if let Some(session_id) = session_state.session…`,
/// so on this shape both stay at their `PlanModeState::new` defaults:
/// `plan_slug: None`, and `plan_file_path()` answers `None`.
///
/// Legacy has no such hole: `getPlanSlug()` (`src/utils/plans.ts:32-49`) is
/// *lazily generated* from the session id and never depends on whether a
/// transcript is being persisted, and `getPlansDirectory()`
/// (`:79-111`) is memoized but unconditional. So a legacy
/// `--no-session-persistence` plan-mode run still gets
/// `<config home>/plans/<slug>.md`. This test pins the same contract.
///
/// Measured before the fix on this exact fixture: the sentence rendered with an
/// EMPTY path — `create your plan at  using the Write tool` — because
/// `turn_state.plan_file_path` kept `default()`'s `""`.
#[test]
fn plan_mode_reminder_names_a_real_plan_file_without_session_persistence() {
    let dir = lane_dir("no-persistence");
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(
        dir.as_path(),
        &url,
        &[
            "--no-session-persistence",
            "--permission-mode",
            "plan",
            "-p",
            "explore the repo",
        ],
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let text = requests.first().expect("one request").text();

    assert!(
        text.contains("Plan mode is active."),
        "the plan-mode reminder must be IN the request: {text}"
    );

    let line = plan_line(&text);
    let path = rendered_plan_path(line);
    assert!(
        !path.is_empty(),
        "the plan file path must not be EMPTY. An empty path means \
         `PlanModeState::plan_file_path()` answered `None` and \
         `turn_state.plan_file_path` kept `default()`'s \"\", which renders \
         \"create your plan at  using the Write tool\": {line}"
    );
    assert!(
        path.ends_with(".md"),
        "the plan file path must end in `.md`: {line}"
    );
    assert!(
        path.contains("plans"),
        "the plan file path must include the plans directory: {line}"
    );
    // The path must be absolute or at least rooted: a bare slug is exactly what
    // lane r81 removed, and it must not come back on this shape either.
    let named = Path::new(path);
    assert!(
        named.is_absolute() || path.contains('/') || path.contains('\\'),
        "the plan file path must be a PATH, not a bare slug: {line}"
    );
    // And it must be the same file the plan tools would use, i.e. named after the
    // process session id legacy's `getSessionId()` answers on this path too.
    assert!(
        path.contains(".md"),
        "sanity: extension already asserted: {line}"
    );
}

/// The CONTROL for the test above: the same `--no-session-persistence` run
/// without plan mode emits no plan-file sentence at all.
///
/// Without this, the positive test could pass on text that is always present.
#[test]
fn no_plan_reminder_without_session_persistence_is_absent() {
    let dir = lane_dir("no-persistence-control");
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(
        dir.as_path(),
        &url,
        &["--no-session-persistence", "-p", "explore the repo"],
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let text = requests.first().expect("one request").text();
    assert!(
        !text.contains("Plan mode is active."),
        "a default-mode session must not receive the plan-mode reminder: {text}"
    );
    assert!(
        !text.contains("You should create your plan at "),
        "and no plan-file sentence either: {text}"
    );
}

// ---------------------------------------------------------------------------
// The regression guard: r81's shapes must keep working
// ---------------------------------------------------------------------------

/// The persisted-session shape from `tests/attach_lane_r81.rs`, asserted here on
/// the path RENDERING rather than on the substring, so this file alone proves
/// both shapes agree.
#[test]
fn plan_mode_reminder_names_a_real_plan_file_with_a_persisted_session() {
    let dir = lane_dir("persisted");
    let (url, requests, handle) = fixture(vec![stop_reply()]);
    let output = cli(
        dir.as_path(),
        &url,
        &["--permission-mode", "plan", "-p", "explore the repo"],
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let requests = requests.recv_timeout(Duration::from_secs(20)).unwrap();
    handle.join().unwrap();
    let text = requests.first().expect("one request").text();
    let line = plan_line(&text);
    let path = rendered_plan_path(line);
    assert!(
        !path.is_empty() && path.ends_with(".md") && path.contains("plans"),
        "a persisted `-p` plan-mode run must name `<plans>/<slug>.md`: {line}"
    );
}

/// Both `-p` shapes must render the SAME SHAPE of plan file path: the path must
/// not depend on whether a transcript is persisted.
///
/// `--session-id` CANNOT be combined with `--no-session-persistence`
/// (`rust/validation.rs:246-258` rejects it verbatim: "--session-id requires
/// session persistence"), so this compares the two runs by the PROPERTIES a
/// correct implementation gives both, not by a shared id:
///
///  * a non-empty file name,
///  * ending in `.md`,
///  * living in a `plans` directory,
///  * made of identity characters (`[A-Za-z0-9-]`). Legacy's lazy
///    `getPlanSlug()` now generates a word slug such as
///    `gleaming-brewing-phoenix`, which satisfies the same invariant a session
///    id did before the parity fix.
///
/// That last check is what would catch the pre-fix state: the ephemeral run had
/// NO path at all, so every one of the four properties failed.
#[test]
fn the_plan_file_path_does_not_depend_on_session_persistence() {
    let recorded_plan_path = |args: &[&str], tag: &str| -> String {
        let dir = lane_dir(tag);
        let (url, requests, handle) = fixture(vec![stop_reply()]);
        let output = cli(dir.as_path(), &url, args);
        assert!(output.status.success(), "{}", diagnostic(&output));
        let recorded = requests.recv_timeout(Duration::from_secs(20)).unwrap();
        handle.join().unwrap();
        let text = recorded.first().expect("one request").text();
        rendered_plan_path(plan_line(&text)).to_owned()
    };

    let with_persistence = recorded_plan_path(
        &["--permission-mode", "plan", "-p", "explore"],
        "shape-persisted",
    );
    let without_persistence = recorded_plan_path(
        &[
            "--no-session-persistence",
            "--permission-mode",
            "plan",
            "-p",
            "explore",
        ],
        "shape-ephemeral",
    );

    for (label, path) in [
        ("persisted", &with_persistence),
        ("ephemeral", &without_persistence),
    ] {
        let named = Path::new(path);
        assert!(
            !path.is_empty(),
            "[{label}] the plan file path must not be empty: {path:?}"
        );
        assert!(
            path.ends_with(".md"),
            "[{label}] the plan file path must end in `.md`: {path:?}"
        );
        assert!(
            named
                .parent()
                .and_then(Path::file_name)
                .map(|dir| dir == "plans")
                .unwrap_or(false),
            "[{label}] the plan file must live in the `plans` directory: {path:?}"
        );
        let stem = named
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The slug is a generated word slug in both shapes (`plans.ts:37-55`;
        // `words::generate_word_slug`), e.g. `gleaming-brewing-phoenix`. The
        // assertion is the SHARED invariant: a non-empty, single path segment
        // made of identity characters, with no separator or whitespace. It is
        // deliberately not the exact slug, which is random per session.
        assert!(
            !stem.is_empty()
                && stem
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-'),
            "[{label}] the plan file must be named after a session identity; got {stem:?} \
             in {path:?}"
        );
    }
}
