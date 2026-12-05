//! PIN-WIRING — a `--worktree` run writes the session record, and `--resume`
//! from the original directory re-enters the recorded worktree.
//!
//! ## The gap this file closes
//!
//! `Session::record_worktree_state` and `WorktreeSession::to_persisted` were
//! unit-tested at the session layer, and the orchestrated mounts are live:
//!
//! ```text
//! startup --worktree record        rust/main.rs:1541-1560   (fresh_worktree)
//! SessionState::open parameter     rust/main.rs:1880, :18379
//! fresh/transcript restore arm     rust/main.rs:18559-18571
//! startup persist                  rust/main.rs:2244-2246
//! ```
//!
//! but nothing drove the shipped binary end to end. `tests/main_chain_fixture.rs`
//! pins `metadata.worktree` and `metadata.cwd` after `--worktree`; it never
//! inspects `metadata.worktree_state` (the record `--resume` actually reads) and
//! never resumes the session it created. This file adds both, plus the control
//! that a session with no worktree is not given one.
//!
//! ## What each test pins
//!
//! * `a_worktree_run_persists_the_legacy_worktree_record` — the fresh run's
//!   session file carries `metadata.worktree`, `metadata.cwd` = the worktree
//!   path, and `metadata.worktree_state` as the stripped camelCase record
//!   legacy's `saveWorktreeState` writes (`src/utils/sessionStorage.ts:2935-2966`,
//!   shape at `src/types/logs.ts:149-159`): `originalCwd`, `worktreePath`,
//!   `worktreeName`, `worktreeBranch`, `sessionId`, and neither ephemeral field
//!   (`creationDurationMs`, `usedSparsePaths`).
//! * `resuming_the_worktree_session_from_the_original_directory_re_enters_it` —
//!   the same run, then `--resume <id>` **from the repository root**. The
//!   discriminating observation is the request body: the process computes its
//!   git snapshot from the current directory (`rust/context.rs:295-327`,
//!   `Current branch: <branch>` at `:311`), so a resumed process that really
//!   re-entered the worktree reports `worktree-topic`, while one that stayed in
//!   the repository reports the pre-worktree branch. The saved session is
//!   checked too, so a restore that clears the record (`WorktreeResume::Exited`)
//!   cannot pass.
//! * `a_session_without_a_worktree_is_not_given_one` — the control: a plain
//!   `-p` run leaves `worktree` null and `worktree_state` absent, so the first
//!   test cannot pass because every session gains a record.
//!
//! ## Seam
//!
//! No lib target: the tests run `CARGO_BIN_EXE_codeness` against a temp git
//! repository under the crate's own `target/` (this host denies
//! `tempfile::tempdir()` there, see `tests/cli_lane_r80.rs:64-74`), with pinned
//! `HOME` / `CODENESS_CONFIG_DIR` / `CLAUDE_CONFIG_DIR` and a loopback Chat
//! Completions mock. No network, no GUI.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// A model whose context window is known.
const MODEL: &str = "claude-sonnet-4-6";
const PROMPT: &str = "W3H_WORKTREE_FRESH_PROMPT";
const FOLLOW_UP: &str = "W3H_WORKTREE_RESUME_PROMPT";

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-w3h-worktree")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// One non-streaming Chat Completions reply: a plain-text turn.
fn reply() -> String {
    json!({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]}).to_string()
}

/// One non-streaming Chat Completions reply: a single tool call.
///
/// The `-p` non-streaming path reads `choices[].message.tool_calls`
/// (`tests/git_operation_wiring_fixture.rs:51-53` builds the same shape), so a
/// plan-JSON body is what makes the real dispatcher run a tool.
fn tool_call_reply(id: &str, name: &str, arguments: Value) -> String {
    json!({
        "choices": [{
            "message": {
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()},
                }],
            },
            "finish_reason": "tool_calls",
        }]
    })
    .to_string()
}

