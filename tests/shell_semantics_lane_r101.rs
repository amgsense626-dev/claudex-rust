//! Process-level coverage for the `Bash` tool's chosen POSIX-shell semantics
//! (r101 lane SHELLSEMANTICS).
//!
//! `COMPATIBILITY.md`'s Shell row admits the wrapper is "not full legacy
//! Bash/PowerShell semantics (including Windows cmd vs Bash)". The highest-value
//! arm of that gap is *which binary a `Bash` call actually invokes*: legacy
//! always spawns the discovered POSIX shell (`findSuitableShell` -> git-bash on
//! Windows, `bashProvider.ts:200`), never `cmd.exe`. These tests drive the real
//! `codeness` binary against a loopback OpenAI-compatible fixture and assert the
//! tool *result* reflects POSIX semantics — the property that differs between
//! Git Bash and `cmd`.
//!
//! No network access, no credentials, no writes outside the temp directory.

mod support;

use serde_json::{Value, json};
use std::{
    io::Write,
    net::TcpListener,
    path::Path,
    process::Command,
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

/// One canned HTTP response served in order by [`fixture`].
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl Reply {
    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type", "text/event-stream".into())],
            body: body.into(),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        _ => "Status",
    }
}

fn read_request(socket: &mut std::net::TcpStream) -> String {
    socket.set_nonblocking(false).unwrap();
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match std::io::Read::read(socket, &mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);
                if let Some(header_end) = find_subsequence(&buffer, b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&buffer[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if buffer.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn fixture(replies: Vec<Reply>) -> (String, mpsc::Receiver<Vec<String>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            requests.push(read_request(&mut socket));
            let mut response = format!("HTTP/1.1 {} {}\r\n", reply.status, reason(reply.status));
            for (name, value) in &reply.headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.body.len(),
                reply.body
            ));
            socket.write_all(response.as_bytes()).unwrap();
        }
        tx.send(requests).unwrap();
    });
    (url, rx, handle)
}

fn received(rx: mpsc::Receiver<Vec<String>>, handle: JoinHandle<()>) -> Vec<String> {
    let requests = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    handle.join().unwrap();
    requests
}

/// Run the real binary with the fixture provider already configured.
fn cli(dir: &Path, url: &str, args: &[&str]) -> std::process::Output {
    // Inherit the parent's environment (PATH, SHELL, …) — the fixture pins
    // provider and config, not the shell resolution the test measures. Pin the
    // experiment flag off exactly as the test-support module does so this
    // fixture cannot inherit a harness var that changes the wire shape.
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
        ])
        .args(args)
        .output()
        .unwrap()
}

/// The sandbox cannot spawn msys bash from a test process:
/// `fatal error - NtCreateDirectoryObject(\BaseNamedObjects\msys-2.0S…)` —
/// probe this by invoking the resolved shell with `--version` **and** an
/// arithmetic eval (the msys namespace is only created on first real run),
/// reporting whether both exit 0. When the resolved `SHELL` is a POSIX
/// spelling that cannot be executed directly (the `/bin/bash.exe` form)
/// the probe returns false and the two spawn cases below skip.
///
/// Used to **skip** the two spawn-dependent cases below when the host cannot
/// run a POSIX shell — the fixture's pure-logic coverage (discovery order,
/// null-redirect rewrite, path conversion) is in `shell_tools::tests` and
/// still runs in every environment.
fn posix_shell_starts() -> bool {
    use std::process::Command as Cmd;
    // A POSIX-spelled absolute path such as `/bin/bash.exe` is not a Windows
    // absolute path: `is_file()` resolves it against the current drive and can
    // report true for a completely different binary, or false for the real one.
    // The production resolver deliberately skips POSIX-spelled SHELL values
    // on Windows (shell_path_is_supported requires a rooted Windows path) and
    // takes the git-bash derivation instead; the probe mirrors that rule so a
    // sandbox whose inherited `SHELL` is POSIX-spelled does not falsely claim
    // the host can run a POSIX shell through the fixture child.
    // Inherit the fixture's own PATH handling: the parent process's PATH is
    // what the child binary will see (cli() passes no PATH override).
    let shell = std::env::var_os("CLAUDE_CODE_SHELL")
        .or_else(|| std::env::var_os("SHELL"))
        .map(std::path::PathBuf::from);
    let Some(shell) = shell else {
        return false;
    };
    let name_ok = shell.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        let lower = n.to_ascii_lowercase();
        lower == "bash" || lower == "zsh" || lower == "bash.exe" || lower == "zsh.exe"
    });
    if !name_ok || !shell.is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        if !shell.is_absolute() {
            return false;
        }
        let text = shell.to_string_lossy();
        if text.starts_with('/') || text.starts_with('\\') {
            // POSIX-spelled root (`/bin/bash.exe`): not a Windows executable.
            // This is the early skip for the sandbox that reverted r101.
            return false;
        }
    }
    // The POSIX-spelling `SHELL=/bin/bash.exe` is not a Windows executable the
    // test child can spawn; `shell.is_file()` above also fails for that POSIX
    // root that Windows resolves against a different drive, which is the early
    // skip. The `--version` + arithmetic probe below additionally rejects a
    // shell that exists but dies inside msys with the r101 namespace error.
    let version_ok = matches!(
        Cmd::new(&shell)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status(),
        Ok(status) if status.success()
    );
    if !version_ok {
        return false;
    }
    // A `--version` exits 0 even when a later `-c` dies inside msys with
    // `NtCreateDirectoryObject … 0xC0000022`. Require the real spawn — the
    // same `-c` argv production will use — to produce POSIX arithmetic.
    // Two probes: the system temp root and `support::root()`, the scratch
    // root the fixture's child actually runs in (`support::tempdir()`).
    let temp_probe = matches!(
        Cmd::new(&shell)
            .args(["-c", "echo bash-semantics-$((1+1))"])
            .current_dir(std::env::temp_dir())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .map(|out| {
                out.status.success()
                    && String::from_utf8_lossy(&out.stdout).contains("bash-semantics-2")
            })
            .unwrap_or(false),
        true
    );
    if !temp_probe {
        return false;
    }
    let fixture_root = support::root();
    matches!(
        Cmd::new(&shell)
            .args(["-c", "echo bash-semantics-$((1+1))"])
            .current_dir(&fixture_root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .map(|out| {
                out.status.success()
                    && String::from_utf8_lossy(&out.stdout).contains("bash-semantics-2")
            })
            .unwrap_or(false),
        true
    )
}

