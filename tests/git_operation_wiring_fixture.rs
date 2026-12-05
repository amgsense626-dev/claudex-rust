//! End-to-end proof that `rust/git_operation.rs` is reachable from the shipped
//! binary, and of WHAT its one live legacy effect is.
//!
//! Legacy's `trackGitOperations`
//! (`src/tools/shared/gitOperationTracking.ts:189`) is called by both shell
//! tools (`src/tools/BashTool/BashTool.tsx:683`,
//! `src/tools/PowerShellTool/PowerShellTool.tsx:504`) with the finished
//! command, its exit code and its output. Four of its five statements are inert
//! in this fork — `logEvent` is a stub (`src/services/analytics/index.ts:135`
//! –`:144`) and the OTLP counters are never built, because `initializeTelemetry`
//! returns before creating a meter (`src/utils/telemetry/instrumentation.ts:402`
//! –`:403`), so `setMeterState` (`src/entrypoints/init.ts:310`) never runs and
//! `getCommitCounter()`/`getPrCounter()` stay `null`
//! (`src/bootstrap/state.ts:324`–`:325`). The fifth is a filesystem write:
//! `linkSessionToPR` appends a `pr-link` entry to the session transcript
//! (`src/utils/sessionStorage.ts:2759`–`:2766`). That is the only observable
//! difference this port can assert, so that is what these tests assert.
//!
//! The positive cases run the real `codeness` binary through a loopback provider
//! that issues a `Bash` tool call, exactly as
//! `tests/migration_wave2.rs::a_shell_tool_call_emits_a_live_tool_progress_frame`
//! does. Nothing touches the network and nothing writes outside the temp dir.
//!
//! Scope note, stated rather than glossed: the transcript written here is a NEW
//! file under `<data_dir>/projects/<cwd>/<session>.jsonl` — the same store
//! `/color` already writes (`rust/commands.rs:10439`) and which
//! `session_jsonl::absorb_metadata` reads back into
//! `LegacyMetadata::{pr_number, pr_url, pr_repository}`
//! (`rust/session_jsonl.rs:1015`–`:1018`). The main session's own record is
//! `data/sessions/<id>.json`, a different file; appending a JSONL line to that
//! one has no reader, so this port does not do it.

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

/// The provider answers with a **plain JSON** chat-completion body, not an SSE
/// stream: `codeness -p` (non-streaming) reads `choices[].message`, and a
/// `data:`-framed body is rejected as `invalid JSON: expected value at line 1
/// column 1`. Captured from this lane's own loopback probe run against
/// `./.lane/target/debug/codeness.exe`. The streaming shape is
/// `tests/migration_wave2.rs:215`–`:232`'s `delta` frame, used there because
/// that fixture drives `--output-format stream-json`.
fn bash_call(id: &str, command: &str) -> String {
    json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"Bash","arguments":json!({"command":command}).to_string()}}]},"finish_reason":"tool_calls"}]}).to_string()
}

fn text_reply(text: &str) -> String {
    json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}]}).to_string()
}

/// Loopback OpenAI-compatible server that answers one request per entry in
/// `replies`, then reports how many it served.
fn provider(replies: Vec<String>) -> (String, mpsc::Receiver<usize>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut served = 0usize;
        for body in replies {
            let (mut socket, _) = listener.accept().unwrap();
            // Rust propagates the listener's non-blocking flag to accepted
            // sockets; force blocking so a read never races the client's first
            // byte (the rule `tests/migration_wave2.rs:75` records).
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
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
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while request.len() < end + length {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0, "request body truncated");
                request.extend_from_slice(&chunk[..size]);
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            served += 1;
        }
        let _ = sender.send(served);
    });
    (url, receiver, handle)
}

