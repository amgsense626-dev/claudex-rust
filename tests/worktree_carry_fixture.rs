//! PIN-WIRING — the two §C worktree residuals that only a real process can
//! observe: `/clear` and `/branch` carry the worktree record, and a
//! `--worktree` session can `ExitWorktree` with `remove`.
//!
//! ## Why this file exists
//!
//! `tests/worktree_write_fixture.rs` pins the fresh record, the resume
//! re-entry and one `ExitWorktree` round trip with `action: "keep"`. The
//! residuals list (`.loop/24h-100/RESIDUALS.md` §C) still named three things as
//! untested, and this file covers them at the CLI level:
//!
//! ```text
//! /clear carry            rust/main.rs:19286  (clear_conversation)
//! /branch carry           rust/main.rs:4661   (Action::Branch)
//! ExitWorktree remove     rust/tools/worktree_session.rs:919-1074
//! ```
//!
//! Legacy writes the record in three places and all three re-save the *live*
//! record, never a copy of the transcript's:
//!
//! * `/clear` — `src/commands/clear/conversation.ts:239-241`:
//!   `const worktreeSession = getCurrentWorktreeSession(); if (worktreeSession)
//!   saveWorktreeState(worktreeSession)`. The `if` matters: a session that
//!   never entered a worktree writes *nothing*, which is why the target's
//!   `worktree_state` key stays absent rather than becoming `null`.
//! * `/branch` — `src/screens/REPL.tsx:1922-1923`, same re-persist, because
//!   `forkLog` carries no `worktreeSession` (`:1905`).
//! * `ExitWorktree` — `src/tools/ExitWorktreeTool/ExitWorktreeTool.ts:290`
//!   `await cleanupWorktree()`, whose `worktree.ts:823` chdirs to
//!   `originalCwd` and whose `:869-884` deletes the temporary branch when the
//!   action is `remove`.
//!
//! `saveWorktreeState` (`src/utils/sessionStorage.ts:2935-2966`) copies the
//! record verbatim, so the carried `sessionId` is still the **creating**
//! session's id. That is the discriminator this file uses: a carried record
//! names a different session than the file it now lives in, while a record
//! re-stamped by its writer would name itself.
//!
//! ## What each test pins
//!
//! * `clearing_a_worktree_session_carries_the_record_into_the_new_session` —
//!   `-p "/clear" --worktree topic` writes a second session file whose
//!   `metadata.worktree` and `metadata.worktree_state` are the source's live
//!   record, with `sessionId` still the source's id and the source file left
//!   intact.
//! * `branching_a_worktree_session_carries_the_record_into_the_branch` — the
//!   same for `/branch`. `fork_for_branch` deliberately drops the inherited
//!   record (`rust/session.rs:1569`), so a passing assertion cannot come from
//!   inheritance.
//! * `removing_a_dirty_worktree_needs_discard_changes_then_returns_to_the_repo`
//!   — the `remove` arm: a dirty worktree refuses without `discard_changes`
//!   (worktree and record untouched), then accepts with it, deletes the
//!   directory, drops it from `git worktree list`, and records the explicit
//!   exit; a follow-up process runs from the launch branch.
//! * `clearing_a_session_without_a_worktree_does_not_invent_one` — the
//!   control for the carries: `/clear` with no live record writes no
//!   `worktree_state` key at all (legacy's `if (worktreeSession)`).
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
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// A model whose context window is known.
const MODEL: &str = "claude-sonnet-4-6";
const CREATE_PROMPT: &str = "R2WT_CARRY_CREATE_PROMPT";
const EXIT_PROMPT: &str = "R2WT_CARRY_EXIT_DIRTY_PROMPT";
const DISCARD_PROMPT: &str = "R2WT_CARRY_EXIT_DISCARD_PROMPT";
const AFTER_PROMPT: &str = "R2WT_CARRY_AFTER_EXIT_PROMPT";

fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-r2-worktree-carry")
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

