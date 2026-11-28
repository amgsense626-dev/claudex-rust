//! PIN-WIRING — a live `-p` turn actually emits the skill listing.
//!
//! ## The gap this file closes
//!
//! `rust/attachments.rs:6861-6872` (`with_skill_listing`) is the ONE place the
//! four inputs of the `skill_listing` producer are assembled, and the producer
//! at `:6758-6795` runs only because that call sets
//! `skill_listing_state = Some(...)`; `prompt_turn_attachments` gates the label
//! on `skill_listing_state.is_some()` (`rust/attachments.rs:7222`). The live
//! turn builder is `rust/main.rs:16954-16964`:
//!
//! ```text
//! skill_tool_available = registry.definitions.iter().any(|d| d.name == SKILL_TOOL_NAME)
//! turn_state = attachments::with_skill_listing(
//!     turn_state,
//!     crate::skills::skill_tool_commands(&skill_cwd),   // <- main.rs:16961
//!     Some(context_window),
//!     skill_tool_available,
//! )
//! ```
//!
//! Nothing asserted that a real turn puts the listing on the wire. The unit
//! tests around it
//! (`rust/attachments.rs:14692-14790`, `rust/skills.rs`'s budget formatter) call
//! `with_skill_listing` and `format_commands_within_budget` directly, so they
//! stay green if `main.rs:16959-16964` is deleted, if the
//! `skills::skill_tool_commands` argument is replaced with an empty `Vec`, or
//! if the producer stops rendering — the whole feature is one call away from
//! silence and no test measured the call.
//!
//! ## The seam
//!
//! No lib target, so this drives the shipped binary (`CARGO_BIN_EXE_claudex`)
//! with an isolated config home, an isolated `HOME`, and a loopback Chat
//! Completions mock that reports the request bodies. The only skill this
//! fixture puts on disk is one project skill —
//! `<cwd>/.claudex/skills/<name>/SKILL.md`, a root `rust/skills.rs:2116-2126`
//! walks for `SkillSource::ProjectSettings` — so that entry can only come from
//! `skill_tool_commands`' own discovery walk. (The build's compiled-in skills
//! are always present, which is why the control below asserts the entry rather
//! than the header.)
//!
//! ## What each test pins
//!
//! * `a_live_turn_lists_the_project_skill_on_the_wire` — the first (and only)
//!   provider request must carry the producer's rendered text
//!   (`rust/attachments.rs:9042-9044`:
//!   `The following skills are available for use with the Skill tool:`) and the
//!   discovery-driven entry line
//!   (`rust/skills.rs:3544`: `- <name>: <description>`), which can only come
//!   from `skills::skill_tool_commands` walking `<cwd>/.claudex/skills`.
//! * `without_a_fixture_skill_the_listing_does_not_name_it` — the control: the
//!   run with no fixture skill on disk must carry no `- pinwiring-listing`
//!   entry. The header itself survives that run, because this build always has
//!   a catalog: `skills::init_bundled_skills` (`rust/main.rs:2213`) registers
//!   compiled-in skills whatever the project contains, so the header alone
//!   cannot tell discovery from a static catalogue. The entry line can — it
//!   exists only because `skills::skill_tool_commands` walked this project.
//!
//! NOT PINNED HERE, deliberately: the plugin settings base
//! (`rust/main.rs:10512,10694,10745` and `rust/plugins.rs:7999`). A CLI fixture
//! cannot observe it, and the reason is a data fact rather than a harness
//! limit — see the report for this lane. Do not re-file it as a missing test
//! without reading `rust/plugins.rs:647-652` (the plugin settings allowlist
//! admits only `agent`) and `rust/main.rs:1788-1793` (the document
//! `settings.agent` is read from, `rust/main.rs:2235-2246`, is built with
//! `None` as the plugin layer).
//!
//! Scratch lives under the crate's own `target/`, never `%TEMP%` (this host
//! denies `tempfile::tempdir()` there — see `tests/cli_lane_r80.rs:64-74`).

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// The skill's frontmatter `name`: the identity the listing line starts with.
const SKILL_NAME: &str = "pinwiring-listing";
/// Its frontmatter `description`, short enough that the budget formatter stays
/// in legacy's "full" mode (`rust/skills.rs:3595-3597`) and the entry keeps its
/// text verbatim.
const SKILL_DESCRIPTION: &str = "PINWIRING live listing probe";
/// The producer's header (`rust/attachments.rs:9042-9044`).
const LISTING_HEADER: &str = "The following skills are available for use with the Skill tool:";
/// The turn's own prompt, so the request is identifiably this run's.
const PROMPT: &str = "PINWIRING_LISTING_PROMPT";
/// A model whose context window is known, so the listing budget is the large
/// one and nothing is truncated (`rust/attachments.rs:6793` needs
/// `context_window` from `compact::model_context_window`, fed by
/// `rust/main.rs:16924-16962`).
const MODEL: &str = "claude-sonnet-4-6";

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-pinwiring-listing")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// One non-streaming Chat Completions reply.
fn reply() -> String {
    json!({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]}).to_string()
}

