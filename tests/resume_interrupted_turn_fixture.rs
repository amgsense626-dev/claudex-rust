//! PIN-WIRING — the print loop actually TAKES `PENDING_RESUME_PROMPT`.
//!
//! ## The gap this file closes
//!
//! Legacy enqueues a resumed session's interrupted turn in-process
//! (`src/cli/print.ts:1187-1191`), so the query loop's first turn is the prompt
//! the killed turn never answered. This port cannot enqueue it at that moment
//! (`SessionState::open` runs before the process's `TurnQueue` exists), so the
//! text parks in a process-wide cell and the print loop takes it just before
//! its first request:
//!
//! 1. producer — `rust/main.rs:18398-18405`: `Session::prepare_for_resume` +
//!    `Session::take_interrupted_prompt` (`rust/session.rs:1000-1016`) remove
//!    the marker and its sentinel from the transcript, and the reported prompt
//!    is stashed via `stash_pending_resume_prompt` (`rust/main.rs:18177-18181`)
//!    into `PENDING_RESUME_PROMPT` (`rust/main.rs:18174`). Gated on
//!    `CLAUDE_CODE_RESUME_INTERRUPTED_TURN` (`rust/cli_args.rs:1997-2004`).
//! 2. consumer — `rust/main.rs:2705-2721`: the print path takes it
//!    (`take_pending_resume_prompt`, `rust/main.rs:18185-18190`) and sends it
//!    as its own `ask_with_cancel` turn BEFORE the `-p` prompt.
//!
//! Between `1` and `2` sits the whole feature: the take at `main.rs:2709` had
//! no test, and neither did the stash that feeds it. The only existing
//! coverage is `rust/session.rs:9191` — a unit test of the *data* half — which
//! passes whether or not `main.rs` ever calls it. Deleting the take leaves the
//! interrupted prompt removed from the transcript and never re-sent: the model
//! silently loses the turn, and no test noticed.
//!
//! ## The seam
//!
//! There is no lib target, so this drives the shipped binary
//! (`CARGO_BIN_EXE_codeness`) over the same loopback shape
//! `tests/legacy_import_warning_fixture.rs` uses: a native session written to
//! `$CODENESS_CONFIG_DIR/data/sessions/<id>.json` whose last flat message is
//! `INTERRUPT_MESSAGE` (`rust/bridge_init.rs:72`), plus a one-URL HTTP mock
//! that reports every request body. Nothing leaves loopback; the config home,
//! `CLAUDE_CONFIG_DIR` and `HOME` all point inside the scratch tree, and every
//! credential variable is removed from the child environment.
//!
//! ## What each test pins
//!
//! * `interrupted_prompt_is_re_sent_as_the_first_turn_under_the_gate` — with
//!   `CLAUDE_CODE_RESUME_INTERRUPTED_TURN=1` the run must issue TWO provider
//!   requests: the first carries the marker text and NOT the `-p` prompt, the
//!   second carries the `-p` prompt. One request, or a first request missing
//!   the marker, means the take (or the stash feeding it) is gone.
//! * `with_the_gate_off_the_interrupted_prompt_stays_in_the_transcript` — the
//!   control: with the gate absent the marker is NOT taken, so the single
//!   request carries both the marker (from transcript history) and the `-p`
//!   prompt. This also proves the fixture really classifies as
//!   `TurnInterruptionState::InterruptedPrompt`, which is what makes the first
//!   test non-vacuous.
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

/// The prompt the killed turn carried, in transcript history.
const FIRST_PROMPT: &str = "PINWIRING_RESUME_FIRST_PROMPT";
/// The assistant turn that was cut off.
const HALF_ANSWER: &str = "PINWIRING_RESUME_HALF_ANSWER";
/// What the user asks for on this run (`-p <prompt>`).
const FOLLOWUP: &str = "PINWIRING_RESUME_FOLLOWUP_PROMPT";
/// `rust/bridge_init.rs:72` (`INTERRUPT_MESSAGE`): the marker whose presence in
/// the last flat message makes the load classify as `InterruptedPrompt`.
const INTERRUPT_MARKER: &str = "[Request interrupted by user]";
/// The native session's file stem (`$CODENESS_CONFIG_DIR/data/sessions/<id>.json`).
const SESSION_ID: &str = "pinwiring-resume";
/// `rust/cli_args.rs:2004` (`RESUME_INTERRUPTED_TURN_ENV`).
const GATE_ENV: &str = "CLAUDE_CODE_RESUME_INTERRUPTED_TURN";

