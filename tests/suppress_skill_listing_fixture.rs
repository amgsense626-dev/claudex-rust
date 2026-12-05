//! PIN-WIRING — `--resume` consumes the process skill-listing latch.
//!
//! ## The gap this file closes
//!
//! Legacy `restoreSkillStateFromMessages`
//! (`src/utils/conversationRecovery.ts:382-403`) marks the resumed conversation
//! as already announced whenever its transcript carries an
//! `attachment.type === 'skill_listing'` entry, and calls
//! `suppressNextSkillListing()`. The Rust port has the same latch in three
//! pieces:
//!
//! ```text
//! session::restore_skill_state_from_entries   rust/session.rs:3436  -> suppress_skill_listing
//! attachments::suppress_process_skill_listing rust/attachments.rs:6831
//! SkillListingState::take_listing             rust/attachments.rs:4772  -> first turn returns None
//! ```
//!
//! and two call sites: the mid-session `/resume`
//! (`rust/main.rs:4442-4444`) and the startup `--resume`/`--continue`
//! (`rust/main.rs:18522-18524`). Every unit test around those pieces drives the
//! helper directly, so deleting either call site leaves the whole tree green
//! while a resumed turn re-announces the entire skills block. This fixture
//! observes the shipped binary instead.
//!
//! ## The seam
//!
//! No lib target, so the test drives `CARGO_BIN_EXE_codeness` with an isolated
//! config home, an isolated `HOME`, a temp project, and a loopback Chat
//! Completions mock that records the request bodies. The resumed session is
//! written to the exact file `SessionStore` reads —
//! `<CODENESS_CONFIG_DIR>/data/sessions/<id>.json` (`rust/session.rs:3841-3844`,
//! `:4146`) — and `--resume <id>` from that project's cwd loads it
//! (`rust/main.rs:18436`).
//!
//! The transcript entry is the whole input to the latch:
//! `restore_skill_state_from_entries` only looks at entries whose
//! `kind == EntryKind::Attachment` and whose `raw.attachment.type` is
//! `skill_listing` (`rust/session.rs:3481`). `messages` is a separate field, so
//! the old listing text is *not* part of the replayed conversation: if it ever
//! reached the wire, either the producer re-rendered it or the transcript was
//! replayed as messages, and both are the failure this test is meant to catch.
//!
//! ## What each test pins
//!
//! * `a_resumed_transcript_with_a_skill_listing_does_not_re_announce` — the
//!   follow-up request after `--resume` carries neither the producer header
//!   (`rust/attachments.rs:9042-9044`) nor the project skill's entry line, which
//!   is exactly what `take_listing`'s `suppress_next` arm returns (`:4777-4783`).
//! * `a_resumed_transcript_without_a_listing_still_announces` — the control,
//!   identical session and cwd with the attachment entry removed. It must carry
//!   the header and the discovered entry (`rust/skills.rs:3544`), so the first
//!   test cannot pass because the run was simply never able to announce.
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