/// A loopback provider that reports every request body it is sent.
///
/// Accepts until dropped, so a title-generation turn is observable instead of
/// hanging a mock that ran out of canned replies. The assertions pick the body
/// that carries the prompt they care about.
///
/// `route` decides the reply from the REQUEST BODY rather than from a fixed
/// sequence, because the exact request order is not what these tests are about:
/// a title request, a retry, or an extra round trip must not shift which turn
/// gets the tool call. A default route answers every request with plain text,
/// which is what the record/resume tests want.
struct Mock {
    address: String,
    requests: mpsc::Receiver<Value>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Mock {
    fn start() -> Self {
        Self::routed(|_| reply())
    }

    fn routed(route: fn(&Value) -> String) -> Self {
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
                        let mut parsed = json!(null);
                        if let Some(body) = read_http_request(&mut socket) {
                            parsed = serde_json::from_slice(&body).unwrap_or(json!(null));
                            let _ = sender.send(parsed.clone());
                        }
                        let reply = route(&parsed);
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
            root.join("repo"),
            root.join("project"),
        ] {
            std::fs::create_dir_all(path).expect("isolated fixture directory");
        }
        Self { root }
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("config").join("data").join("sessions")
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.repo())
            .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_output(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.repo())
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A committed repository on a known branch, so the resume probe can name
    /// the branch the pre-worktree process was on.
    fn init_repository(&self) {
        self.git(&["init"]);
        self.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        self.git(&["config", "user.email", "codeness@example.invalid"]);
        self.git(&["config", "user.name", "CodeNess"]);
        std::fs::write(self.repo().join("README"), "fixture").expect("README written");
        self.git(&["add", "README"]);
        self.git(&["commit", "-m", "initial"]);
    }