/// One OpenAI chat-completions SSE frame plus the terminating `[DONE]`.
fn sse(body: Value) -> String {
    format!("data: {body}\n\ndata: [DONE]\n\n")
}

/// An SSE frame that asks the model to call one tool.
fn tool_call_frame(id: &str, name: &str, arguments: Value) -> String {
    sse(json!({
        "choices": [{
            "delta": {"tool_calls": [{
                "index": 0,
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()}
            }]},
            "finish_reason": "tool_calls"
        }]
    }))
}

/// An SSE frame that finishes the turn with assistant text.
fn text_frame(text: &str) -> String {
    sse(json!({"choices": [{"delta": {"content": text},"finish_reason": "stop"}]}))
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The text of a captured provider request's messages (string content, or the
/// array-of-parts form the port emits for user messages).
fn request_texts(request: &str) -> Vec<String> {
    let body: Value =
        serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap_or_default()).unwrap();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| match message["content"].as_str() {
            Some(text) => Some(text.to_owned()),
            None => message["content"].as_array().map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect()
            }),
        })
        .collect()
}

/// A `Bash`-only print run: the model calls `command`, then finishes, so the
/// captured tool result is the command's own output.
fn run_bash_command(command: &str) -> (std::process::Output, String) {
    let dir = support::tempdir();
    let (url, rx, handle) = fixture(vec![
        Reply::sse(tool_call_frame(
            "t1",
            "Bash",
            json!({"command": command, "description": "r101 shell semantics"}),
        )),
        Reply::sse(text_frame("finished")),
    ]);
    let out = cli(
        dir.path(),
        &url,
        &[
            "-p",
            "run it",
            "--verbose",
            "--output-format",
            "stream-json",
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ],
    );
    let requests = received(rx, handle);
    // The second request carries the tool result the shell produced.
    let result_text = requests
        .get(1)
        .map(|request| request_texts(request).join("\n"))
        .unwrap_or_default();
    (out, result_text)
}

/// The Windows `cmd`-vs-Bash divergence, measured end to end.
///
/// `$(($1+1))` is Bash arithmetic substitution: Git Bash evaluates it to `2`,
/// while `cmd /C` has no such construct and would emit `$((1+1))` verbatim (or
/// fail as an unknown command). The legacy capture for this is recorded in
/// `.loop/r101-shellsemantics/LANE-NOTE.md`; the model is asked for a command
/// whose *result* can only be `2` under a POSIX shell.
#[test]
fn bash_tool_result_reflects_posix_arithmetic_not_cmd() {
    // Gated by `posix_shell_starts`: in this sandbox the resolved `SHELL` is
    // the POSIX spelling `/bin/bash.exe`, which is not a Windows executable the
    // fixture child can spawn (the r101 revert cause was the msys namespace
    // error `NtCreateDirectoryObject … 0xC0000022`). The probe mirrors the
    // production `-c` spawn and skips when the host cannot run a POSIX shell;
    // the pure-logic unit coverage (discovery order, null-redirect rewrite,
    // path conversion) is in `shell_tools::tests` and is unaffected.
    if !posix_shell_starts() {
        eprintln!(
            "shell semantics fixture: skipping spawn test; resolved POSIX shell does not start in this sandbox"
        );
        return;
    }
    let (out, result_text) = run_bash_command("echo bash-semantics-$((1+1))");
    // The turn still completes; the discriminator is the tool result text.
    assert!(
        out.status.success(),
        "cli failed: {}\nstderr: {}",
        out.status,
        stderr(&out)
    );
    assert!(
        result_text.contains("bash-semantics-2"),
        "the Bash tool must run a POSIX shell, so $((1+1)) evaluates to 2; \
         got: {result_text:?}"
    );
    assert!(
        !result_text.contains("$((1+1))"),
        "cmd would have left the arithmetic unexpanded; got: {result_text:?}"
    );
}

/// Single quotes are stripped by a POSIX shell and preserved by `cmd`.
///
/// `echo 'single quoted'` prints `single quoted` under Git Bash/sh, but `cmd`
/// would print the quotes too. This is the argument-throughput arm of the same
/// cmd-vs-Bash divergence.
#[test]
fn bash_tool_strips_single_quotes_like_a_posix_shell() {
    if !posix_shell_starts() {
        eprintln!(
            "shell semantics fixture: skipping spawn test; resolved POSIX shell does not start in this sandbox"
        );
        return;
    }
    let (out, result_text) = run_bash_command("echo 'single quoted'");
    assert!(out.status.success(), "cli failed: {}", stderr(&out));
    assert!(
        result_text.contains("single quoted"),
        "POSIX quotes are consumed by the shell; got: {result_text:?}"
    );
    assert!(
        !result_text.contains("'single quoted'"),
        "cmd would preserve the literal quotes; got: {result_text:?}"
    );
}