/// Scratch under the crate's own `target/`, never `%TEMP%`.
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-pinwiring-resume")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// One non-streaming Chat Completions reply; the mock answers every request
/// with it, so the run's shape (how many turns it issues) is what the
/// assertions read, not the answer text.
fn reply() -> String {
    json!({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]}).to_string()
}

/// A loopback provider that reports every request body it is sent.
///
/// Accepts until dropped, so a build that issues MORE turns than expected is
/// observable (`extra_requests`) instead of hanging on a mock that ran out of
/// canned replies.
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
    /// arrived. `count` mismatches are reported with the bodies that did
    /// arrive, so a missing turn reads as "1 request, no marker" rather than a
    /// generic timeout.
    fn expect_turns(&self, count: usize) -> Vec<Value> {
        let mut collected = Vec::new();
        while collected.len() < count {
            match self.requests.recv_timeout(Duration::from_secs(60)) {
                Ok(body) => collected.push(body),
                Err(error) => panic!(
                    "expected {count} provider request(s), got {}: {error}\nbodies={}",
                    collected.len(),
                    summarise(&collected)
                ),
            }
        }
        // The child has already exited by the time this is called; a further
        // request would mean an extra turn was issued.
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

/// The `messages` array of a request body, as text: what the model was told.
fn messages(body: &Value) -> String {
    body.get("messages")
        .map(Value::to_string)
        .unwrap_or_else(|| body.to_string())
}

fn summarise(bodies: &[Value]) -> String {
    bodies
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let text = messages(body);
            let snippet: String = text.chars().take(600).collect();
            format!("[{index}] {snippet}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The two config homes this port needs, plus an isolated `HOME`.
///
/// `rust/session.rs` documents that the Rust-native store and the legacy read
/// must not share a home (they collide on the session lock file), so the
/// fixture keeps them apart exactly as `tests/legacy_import_warning_fixture.rs`
/// does.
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
    std::fs::create_dir_all(homes.rust.join("data/sessions")).expect("session store");
    homes
}

/// Write the resumed native session: two answered turns, then the marker a
/// killed turn leaves behind.
///
/// The shape is the one `rust/session.rs:9191-9207` builds in process — a flat
/// `messages` track ending in `Message::user(INTERRUPT_MESSAGE)` and a
/// `rich_history` track with the same three turns — persisted through the same
/// serde shape `tests/cli_fixture.rs:245-267` writes. `metadata.cwd` names the
/// run's own directory so the resume resolves against this fixture.
fn write_interrupted_session(homes: &Homes, cwd: &Path) {
    let session = json!({
        "version": 2,
        "id": SESSION_ID,
        "name": null,
        "created_at": 1,
        "updated_at": 2,
        "messages": [
            {"role": "user", "content": FIRST_PROMPT},
            {"role": "assistant", "content": HALF_ANSWER},
            {"role": "user", "content": INTERRUPT_MARKER}
        ],
        "rich_history": [
            {"role": "user", "content": [{"Text": FIRST_PROMPT}]},
            {"role": "assistant", "content": [{"Text": HALF_ANSWER}]},
            {"role": "user", "content": [{"Text": INTERRUPT_MARKER}]}
        ],
        "parent_id": null,
        "forked_from": null,
        "metadata": {"cwd": cwd.to_string_lossy()},
        "checkpoints": []
    });
    std::fs::write(
        homes
            .rust
            .join("data/sessions")
            .join(format!("{SESSION_ID}.json")),
        session.to_string(),
    )
    .expect("native session written");
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// One isolated `-p --resume` run against the loopback mock.
///
/// Every credential-like variable is removed rather than blanked, so a key in
/// the operator's own environment can never reach this child; the only
/// credential it gets is the local fake, and the only endpoint it can use is
/// the loopback mock below.
fn run(cwd: &Path, homes: &Homes, url: &str, gate: bool) -> Run {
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
    ] {
        command.env_remove(name);
    }
    command.env_remove(GATE_ENV);
    command
        .current_dir(cwd)
        .env("CODENESS_CONFIG_DIR", &homes.rust)
        .env("CLAUDE_CONFIG_DIR", &homes.legacy)
        .env("HOME", &homes.home)
        .env("USERPROFILE", &homes.home)
        .env("CODENESS_API_KEY", "fixture-key")
        // One canned reply per request: without this the streaming→
        // non-streaming fallback could re-issue a stream into a mock that
        // answers every connection identically, turning one turn into two.
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
            "-p",
            "--resume",
            SESSION_ID,
            FOLLOWUP,
        ]);
    if gate {
        command.env(GATE_ENV, "1");
    }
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
// (a) The gate is on: the interrupted prompt is re-sent as its own first turn
// ---------------------------------------------------------------------------

/// With `CLAUDE_CODE_RESUME_INTERRUPTED_TURN` set, the print loop must take the
/// parked prompt (`rust/main.rs:2709`) and send it as the FIRST provider turn.
///
/// The wiring is `rust/main.rs:18398-18405` (stash) → `rust/main.rs:2705-2721`
/// (take). Both halves are load-bearing and neither had a test:
///
/// * no stash — nothing is parked, the marker was already spliced out of the
///   transcript by `rust/session.rs:1000-1016`, and the run issues ONE request
///   without the marker: the turn is silently lost;
/// * no take — identical observable, one request without the marker.
///
/// The request count and the marker's position are therefore the assertion:
/// TWO turns, the marker in the first and in neither the `-p` prompt's slot.
#[test]
fn interrupted_prompt_is_re_sent_as_the_first_turn_under_the_gate() {
    let root = scratch("gate-on");
    let homes = homes(&root);
    write_interrupted_session(&homes, &root);

    let mock = Mock::start();
    let result = run(&root, &homes, &mock.address, true);
    assert_eq!(
        result.code,
        Some(0),
        "the resumed print run must succeed; stdout={:?} stderr={:?}",
        result.stdout,
        result.stderr
    );

    let turns = mock.expect_turns(2);
    let first = messages(&turns[0]);
    let second = messages(&turns[1]);
    assert!(
        first.contains(INTERRUPT_MARKER),
        "the taken prompt must be the first provider turn - without the take at \
         rust/main.rs:2709 the marker is spliced out at rust/session.rs:1008 and \
         never re-sent; first turn={first}"
    );
    assert!(
        first.contains(FIRST_PROMPT),
        "the re-offered turn must continue the resumed transcript; first turn={first}"
    );
    assert!(
        !first.contains(FOLLOWUP),
        "the re-offered interrupted prompt is its OWN turn, ahead of the -p prompt \
         (rust/main.rs:2709-2732); first turn={first}"
    );
    assert!(
        second.contains(FOLLOWUP),
        "the -p prompt must follow the re-offered turn; second turn={second}"
    );
    assert!(
        second.contains(INTERRUPT_MARKER) && second.contains(FIRST_PROMPT),
        "the second turn replays the conversation the re-offered turn extended; \
         second turn={second}"
    );
}

// ---------------------------------------------------------------------------
// (b) The gate is off: the marker stays in the transcript, nothing is re-sent
// ---------------------------------------------------------------------------

/// The control for the test above, and the proof that the fixture is really an
/// interrupted prompt.
///
/// Legacy's gate (`rust/main.rs:18400`, `rust/cli_args.rs:1997-2004`) keeps the
/// prompt in the transcript when it is off, so the single request carries the
/// marker as history and the `-p` prompt as its last turn. If this run also
/// issued two turns, the first test would be measuring something other than
/// the gate; if it did not carry the marker at all, the first test would be
/// vacuous because the fixture never classified as `InterruptedPrompt`.
#[test]
fn with_the_gate_off_the_interrupted_prompt_stays_in_the_transcript() {
    let root = scratch("gate-off");
    let homes = homes(&root);
    write_interrupted_session(&homes, &root);

    let mock = Mock::start();
    let result = run(&root, &homes, &mock.address, false);
    assert_eq!(
        result.code,
        Some(0),
        "the resumed print run must succeed; stdout={:?} stderr={:?}",
        result.stdout,
        result.stderr
    );

    let turns = mock.expect_turns(1);
    let only = messages(&turns[0]);
    assert!(
        only.contains(INTERRUPT_MARKER),
        "with the gate off the marker must stay in the transcript (rust/main.rs:18396-18397); \
         turn={only}"
    );
    assert!(
        only.contains(FIRST_PROMPT),
        "the resumed history must reach the model; turn={only}"
    );
    assert!(
        only.contains(FOLLOWUP),
        "the -p prompt is the turn's own message; turn={only}"
    );
}