/// Whether this request is the model's FIRST look at `prompt`, i.e. the last
/// message is the user turn carrying it.
///
/// Keying on the last message is what makes the tool call land exactly once: a
/// resumed session replays earlier turns (including earlier tool results), so
/// "the body mentions the prompt" is true for the follow-up request too, and a
/// route that re-issued the call would loop forever.
fn prompt_turn(body: &Value, prompt: &str) -> bool {
    body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .is_some_and(|message| {
            message["role"] == "user" && message["content"].to_string().contains(prompt)
        })
}

/// `remove` without `discard_changes`: the refusal arm.
fn route_dirty_refusal(body: &Value) -> String {
    if prompt_turn(body, EXIT_PROMPT) {
        tool_call_reply(
            "call-exit-refused",
            "ExitWorktree",
            json!({"action": "remove"}),
        )
    } else {
        reply()
    }
}

/// `remove` with `discard_changes: true`: the discard arm.
fn route_discard(body: &Value) -> String {
    if prompt_turn(body, DISCARD_PROMPT) {
        tool_call_reply(
            "call-exit-discarded",
            "ExitWorktree",
            json!({"action": "remove", "discard_changes": true}),
        )
    } else {
        reply()
    }
}

/// A loopback provider that reports every request body it is sent.
///
/// Accepts until dropped, so an extra round trip (a title request, a retry)
/// cannot hang the mock; the assertions look for the request that carries the
/// prompt they care about.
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

    /// Where `--worktree <name>` puts the tree (`lifecycle::create_git_worktree`).
    fn worktree(&self, name: &str) -> PathBuf {
        self.repo().join(".claude").join("worktrees").join(name)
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

    /// A committed repository on a known branch, so a follow-up turn's git
    /// snapshot can name the branch the launch directory was on.
    fn init_repository(&self) {
        self.git(&["init"]);
        self.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        self.git(&["config", "user.email", "codeness@example.invalid"]);
        self.git(&["config", "user.name", "CodeNess"]);
        std::fs::write(self.repo().join("README"), "fixture").expect("README written");
        self.git(&["add", "README"]);
        self.git(&["commit", "-m", "initial"]);
    }

    fn session_files(&self) -> Vec<PathBuf> {
        let mut files = std::fs::read_dir(self.sessions())
            .expect("the run created a sessions directory")
            .map(|entry| entry.expect("session entry").path())
            .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
            .collect::<Vec<_>>();
        files.sort();
        files
    }

    fn only_session_file(&self) -> PathBuf {
        let files = self.session_files();
        assert_eq!(files.len(), 1, "exactly one session file, got {files:?}");
        files.into_iter().next().expect("the only session file")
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

    /// The `(source, child)` pair of the two files a carry writes: the child is
    /// the lineage `/clear` or `/branch` created, and its `parent_id` names the
    /// file it was forked from.
    fn source_and_child(&self) -> (PathBuf, PathBuf) {
        let files = self.session_files();
        assert_eq!(
            files.len(),
            2,
            "a carry persists the new lineage beside the source, got {files:?}"
        );
        for child in &files {
            let session = Self::read_session(child);
            let Some(parent) = session["parent_id"].as_str() else {
                continue;
            };
            if let Some(source) = files
                .iter()
                .find(|path| Self::session_id(path.as_path()) == parent)
            {
                return (source.clone(), child.clone());
            }
        }
        panic!("neither session file names the other as its parent: {files:?}");
    }

    /// Paths `git worktree list --porcelain` reports, canonicalised.
    fn listed_worktrees(&self) -> Vec<PathBuf> {
        self.git_output(&["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|line| line.strip_prefix("worktree ").map(PathBuf::from))
            .map(|path| canonical(&path))
            .collect()
    }

    /// One isolated print-mode run from `cwd` against the loopback mock.
    ///
    /// Credential-like variables are removed rather than blanked, so a key in
    /// the operator's environment can never reach this child. `NODE_ENV` is
    /// removed because the transport answers with no meta context under
    /// `NODE_ENV=test` (`rust/context.rs:32`), which would delete the git
    /// snapshot the follow-up assertions read.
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
            // or remote flag would hide it and turn the follow-up probe into a
            // no-op assertion.
            "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS",
            "CLAUDE_CODE_REMOTE",
            // A stale interrupted-turn flag would queue a synthetic prompt
            // ahead of the prompt this test routes on.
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

/// A path-valued JSON field. `worktreePath`, `originalCwd` and `cwd` are
/// compared canonically: `originalCwd` is `current_dir()` while `worktreePath`
/// comes through git's canonical root, so byte equality is not the property
/// under test — the directory identity is.
fn record_path(value: &Value) -> PathBuf {
    PathBuf::from(value.as_str().expect("a path-valued record field"))
}

fn bodies_with(bodies: &[Value], marker: &str) -> Vec<String> {
    bodies
        .iter()
        .filter(|body| body.to_string().contains(marker))
        .map(Value::to_string)
        .collect()
}

/// The decoded text of every request body, for substring assertions.
///
/// Joining `Value::to_string()` would keep JSON escaping, so a Windows path in
/// a tool result would read `E:\\agent\\...` and never match the raw
/// `Path::display()` the test compares against. Walk the string leaves instead.
fn joined(bodies: &[Value]) -> String {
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
    for body in bodies {
        collect(body, &mut leaves);
    }
    leaves.join("\n")
}

fn assert_success(output: &Output, what: &str) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{what} must succeed; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The record a carry must have written, with the legacy anchor named in the
/// failure message. `worktree_state` is absent when nothing was re-saved and
/// `null` when the write was an explicit exit, so requiring an object rejects
/// both of the ways a broken carry could look "fine" at a glance.
fn carried_record<'a>(metadata: &'a Value, what: &str) -> &'a Value {
    let record = &metadata["worktree_state"];
    assert!(
        record.is_object(),
        "{what} must re-save the live worktree record; metadata={metadata}"
    );
    record
}

/// The pinned record fields every carry must reproduce, checked against
/// `saveWorktreeState`'s shape (`src/utils/sessionStorage.ts:2935-2966`).
fn assert_carried_record(record: &Value, fixture: &Fixture, creator: &str) {
    assert!(
        record.is_object(),
        "a successful carry writes the record object; record={record}"
    );
    let worktree = fixture.worktree("topic");
    assert_eq!(
        record["worktreeName"].as_str(),
        Some("topic"),
        "the carried record keeps the worktree name; record={record:?}"
    );
    assert_eq!(
        canonical(&record_path(&record["worktreePath"])),
        canonical(&worktree),
        "the carried record points at the same worktree; record={record:?}"
    );
    assert_eq!(
        canonical(&record_path(&record["originalCwd"])),
        canonical(&fixture.repo()),
        "the carried record keeps the launch directory; record={record:?}"
    );
    assert_eq!(
        record["worktreeBranch"].as_str(),
        Some("worktree-topic"),
        "the carried record keeps the branch; record={record:?}"
    );
    assert_eq!(
        record["sessionId"].as_str(),
        Some(creator),
        "`saveWorktreeState` copies the record verbatim \
         (src/utils/sessionStorage.ts:2949), so the carried sessionId is the \
         CREATOR's, not the writer's; record={record:?}"
    );
}

// ---------------------------------------------------------------------------
// (a) `/clear` carries the record into the new lineage
// ---------------------------------------------------------------------------

/// `-p "/clear" --worktree topic`: the cleared lineage must re-save the live
/// record (`clear/conversation.ts:239-241`). Two observations make this fail
/// if the carry is broken in either direction: the new file must own the
/// record, and its `sessionId` must still name the source (a re-stamp by the
/// writer would name the cleared session itself).
#[test]
fn clearing_a_worktree_session_carries_the_record_into_the_new_session() {
    let fixture = Fixture::new("clear");
    fixture.init_repository();
    let worktree = fixture.worktree("topic");

    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["-p", "/clear", "--worktree", "topic"],
    );

    assert_success(&out, "the --worktree /clear run");
    assert!(
        stdout(&out).contains("Conversation cleared."),
        "the /clear handler must run in print mode; stdout={:?} stderr={:?}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );

    let (source, cleared) = fixture.source_and_child();
    let source_id = Fixture::session_id(&source);
    let cleared_id = Fixture::session_id(&cleared);
    assert_ne!(source_id, cleared_id, "/clear starts a new lineage");

    let session = Fixture::read_session(&cleared);
    let metadata = &session["metadata"];
    assert_eq!(
        metadata["worktree"].as_str(),
        Some("topic"),
        "the cleared session is still in the worktree, so its name must carry; \
         metadata={metadata}"
    );
    assert_eq!(
        canonical(&record_path(&metadata["cwd"])),
        canonical(&worktree),
        "the cleared session's cwd is the worktree it was cleared in; metadata={metadata}"
    );
    let record = carried_record(metadata, "`/clear` (clear/conversation.ts:239-241)");
    assert_carried_record(record, &fixture, &source_id);

    // The source transcript is left intact for explicit resume.
    let original = Fixture::read_session(&source);
    assert!(
        original["metadata"]["worktree_state"].is_object(),
        "the source session keeps its own record; metadata={}",
        original["metadata"]
    );
    // The carry does not leave the worktree; only `ExitWorktree` does.
    assert!(
        worktree.is_dir(),
        "`/clear` must not delete {}",
        worktree.display()
    );
    assert!(
        fixture
            .listed_worktrees()
            .iter()
            .any(|path| *path == canonical(&worktree)),
        "the worktree is still registered with git"
    );
}

// ---------------------------------------------------------------------------
// (b) `/branch` carries the record into the branch
// ---------------------------------------------------------------------------

/// A `--worktree` conversation, then `-p "/branch carried"` on it: a branch
/// re-saves the process's live record (`REPL.tsx:1922-1923`) even though
/// `forkLog` carries none. `fork_for_branch` drops the inherited value
/// (`rust/session.rs:1569`), so the record can only be there because the carry
/// wrote it.
///
/// The branch needs a conversation to fork: `fork_for_branch` refuses an empty
/// session with `No conversation to branch` (`rust/session.rs:1524-1526`), the
/// same refusal legacy's `branch.ts` carries.
#[test]
fn branching_a_worktree_session_carries_the_record_into_the_branch() {
    let fixture = Fixture::new("branch");
    fixture.init_repository();
    let worktree = fixture.worktree("topic");

    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["-p", CREATE_PROMPT, "--worktree", "topic"],
    );
    let _ = mock.drain();
    assert_success(&out, "the creating --worktree run");
    let source = fixture.only_session_file();
    let source_id = Fixture::session_id(&source);

    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["--resume", &source_id, "-p", "/branch carried"],
    );

    assert_success(&out, "the --worktree /branch run");
    let printed = stdout(&out);
    assert!(
        printed.contains("Branched conversation \"carried\"."),
        "the /branch handler must run; stdout={printed:?}"
    );

    let (source_file, branch) = fixture.source_and_child();
    assert_eq!(
        Fixture::session_id(&source_file),
        source_id,
        "the branch was forked from the session this test resumed"
    );
    let branch_id = Fixture::session_id(&branch);
    assert!(
        printed.contains(&format!("To resume the original: claude -r {source_id}")),
        "the branch message names the source it was forked from; \
         stdout={printed:?}"
    );

    let session = Fixture::read_session(&branch);
    assert_eq!(
        session["name"].as_str(),
        Some("carried (Branch)"),
        "the branch gets its own title, not the source's; session={session}"
    );
    let metadata = &session["metadata"];
    assert_eq!(
        metadata["worktree"].as_str(),
        Some("topic"),
        "the branch is still in the worktree, so its name must carry; \
         metadata={metadata}"
    );
    assert_eq!(
        canonical(&record_path(&metadata["cwd"])),
        canonical(&worktree),
        "the branch's cwd is the worktree; metadata={metadata}"
    );
    let record = carried_record(metadata, "`/branch` (REPL.tsx:1922-1923)");
    assert_carried_record(record, &fixture, &source_id);
    assert_ne!(branch_id, source_id, "a branch is a new lineage");
}

