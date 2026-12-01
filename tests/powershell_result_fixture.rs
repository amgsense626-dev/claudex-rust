//! Black-box `PowerShell` tool result shape — lane r141 `powerfollow`.
//!
//! Before this lane `shell_tools::execute` sent PowerShell a labelled
//! `exit code:/stdout:/stderr:` body and marked every non-zero exit as an
//! error. Legacy does neither: `PowerShellTool.tsx:383-436` joins the trimmed
//! stdout with the trimmed stderr, and `PowerShellTool/commandSemantics.ts`
//! exempts `grep`/`rg`/`findstr` exit 1 and `robocopy` codes 0-7. A genuine
//! failure throws `ShellError` and is rendered as `Exit code N`, stderr, then
//! stdout by `getErrorParts` (`src/utils/toolErrors.ts:30-42`).
//!
//! This file spawns the real `claudex` binary against a loopback Messages
//! endpoint, asks for PowerShell calls, and asserts on the model-facing
//! `tool_result` blocks of the final request. `powershell.exe` is Windows
//! PowerShell 5.1 on this host, the edition the tool description names.
//!
//! Loopback only, fake credentials only, no network egress.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Loopback Messages endpoint (same shape as bash_exec_fixture.rs)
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
    /// Owns `CLAUDEX_CONFIG_DIR`.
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
}

