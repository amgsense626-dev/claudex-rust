//! Black-box `Bash` tool execution on Windows — lane r140 `bashfollow`.
//!
//! `tools/shell_tools.rs` unit tests spawn the shell in-process, and
//! `tests/e2e_r123_tool_roundtrip.rs` proves one `echo` reaches the model. The
//! permission decision, the merged-stream result shape, the exit-status
//! semantics and cwd persistence had no end-to-end evidence at all. This file
//! supplies it by spawning the real `codeness` binary against a loopback
//! Messages endpoint and asserting on the SECOND (and, for the cwd case, THIRD)
//! request body — the model-facing bytes.
//!
//! The four contracts pinned here, and their legacy owners:
//!
//! * **Permission** — a command the default policy does not pre-approve reaches
//!   an ask whose model-facing text is `createPermissionRequestMessage`
//!   (`src/utils/permissions/permissions.ts:137-211`), and print mode has no
//!   prompt to answer it (`src/cli/print.ts:4276-4292` falls through to
//!   `hasPermissionsToUseTool`), so the command is denied and never runs.
//!   `--allowed-tools Bash` pre-approves the same call and it actually runs.
//!   `touch` is the probe because it is NOT read-only, so
//!   `bashToolCheckPermission` (`src/tools/BashTool/bashPermissions.ts:1050`)
//!   cannot auto-allow it.
//! * **Stream shape** — legacy gives the child ONE descriptor (`Shell.ts`
//!   `stdio: ['pipe', fd, fd]`), so `result.stdout` already contains stderr
//!   (`BashTool.tsx:686`), and `mapToolResultToToolResultBlockParam`
//!   (`:555-622`) sends that merged text with no `stdout:`/`stderr:` labels.
//! * **Exit status** — a non-zero status is not automatically an error:
//!   `interpretCommandResult` (`src/tools/BashTool/commandSemantics.ts:117`)
//!   exempts `grep`/`rg`/`find`/`diff`/`test`/`[` exit 1. A genuinely failed
//!   command becomes `Exit code N` followed by the merged output
//!   (`src/utils/toolErrors.ts:24-35`).
//! * **cwd** — a foreground `Bash` call persists `cd` into later calls through
//!   the `pwd -P >| <file>` trailer (`src/utils/shell/bashProvider.ts:112-196`)
//!   and `setCwd` (`src/utils/Shell.ts`). On Windows that round trip uses a
//!   POSIX path inside the shell and a native path in the process that reads
//!   it back.
//!
//! Loopback only, fake credentials only, no network egress. The mock shape is
//! copied from `tests/e2e_r123_tool_roundtrip.rs` (the Anthropic wire, so the
//! `tool_result` block and its `is_error` key are readable verbatim).

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Loopback Messages endpoint (same shape as e2e_r123_tool_roundtrip.rs)
// ---------------------------------------------------------------------------

struct Reply {
    body: String,
}

impl Reply {
    fn json(body: impl Into<String>) -> Self {
        Self { body: body.into() }
    }
}

#[derive(Debug, Clone)]
struct Captured {
    request_line: String,
    body: Value,
}

fn mock(
    replies: Vec<Reply>,
) -> (
    String,
    mpsc::Receiver<Vec<Captured>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut socket = loop {
                match listener.accept() {
                    Ok((connection, _)) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept: {error}"),
                }
            };
            let (head, body_text) = read_request(&mut socket);
            let body = serde_json::from_str(&body_text).unwrap_or_else(|error| {
                panic!("the CLI sent a body that is not JSON ({error}): {body_text:.300}")
            });
            captured.push(Captured {
                request_line: head.lines().next().unwrap_or_default().to_owned(),
                body,
            });
            let payload = reply.body.as_bytes();
            write!(
                socket,
                "HTTP/1.1 200 Mocked\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            )
            .unwrap();
            socket.write_all(payload).unwrap();
            socket.flush().unwrap();
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
        let _ = sender.send(captured);
    });
    (address, receiver, handle)
}