/// Run the real binary with a config home inside `dir`, so nothing touches the
/// operator's `~/.codeness`.
fn cli(dir: &Path, url: &str, session_id: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env_remove("CLAUDE_CONFIG_DIR")
        // The inherited provider-managed base URL on this box is deleted by
        // `managedEnv.ts` before anything routes on it; passing `--base-url`
        // plus an explicit key is the documented route (PREFLIGHT §1a).
        .env_remove("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
            "-p",
            "run it",
            // Prompt first: `--allowed-tools <tools...>` is variadic
            // (`src/main.tsx:994`) and would otherwise swallow later words.
            "--session-id",
            session_id,
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ])
        .output()
        .unwrap()
}

fn stderr_text(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Every transcript the run created under the native projects store.
fn written_transcripts(dir: &Path) -> Vec<PathBuf> {
    let root = dir.join("config").join("data").join("projects");
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return found;
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_some_and(|value| value == "jsonl") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The single `pr-link` line written by a successful run, parsed.
fn only_pr_link(dir: &Path, session_id: &str) -> Value {
    let files = written_transcripts(dir);
    assert_eq!(
        files.len(),
        1,
        "expected exactly one transcript for session {session_id}, found {files:?}"
    );
    let name = files[0]
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    assert_eq!(
        name,
        format!("{session_id}.jsonl"),
        "the entry must be appended to the transcript named after the session"
    );
    let lines: Vec<Value> = std::fs::read_to_string(&files[0])
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut links = lines
        .iter()
        .filter(|line| line["type"] == "pr-link")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        links.len(),
        1,
        "expected exactly one pr-link entry in {files:?}: {lines:#?}"
    );
    links.pop().unwrap()
}

/// `gh pr create` whose stdout carries a GitHub PR URL links the session: one
/// `pr-link` transcript entry, carrying legacy's four fields
/// (`src/utils/sessionStorage.ts:2760`–`:2764`).
///
/// **This test goes red if the `track_git_operations` call in
/// `rust/tools/shell_tools.rs` is removed** — with the call deleted the file is
/// never created, and the assertion fails on `files.len()`.
#[test]
fn gh_pr_create_with_a_url_in_stdout_links_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let (url, served, handle) = provider(vec![
        bash_call(
            "c1",
            "echo \"gh pr create https://github.com/owner/repo/pull/42\"",
        ),
        text_reply("done"),
    ]);
    let output = cli(dir.path(), &url, "aaaaaaaa-0000-4000-8000-000000000001");
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert_eq!(served.recv_timeout(Duration::from_secs(20)).unwrap(), 2);
    handle.join().unwrap();

    let link = only_pr_link(dir.path(), "aaaaaaaa-0000-4000-8000-000000000001");
    assert_eq!(link["prNumber"], 42);
    assert_eq!(link["prUrl"], "https://github.com/owner/repo/pull/42");
    assert_eq!(link["prRepository"], "owner/repo");
    // `linkSessionToPR` is called with `getSessionId()`
    // (`gitOperationTracking.ts:235`–`:242`), so the entry names this session.
    assert_eq!(link["sessionId"], "aaaaaaaa-0000-4000-8000-000000000001");
    assert!(link["timestamp"].is_string(), "{link:#?}");
    assert!(link["uuid"].is_string(), "{link:#?}");
}

/// Legacy hands `trackGitOperations` a MERGED stream, not stdout alone:
/// "stderr is interleaved in stdout (merged fd) — result.stdout has both"
/// (`src/tools/BashTool/BashTool.tsx:685`). So a PR URL that reaches only
/// stderr still links. This pins that the Rust call passes the joined text and
/// not `stdout` by itself.
#[test]
fn a_pr_url_on_stderr_only_still_links_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let (url, served, handle) = provider(vec![
        bash_call(
            "c1",
            "echo \"gh pr create https://github.com/other/thing/pull/7\" 1>&2",
        ),
        text_reply("done"),
    ]);
    let output = cli(dir.path(), &url, "aaaaaaaa-0000-4000-8000-000000000002");
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert_eq!(served.recv_timeout(Duration::from_secs(20)).unwrap(), 2);
    handle.join().unwrap();

    let link = only_pr_link(dir.path(), "aaaaaaaa-0000-4000-8000-000000000002");
    assert_eq!(link["prNumber"], 7);
    assert_eq!(link["prRepository"], "other/thing");
}