// ---------------------------------------------------------------------------
// (c) `ExitWorktree` with `remove`: refusal, then discard, then the repo
// ---------------------------------------------------------------------------

/// The `remove` round trip the residuals list as untested. Three process runs
/// against one session:
///
/// 1. `--worktree topic` creates the tree, then the test dirties it from the
///    outside (one untracked file) — the state `discard_changes` exists for.
/// 2. `--resume` the session at the launch directory, model issues
///    `ExitWorktree {"action":"remove"}`: the tool must REFUSE and report the
///    uncommitted file, leaving the directory and the record untouched
///    (`worktree_session.rs:966-1002`).
/// 3. `--resume` again with `discard_changes: true`: the directory must be
///    gone, `git worktree list` must no longer name it, and the session must
///    record the exit (`worktree`: null, `worktree_state`: null) with its cwd
///    back at the launch directory. A fresh process then proves the launch
///    branch again via the git snapshot in its system context.
///
/// Residual this test deliberately does NOT assert (production gap, read from
/// the current tree): legacy's `cleanupWorktree` also deletes the temporary
/// branch (`src/utils/worktree.ts:869-884`, `git branch -D worktree-<name>`),
/// while `remove_worktree` (`rust/tools/worktree_session.rs:479-493`) only runs
/// `git worktree remove --force`. A plain `git worktree remove --force` leaves
/// the branch behind, so the port inherits that difference; the test cannot
/// assert the deletion without failing on today's code.
#[test]
fn removing_a_dirty_worktree_needs_discard_changes_then_returns_to_the_repo() {
    let fixture = Fixture::new("exit-remove");
    fixture.init_repository();
    let original_branch = fixture.git_output(&["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(original_branch, "main");
    let worktree = fixture.worktree("topic");
    let repo = canonical(&fixture.repo());

    // (1) Create the worktree session.
    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["-p", CREATE_PROMPT, "--worktree", "topic"],
    );
    let _ = mock.drain();
    assert_success(&out, "the creating --worktree run");
    assert!(
        worktree.is_dir(),
        "the fixture's worktree must exist: {}",
        worktree.display()
    );
    let path = fixture.only_session_file();
    let id = Fixture::session_id(&path);
    // Dirty the tree the way a user's edits would: one untracked file.
    std::fs::write(worktree.join("dirty.txt"), "uncommitted\n").expect("dirty file written");

    // (2) `remove` without `discard_changes` must refuse.
    let mock = Mock::routed(route_dirty_refusal);
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &[
            "--resume",
            &id,
            "-p",
            EXIT_PROMPT,
            "--tools",
            "ExitWorktree",
            "--allowed-tools",
            "ExitWorktree",
        ],
    );
    let bodies = mock.drain();
    assert_success(&out, "the refusal run");
    let text = joined(&bodies);
    assert!(
        !bodies_with(&bodies, EXIT_PROMPT).is_empty(),
        "the exit turn must reach the provider; bodies={bodies:?}"
    );
    assert!(
        text.contains("Worktree has 1 uncommitted file."),
        "a dirty worktree must be reported, not removed; bodies={text}"
    );
    assert!(
        text.contains("discard_changes: true"),
        "the refusal must tell the model how to proceed; bodies={text}"
    );
    assert!(
        worktree.is_dir(),
        "a refused remove must not delete {}",
        worktree.display()
    );
    let session = Fixture::read_session(&path);
    assert!(
        session["metadata"]["worktree_state"].is_object(),
        "a refused remove must not touch the record; metadata={}",
        session["metadata"]
    );

    // (3) `remove` with `discard_changes: true` must remove the tree.
    let mock = Mock::routed(route_discard);
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &[
            "--resume",
            &id,
            "-p",
            DISCARD_PROMPT,
            "--tools",
            "ExitWorktree",
            "--allowed-tools",
            "ExitWorktree",
        ],
    );
    let bodies = mock.drain();
    assert_success(&out, "the discard run");
    let text = joined(&bodies);
    assert!(
        text.contains("Exited and removed worktree at"),
        "the discard turn must report the removal; bodies={text}"
    );
    assert!(
        text.contains("Discarded 1 uncommitted file."),
        "the result must name what was discarded; bodies={text}"
    );
    let back = [fixture.repo(), repo.clone()].iter().any(|candidate| {
        text.contains(&format!("Session is now back in {}.", candidate.display()))
    });
    assert!(
        back,
        "the result must name the launch directory {}; bodies={text}",
        repo.display()
    );

    assert!(
        !worktree.exists(),
        "`action: remove` with `discard_changes` must delete {}",
        worktree.display()
    );
    let listed = fixture.listed_worktrees();
    assert!(
        !listed.iter().any(|path| *path == canonical(&worktree)),
        "git must no longer register the removed worktree; listed={listed:?}"
    );

    let session = Fixture::read_session(&path);
    let metadata = &session["metadata"];
    assert!(
        metadata["worktree"].is_null(),
        "an exited session must not keep the worktree name; metadata={metadata}"
    );
    assert_eq!(
        metadata["worktree_state"],
        json!(null),
        "the exit is recorded as an explicit null (`saveWorktreeState(null)`), \
         distinct from a session that never entered; metadata={metadata}"
    );
    assert_eq!(
        canonical(&record_path(&metadata["cwd"])),
        repo,
        "the session's cwd is the launch directory again; metadata={metadata}"
    );

    // (4) A follow-up process runs from the launch directory: the git snapshot
    // names `main`, so the exit really returned the session to the repo.
    let mock = Mock::start();
    let out = fixture.cli(
        &fixture.repo(),
        &mock.address,
        &["--resume", &id, "-p", AFTER_PROMPT],
    );
    let bodies = mock.drain();
    assert_success(&out, "the follow-up run");
    let after = bodies_with(&bodies, AFTER_PROMPT);
    assert!(
        !after.is_empty(),
        "the follow-up turn must reach the provider; bodies={bodies:?}"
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
}