/// One assistant turn that asks for one `PowerShell` call.
fn tool_turn(id: &str, command: &str) -> Reply {
    Reply::json(
        json!({
            "id": "msg_r141_ps",
            "type": "message",
            "role": "assistant",
            "model": "r141-model",
            "content": [{
                "type": "tool_use",
                "id": id,
                "name": "PowerShell",
                "input": {"command": command, "description": "r141 powershell probe"}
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
            "id": "msg_r141_ps_final",
            "type": "message",
            "role": "assistant",
            "model": "r141-model",
            "content": [{"type": "text", "text": "done"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 7, "output_tokens": 3}
        })
        .to_string(),
    )
}

fn run_powershell(calls: &[(&str, &str)]) -> Run {
    let work = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let mut replies = Vec::new();
    for (id, command) in calls {
        replies.push(tool_turn(id, command));
    }
    replies.push(final_turn());
    let (url, rx, handle) = mock(replies);

    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(work.path())
        .env("CLAUDEX_CONFIG_DIR", config.path())
        .env("CLAUDEX_API_KEY", "r141-powershell-fixture-key")
        .env("CLAUDEX_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CLAUDE_CODE_USE_POWERSHELL_TOOL", "1")
        .env("CLAUDEX_BASE_URL", &url)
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
            "run the powershell probe",
            "--tools",
            "PowerShell",
            "--allowed-tools",
            "PowerShell",
        ]);
    let output = command.output().expect("the claudex binary runs");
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

fn result_content(result: &Value) -> &str {
    result["content"]
        .as_str()
        .unwrap_or_else(|| panic!("a PowerShell tool_result is text: {result}"))
}

fn result_is_error(result: &Value) -> bool {
    result["is_error"].as_bool().unwrap_or(false)
}

// ---------------------------------------------------------------------------
// The contracts
// ---------------------------------------------------------------------------

/// The completed-command result is the merged stream text with no
/// `stdout:`/`stderr:`/`exit code:` labels. Legacy's file mode puts both
/// streams on one fd (`PowerShellTool.tsx:565`); this runner concatenates its
/// two pipes, so the assertion pins both markers and the absence of labels,
/// not a cross-stream order the two-pipe capture cannot recover.
#[test]
fn powershell_success_merges_both_streams_without_labels() {
    let run = run_powershell(&[(
        "toolu_r141_ps_streams",
        "[Console]::Error.WriteLine('r141-ps-err'); Write-Output 'r141-ps-out'",
    )]);
    let results = run.tool_results();
    assert_eq!(results.len(), 1, "{}", run.stderr());
    let content = result_content(&results[0]);
    assert!(
        content.contains("r141-ps-out"),
        "stdout reaches the model: {content:?}"
    );
    assert!(
        content.contains("r141-ps-err"),
        "stderr reaches the model through the merged text: {content:?}"
    );
    assert!(
        !content.contains("stdout:") && !content.contains("stderr:"),
        "the labelled shape is the pre-r141 bug: {content:?}"
    );
    assert!(
        !content.to_ascii_lowercase().contains("exit code"),
        "a successful command carries no exit-code prefix: {content:?}"
    );
    assert!(
        !result_is_error(&results[0]),
        "exit 0 is a success: {content:?}"
    );
}

/// `formatError`/`getErrorParts` (`toolErrors.ts:5-42`): `Exit code N` followed
/// by the merged output. `stderr` in the legacy data object is always empty for
/// a completed command because both streams share the output file.
#[test]
fn powershell_nonzero_exit_reports_exit_code_and_the_merged_output() {
    let run = run_powershell(&[(
        "toolu_r141_ps_exit7",
        "[Console]::Error.WriteLine('r141-ps-boom'); cmd /c exit 7",
    )]);
    let results = run.tool_results();
    assert_eq!(results.len(), 1, "{}", run.stderr());
    let content = result_content(&results[0]);
    assert!(
        result_is_error(&results[0]),
        "`cmd /c exit 7` is a default-semantic failure: {content:?}"
    );
    assert_eq!(
        content, "Exit code 7\nr141-ps-boom",
        "legacy's ShellError text is `Exit code N` plus the merged output"
    );
}

/// `PowerShellTool/commandSemantics.ts:56-72`: `findstr` exit 1 means no
/// match, so the tool result is a success. Empty success content takes the
/// shared `(<tool> completed with no output)` marker.
#[test]
fn powershell_findstr_exit_one_is_not_a_tool_error() {
    let run = run_powershell(&[(
        "toolu_r141_ps_findstr",
        "Write-Output 'haystack' | findstr r141-definitely-absent",
    )]);
    let results = run.tool_results();
    assert_eq!(results.len(), 1, "{}", run.stderr());
    assert!(
        !result_is_error(&results[0]),
        "findstr exit 1 is `No matches found`, not an error: {:?}",
        results[0]
    );
    assert_eq!(
        result_content(&results[0]),
        "(PowerShell completed with no output)",
        "an `Exit code 1` line would be the unfixed shape"
    );
}

/// `robocopy` is the Windows-specific row of the semantics table: exit 1 means
/// "files copied", not failure (`commandSemantics.ts:82-102`).
#[test]
fn powershell_robocopy_exit_one_is_success() {
    let run = run_powershell(&[
        (
            "toolu_r141_ps_robocopy_setup",
            "New-Item -ItemType Directory -Force r141-src | Out-Null; \
             Set-Content -Path (Join-Path r141-src 'a.txt') -Value 'x'",
        ),
        (
            "toolu_r141_ps_robocopy",
            "robocopy r141-src r141-dst /njh /njs /ndl /nc /ns",
        ),
    ]);
    let results = run.tool_results();
    assert_eq!(results.len(), 2, "{}", run.stderr());
    assert!(
        !result_is_error(&results[0]),
        "setup ran: {:?} (stderr {})",
        results[0],
        run.stderr()
    );
    assert!(
        !result_is_error(&results[1]),
        "robocopy exit 1 is `Files copied successfully`, not an error: {:?}",
        results[1]
    );
    assert!(
        run.work.join("r141-dst").join("a.txt").exists(),
        "robocopy actually copied the file; stderr={}",
        run.stderr()
    );
}

/// cwd: `Set-Location <nested>` persists into the next PowerShell call.
/// `createPowerShellProvider().buildExecCommand` writes
/// `(Get-Location).Path` through `Out-File` (`powershellProvider.ts:65-74`) and
/// `Shell.exec` adopts it (`Shell.ts:385-421`); before r142 the tracker was
/// allocated for Bash only, so this call pair used to write into the original
/// workspace root. The probe is asserted by file location, not by a `pwd`
/// spelling.
#[test]
fn powershell_set_location_persists_into_the_next_call() {
    let run = run_powershell(&[
        (
            "toolu_r142_ps_cd",
            "New-Item -ItemType Directory -Force r142-nested | Out-Null; \
             Set-Location r142-nested",
        ),
        (
            "toolu_r142_ps_write_after_cd",
            "Set-Content -Path where.txt -Value 'r142-nested-marker'",
        ),
    ]);
    let results = run.tool_results();
    assert_eq!(results.len(), 2, "{}", run.stderr());
    assert!(
        !result_is_error(&results[0]) && !result_is_error(&results[1]),
        "both calls ran: {results:?} (stderr {})",
        run.stderr()
    );
    assert_eq!(
        std::fs::read_to_string(run.work.join("r142-nested").join("where.txt"))
            .unwrap_or_default()
            .trim_end(),
        "r142-nested-marker",
        "the second call must run in the directory the first call set; \
         the workspace root copy must not exist (present: {})",
        run.work.join("where.txt").exists()
    );
    assert!(
        !run.work.join("where.txt").exists(),
        "the write must not land in the original workspace root"
    );
}

/// `resetCwdIfOutsideProject` (`src/tools/BashTool/utils.ts:170-192`), called
/// from `PowerShellTool.tsx:518-523`: a `Set-Location` outside the allowed
/// working roots is undone, and the successful result carries legacy's
/// `Shell cwd was reset to <original>` notice.
///
/// `Set-Location ..` moves to the temp directory holding this fixture's
/// workspace, which is provably outside the project. The probe is created
/// BEFORE the move, and the next call reads it by relative name: only a reset
/// cwd can find it.
#[test]
fn powershell_set_location_outside_the_project_is_reset_to_the_original_root() {
    let run = run_powershell(&[
        (
            "toolu_r142_ps_cd_outside",
            "Set-Content -Path r142-reset-probe.txt -Value 'probe'; Set-Location ..",
        ),
        (
            "toolu_r142_ps_after_reset",
            "Get-Content -Path r142-reset-probe.txt -Raw",
        ),
    ]);
    let results = run.tool_results();
    assert_eq!(results.len(), 2, "{}", run.stderr());
    let first = result_content(&results[0]);
    assert!(
        !result_is_error(&results[0]),
        "the command pair itself succeeds: {first:?} (stderr {})",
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
        result_content(&results[1]).contains("probe"),
        "the relative read resolved against the project root: {:?}",
        results[1]
    );
}