/// Gates that must NOT link, each isolating one clause of
/// `gitOperationTracking.ts:194`–`:229`:
///
/// * `exitCode !== 0` (`:194`–`:197`) — a failed `gh pr create` links nothing,
///   even with a URL in its output.
/// * action other than `created` (`:225`) — `gh pr merge` prints a URL and is
///   counted in legacy's analytics, but the link branch is `created`-only.
/// * `gh pr create` with no PR URL and no "pull request N" text in the output
///   (`:229` `findPrInStdout`) — nothing to link.
/// * a `git commit` whose output is the real `[branch sha] msg` shape — the
///   commit branch (`:199`–`:211`) only calls the inert `logEvent` and the
///   never-constructed `getCommitCounter()`, so it must produce no transcript at
///   all. This is the case that pins the port as NOT inventing an effect for a
///   statement that has none in this fork.
#[test]
fn failed_merged_or_non_create_commands_link_nothing() {
    for (label, command, session_id) in [
        (
            "exit code 1",
            "echo \"gh pr create https://github.com/a/b/pull/1\" && exit 1",
            "aaaaaaaa-0000-4000-8000-000000000003",
        ),
        (
            "gh pr merge, not create",
            "echo \"gh pr merge https://github.com/a/b/pull/2\"",
            "aaaaaaaa-0000-4000-8000-000000000004",
        ),
        (
            "no PR URL in output",
            "echo \"gh pr create done\"",
            "aaaaaaaa-0000-4000-8000-000000000005",
        ),
        (
            "git commit (inert counter branch)",
            "echo \"git commit -m x\" && echo \"[master 1a2b3c4] committed a change\"",
            "aaaaaaaa-0000-4000-8000-000000000006",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (url, served, handle) = provider(vec![bash_call("c1", command), text_reply("done")]);
        let output = cli(dir.path(), &url, session_id);
        assert_eq!(
            served.recv_timeout(Duration::from_secs(20)).unwrap(),
            2,
            "{label}: the tool call should have reached the provider twice"
        );
        handle.join().unwrap();
        // A non-zero exit code makes the TOOL result an error; the run still
        // finishes (the CLI feeds the error back to the model), so only the
        // two-request count and the transcript are asserted here.
        let _ = &output;
        let files = written_transcripts(dir.path());
        assert!(
            files.is_empty(),
            "{label} must not write a pr-link entry, found {files:?}"
        );
        let _ = label;
    }
}

/// The wiring must not perturb the tool result the model sees. Legacy's
/// `trackGitOperations` returns `void` (`:193`) and none of its statements
/// touch the output, so the linking run's user-facing answer must be exactly
/// the final reply, with no git-operation notice injected.
#[test]
fn tracking_does_not_alter_the_output_the_model_or_user_sees() {
    let dir = tempfile::tempdir().unwrap();
    let (url, served, handle) = provider(vec![
        bash_call(
            "c1",
            "echo \"gh pr create https://github.com/owner/repo/pull/42\"",
        ),
        text_reply("done"),
    ]);
    let output = cli(dir.path(), &url, "aaaaaaaa-0000-4000-8000-000000000007");
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert_eq!(served.recv_timeout(Duration::from_secs(20)).unwrap(), 2);
    handle.join().unwrap();

    // The transcript write happened...
    only_pr_link(dir.path(), "aaaaaaaa-0000-4000-8000-000000000007");
    // ...and the run's own stdout is the plain answer: no git-operation notice
    // was injected into the model-facing or user-facing output.
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert_eq!(text.trim(), "done", "unexpected stdout: {text:?}");
}