/// Read one HTTP request; returns the raw header block and the body text.
///
/// The blocking flip belongs here: on Windows an accepted socket inherits the
/// listener's non-blocking mode, so a `read` straight after `accept` returns
/// os error 10035 instead of blocking.
fn read_request(socket: &mut std::net::TcpStream) -> (String, String) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = socket.read(&mut chunk).expect("mock reads the request");
        assert!(count > 0, "request ended before headers were complete");
        data.extend_from_slice(&chunk[..count]);
        if let Some(at) = data.windows(4).position(|part| part == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&data[..header_end]).to_string();
    let length: usize = head
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    while data.len() < header_end + length {
        let count = socket.read(&mut chunk).expect("mock reads the body");
        assert!(count > 0, "request body truncated mid-read");
        data.extend_from_slice(&chunk[..count]);
    }
    (
        head,
        String::from_utf8_lossy(&data[header_end..header_end + length]).to_string(),
    )
}

fn take(receiver: mpsc::Receiver<Vec<Captured>>) -> Vec<Captured> {
    receiver
        .recv_timeout(Duration::from_secs(120))
        .expect("the mock never received a request from the CLI")
}

// ---------------------------------------------------------------------------
// CLI driver
// ---------------------------------------------------------------------------

struct Run {
    /// Owns the scratch directory; `work` is its path for the assertions.
    _work: tempfile::TempDir,
    work: PathBuf,
    /// Owns `CODENESS_CONFIG_DIR`.
    _config: tempfile::TempDir,
    output: std::process::Output,
    requests: Vec<Captured>,
}

impl Run {
    /// The `tool_result` blocks of the last request, in transcript order.
    fn tool_results(&self) -> Vec<Value> {
        let last = &self.requests[self.requests.len() - 1].body;
        last["messages"]
            .as_array()
            .unwrap_or_else(|| panic!("last request has no messages: {last}"))
            .iter()
            .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
            .filter(|block| block["type"] == "tool_result")
            .collect()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).to_string()
    }

    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.output.stdout).to_string()
    }
}