/// A loopback provider that reports every request body it is sent.
///
/// Accepts until dropped, so an extra turn (a retry, a token-count probe) is
/// observable instead of hanging a mock that ran out of canned replies.
struct Mock {
    address: String,
    requests: mpsc::Receiver<Value>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Mock {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
        listener
            .set_nonblocking(true)
            .expect("the accept loop polls with a sleep");
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket
                            .set_nonblocking(false)
                            .expect("blocking accepted socket");
                        socket
                            .set_read_timeout(Some(Duration::from_secs(10)))
                            .expect("the mock sets a read timeout");
                        if let Some(body) = read_http_request(&mut socket) {
                            let parsed = serde_json::from_slice(&body).unwrap_or(json!(null));
                            let _ = sender.send(parsed);
                        }
                        let reply = reply();
                        let _ = write!(
                            socket,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                            reply.len()
                        );
                        let _ = socket.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    /// Collect exactly `count` request bodies, then prove no further request
    /// arrived.
    fn expect_turns(&self, count: usize) -> Vec<Value> {
        let mut collected = Vec::new();
        while collected.len() < count {
            match self.requests.recv_timeout(Duration::from_secs(120)) {
                Ok(body) => collected.push(body),
                Err(error) => panic!(
                    "expected {count} provider request(s), got {}: {error}",
                    collected.len()
                ),
            }
        }
        thread::sleep(Duration::from_millis(200));
        if let Ok(extra) = self.requests.try_recv() {
            collected.push(extra);
        }
        assert_eq!(
            collected.len(),
            count,
            "an extra provider turn was issued; bodies={}",
            summarise(&collected)
        );
        collected
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Read one HTTP request (headers consumed, `Content-Length` honoured).
fn read_http_request(socket: &mut std::net::TcpStream) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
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
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..count]);
    }
    Some(data[header_end..].to_vec())
}

/// Everything the model was told: the `messages` array plus the system prompt.
///
/// The attachment is merged into a user message by the turn builder, but the
/// whole body is searched so a future placement change cannot turn this test
/// into a false failure — the assertion is "the listing reached the provider",
/// not "it sat at index 3".
fn wire_text(body: &Value) -> String {
    body.to_string()
}

