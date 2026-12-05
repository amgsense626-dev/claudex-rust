//! Lane r59-pairwire: the PR-attribution call site must FORWARD the transcript
//! pair it computes, and this file is what fails if it stops.
//!
//! ## The defect class this exists for
//!
//! `attribution::get_enhanced_pr_attribution` takes `prompt_count` and
//! `memory_access_count` as inputs (`rust/attribution.rs:467-490`), while the
//! producer of that pair — `session::transcript_stats` (`rust/session.rs:1123`,
//! 36 rows pinned against live legacy by r58-stats) — sat with **zero external
//! callers**. The call site in `rust/commands.rs` answered it with literals:
//!
//! ```text
//!   claude_percent: None,
//!   prompt_count: 0,
//!   memory_access_count: 0,
//! ```
//!
//! So every test in the tree could stay green while the pair was thrown away:
//! the formatter's own byte tests (`attribution.rs:925`, `:939`) pass their
//! counts in directly and never see a caller, and `session`'s tests call the
//! producer and never see the consumer. `memory_file_detection.rs:1081` named
//! exactly this failure — "`(0% 0-shotted by …, 2 memories recalled)`" — and
//! `.loop/r58-lanes/STATS-NEXT-SITE.md` §"What the person applying this must
//! run", step 3, is the requirement met here: *"nothing today asserts the
//! caller passes the pair it got."*
//!
//! ## Why the assertions run the real binary and read the wire
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so an integration target
//! cannot `use codeness::commands::…` — the structural fact
//! `tests/api_protocol_verification.rs:9`, `tests/colour_band_fixture.rs:6` and
//! `tests/memory_file_wiring_fixture.rs:6` each record for their own subject. A
//! source-text fixture (the shape `colour_band_fixture.rs` uses) would also have
//! been too weak: reading for `stats.prompt_count` inside
//! `enhanced_pr_attribution` is satisfied by a caller that computes the pair and
//! re-zeroes it one statement later — precisely the mutation this file must
//! catch.
//!
//! So the seam is `codeness -p /commit-push-pr` for a session whose transcript is
//! on disk. `/commit-push-pr` builds the prompt and hands it to the model
//! (`rust/main.rs:661-692` dispatches, `handle_action`'s `Action::Prompt` arm at
//! `:2270` calls `ask`), so the rendered attribution line is asserted where it
//! provably arrives: the request body, captured on a loopback provider exactly
//! as `tests/attachment_prompt_fixture.rs` captures `@`-mention bytes. The model
//! answers `finish_reason: stop`, nothing leaves the machine, and no real
//! endpoint is reachable — the base URL is pinned under both names because
//! `managedEnv.ts:204-214` deletes `ANTHROPIC_BASE_URL` alone
//! (PREFLIGHT §1a; the rule `tests/api_protocol_verification.rs:286-295` states).
//!
//! ## What is NOT proven here, stated plainly
//!
//! * `claude_percent` is asserted as `0` **because it must be**: it is
//!   structurally 0 in this build (roster item 4; the full argument is in the doc
//!   comment on `enhanced_pr_attribution` in `rust/commands.rs`, and live legacy
//!   answered `claude_percent: 0` for all 36 golden rows, including rows where
//!   the enhanced string did appear). Filling it from the Rust file tracker —
//!   which records modifications with no feature gate, unlike this shipped tree —
//!   would emit a non-zero percent where legacy prints `0%`. If someone wires
//!   it, the `0%` assertions go red: the correct outcome, not a test to relax.
//! * `sanitize_path` is restated here (it is private to the binary) for the one
//!   input used, an absolute temp path far under the 200-char truncation limit.
//!   If the two ever disagree the transcript simply is not where the command
//!   looks, and the first test fails on the count — it cannot pass vacuously,
//!   because an unreadable transcript means the zero pair and therefore the bare
//!   default line, which is the second test's positive assertion.
//! * One request is expected and asserted. A tool-call loop would change that,
//!   so the canned reply carries no tool calls.
//!
//! ## Doc claims in OTHER files this merge makes stale (not this lane's files)
//!
//! Written here rather than only in a report because `.lane/` is gitignored and
//! dies with the lane — the lesson WAVE59.md records. Each is a reachability
//! sentence, not a behaviour, so nothing below is weaker for the staleness.
//!
//! * `rust/memory_file_detection.rs:953` — "`is_memory_file_access` … IMPLEMENTED,
//!   not reachable", and `:1067-1069` "three things still stand between it and a
//!   caller". It now has one, through this call site:
//!   `commands.rs` → `session::transcript_stats` → `count_memory_file_access` →
//!   `is_memory_file_access` (`session.rs:1297`). Correct status: reachable from
//!   `/commit-push-pr`; still NOT reachable from the PostToolUse hook path, which
//!   remains analytics-only.
//! * `rust/memory_file_detection.rs:1053-1054` cites the literals at
//!   "`commands.rs:9734`" / "`:9724`" / "`:9935`" as the unwired site. The lines
//!   have moved again (they read `:9908-9912` at this lane's base `af789e1` and
//!   are gone after it) — which is the same drift `:1058-1061` warns about. The
//!   site should be located by signature: `fn enhanced_pr_attribution`.
//! * `rust/memory_file_detection.rs:1055-1057` — `count_user_prompts_in_messages`
//!   "has **no non-test caller**". It had one non-test caller already, before
//!   this merge (`session.rs:1234`, inside `count_user_prompts_from_entries`);
//!   what it had none of was a caller REACHABLE from the CLI. That is what this
//!   merge supplies. The distinction matters for the next reader of that note:
//!   "uncalled" and "unreachable" are different claims and the note conflated
//!   them.
//! * `rust/attribution.rs:471` — "`getTranscriptStats().promptCount` (`:251-282`,
//!   **unported reader**)". The reader is ported (`session::transcript_stats`)
//!   and now called here; `claude_percent` at `:469` remains the one input no
//!   production caller can supply, for the reason in
//!   `enhanced_pr_attribution`'s doc comment in `rust/commands.rs`.
//! * `calculate_commit_attribution` (`rust/commit_attribution.rs`) is still
//!   uncalled, and that is the CORRECT state per roster item 4 — see the
//!   `claude_percent: None` argument. It should not be "cleaned up" into a call.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// The session id every run uses. `--session-id` is honoured by
/// `SessionState::open` (`rust/main.rs:8029-8031`, `locator.new_or_load`), which
/// also binds it as the process session id (`:8050`) — the value legacy's
/// `getTranscriptPath()` reads (`sessionStorage.ts:202-205`) and the one
/// `commands.rs::attribution_transcript_path` resolves through. Alphanumeric
/// only: `session::sanitize_path` (`rust/session.rs:118-131`) keeps just
/// `[A-Za-z0-9]`, so any other separator silently moves the project directory.
const SESSION_ID: &str = "ee55ff66-aa77-4b88-9c99-334455667788";