/// The producer's header (`rust/attachments.rs:9042-9044`).
const LISTING_HEADER: &str = "The following skills are available for use with the Skill tool:";
/// The project skill both cases put on disk, so the listing always has a
/// discovery-driven entry to find (or to stay silent about).
const SKILL_NAME: &str = "w3d-suppress-probe";
const SKILL_DESCRIPTION: &str = "W3D resume suppression probe";
/// The follow-up prompt: the request carrying it is the first turn of the
/// resumed process, the one the latch governs.
const PROMPT: &str = "W3D_SUPPRESS_RESUME_FOLLOWUP_PROMPT";
/// A model whose context window is known, so the listing budget is the large
/// one and nothing is truncated.
const MODEL: &str = "claude-sonnet-4-6";

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-w3d-suppress")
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
/// Accepts until dropped, so a retry or a title-generation turn is observable
/// instead of hanging a mock that ran out of canned replies. The assertions
/// below pick the bodies that carry [`PROMPT`], so an unrelated probe request
/// can never satisfy them.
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

    /// Every request the child issued, drained until the channel idles.
    ///
    /// Called after the child exits: a request the child needed a reply for has
    /// already been recorded (the send precedes the reply write), so the drain
    /// races nothing and only waits out the idle window.
    fn drain(&self) -> Vec<Value> {
        let mut bodies = Vec::new();
        while let Ok(body) = self.requests.recv_timeout(Duration::from_secs(2)) {
            bodies.push(body);
            if bodies.len() >= 16 {
                break;
            }
        }
        bodies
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

/// The bodies that belong to the follow-up turn: the whole body is searched so
/// a future placement change cannot turn this into a false failure.
fn follow_up_bodies(bodies: &[Value]) -> Vec<String> {
    bodies
        .iter()
        .filter(|body| body.to_string().contains(PROMPT))
        .map(|body| body.to_string())
        .collect()
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let root = scratch(tag);
        for path in [
            root.join("config"),
            root.join("legacy-home"),
            root.join("home"),
            root.join("project"),
        ] {
            std::fs::create_dir_all(path).expect("isolated fixture directory");
        }
        Self { root }
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("config").join("data").join("sessions")
    }

    /// One project skill under the root `rust/skills.rs:2116-2126` walks, so the
    /// listing has a discovery-driven entry in both cases.
    fn write_project_skill(&self) {
        let folder = self.project().join(".codeness/skills").join(SKILL_NAME);
        std::fs::create_dir_all(&folder).expect("skill directory");
        std::fs::write(
            folder.join("SKILL.md"),
            format!(
                "---\nname: {SKILL_NAME}\ndescription: {SKILL_DESCRIPTION}\n---\n\n# {SKILL_NAME}\n"
            ),
        )
        .expect("SKILL.md written");
    }

    /// Write the native session `SessionStore::load` reads.
    ///
    /// Shape mirrors `tests/session_restore_fixture.rs::write_native_session`:
    /// `messages` + `rich_history` are the replayed conversation, and
    /// `transcript` is the entry log. `with_listing` adds the one attachment
    /// entry the latch looks for (`rust/session.rs:3481`); its stored content
    /// deliberately keeps the real header and a distant skill name, so a build
    /// that replayed the transcript instead of suppressing the producer would
    /// fail the assertion rather than pass by accident.
    fn write_session(&self, id: &str, with_listing: bool) {
        std::fs::create_dir_all(self.sessions()).expect("sessions directory");
        let cwd = self.project().to_string_lossy().into_owned();
        let mut transcript = vec![
            json!({
                "kind": "user",
                "uuid": "w3d-u1",
                "session_id": id,
                "raw": {
                    "type": "user",
                    "uuid": "w3d-u1",
                    "parentUuid": null,
                    "sessionId": id,
                    "cwd": cwd,
                    "message": {"role": "user", "content": "earlier question"}
                }
            }),
            json!({
                "kind": "assistant",
                "uuid": "w3d-a1",
                "parent_uuid": "w3d-u1",
                "session_id": id,
                "raw": {
                    "type": "assistant",
                    "uuid": "w3d-a1",
                    "parentUuid": "w3d-u1",
                    "sessionId": id,
                    "cwd": cwd,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "earlier answer"}]}
                }
            }),
        ];
        if with_listing {
            transcript.push(json!({
                "kind": "attachment",
                "uuid": "w3d-att1",
                "parent_uuid": "w3d-a1",
                "session_id": id,
                "raw": {
                    "type": "attachment",
                    "uuid": "w3d-att1",
                    "parentUuid": "w3d-a1",
                    "sessionId": id,
                    "cwd": cwd,
                    "attachment": {
                        "type": "skill_listing",
                        "content": format!("{LISTING_HEADER}\n- already-announced: 0.1.0"),
                        "isInitial": true,
                        "skillCount": 1
                    }
                }
            }));
        }
        let session = json!({
            "version": 2,
            "id": id,
            "name": "suppress listing fixture",
            "created_at": 1,
            "updated_at": 2,
            "messages": [
                {"role": "user", "content": "earlier question"},
                {"role": "assistant", "content": "earlier answer"}
            ],
            "rich_history": [
                {"role": "user", "content": [{"Text": "earlier question"}]},
                {"role": "assistant", "content": [{"Text": "earlier answer"}]}
            ],
            "parent_id": null,
            "forked_from": null,
            "metadata": {"cwd": cwd},
            "checkpoints": [],
            "transcript": transcript
        });
        std::fs::write(
            self.sessions().join(format!("{id}.json")),
            session.to_string(),
        )
        .expect("native session file written");
    }
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// One isolated `-p --resume <id>` run against the loopback mock, from the
/// project's own cwd (the session's recorded cwd).
///
/// Every credential-like variable is removed rather than blanked, so a key in
/// the operator's own environment can never reach this child.
fn run(fixture: &Fixture, url: &str, id: &str) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CODENESS_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "OPENAI_API_KEY",
        "DOGE_API_KEY",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        // The listing producer answers `None` under NODE_ENV=test
        // (`rust/attachments.rs:6768-6770`); a live binary must not inherit it.
        "NODE_ENV",
        // A stale interrupted-turn flag would queue a synthetic prompt ahead of
        // the follow-up and shift which turn the latch governs.
        "CLAUDE_CODE_RESUME_INTERRUPTED_TURN",
    ] {
        command.env_remove(name);
    }
    command
        .current_dir(fixture.project())
        .env("CODENESS_CONFIG_DIR", fixture.root.join("config"))
        .env("CLAUDE_CONFIG_DIR", fixture.root.join("legacy-home"))
        .env("HOME", fixture.root.join("home"))
        .env("USERPROFILE", fixture.root.join("home"))
        .env("CODENESS_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            MODEL,
            "--resume",
            id,
            "-p",
            PROMPT,
        ]);
    let output = command
        .output()
        .expect("the codeness binary under test runs");
    Run {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

// ---------------------------------------------------------------------------
// (a) A resumed transcript that already listed the skills stays quiet
// ---------------------------------------------------------------------------

/// `--resume` over a transcript carrying one `skill_listing` attachment must
/// consume the process latch, so the follow-up turn announces nothing.
///
/// The chain is `rust/main.rs:18522-18524` → `attachments.rs:6831` →
/// `take_listing`'s `suppress_next` arm (`:4777-4783`). Delete the call site or
/// the latch and the next request carries the header and the project skill
/// entry, which is what this test measures.
#[test]
fn a_resumed_transcript_with_a_skill_listing_does_not_re_announce() {
    let id = "a1b2c3d4-0000-4000-8000-00000000d001";
    let fixture = Fixture::new("listed");
    fixture.write_project_skill();
    fixture.write_session(id, true);

    let mock = Mock::start();
    let result = run(&fixture, &mock.address, id);
    let bodies = mock.drain();

    assert_eq!(
        result.code,
        Some(0),
        "the resumed print run must succeed; stdout={:?} stderr={:?}",
        result.stdout,
        result.stderr
    );
    let follow_up = follow_up_bodies(&bodies);
    assert!(
        !follow_up.is_empty(),
        "no provider request carried the follow-up prompt {PROMPT:?}; bodies={bodies:?}"
    );
    for wire in &follow_up {
        assert!(
            !wire.contains(LISTING_HEADER),
            "a resumed transcript that already carries a skill_listing must not \
             re-announce it (rust/main.rs:18522 -> attachments.rs:4777); wire={wire}"
        );
        assert!(
            !wire.contains(&format!("- {SKILL_NAME}:")),
            "the suppressed turn must not name the discovered skill either; \
             wire={wire}"
        );
    }
}

// ---------------------------------------------------------------------------
// (b) Control: without the attachment the same session announces
// ---------------------------------------------------------------------------

/// The control for the test above: identical session, cwd, and provider, with
/// only the `skill_listing` attachment entry removed. The follow-up turn must
/// carry the listing, proving case (a) measured the latch rather than a run
/// that never announces at all.
#[test]
fn a_resumed_transcript_without_a_listing_still_announces() {
    let id = "a1b2c3d4-0000-4000-8000-00000000d002";
    let fixture = Fixture::new("unlisted");
    fixture.write_project_skill();
    fixture.write_session(id, false);

    let mock = Mock::start();
    let result = run(&fixture, &mock.address, id);
    let bodies = mock.drain();

    assert_eq!(
        result.code,
        Some(0),
        "the resumed print run must succeed; stdout={:?} stderr={:?}",
        result.stdout,
        result.stderr
    );
    let follow_up = follow_up_bodies(&bodies);
    assert!(
        !follow_up.is_empty(),
        "no provider request carried the follow-up prompt {PROMPT:?}; bodies={bodies:?}"
    );
    let wire = &follow_up[0];
    assert!(
        wire.contains(LISTING_HEADER),
        "a resumed session with no stored listing must announce the catalog \
         (rust/attachments.rs:9042-9044); wire={wire}"
    );
    assert!(
        wire.contains(&format!("- {SKILL_NAME}: {SKILL_DESCRIPTION}")),
        "the announcement must carry the project skill discovered under this \
         cwd (rust/skills.rs:3544); wire={wire}"
    );
}