fn summarise(bodies: &[Value]) -> String {
    bodies
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let text = wire_text(body);
            let snippet: String = text.chars().take(600).collect();
            format!("[{index}] {snippet}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct Homes {
    rust: PathBuf,
    legacy: PathBuf,
    home: PathBuf,
}

fn homes(root: &Path) -> Homes {
    let homes = Homes {
        rust: root.join("rust-home"),
        legacy: root.join("legacy-home"),
        home: root.join("home"),
    };
    for path in [&homes.rust, &homes.legacy, &homes.home] {
        std::fs::create_dir_all(path).expect("isolated home");
    }
    homes
}

/// Write one project skill under the root `rust/skills.rs:2116-2126` walks.
///
/// Frontmatter is `name` + `description`, the shape
/// `tests/tool_search_fixture.rs:259-262` uses; `loadedFrom` is `skills` here,
/// so the listing filter (`rust/skills.rs:3104-3126`) keeps it unconditionally.
fn write_project_skill(cwd: &Path) {
    let folder = cwd.join(".claudex/skills").join(SKILL_NAME);
    std::fs::create_dir_all(&folder).expect("skill directory");
    std::fs::write(
        folder.join("SKILL.md"),
        format!(
            "---\nname: {SKILL_NAME}\ndescription: {SKILL_DESCRIPTION}\n---\n\n# {SKILL_NAME}\n"
        ),
    )
    .expect("SKILL.md written");
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// One isolated `-p` run against the loopback mock.
///
/// Every credential-like variable is removed rather than blanked, so a key in
/// the operator's own environment can never reach this child.
fn run(cwd: &Path, homes: &Homes, url: &str) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CLAUDEX_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "OPENAI_API_KEY",
        "DOGE_API_KEY",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        // The listing producer answers `None` under NODE_ENV=test
        // (`rust/attachments.rs:6768-6770`); a live binary must not inherit it.
        "NODE_ENV",
    ] {
        command.env_remove(name);
    }
    command
        .current_dir(cwd)
        .env("CLAUDEX_CONFIG_DIR", &homes.rust)
        .env("CLAUDE_CONFIG_DIR", &homes.legacy)
        .env("HOME", &homes.home)
        .env("USERPROFILE", &homes.home)
        .env("CLAUDEX_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            MODEL,
            "-p",
            "--no-session-persistence",
            PROMPT,
        ]);
    let output = command
        .output()
        .expect("the claudex binary under test runs");
    Run {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

// ---------------------------------------------------------------------------
// (a) A skill on disk reaches the wire as a listing
// ---------------------------------------------------------------------------

/// A live turn must carry the `skill_listing` attachment.
///
/// The whole chain is `rust/main.rs:16959-16964` → `with_skill_listing`
/// (`rust/attachments.rs:6861-6872`) → producer
/// (`rust/attachments.rs:6758-6795`, gated on `skill_listing_state`)
/// → render (`rust/attachments.rs:9038-9046`). Drop the `with_skill_listing`
/// call, or feed it an empty command list, and the model is simply never told
/// the skill exists — which is what this test measures.
#[test]
fn a_live_turn_lists_the_project_skill_on_the_wire() {
    let root = scratch("skill-present");
    let homes = homes(&root);
    write_project_skill(&root);

    let mock = Mock::start();
    let result = run(&root, &homes, &mock.address);
    assert_eq!(
        result.code,
        Some(0),
        "the print run must succeed; stdout={:?} stderr={:?}",
        result.stdout,
        result.stderr
    );

    let turns = mock.expect_turns(1);
    let wire = wire_text(&turns[0]);
    assert!(
        wire.contains(LISTING_HEADER),
        "the live turn never emitted the skill listing header \
         (rust/attachments.rs:9042-9044) - `with_skill_listing` at \
         rust/main.rs:16959 is the only thing that turns the producer on; wire={wire}"
    );
    assert!(
        wire.contains(&format!("- {SKILL_NAME}: {SKILL_DESCRIPTION}")),
        "the listing must carry the discovered skill and its description \
         (rust/skills.rs:3544, fed by skills::skill_tool_commands at \
         rust/main.rs:16961); wire={wire}"
    );
}

// ---------------------------------------------------------------------------
// (b) No skill on disk: no listing
// ---------------------------------------------------------------------------

/// The control for the test above.
///
/// The header is produced from the discovered catalog, not from static prompt
/// The control for the test above: no fixture skill on disk, no entry for it.
///
/// The listing header still appears in this run — `init_bundled_skills`
/// (`rust/main.rs:2213`) registers the build's compiled-in skills regardless of
/// the project — so the header cannot distinguish disk discovery from a static
/// catalogue. The entry line can: `- pinwiring-listing: …` can only exist
/// because `skills::skill_tool_commands(&skill_cwd)` (`rust/main.rs:16961`)
/// walked the project root, which is the argument under test.
#[test]
fn without_a_fixture_skill_the_listing_does_not_name_it() {
    let root = scratch("skill-absent");
    let homes = homes(&root);

    let mock = Mock::start();
    let result = run(&root, &homes, &mock.address);
    assert_eq!(
        result.code,
        Some(0),
        "the print run must succeed; stdout={:?} stderr={:?}",
        result.stdout,
        result.stderr
    );

    let turns = mock.expect_turns(1);
    let wire = wire_text(&turns[0]);
    assert!(
        wire.contains(PROMPT),
        "the run's own prompt must reach the provider; wire={wire}"
    );
    assert!(
        !wire.contains(&format!("- {SKILL_NAME}:")),
        "with no fixture skill on disk the listing must not name one, so the entry \
         the sibling test asserts is discovery-driven (rust/main.rs:16961); wire={wire}"
    );
}