/// The model in the fixture home's `settings.json`, which is what
/// `resolved_attribution_model` (`commands.rs:9886`) reaches once `--model` and
/// `ANTHROPIC_MODEL` are accounted for. Both spellings are the same string, so
/// `sanitize_model_name` (`attribution.rs:307-325`) returns it unchanged via its
/// `opus-4-6` arm.
const FIXTURE_MODEL: &str = "claude-opus-4-6";

/// The whole rendered line in each of the three states the call site can be in.
const PAIR_TAIL: &str = "(0% 3-shotted by claude-opus-4-6, 2 memories recalled)";
const POST_BOUNDARY_TAIL: &str = "(0% 1-shotted by claude-opus-4-6)";
const DEFAULT_PR_LINE: &str = "Generated with [Claude Code](https://claude.com/claude-code)";

/// One fixture run: a throwaway cwd holding a committed repo, a Rust-native
/// config home, and a legacy (`CLAUDE_CONFIG_DIR`) home.
struct Run {
    root: PathBuf,
    config: PathBuf,
    legacy: PathBuf,
}

/// `<crate>/.lane/probe` — gitignored scratch (PREFLIGHT §1a), and the only
/// place on this box whose absolute spelling is stable across a process spawn.
fn scratch_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".lane")
        .join("probe")
}