    /// The one session file this fixture's process wrote.
    fn only_session_file(&self) -> PathBuf {
        let mut files = std::fs::read_dir(self.sessions())
            .expect("the run created a sessions directory")
            .map(|entry| entry.expect("session entry").path())
            .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1, "exactly one session file, got {files:?}");
        files.pop().expect("the only session file")
    }

    fn session_id(path: &Path) -> String {
        path.file_stem()
            .and_then(|value| value.to_str())
            .expect("a session file is named after its id")
            .to_owned()
    }

    fn read_session(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).expect("the session file is readable"))
            .expect("the session file is JSON")
    }

    /// One isolated print-mode run from `cwd` against the loopback mock.
    ///
    /// Credential-like variables are removed rather than blanked, so a key in
    /// the operator's environment can never reach this child. `NODE_ENV` is
    /// removed because the transport answers with no meta context under
    /// `NODE_ENV=test` (`rust/context.rs:32`), which would delete the git
    /// snapshot the resume test reads.
    fn cli(&self, cwd: &Path, url: &str, args: &[&str]) -> Output {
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
            "NODE_ENV",
            // The git snapshot is what proves the process cwd; a stray disable
            // or remote flag would hide it and turn the resume probe into a
            // no-op assertion.
            "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS",
            "CLAUDE_CODE_REMOTE",
            // A stale interrupted-turn flag would queue a synthetic prompt
            // ahead of the follow-up and shift which request carries it.
            "CLAUDE_CODE_RESUME_INTERRUPTED_TURN",
        ] {
            command.env_remove(name);
        }
        command
            .current_dir(cwd)
            .env("CODENESS_CONFIG_DIR", self.root.join("config"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("legacy-home"))
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("CODENESS_API_KEY", "fixture-key")
            .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
            .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
            .env("API_TIMEOUT_MS", "20000")
            .args([
                "--api-format",
                "openai",
                "--base-url",
                url,
                "--model",
                MODEL,
            ])
            .args(args)
            .output()
            .expect("the codeness binary under test runs")
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A path-valued JSON field. `worktreePath` and `originalCwd` are compared
/// canonically: `originalCwd` is `current_dir()` (backslashes on Windows) while
/// `worktreePath` comes through git's canonical root, so byte equality is not
/// the property under test — the directory identity is.
fn record_path(value: &Value) -> PathBuf {
    PathBuf::from(value.as_str().expect("a path-valued record field"))
}

fn bodies_with<'a>(bodies: &'a [Value], marker: &str) -> Vec<String> {
    bodies
        .iter()
        .filter(|body| body.to_string().contains(marker))
        .map(Value::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// (a) The fresh `--worktree` run saves the legacy record
// ---------------------------------------------------------------------------

/// `--worktree topic` must persist `metadata.worktree`, `metadata.cwd` and the
/// full `metadata.worktree_state` record, in the stripped camelCase shape
/// legacy's `saveWorktreeState` writes.
#[test]
fn a_worktree_run_persists_the_legacy_worktree_record() {
    let fixture = Fixture::new("fresh");
    fixture.init_repository();

    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["-p", PROMPT, "--worktree", "topic"],
    );
    let bodies = mock.drain();

    assert_eq!(
        out.status.code(),
        Some(0),
        "the --worktree print run must succeed; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !bodies_with(&bodies, PROMPT).is_empty(),
        "the fresh run must reach the provider with {PROMPT:?}; bodies={bodies:?}"
    );

    let path = fixture.only_session_file();
    let id = Fixture::session_id(&path);
    let session = Fixture::read_session(&path);
    let metadata = &session["metadata"];
    let worktree = fixture
        .repo()
        .join(".claude")
        .join("worktrees")
        .join("topic");
    assert!(
        worktree.is_dir(),
        "the fixture's worktree directory must exist: {}",
        worktree.display()
    );

    assert_eq!(
        metadata["worktree"].as_str(),
        Some("topic"),
        "metadata.worktree names the entered worktree; metadata={metadata}"
    );
    assert_eq!(
        canonical(&record_path(&metadata["cwd"])),
        canonical(&worktree),
        "metadata.cwd must be the directory the process entered; metadata={metadata}"
    );

    let record = metadata["worktree_state"].as_object().unwrap_or_else(|| {
        panic!("a fresh --worktree session must persist worktree_state; metadata={metadata}")
    });
    assert_eq!(record["worktreeName"].as_str(), Some("topic"), "{record:?}");
    assert_eq!(
        canonical(&record_path(&record["worktreePath"])),
        canonical(&worktree),
        "worktreePath must be the created worktree; record={record:?}"
    );
    assert_eq!(
        canonical(&record_path(&record["originalCwd"])),
        canonical(&fixture.repo()),
        "originalCwd must be the launch directory; record={record:?}"
    );
    assert_eq!(
        record["worktreeBranch"].as_str(),
        Some("worktree-topic"),
        "the branch lifecycle::create_git_worktree created; record={record:?}"
    );
    assert_eq!(
        record["sessionId"].as_str(),
        Some(id.as_str()),
        "the record's sessionId is the session that owns the file; record={record:?}"
    );
    // `saveWorktreeState`'s strip (`src/utils/sessionStorage.ts:2941-2953`):
    // the ephemeral creation fields never reach the transcript.
    for key in ["creationDurationMs", "usedSparsePaths"] {
        assert!(
            !record.contains_key(key),
            "{key} is an ephemeral field legacy strips; record={record:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// (b) `--resume` from the original directory re-enters the worktree
// ---------------------------------------------------------------------------

/// The resumed process must chdir into the recorded worktree before it builds
/// its system context. The mock observes the git snapshot the resumed turn
/// sends: `Current branch: worktree-topic` can only come from a process whose
/// cwd is the worktree (`rust/git_state.rs:915-923` follows the worktree `.git`
/// pointer). The saved session must still carry the record afterwards.
#[test]
fn resuming_the_worktree_session_from_the_original_directory_re_enters_it() {
    let fixture = Fixture::new("resume");
    fixture.init_repository();
    let original_branch = fixture.git_output(&["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(original_branch, "main");

    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["-p", PROMPT, "--worktree", "topic"],
    );
    let _ = mock.drain();
    assert_eq!(
        out.status.code(),
        Some(0),
        "the creating run must succeed; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let path = fixture.only_session_file();
    let id = Fixture::session_id(&path);
    let worktree = fixture
        .repo()
        .join(".claude")
        .join("worktrees")
        .join("topic");

    // Resume from the repository root, the directory the session was launched
    // from — not from the worktree itself.
    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["--resume", &id, "-p", FOLLOW_UP],
    );
    let bodies = mock.drain();

    assert_eq!(
        out.status.code(),
        Some(0),
        "the --resume run must succeed; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let follow_up = bodies_with(&bodies, FOLLOW_UP);
    assert!(
        !follow_up.is_empty(),
        "the resumed run must reach the provider with {FOLLOW_UP:?}; bodies={bodies:?}"
    );
    for wire in &follow_up {
        assert!(
            wire.contains("Current branch: worktree-topic"),
            "a --resume from the original directory must re-enter the recorded \
             worktree before the system context is built \
             (rust/main.rs:18559-18571 -> rust/context.rs:311); wire={wire}"
        );
        assert!(
            !wire.contains(&format!("Current branch: {original_branch}")),
            "the resumed process must not still be on the pre-worktree branch \
             {original_branch:?}; wire={wire}"
        );
    }

    let resumed = Fixture::read_session(&path);
    let metadata = &resumed["metadata"];
    assert_eq!(
        metadata["worktree"].as_str(),
        Some("topic"),
        "the resume must not clear the worktree name; metadata={metadata}"
    );
    assert_eq!(
        canonical(&record_path(&metadata["cwd"])),
        canonical(&worktree),
        "the resumed session's cwd stays the worktree; metadata={metadata}"
    );
    let record = metadata["worktree_state"].as_object().unwrap_or_else(|| {
        panic!("the resume must not clear the worktree record; metadata={metadata}")
    });
    assert_eq!(
        canonical(&record_path(&record["worktreePath"])),
        canonical(&worktree),
        "the resumed record still points at the worktree; record={record:?}"
    );
}

// ---------------------------------------------------------------------------
// (c) Control: a session with no worktree is not given one
// ---------------------------------------------------------------------------

/// The control for (a): an ordinary `-p` run in a non-repository directory
/// leaves `worktree` null and writes no `worktree_state` key at all — the
/// `None` of "never entered", distinct from the explicit `null` of an exit
/// (`src/types/logs.ts:51,167-171`).
#[test]
fn a_session_without_a_worktree_is_not_given_one() {
    let fixture = Fixture::new("control");

    let mock = Mock::start();
    let out = fixture.cli(&fixture.project(), &mock.address, &["-p", PROMPT]);
    let bodies = mock.drain();

    assert_eq!(
        out.status.code(),
        Some(0),
        "the plain print run must succeed; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !bodies_with(&bodies, PROMPT).is_empty(),
        "the control run must reach the provider; bodies={bodies:?}"
    );

    let path = fixture.only_session_file();
    let session = Fixture::read_session(&path);
    let metadata = &session["metadata"];
    assert!(
        metadata["worktree"].is_null(),
        "a session that never entered a worktree must not gain a name; metadata={metadata}"
    );
    assert!(
        metadata.get("worktree_state").is_none(),
        "a session that never entered a worktree must have no record at all; metadata={metadata}"
    );
    assert_eq!(
        canonical(&record_path(&metadata["cwd"])),
        canonical(&fixture.project()),
        "the control session's cwd is the directory it ran in; metadata={metadata}"
    );
}

// ---------------------------------------------------------------------------
// (d) `--worktree` → `ExitWorktree` → back in the original cwd
// ---------------------------------------------------------------------------

/// The round trip the residuals listed as untested: a session started with
/// `--worktree`, told by the model to leave it, must end up **in the launch
/// directory** — in the tool result the model sees, in the session record, and
/// for the next turn's own working directory.
///
/// Three independent observations, so no single one can carry the test:
///
/// * the tool result frame carries `Session is now back in <repo>` — that string
///   is built from `record.original_cwd` inside `worktree_session::exit`
///   (`rust/tools/worktree_session.rs:892`, legacy `ExitWorktreeTool.ts:309-319`);
/// * the saved session records the exit: `worktree` null and
///   `worktree_state` explicitly null (`saveWorktreeState(null)`,
///   `src/utils/sessionStorage.ts:2954-2965`, `rust/session.rs:1139-1150`);
/// * the FOLLOW-UP turn's git snapshot names `main`, the launch branch — the
///   process really left `worktree-topic`. `rust/context.rs:295-327` computes
///   that snapshot from `current_dir()`, and `git_state.rs:915-923` follows the
///   worktree `.git` pointer, so `Current branch: worktree-topic` can only come
///   from inside the worktree.
///
/// This is a real-process test: `--worktree` at startup, one provider-issued
/// `ExitWorktree` call, then a second turn. `action: "keep"` is used because
/// `remove` on a `--worktree` startup record is refused without
/// `discard_changes` in legacy too (the seeded record has a baseline, but the
/// point here is the cwd round trip, not the discard gate — which the unit tests
/// cover against a dirty tree).
#[test]
fn exiting_a_worktree_session_returns_the_session_to_the_original_directory() {
    let fixture = Fixture::new("exit");
    fixture.init_repository();
    let original_branch = fixture.git_output(&["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(original_branch, "main");

    const EXIT_PROMPT: &str = "W5H_EXIT_WORKTREE_PROMPT";
    const AFTER_PROMPT: &str = "W5H_AFTER_EXIT_PROMPT";

    // The route keys on the prompt the request carries: the exit prompt gets the
    // `ExitWorktree` call, everything else gets plain text. That way the tool
    // call lands on the turn the test intends no matter how many title/retry
    // round trips the run makes.
    fn route(body: &Value) -> String {
        let text = body.to_string();
        // The second request carries the tool result. Anthropic-format bodies
        // spell it `tool_result`; this fixture runs `--api-format openai`,
        // where the same turn is `{"role":"tool",...}`. Without that arm the
        // route re-issues the call forever and the run never terminates.
        let has_tool_result = text.contains("tool_result") || text.contains("\"role\":\"tool\"");
        if text.contains(EXIT_PROMPT) && !has_tool_result {
            tool_call_reply(
                "call-exit-worktree",
                "ExitWorktree",
                json!({"action": "keep"}),
            )
        } else {
            reply()
        }
    }

    let mock = Mock::routed(route);
    // `--worktree topic` at startup, then the prompt that triggers the exit.
    // `--allowed-tools` names the tool so the non-interactive run does not stop
    // on a permission prompt out of protocol; `--tools` adds it to the
    // advertised set (`EnterWorktree`/`ExitWorktree` are preset members,
    // `rust/permissions.rs:9477-9478`, so the call would be dispatchable either
    // way).
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &[
            "--worktree",
            "topic",
            "--tools",
            "ExitWorktree",
            "--allowed-tools",
            "ExitWorktree",
            "-p",
            EXIT_PROMPT,
        ],
    );
    let bodies = mock.drain();
    assert_eq!(
        out.status.code(),
        Some(0),
        "the --worktree run must succeed; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // Decoded string leaves, not `Value::to_string()`: JSON escaping would turn
    // a Windows path into `E:\\agent\\...`, which can never match the raw
    // `Path::display()` compared below.
    let all = {
        fn collect(value: &Value, out: &mut Vec<String>) {
            match value {
                Value::String(text) => out.push(text.clone()),
                Value::Array(items) => {
                    for item in items {
                        collect(item, out);
                    }
                }
                Value::Object(map) => {
                    for item in map.values() {
                        collect(item, out);
                    }
                }
                _ => {}
            }
        }
        let mut leaves = Vec::new();
        for body in &bodies {
            collect(body, &mut leaves);
        }
        leaves.join("\n")
    };
    let worktree = fixture
        .repo()
        .join(".claude")
        .join("worktrees")
        .join("topic");
    let repo = canonical(&fixture.repo());
    let worktree_text = canonical(&worktree).to_string_lossy().into_owned();

    // (1) The session entered the worktree before the exit: the first request's
    // git snapshot names the worktree branch.
    assert!(
        all.contains("Current branch: worktree-topic"),
        "the --worktree run must have started inside the worktree; bodies={bodies:?}"
    );
    // (2) The exit's tool result reports the launch directory.
    assert!(
        all.contains("Session is now back in"),
        "the ExitWorktree result must report the return directory; bodies={bodies:?}"
    );
    // `originalCwd` is stored as the session cwd (`current_dir()`), which on
    // Windows is the plain spelling while `canonical()` adds the `\\?\` prefix.
    // Accept either spelling of the same directory.
    let back = [fixture.repo(), repo.clone()]
        .iter()
        .any(|candidate| all.contains(&format!("Session is now back in {}.", candidate.display())));
    assert!(
        back,
        "the result must name the launch directory {repo:?}, not the worktree; \
         bodies={bodies:?}"
    );
    // (3) `keep` left the worktree on disk; only the session record went.
    assert!(
        worktree.is_dir(),
        "`action: keep` must not delete {}",
        worktree.display()
    );

    let path = fixture.only_session_file();
    let id = Fixture::session_id(&path);
    let session = Fixture::read_session(&path);
    let metadata = &session["metadata"];
    assert!(
        metadata["worktree"].is_null(),
        "an exited session must not keep the worktree name; metadata={metadata}"
    );
    assert_eq!(
        metadata["worktree_state"],
        json!(null),
        "`saveWorktreeState(null)` records an explicit exit, distinct from \
         `None` (never entered); metadata={metadata}"
    );
    assert_eq!(
        canonical(&record_path(&metadata["cwd"])),
        repo,
        "the session's cwd must be the launch directory again; metadata={metadata}"
    );
    // The record is a `worktree-state` exit, so nothing in it may still point at
    // the worktree.
    assert!(
        !metadata.to_string().contains(&worktree_text),
        "no metadata field may still name the worktree ({worktree_text}); \
         metadata={metadata}"
    );

    // (4) A follow-up turn runs from the launch directory: the git snapshot names
    // `main` and not the worktree branch.
    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["--resume", &id, "-p", AFTER_PROMPT],
    );
    let bodies = mock.drain();
    assert_eq!(
        out.status.code(),
        Some(0),
        "the follow-up run must succeed; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let after = bodies_with(&bodies, AFTER_PROMPT);
    assert!(
        !after.is_empty(),
        "the follow-up turn must reach the provider with {AFTER_PROMPT:?}; \
         bodies={bodies:?}"
    );
    for wire in &after {
        assert!(
            wire.contains(&format!("Current branch: {original_branch}")),
            "after the exit the process must be on {original_branch:?}, not in \
             the worktree; wire={wire}"
        );
        assert!(
            !wire.contains("Current branch: worktree-topic"),
            "the follow-up turn must not still be inside the worktree; wire={wire}"
        );
    }

    // The resumed session must not re-enter the worktree it exited: the transcript
    // says the last `worktree-state` entry was an exit
    // (`rust/session.rs:1091-1105`).
    let resumed = Fixture::read_session(&path);
    assert!(
        resumed["metadata"]["worktree"].is_null(),
        "`--resume` must not restore an exited worktree; metadata={}",
        resumed["metadata"]
    );
    assert_eq!(
        canonical(&record_path(&resumed["metadata"]["cwd"])),
        repo,
        "the resumed session's cwd is the launch directory; metadata={}",
        resumed["metadata"]
    );
}