// ---------------------------------------------------------------------------
// (d) Control: `/clear` invents no record for a session without a worktree
// ---------------------------------------------------------------------------

/// Legacy guards the re-save with `if (worktreeSession)`
/// (`clear/conversation.ts:238-241`), so a plain session's cleared lineage has
/// no `worktree_state` key at all — not `null`, which means "exited". This is
/// the control that stops (a) passing because every `/clear` gains a record.
#[test]
fn clearing_a_session_without_a_worktree_does_not_invent_one() {
    let fixture = Fixture::new("clear-control");

    let mock = Mock::start();
    let out = fixture.cli(&fixture.project(), &mock.address, &["-p", "/clear"]);

    assert_success(&out, "the plain /clear run");
    assert!(
        stdout(&out).contains("Conversation cleared."),
        "the /clear handler must run; stdout={:?}",
        stdout(&out)
    );

    // `SessionState::open` creates and saves the source (`SessionStore::create`,
    // `rust/session.rs:3621-3630`), so the control has two files: the source and
    // the cleared lineage, which declares the source as its parent.
    let files = fixture.session_files();
    assert_eq!(
        files.len(),
        2,
        "`/clear` persists a new lineage beside the source, got {files:?}"
    );
    let cleared = files
        .iter()
        .find(|path| Fixture::read_session(path.as_path())["parent_id"].is_string())
        .cloned()
        .unwrap_or_else(|| panic!("the cleared lineage names its parent: {files:?}"));
    let session = Fixture::read_session(&cleared);
    let metadata = &session["metadata"];
    assert!(
        metadata["worktree"].is_null(),
        "a session that never entered a worktree must not gain a name; \
         metadata={metadata}"
    );
    assert!(
        metadata.get("worktree_state").is_none(),
        "legacy writes nothing when no record is live (`if (worktreeSession)`), \
         so the key must be absent rather than null; metadata={metadata}"
    );
    // A slash-only run never commits a turn, so `metadata.cwd` is only present
    // if a startup path set it; when it is there it must still be the directory
    // the process ran in (legacy's `projectRoot` is not moved by `/clear`).
    if let Some(cwd) = metadata.get("cwd").filter(|value| !value.is_null()) {
        assert_eq!(
            canonical(&record_path(cwd)),
            canonical(&fixture.project()),
            "the cleared session stays in the directory it ran in; metadata={metadata}"
        );
    }
}