impl Run {
    /// `commit_push_pr_prompt_with_attribution` runs four real `git` commands
    /// (`status`, `diff HEAD`, `branch --show-current`, `<default>...HEAD`)
    /// BEFORE it reaches the attribution text, so the cwd must be a repo with a
    /// commit — otherwise the command bails in `git_output` and every assertion
    /// below would be about the wrong failure.
    ///
    /// # Why the scratch root is not a `tempdir()`
    ///
    /// The transcript the command reads is addressed by
    /// `sanitize_path(std::env::current_dir())` **of the child process**, so the
    /// fixture has to predict the child's cwd spelling. `tempfile::tempdir()`
    /// yields `C:\Users\ADMINI~1\AppData\Local\Temp\…` on this box (8.3 short
    /// form, measured with `python -c "import tempfile; print(tempfile.gettempdir())"`),
    /// while the child's `current_dir()` resolves the long form. Those two
    /// spellings put the transcript in a directory nothing reads, the run answers
    /// the zero pair, and every positive assertion here fails for a reason that
    /// has nothing to do with the wiring — the exact silent-disable class this
    /// project already recorded for Windows path spelling (`/c/Users/ADMINI~1` vs
    /// canonical vs `\\?\`). So the scratch lives under the crate root:
    /// drive-lettered, long-form, space-free, byte-identical on both sides of the
    /// spawn.
    fn new(tag: &str) -> Run {
        let root = scratch_root().join(format!("proj-{tag}"));
        // Each test owns its own `tag`, so a parallel cargo run cannot have one
        // test clearing another's tree.
        let _ = std::fs::remove_dir_all(&root);
        let config = root.join("config");
        let legacy = root.join("legacy-home");
        std::fs::create_dir_all(&config).expect("config dir");
        std::fs::create_dir_all(&legacy).expect("legacy dir");
        // The attribution model comes from the settings FILE as well as `--model`:
        // `commit_push_pr_prompt` is handed `state.model_override`, and the slash
        // runtime that would carry it is never installed on the print path
        // (`install_slash_runtime` has no caller outside `commands.rs`), so argv
        // sets the client's model while the ATTRIBUTION falls through to settings.
        std::fs::write(
            config.join("settings.json"),
            format!("{{\"model\":\"{FIXTURE_MODEL}\"}}"),
        )
        .expect("write settings");
        git(&root, &["init"]);
        git(&root, &["config", "user.email", "pairwire@example.invalid"]);
        git(&root, &["config", "user.name", "Pairwire"]);
        std::fs::write(root.join("README"), "pairwire fixture\n").expect("write README");
        git(&root, &["add", "README"]);
        git(&root, &["commit", "-m", "initial"]);
        Run {
            root,
            config,
            legacy,
        }
    }

    /// The transcript a run under `--session-id pairwire59session` reads:
    /// `<config>/data/projects/<sanitizePath(cwd)>/<SESSION_ID>.jsonl` — the one
    /// spelling of "this session's JSONL" in `rust/` (`git_operation.rs:845`,
    /// shared by `/color` at `commands.rs:10617` and the subagent writer). The
    /// `data/projects` shape is confirmed by
    /// `tests/git_operation_wiring_fixture.rs::written_transcripts`.
    fn transcript(&self) -> PathBuf {
        self.config
            .join("data")
            .join("projects")
            .join(sanitize_path(&self.root.to_string_lossy()))
            .join(format!("{SESSION_ID}.jsonl"))
    }

    /// `/commit-push-pr` against the loopback provider at `base_url`.
    fn commit_push_pr(&self, base_url: &str) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
        command
            .current_dir(&self.root)
            .env("CODENESS_CONFIG_DIR", &self.config)
            // The Rust port reads `~/.doge` for legacy scopes only; here it is a
            // fixture directory, and it is ALSO what
            // `MemoryDetectionEnv::config_dir` becomes (`session.rs:1361`, via
            // `legacy_config_home()`) — the root the `session-memory` arm of the
            // predicate tests against.
            .env("CLAUDE_CONFIG_DIR", &self.legacy)
            .env("CODENESS_API_KEY", "pairwire-fixture-key")
            // Containment, not a live leg: the base URL is pinned so a
            // regression reaches a closed port instead of the host proxy this box
            // inherits (PREFLIGHT §1a).
            .env("CODENESS_BASE_URL", base_url)
            .env("ANTHROPIC_BASE_URL", base_url)
            // `context.rs:31-33` suppresses injected meta context under
            // `NODE_ENV=test`; an inherited value would change the request.
            .env_remove("NODE_ENV")
            // The attribution model falls through to settings only if
            // `ANTHROPIC_MODEL` is unset; on this box it can be inherited.
            .env_remove("ANTHROPIC_MODEL")
            .env_remove("CLAUDE_CODE_SIMPLE")
            .env_remove("CLAUDE_CODE_REMOTE")
            .env_remove("CLAUDE_CODE_REMOTE_MEMORY_DIR")
            .env_remove("CLAUDE_COWORK_MEMORY_PATH_OVERRIDE")
            .env_remove("USER_TYPE")
            .env_remove("CLAUDE_CODE_UNDERCOVER")
            // Auto memory must be ON for the memory leg to resolve a root at all
            // (`session.rs:1373-1375`: `auto_mem_path` is `None` when disabled).
            // "0" is the explicit not-disabled spelling
            // (`prompt_memory.rs:70-81`), immune to an inherited "1".
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "0")
            // `git` is not on PATH by default on this box (PREFLIGHT §1) and the
            // prompt builder shells out to it before touching attribution.
            .env_prepend_git_path();
        command.args([
            "--api-format",
            "openai",
            "--base-url",
            base_url,
            "--model",
            FIXTURE_MODEL,
            "-p",
            "/commit-push-pr",
            "--session-id",
            SESSION_ID,
        ]);
        let output = command.output().expect("the codeness binary runs");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "the slash command failed (status {:?}).\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
            output.status
        );
        output
    }
}