/// One assistant turn that asks for one `Bash` call.
fn tool_turn(id: &str, command: &str) -> Reply {
    Reply::json(
        json!({
            "id": "msg_r140",
            "type": "message",
            "role": "assistant",
            "model": "r140-model",
            "content": [{
                "type": "tool_use",
                "id": id,
                "name": "Bash",
                "input": {"command": command, "description": "r140 probe"}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 7, "output_tokens": 3}
        })
        .to_string(),
    )
}

fn final_turn() -> Reply {
    Reply::json(
        json!({
            "id": "msg_r140_final",
            "type": "message",
            "role": "assistant",
            "model": "r140-model",
            "content": [{"type": "text", "text": "done"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 7, "output_tokens": 3}
        })
        .to_string(),
    )
}

/// Run the real binary against the mock, asking for `calls` in order.
///
/// `grants` are extra CLI arguments: the allowed run passes
/// `["--allowed-tools", "Bash"]`, the denied run passes nothing.
fn run_bash(calls: &[(&str, &str)], grants: &[&str]) -> Run {
    let work = scratch("work");
    let config = scratch("config");
    let mut replies = Vec::new();
    for (id, command) in calls {
        replies.push(tool_turn(id, command));
    }
    replies.push(final_turn());
    let (url, rx, handle) = mock(replies);

    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(work.path())
        .env("CODENESS_CONFIG_DIR", config.path())
        .env("CODENESS_API_KEY", "r140-bash-fixture-key")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CODENESS_BASE_URL", &url)
        .env("ANTHROPIC_BASE_URL", &url)
        .args([
            "--api-format",
            "anthropic",
            "--model",
            "claude-opus-5",
            "--output-format",
            "json",
            "--no-session-persistence",
            "-p",
            "run the probe",
            "--tools",
            "Bash",
        ])
        .args(grants);
    let output = command.output().expect("the codeness binary runs");
    let requests = take(rx);
    handle.join().unwrap();
    assert_eq!(
        requests.len(),
        calls.len() + 1,
        "one tool round trip per call plus the final text turn; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        requests
            .last()
            .unwrap()
            .request_line
            .starts_with("POST /v1/messages"),
        "unexpected request line {:?}",
        requests.last().unwrap().request_line
    );
    Run {
        work: work.path().to_path_buf(),
        _work: work,
        _config: config,
        output,
        requests,
    }
}

/// A scratch directory on the Cargo target volume, not the OS temp root.
///
/// Git Bash aliases the Windows temp directory as `/tmp`; `pwd -P` in a
/// `tempfile::tempdir()` therefore reports `/tmp/...`, which legacy's
/// `posixPathToWindowsPath` (and this port) deliberately does not translate.
/// The cwd-tracking assertions are about `cd` semantics, not that alias, so the
/// fixture keeps its child-visible directories on the target drive where the
/// shell reports the `/e/...` form the converter owns.
fn scratch(tag: &str) -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bash_exec_fixture");
    std::fs::create_dir_all(&root).expect("bash fixture scratch root");
    tempfile::Builder::new()
        .prefix(&format!("{tag}-"))
        .tempdir_in(&root)
        .expect("scratch dir under the target volume")
}

fn result_content(result: &Value) -> &str {
    result["content"]
        .as_str()
        .unwrap_or_else(|| panic!("a Bash tool_result is text: {result}"))
}

fn result_is_error(result: &Value) -> bool {
    result["is_error"].as_bool().unwrap_or(false)
}

// ---------------------------------------------------------------------------
// The contracts
// ---------------------------------------------------------------------------

/// Permission decision, end to end: the default policy asks, print mode has no
/// prompt so the call is denied and the command never runs; an explicit allow
/// rule approves the same call and it executes.
#[test]
fn bash_permission_headless_denial_blocks_the_command_and_an_allow_rule_runs_it() {
    let denied = run_bash(
        &[("toolu_r140_perm_denied", "touch r140-perm-denied.txt")],
        &[],
    );
    let denied_results = denied.tool_results();
    assert_eq!(denied_results.len(), 1, "{}", denied.stderr());
    let denied_content = result_content(&denied_results[0]);
    assert!(
        denied_content.starts_with(
            "Claude requested permissions to use Bash, but you haven't granted it yet."
        ),
        "legacy's createPermissionRequestMessage, rendered because print mode has no prompt:          {denied_content:?}"
    );
    assert!(
        result_is_error(&denied_results[0]),
        "a denied call is an error result: {denied_results:?}"
    );
    assert!(
        !denied.work.join("r140-perm-denied.txt").exists(),
        "the shell must not run when permission is denied; stdout={} stderr={}",
        denied.stdout(),
        denied.stderr()
    );

    let allowed = run_bash(
        &[("toolu_r140_perm_allowed", "touch r140-perm-allowed.txt")],
        &["--allowed-tools", "Bash"],
    );
    let allowed_results = allowed.tool_results();
    assert_eq!(allowed_results.len(), 1, "{}", allowed.stderr());
    assert!(
        !result_is_error(&allowed_results[0]),
        "an allowed call succeeds: {:?}",
        allowed_results[0]
    );
    assert!(
        allowed.work.join("r140-perm-allowed.txt").exists(),
        "the shell actually ran in the workspace; stdout={} stderr={}",
        allowed.stdout(),
        allowed.stderr()
    );
}

/// Stream shape: stderr is part of the single model-facing result text, with
/// no `stdout:`/`stderr:` labels — legacy merges both descriptors in the child.
#[test]
fn bash_result_merges_stderr_into_the_output_text_without_labels() {
    let run = run_bash(
        &[(
            "toolu_r140_streams",
            "printf 'r140-out-marker\\n'; printf 'r140-err-marker\\n' >&2",
        )],
        &["--allowed-tools", "Bash"],
    );
    let results = run.tool_results();
    assert_eq!(results.len(), 1, "{}", run.stderr());
    let content = result_content(&results[0]);
    assert!(
        content.contains("r140-out-marker"),
        "stdout must reach the model: {content:?}"
    );
    assert!(
        content.contains("r140-err-marker"),
        "stderr must reach the model too (merged fd): {content:?}"
    );
    assert!(
        content.find("r140-out-marker") < content.find("r140-err-marker"),
        "the sequential writes keep their order: {content:?}"
    );
    assert!(
        !content.contains("stdout:") && !content.contains("stderr:"),
        "legacy's mapper sends the merged text, not labelled streams: {content:?}"
    );
    assert!(
        !content.to_ascii_lowercase().contains("exit code"),
        "a successful command carries no exit-code prefix: {content:?}"
    );
    assert!(
        !result_is_error(&results[0]),
        "both streams written, exit 0: {content:?}"
    );
}

/// Exit status: `exit 7` is a failure whose content starts with `Exit code 7`
/// (`toolErrors.ts:24-35`), and the result carries `is_error: true`.
#[test]
fn bash_nonzero_exit_reports_exit_code_text_and_marks_the_result_failed() {
    let run = run_bash(
        &[("toolu_r140_exit7", "exit 7")],
        &["--allowed-tools", "Bash"],
    );
    let results = run.tool_results();
    assert_eq!(results.len(), 1, "{}", run.stderr());
    assert!(
        result_is_error(&results[0]),
        "exit 7 is an error: {:?}",
        results[0]
    );
    assert_eq!(
        result_content(&results[0]),
        "Exit code 7",
        "legacy's ShellError text is `Exit code N` plus the (empty) output"
    );
}

/// Exit status semantics: `grep` exit 1 means "no matches", not failure
/// (`commandSemantics.ts:39-47`), so the tool result is a success. Its empty
/// text takes legacy's `(Bash completed with no output)` marker
/// (`toolResultStorage.ts:283-295`); this is what separates the ported
/// `interpret_command_result` from a bare `status.success()` check.
#[test]
fn bash_grep_exit_one_is_not_a_tool_error() {
    let run = run_bash(
        &[(
            "toolu_r140_grep",
            "printf 'haystack\\n' | grep r140-definitely-absent",
        )],
        &["--allowed-tools", "Bash"],
    );
    let results = run.tool_results();
    assert_eq!(results.len(), 1, "{}", run.stderr());
    assert!(
        !result_is_error(&results[0]),
        "grep exit 1 is `No matches found`, not an error: {:?}",
        results[0]
    );
    assert_eq!(
        result_content(&results[0]),
        "(Bash completed with no output)",
        "the empty success content takes legacy's marker (`toolResultStorage.ts:283-295`);          an `Exit code 1` line would be the unfixed shape"
    );
}

/// cwd: a successful `cd` persists into the next Bash call in the same
/// session. The probe writes a file, so the assertion is about the directory
/// the shell actually used, not a `pwd` spelling.
#[test]
fn bash_cd_persists_into_the_next_call() {
    let run = run_bash(
        &[
            ("toolu_r140_cd", "mkdir -p r140-nested && cd r140-nested"),
            (
                "toolu_r140_write_after_cd",
                "printf 'r140-nested-marker' > where.txt",
            ),
        ],
        &["--allowed-tools", "Bash"],
    );
    let results = run.tool_results();
    assert_eq!(results.len(), 2, "{}", run.stderr());
    assert!(
        !result_is_error(&results[0]) && !result_is_error(&results[1]),
        "both calls ran: {results:?} (stderr {})",
        run.stderr()
    );
    assert_eq!(
        std::fs::read_to_string(run.work.join("r140-nested").join("where.txt")).unwrap_or_default(),
        "r140-nested-marker",
        "the second call must run in the directory the first call `cd`-ed into; \
         the workspace root copy must not exist (present: {})",
        run.work.join("where.txt").exists()
    );
    assert!(
        !run.work.join("where.txt").exists(),
        "the write must not land in the original workspace root"
    );
}

/// `resetCwdIfOutsideProject` (`src/tools/BashTool/utils.ts:170-192`): a `cd`
/// outside the allowed working roots is undone before the next call, and the
/// successful result carries `Shell cwd was reset to <original>`.
///
/// `cd ..` moves to the temp directory that holds this fixture's workspace,
/// so the adopted directory is provably outside the project. The probe file is
/// created BEFORE the `cd`, and the next call `ls`es it by relative name: only
/// a reset cwd can find it.
#[test]
fn bash_cd_outside_the_project_is_reset_to_the_original_root() {
    let run = run_bash(
        &[
            ("toolu_r141_cd_outside", "touch r141-reset-probe.txt; cd .."),
            ("toolu_r141_after_reset", "ls r141-reset-probe.txt"),
        ],
        &["--allowed-tools", "Bash"],
    );
    let results = run.tool_results();
    assert_eq!(results.len(), 2, "{}", run.stderr());
    let first = result_content(&results[0]);
    assert!(
        !result_is_error(&results[0]),
        "`cd ..` itself succeeds: {first:?} (stderr {})",
        run.stderr()
    );
    assert!(
        first.starts_with("Shell cwd was reset to "),
        "legacy's stdErrAppendShellResetMessage notice: {first:?}"
    );
    let original = run.work.canonicalize().unwrap();
    let original = original.to_string_lossy();
    let original = original.strip_prefix(r"\\?\").unwrap_or(original.as_ref());
    assert!(
        first.contains(original),
        "the notice names the original cwd {original:?}: {first:?}"
    );
    assert!(
        !result_is_error(&results[1]),
        "the next call runs in the reset cwd and finds the probe: {:?} (stderr {})",
        results[1],
        run.stderr()
    );
    assert!(
        result_content(&results[1]).contains("r141-reset-probe.txt"),
        "the relative `ls` resolved against the project root: {:?}",
        results[1]
    );
}
