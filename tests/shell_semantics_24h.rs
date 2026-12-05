//! Process-level coverage for the shell-assembly semantics this lane changed or
//! relied on: the Windows `>nul` rewrite, pipeline input, and argument quoting
//! through `eval`.
//!
//! Legacy evidence (`src/utils/shell/bashProvider.ts:126-134`,
//! `src/utils/bash/shellQuoting.ts:74-140`): before spawning, the Bash provider
//! rewrites a cmd-style `>nul` to `/dev/null` (`rewriteWindowsNullRedirect`),
//! decides whether to add `< /dev/null` (`shouldAddStdinRedirect`) and quotes
//! the command with `quoteShellCommand`, so the `eval`'d command never inherits
//! the session's stdin and each argument keeps its boundary.
//!
//! These tests drive the real `codeness` binary against a loopback
//! OpenAI-compatible fixture and assert the *tool result* and the files the
//! command leaves behind, which is what the model and the user can observe.
//! No network access, no credentials, no writes outside the temp directory.

mod support;

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

struct Reply {
    status: u16,
    body: String,
}

impl Reply {
    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            body: body.into(),
        }
    }
}

fn reason(status: u16) -> &'static str {
    if status == 200 { "OK" } else { "Status" }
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
            response.push_str("Content-Type: text/event-stream\r\n");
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
    let requests = rx.recv_timeout(Duration::from_secs(90)).unwrap();
    handle.join().unwrap();
    requests
}

fn sse(body: Value) -> String {
    format!("data: {body}\n\ndata: [DONE]\n\n")
}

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

fn text_frame(text: &str) -> String {
    sse(json!({"choices": [{"delta": {"content": text},"finish_reason": "stop"}]}))
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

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

/// Run the fixture child to completion, bounded: a hung CLI is a failure, not a
/// hung test run. Output is drained on reader threads so a full pipe cannot
/// deadlock the wait.
fn wait_bounded(mut child: std::process::Child, what: &str) -> std::process::Output {
    let mut stdout_pipe = child.stdout.take().expect("stdout pipe");
    let mut stderr_pipe = child.stderr.take().expect("stderr pipe");
    let stdout_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buffer);
        buffer
    });
    let stderr_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buffer);
        buffer
    });
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("codeness did not finish within 90s for {what:?}");
        }
        thread::sleep(Duration::from_millis(50));
    };
    let stdout = stdout_reader.join().unwrap();
    let stderr = stderr_reader.join().unwrap();
    std::process::Output {
        status,
        stdout,
        stderr,
    }
}

/// One `Bash`-only print run in `dir`: the model calls `command`, then
/// finishes, so the captured tool result is the command's own output.
fn run_bash_command(dir: &Path, command: &str, timeout_ms: u64) -> (std::process::Output, String) {
    let (url, rx, handle) = fixture(vec![
        Reply::sse(tool_call_frame(
            "t1",
            "Bash",
            json!({
                "command": command,
                "description": "shell semantics 24h",
                "timeout": timeout_ms,
            }),
        )),
        Reply::sse(text_frame("finished")),
    ]);
    let child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
        ])
        .args([
            "-p",
            "run it",
            "--verbose",
            "--output-format",
            "stream-json",
            "--tools",
            "Bash",
            "--allowed-tools",
            "Bash",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codeness");
    let out = wait_bounded(child, command);
    let requests = received(rx, handle);
    let result_text = requests
        .get(1)
        .map(|request| request_texts(request).join("\n"))
        .unwrap_or_default();
    (out, result_text)
}

fn windows_rooted(path: &Path) -> bool {
    let text = path.to_string_lossy();
    path.is_absolute() && !text.starts_with('/') && !text.starts_with('\\')
}

fn shell_works(path: &Path) -> bool {
    Command::new(path)
        .args(["-c", "echo shell-24h-$((1+1))"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("shell-24h-2")
        })
        .unwrap_or(false)
}

/// The POSIX shell the production resolver can find: a Windows-rooted
/// `CLAUDE_CODE_SHELL`/`SHELL`, else `bash.exe` on `PATH` (Git Bash installs
/// put `usr/bin` there, which is what `where bash` resolves on this host).
fn posix_shell() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CLAUDE_CODE_SHELL")
        .or_else(|| std::env::var_os("SHELL"))
        .map(PathBuf::from)
        && windows_rooted(&path)
        && shell_works(&path)
    {
        return Some(path);
    }
    for directory in std::env::split_paths(&std::env::var_os("PATH")?) {
        let candidate = directory.join("bash.exe");
        if candidate.is_file() && shell_works(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn skip_without_shell() -> bool {
    if posix_shell().is_none() {
        eprintln!("shell_semantics_24h: skipping spawn test; no usable POSIX shell on PATH");
        return true;
    }
    false
}

/// `rewriteWindowsNullRedirect` (`shellQuoting.ts:126-140`, called from
/// `bashProvider.ts:127`) exists because Git Bash creates a literal file named
/// `nul` for `>nul` — a reserved Windows device name that then breaks
/// `git add .`. Both halves are observable: the stdout still arrives and no
/// `nul` entry appears in the working directory.
#[test]
fn bash_tool_rewrites_a_cmd_nul_redirect() {
    if skip_without_shell() {
        return;
    }
    let dir = support::tempdir();
    let (out, result_text) = run_bash_command(dir.path(), "echo nul-rewrite 2>nul", 8_000);
    assert!(out.status.success(), "cli failed: {}", stderr(&out));
    assert!(
        result_text.contains("nul-rewrite"),
        "stdout must still reach the tool result; got: {result_text:?}"
    );
    assert!(
        !dir.path().join("nul").exists(),
        "`2>nul` must be rewritten to /dev/null, not create a file named `nul`"
    );
}

/// Legacy moves its stdin redirect onto the first pipeline segment
/// (`bashPipeCommand.ts`), so the pipe's own data still reaches `cat`. A
/// regression that redirected the whole `eval` would starve the first segment.
#[test]
fn bash_tool_pipeline_keeps_its_own_stdin() {
    if skip_without_shell() {
        return;
    }
    let dir = support::tempdir();
    let (out, result_text) = run_bash_command(dir.path(), "printf 'pipe-ok\\n' | cat", 8_000);
    assert!(out.status.success(), "cli failed: {}", stderr(&out));
    assert!(
        result_text.contains("pipe-ok"),
        "the pipeline's input must reach `cat`; got: {result_text:?}"
    );
}

/// The whole command is `eval`'d inside one quoted word, so every quoting layer
/// has to survive: single and double quotes, and Bash's ANSI-C form. Legacy
/// quotes that word with shell-quote's `quote([command])`
/// (`shellQuoting.ts:88-98`).
#[test]
fn bash_tool_quotes_arguments_through_eval() {
    if skip_without_shell() {
        return;
    }
    let dir = support::tempdir();
    let (out, result_text) =
        run_bash_command(dir.path(), "printf '%s|' 'a b' \"c d\" $'e f'", 8_000);
    assert!(out.status.success(), "cli failed: {}", stderr(&out));
    assert!(
        result_text.contains("a b|c d|e f|"),
        "argument boundaries must survive the eval round trip; got: {result_text:?}"
    );
}