/// `Command` has no prepend, and the pinned mingit directory is spelled
/// differently per platform on this box — the same three candidates
/// `tests/memory_file_wiring_fixture.rs:101-112` tries.
trait PrependGitPath {
    fn env_prepend_git_path(&mut self) -> &mut Self;
}

impl PrependGitPath for Command {
    fn env_prepend_git_path(&mut self) -> &mut Self {
        let separator = if cfg!(windows) { ";" } else { ":" };
        let Some(candidate) = [r"E:\tools\mingit\cmd", "/e/tools/mingit/cmd"]
            .into_iter()
            .find(|dir| Path::new(dir).is_dir())
        else {
            return self;
        };
        let mut value = std::ffi::OsString::from(candidate);
        value.push(separator);
        value.push(std::env::var_os("PATH").unwrap_or_default());
        self.env("PATH", value)
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new(git_program())
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Pairwire")
        .env("GIT_AUTHOR_EMAIL", "pairwire@example.invalid")
        .env("GIT_COMMITTER_NAME", "Pairwire")
        .env("GIT_COMMITTER_EMAIL", "pairwire@example.invalid")
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} could not run ({error})"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_program() -> std::ffi::OsString {
    for candidate in [
        r"E:\tools\mingit\cmd\git.exe",
        "/e/tools/mingit/cmd/git",
        "/e/tools/mingit/cmd/git.exe",
    ] {
        if Path::new(candidate).is_file() {
            return candidate.into();
        }
    }
    "git".into()
}

/// `session::sanitize_path` (`session.rs:118-136`) is private to the binary.
fn sanitize_path(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// One raw transcript line: a non-sidechain user turn with visible text — what
/// `attribution::count_user_prompts_in_messages` (`attribution.rs:414-459`)
/// counts. Deliberately the RAW entry shape `parseJSONL` yields (`type`,
/// `message`), not the typed `session_jsonl` record, because `transcript_stats`
/// uses the raw reader on purpose (`session.rs:1131-1141`, golden row
/// `duplicate-uuid-entries`, where the typed reader would under-count).
fn user_line(text: &str) -> Value {
    json!({
        "parentUuid": null,
        "isSidechain": false,
        "userType": "external",
        "cwd": "X:/pairwire",
        "sessionId": SESSION_ID,
        "type": "user",
        "message": {"role": "user", "content": text},
        "uuid": uuid_for(text),
        "timestamp": "2026-10-26T00:00:00.000Z",
    })
}

/// An assistant turn whose `Read` of a file under the legacy home's
/// `session-memory/` directory is what
/// `memory_file_detection::is_memory_file_access` counts, through the same
/// `detectSessionFileType` arm legacy runs (`memoryFileDetection.ts:40-59`):
/// under `env.config_dir`, containing `/session-memory/`, ending `.md`. The
/// input carries ONLY `file_path`, because all five tool schemas are
/// `z.strictObject` and a rejected block counts as nothing
/// (`memory_file_detection.rs:940-950`).
fn memory_read_line(legacy_home: &Path, name: &str) -> Value {
    let path = legacy_home
        .join("session-memory")
        .join(format!("{name}.md"));
    json!({
        "parentUuid": null,
        "isSidechain": false,
        "userType": "external",
        "cwd": "X:/pairwire",
        "sessionId": SESSION_ID,
        "type": "assistant",
        "uuid": uuid_for(&format!("assistant-{name}")),
        "timestamp": "2026-10-26T00:00:01.000Z",
        "message": {
            "role": "assistant",
            "model": FIXTURE_MODEL,
            "content": [{
                "type": "tool_use",
                "id": format!("toolu_{name}"),
                "name": "Read",
                "input": {"file_path": path.to_string_lossy()},
            }],
            "usage": {"input_tokens": 1, "output_tokens": 1},
        },
    })
}

/// A `compact_boundary` system line: `attribution.ts:267-274` slices to
/// everything AFTER the last one before either leg counts.
fn boundary_line() -> Value {
    json!({
        "type": "system",
        "subtype": "compact_boundary",
        "uuid": uuid_for("boundary"),
        "sessionId": SESSION_ID,
        "timestamp": "2026-10-26T00:00:02.000Z",
    })
}

/// Ids stay distinct so a count is never ambiguous about which line produced it.
fn uuid_for(seed: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut hasher);
    format!("{:016x}-pairwire", hasher.finish())
}

/// Write the transcript, creating the project directory the live writers create
/// (`session_jsonl::append_line` mkdirs the parent, `session_jsonl.rs:2573-2577`).
fn write_transcript(path: &Path, lines: &[Value]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("transcript project dir");
    }
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    std::fs::write(path, text).expect("write transcript");
}

/// A plain-JSON (non-SSE) chat completion with no tool calls, so the run makes
/// exactly one request and ends. The shape and the reason for it are
/// `tests/git_operation_wiring_fixture.rs:47-56`: `codeness -p` in openai format
/// reads `choices[].message`, and a `data:`-framed body is rejected.
fn stop_reply() -> String {
    json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}).to_string()
}

/// Loopback provider answering one request, returning its URL, the parsed body,
/// and the join handle. Modelled on `tests/git_operation_wiring_fixture.rs:60`.
fn provider_once() -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // Nonblocking so a run that never connects fails with the deadline message
    // instead of hanging `handle.join()` forever (`tests/attachment_prompt_fixture.rs:32`).
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let body = stop_reply();
        let deadline = Instant::now() + Duration::from_secs(60);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "the binary never connected");
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("fixture accept: {error}"),
            }
        };
        // Accepted sockets inherit the listener's non-blocking flag; force it
        // off so a read cannot race the client's first byte
        // (`tests/git_operation_wiring_fixture.rs:73-75`).
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 8192];
        let end = loop {
            let size = socket.read(&mut chunk).unwrap();
            assert!(size > 0, "request headers truncated");
            request.extend_from_slice(&chunk[..size]);
            if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap_or_else(|| panic!("no content-length in:\n{headers}"))
            .trim()
            .parse()
            .unwrap();
        while request.len() < end + length {
            let size = socket.read(&mut chunk).unwrap();
            assert!(size > 0, "request body truncated");
            request.extend_from_slice(&chunk[..size]);
        }
        let _ = sender.send(String::from_utf8_lossy(&request[end..end + length]).into_owned());
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (url, receiver, handle)
}

/// The USER turn the binary actually sent, as text.
///
/// Only user-role message content is kept, and it is asserted to be the
/// commit-push-pr prompt: the shipped system prompt carries the plain
/// `Generated with [Claude Code](…)` attribution string too (this very repo's
/// commit-message convention is written there), so flattening every message would
/// let a disappeared PR line pass on a system-prompt coincidence.
fn sent_prompt(run: &Run) -> String {
    let (url, receiver, handle) = provider_once();
    let output = run.commit_push_pr(&url);
    let text = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("the binary made one request");
    // The body is fully read and answered before the thread ends, so joining
    // first cannot deadlock on a request the client abandoned.
    handle.join().unwrap();
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("request body was not JSON ({error}): {text:.600}"));
    let user_turns: Vec<String> = parsed["messages"]
        .as_array()
        .expect("`messages` is an array")
        .iter()
        .filter(|message| message["role"] == "user")
        .map(|message| match &message["content"] {
            Value::String(content) => content.clone(),
            other => other.to_string(),
        })
        .collect();
    let prompt = user_turns.join("\n");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        prompt.contains("gh pr create"),
        "the commit-push-pr prompt never reached the model; the run sent \
         something else. user turns: {user_turns:?}\nstdout:\n{stdout}"
    );
    assert!(
        prompt.contains(DEFAULT_PR_LINE),
        "no PR-attribution line reached the model at all. stdout:\n{stdout}\nprompt:\n{prompt}"
    );
    prompt
}

#[test]
fn the_prompt_carries_the_pair_read_from_the_sessions_own_transcript() {
    // THE acceptance test (STATS-NEXT-SITE.md step 3): three user turns and two
    // memory reads in the transcript this session owns, and the forwarded string
    // must carry BOTH counts. Reverting the forwarding in `commands.rs` (back to
    // the two `0` literals) emits the bare default and fails this; re-zeroing
    // either field between the read and the call fails it too — the gap every
    // pre-existing test left open, because the formatter's own byte tests hand it
    // their counts and never see a caller.
    let run = Run::new("pair");
    let memory_dir = run.legacy.join("session-memory");
    std::fs::create_dir_all(&memory_dir).expect("session-memory dir");
    std::fs::write(memory_dir.join("first.md"), "# first\n").expect("write memory 1");
    std::fs::write(memory_dir.join("second.md"), "# second\n").expect("write memory 2");

    let transcript = run.transcript();
    write_transcript(
        &transcript,
        &[
            user_line("first prompt"),
            memory_read_line(&run.legacy, "first"),
            user_line("second prompt"),
            memory_read_line(&run.legacy, "second"),
            user_line("third prompt"),
        ],
    );
    assert!(
        transcript.is_file(),
        "the fixture transcript is not at {}",
        transcript.display()
    );

    let prompt = sent_prompt(&run);
    assert!(
        prompt.contains(PAIR_TAIL),
        "the forwarded attribution is not the (3, 2) pair from {} — the call site \
         is dropping or re-zeroing it. Expected `{PAIR_TAIL}` inside:\n{prompt}",
        transcript.display()
    );
    // Both legs moved, and each leg alone is a half-wiring: assert neither count
    // arrived as zero, so a caller that forwarded only one of the two cannot
    // pass on the strength of the other.
    assert!(
        !prompt.contains("(0% 0-shotted") && !prompt.contains("0 memories recalled"),
        "a zeroed leg appears in the forwarded string despite the pair being \
         non-zero in the transcript:\n{prompt}"
    );
}

#[test]
fn a_transcript_with_nothing_to_report_still_emits_the_plain_default_line() {
    // The zero arm, and the control that stops the test above from passing for
    // the wrong reason: with an empty transcript the AND at
    // `attribution.ts:364` (`claude_percent == 0 && prompt_count == 0 &&
    // memory_access_count == 0`) holds, so legacy emits the bare default with NO
    // parenthetical. A caller that emitted `(0% 0-shotted by X)` here — or that
    // interpolated the summary unconditionally — fails this while the positive
    // test still passes.
    let run = Run::new("empty");
    write_transcript(&run.transcript(), &[]);
    let prompt = sent_prompt(&run);
    assert!(
        !prompt.contains("-shotted"),
        "an empty transcript must yield the bare default attribution, not a \
         zero-filled enhanced one:\n{prompt}"
    );
    assert!(
        prompt.contains(DEFAULT_PR_LINE),
        "the default attribution disappeared:\n{prompt}"
    );
}

#[test]
fn a_compact_boundary_excludes_the_prompts_before_it() {
    // The forwarded pair is not "counts of the whole file": legacy slices at the
    // LAST `compact_boundary` (`attribution.ts:267-274`) before counting either
    // leg, and `transcript_stats` ports that slice
    // (`slice_after_last_compact_boundary`). A caller that counted the raw file
    // sends `4-shotted` where the spec says `1-shotted`, so this pins the slicing
    // THROUGH the call site rather than only inside the producer's own module.
    let run = Run::new("boundary");
    write_transcript(
        &run.transcript(),
        &[
            user_line("before one"),
            user_line("before two"),
            user_line("before three"),
            boundary_line(),
            user_line("after"),
        ],
    );
    let prompt = sent_prompt(&run);
    assert!(
        prompt.contains(POST_BOUNDARY_TAIL),
        "expected `{POST_BOUNDARY_TAIL}` — the slice at the last compact boundary \
         was not applied by the time the pair reached the formatter:\n{prompt}"
    );
    assert!(
        !prompt.contains("4-shotted"),
        "pre-boundary prompts leaked into the forwarded count:\n{prompt}"
    );
}
