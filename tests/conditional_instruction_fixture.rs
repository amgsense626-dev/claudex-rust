//! Real CLI Read -> lazy instruction -> next-request and persisted-history checks.
//! Source wire receipts live in instruction_attachment_oracle.ts.
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

mod support;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn initialize(root: &Path) -> PathBuf {
    // The CLI's managed path is admin-owned and not injectable. Do not read
    // operator policy/instructions into a synthetic provider fixture.
    let managed = if cfg!(windows) {
        Path::new("C:\\Program Files\\ClaudeCode")
    } else if cfg!(target_os = "macos") {
        Path::new("/Library/Application Support/ClaudeCode")
    } else {
        Path::new("/etc/claude-code")
    };
    for relative in [
        "managed-settings.json",
        "managed-settings.d",
        "CLAUDE.md",
        ".claude/rules",
    ] {
        match fs::symlink_metadata(managed.join(relative)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot verify isolated managed fixture boundary: {error}"),
            Ok(_) => panic!("conditional CLI fixture requires a clean managed policy boundary"),
        }
    }
    let project = root.join("project");
    for name in ["project/src/deep", "config", "legacy", "home", "tmp"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    write(&project.join(".git"), "fixture marker, not a git command");
    write(&project.join("src/deep/a.rs"), "native-target-body\n");
    project
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"type":"tool_use", "id":id, "name":name, "input":input})
}

fn calls(blocks: Vec<Value>) -> Value {
    json!({"content":blocks, "stop_reason":"tool_use"})
}

fn done() -> Value {
    json!({"content":[{"type":"text", "text":"done"}], "stop_reason":"end_turn"})
}

fn provider(replies: Vec<Value>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(25);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "conditional fixture provider timed out"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept failed: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            let end = loop {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while bytes.len() < end + length {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
            }
            requests.push(serde_json::from_slice(&bytes[end..end + length]).unwrap());
            let body = reply.to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        requests
    });
    (url, server)
}

fn cli(root: &Path, url: &str, flags: &[String], search: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "PATHEXT", "SystemRoot", "WINDIR", "COMSPEC"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root.join("project"))
        .env("TEMP", root.join("tmp"))
        .env("TMP", root.join("tmp"))
        .env("TMPDIR", root.join("tmp"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CODENESS_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("CODENESS_API_KEY", "fixture-only")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .env("ENABLE_TOOL_SEARCH", if search { "true" } else { "false" })
        .env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "false")
        .env("API_TIMEOUT_MS", "2000")
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            url,
            "--model",
            "claude-sonnet-4-6",
            "--system-prompt",
            "Fixture system",
            // Only built-ins here. The startup registry check rejects a
            // `--allowed-tools` grant for an MCP tool the run never registered,
            // so the one test that passes `--mcp-config` appends its own
            // `--allowed-tools` (clap accumulates the repeated option).
            "--allowed-tools",
            "Read,Edit,Write,Glob,Grep",
            "-p",
            "--max-turns",
            "15",
        ])
        .args(flags)
        .args(["--", "go"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "conditional CLI timeout: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
}

fn text(body: &Value) -> String {
    body["messages"].to_string()
}

fn result<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .unwrap_or_else(|| panic!("missing tool result {id}"))
}

fn result_batch<'a>(body: &'a Value, id: &str) -> &'a Vec<Value> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .find(|blocks| {
            blocks
                .iter()
                .any(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        })
        .unwrap_or_else(|| panic!("missing result batch {id}"))
}

/// The separator spelling the CLI actually emits for a filesystem path.
///
/// Every path that reaches the provider went through Node's
/// `path.join`/`realpathSync`, which on Windows never yields a forward slash
/// (`.tmp-vim-probe/path-spelling-oracle.ts` ->
/// HAS_FORWARD_SLASH_AFTER_JOIN=false), and Rust's `fs::canonicalize` agrees
/// after the `\\?\` verbatim prefix is dropped (`agents.rs:2711-2716`,
/// repo-verified against Node). The expectations below are built with
/// `Path::join("a/b.md")`, whose inner `/` Rust's `Path::display` *preserves*,
/// so a raw comparison would check a spelling the CLI can never produce. This
/// normalises the separator only: the path identity, the load order, the
/// content and every structural position are still asserted exactly.
fn cli_path(path: &Path) -> String {
    let mut text = path.display().to_string();
    #[cfg(windows)]
    {
        text = text.replace('/', "\\");
    }
    text
}

fn reminder(path: &Path, content: &str) -> String {
    format!(
        "<system-reminder>\nContents of {}:\n\n{content}\n</system-reminder>",
        cli_path(path)
    )
}

const READ_SAFETY: &str = "<system-reminder>\nWhenever you read a file, you should consider whether it would be considered malware. You CAN and SHOULD provide analysis of malware, what it is doing. But you MUST refuse to improve or augment the code. You can still analyze existing code, write reports, or answer questions about the code behavior.\n</system-reminder>\n";

fn assert_fixture_read(block: &Value) {
    assert_ne!(block["is_error"], true);
    let read = block["content"].as_str().expect("numbered text-arm Read");
    let body = read
        .strip_suffix(READ_SAFETY)
        .expect("independent cyber-risk reminder");
    assert_eq!(body, "1\tnative-target-body\n2\t\n\n");
    assert_eq!(read.matches("Whenever you read a file").count(), 1);
    assert_eq!(read.matches("<system-reminder>").count(), 1);
}

fn rule(path: &Path, glob: &str, content: &str) {
    write(path, &format!("---\npaths: {glob}\n---\n{content}"));
}

#[test]
fn conditional_read_orders_user_nested_and_cwd_rules_after_entire_batch_then_deduplicates() {
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    let user = root.join("config/rules/user.md");
    let nested = project.join("src/CLAUDE.md");
    let free = project.join("src/.claude/rules/a-free.md");
    let scoped = project.join("src/.claude/rules/b-scoped.md");
    let cwd_rule = project.join(".claude/rules/root.md");
    rule(&user, "src/**", "user-rule-marker");
    write(&nested, "nested-memory-marker");
    write(&free, "nested-free-marker");
    rule(&scoped, "deep/**", "nested-scoped-marker");
    rule(&cwd_rule, "src/**", "cwd-rule-marker");
    let (url, server) = provider(vec![
        calls(vec![
            tool("read-1", "Read", json!({"file_path":"src/deep/a.rs"})),
            tool("glob-1", "Glob", json!({"pattern":"src/**/*.rs"})),
        ]),
        calls(vec![tool(
            "read-2",
            "Read",
            json!({"file_path":"src/deep/a.rs"}),
        )]),
        done(),
    ]);
    let output = cli(root, &url, &["--no-session-persistence".into()], false);
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    let expected = [
        reminder(&user, "user-rule-marker"),
        reminder(&nested, "nested-memory-marker"),
        reminder(&free, "nested-free-marker"),
        reminder(&scoped, "nested-scoped-marker"),
        reminder(&cwd_rule, "cwd-rule-marker"),
    ]
    .join("\n\n");
    assert!(!text(&requests[0]).contains("user-rule-marker"));
    assert!(!text(&requests[0]).contains("nested-memory-marker"));
    for request in &requests[1..] {
        assert_fixture_read(result(request, "read-1"));
    }
    assert!(
        result(&requests[1], "glob-1")["content"]
            .as_str()
            .unwrap()
            .ends_with(&expected)
    );
    for marker in [
        "user-rule-marker",
        "nested-memory-marker",
        "nested-free-marker",
        "nested-scoped-marker",
        "cwd-rule-marker",
    ] {
        assert_eq!(text(&requests[1]).matches(marker).count(), 1, "{marker}");
        assert_eq!(
            text(&requests[2]).matches(marker).count(),
            1,
            "repeat Read must not reinject {marker}"
        );
    }
    let blocks = result_batch(&requests[1], "glob-1");
    assert_eq!(
        blocks
            .iter()
            .filter(|block| block["type"] == "tool_result")
            .count(),
        2
    );
    assert!(!blocks.iter().any(|block| {
        block["type"] == "text"
            && block["text"]
                .as_str()
                .is_some_and(|value| value.contains("user-rule-marker"))
    }));
}

#[test]
fn conditional_includes_use_own_globs_and_lazy_project_external_policy_even_when_approved() {
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    let parent = project.join(".claude/rules/a-parent.md");
    rule(
        &parent,
        "src/**",
        "parent-rule-marker\n@./children/b-match.md\n@./children/c-other.md\n@../../../outside-project.md\n@./excluded.md",
    );
    rule(
        &project.join(".claude/rules/children/b-match.md"),
        "src/deep/**",
        "child-match-marker",
    );
    rule(
        &project.join(".claude/rules/children/c-other.md"),
        "other/**",
        "child-mismatch-marker",
    );
    rule(
        &project.join(".claude/rules/excluded.md"),
        "src/**",
        "excluded-rule-marker",
    );
    rule(
        &root.join("outside-project.md"),
        "src/**",
        "project-external-marker",
    );
    rule(
        &root.join("config/rules/user.md"),
        "src/**",
        "user-parent-marker\n@../../outside-user.md",
    );
    rule(
        &root.join("outside-user.md"),
        "src/**",
        "user-external-marker",
    );
    write(
        &root.join("config/settings.json"),
        r#"{"claudeMdExcludes":["**/excluded.md"]}"#,
    );
    let mut global = json!({"projects":{}});
    // Legacy's normalised project key: forward slashes over the canonical git
    // root (`src/utils/config.ts:1625-1637`, `src/utils/path.ts:149-155`). Not a
    // repository here, so the git root is this directory and only the separators
    // differ. Hard-coded rather than computed by the helper under test, so the
    // helper can still regress and be caught.
    global["projects"][&project.to_string_lossy().replace('\\', "/")] =
        json!({"hasClaudeMdExternalIncludesApproved":true});
    write(&root.join("legacy/.claude.json"), &global.to_string());
    write(
        &project.join("CLAUDE.md"),
        "eager-parent-marker\n@../approved-eager.md",
    );
    write(&root.join("approved-eager.md"), "approval-active-marker");
    let (url, server) = provider(vec![
        calls(vec![tool(
            "read",
            "Read",
            json!({"file_path":"src/deep/a.rs"}),
        )]),
        done(),
    ]);
    let output = cli(root, &url, &["--no-session-persistence".into()], false);
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    assert!(
        text(&requests[0]).contains("approval-active-marker"),
        "fixture must prove external approval was actually active eagerly"
    );
    for marker in [
        "parent-rule-marker",
        "child-match-marker",
        "user-parent-marker",
        "user-external-marker",
    ] {
        assert!(
            !text(&requests[0]).contains(marker),
            "must be lazy: {marker}"
        );
        assert!(
            text(&requests[1]).contains(marker),
            "must be loaded: {marker}"
        );
    }
    for marker in [
        "child-mismatch-marker",
        "project-external-marker",
        "excluded-rule-marker",
    ] {
        assert!(
            !text(&requests[1]).contains(marker),
            "must remain absent: {marker}"
        );
    }
}

#[test]
fn partial_instruction_injection_and_failed_read_do_not_grant_edit_but_real_read_does() {
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    let instruction = project.join(".claude/rules/partial.md");
    let raw = "---\npaths: src/**\n---\npartial-edit-marker\n<!-- hidden-disk-marker -->";
    write(&instruction, raw);
    let edit = |id| {
        tool(
            id,
            "Edit",
            json!({
                "file_path":".claude/rules/partial.md", "old_string":"partial-edit-marker", "new_string":"edited-rule-marker",
            }),
        )
    };
    let (url, server) = provider(vec![
        calls(vec![tool(
            "target-read",
            "Read",
            json!({"file_path":"src/deep/a.rs"}),
        )]),
        calls(vec![edit("edit-before-read")]),
        calls(vec![tool(
            "invalid-rule-read",
            "Read",
            json!({"file_path":".claude/rules/partial.md", "offset":-1}),
        )]),
        calls(vec![edit("edit-after-failed-read")]),
        calls(vec![tool(
            "real-rule-read",
            "Read",
            json!({"file_path":".claude/rules/partial.md"}),
        )]),
        calls(vec![edit("edit-after-real-read")]),
        done(),
    ]);
    let output = cli(root, &url, &["--no-session-persistence".into()], false);
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 7);
    // The injection half of the property, unchanged by the dangerous-dir port:
    // the next request sees the rule's VISIBLE body and never the stripped
    // HTML comment.
    assert!(text(&requests[1]).contains("partial-edit-marker"));
    assert!(!text(&requests[1]).contains("hidden-disk-marker"));
    // Every Edit against `.claude/rules/**` is now denied, before and after a
    // real read, by the ported write-side safety check
    // (`isDangerousFilePathToAutoEdit` → `.claude` segment,
    // `filesystem.ts:435-488`, step 1g bypass-immune per `permissions.ts:1252-1260`).
    // Measured, not assumed: these exact bytes come from this fixture's own
    // debug run — req[2], req[4], and req[6] all returned
    // `Claude requested permissions to edit .claude/rules/partial.md which is a
    // sensitive file.` with the disk left at its written bytes (the read at
    // req[5] still returned the full content INCLUDING the hidden comment, which
    // is why the pre-port test once passed: the old Rust let that edit through,
    // and legacy never would in headless — approval there is forced
    // interactive, and `-p` has no prompt). The read-first gate this test
    // originally pinned on the pre-edit denials remains pinned where legacy
    // still applies it, on non-protected paths: `tools/file_tools.rs:565`,
    // `:871`, `subagent_runner.rs:1514`. What is NOT covered end-to-end
    // headless anywhere (legacy included): the `.claude` unlock chain — a real
    // read followed by an accepted edit — because the safety check preempts it
    // regardless of read state. Named, not hidden.
    let sensitive =
        "Claude requested permissions to edit .claude/rules/partial.md which is a sensitive file.";
    for (index, id) in [
        (2, "edit-before-read"),
        (4, "edit-after-failed-read"),
        (6, "edit-after-real-read"),
    ] {
        let denied = result(&requests[index], id);
        assert_eq!(denied["is_error"], true, "{id} must be denied");
        assert_eq!(denied["content"].as_str().unwrap(), sensitive, "{id}");
    }
    assert_eq!(result(&requests[3], "invalid-rule-read")["is_error"], true);
    assert!(
        result(&requests[5], "real-rule-read")["content"]
            .as_str()
            .unwrap()
            .contains("hidden-disk-marker"),
        "the read itself is still allowed and returns the full view"
    );
    assert_eq!(
        fs::read_to_string(&instruction).unwrap(),
        raw,
        "a denied edit must not touch the file"
    );
}

#[test]
fn unchanged_plain_nested_instruction_is_a_complete_view_and_can_be_edited() {
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    let instruction = project.join("src/CLAUDE.md");
    write(&instruction, "plain-complete-marker");
    let (url, server) = provider(vec![
        calls(vec![tool(
            "read",
            "Read",
            json!({"file_path":"src/deep/a.rs"}),
        )]),
        calls(vec![tool(
            "edit",
            "Edit",
            json!({"file_path":"src/CLAUDE.md",
            "old_string":"plain-complete-marker", "new_string":"edited-complete-marker"}),
        )]),
        done(),
    ]);
    let output = cli(root, &url, &["--no-session-persistence".into()], false);
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    assert!(text(&requests[1]).contains("plain-complete-marker"));
    assert_ne!(
        result(&requests[2], "edit")["is_error"],
        true,
        "an unchanged whole-file injection is not a partial view"
    );
    assert_eq!(
        fs::read_to_string(instruction).unwrap(),
        "edited-complete-marker"
    );
}

#[test]
fn grep_glob_failed_and_outside_reads_do_not_trigger_lazy_instructions() {
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    rule(
        &project.join(".claude/rules/scoped.md"),
        "src/**",
        "read-only-trigger-marker",
    );
    write(&root.join("outside/a.rs"), "outside body");
    write(
        &root.join("outside/CLAUDE.md"),
        "outside-instruction-marker",
    );
    let (url, server) = provider(vec![
        calls(vec![
            tool("glob", "Glob", json!({"pattern":"src/**/*.rs"})),
            tool(
                "grep",
                "Grep",
                json!({"pattern":"native-target-body", "path":"src", "output_mode":"content"}),
            ),
            tool(
                "invalid",
                "Read",
                json!({"file_path":"src/deep/a.rs", "offset":-1}),
            ),
            tool("missing", "Read", json!({"file_path":"src/missing.rs"})),
            tool(
                "outside",
                "Read",
                json!({"file_path":root.join("outside/a.rs")}),
            ),
        ]),
        calls(vec![tool(
            "valid",
            "Read",
            json!({"file_path":"src/deep/a.rs"}),
        )]),
        done(),
    ]);
    let output = cli(root, &url, &["--no-session-persistence".into()], false);
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    assert!(!text(&requests[0]).contains("read-only-trigger-marker"));
    assert!(!text(&requests[1]).contains("read-only-trigger-marker"));
    assert!(!text(&requests[1]).contains("outside-instruction-marker"));
    for id in ["invalid", "missing", "outside"] {
        assert_eq!(result(&requests[1], id)["is_error"], true);
    }
    assert!(text(&requests[2]).contains("read-only-trigger-marker"));
}

#[test]
fn source_user_only_selection_keeps_lazy_project_rules_but_skips_nested_project_memory() {
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    write(
        &project.join("src/CLAUDE.md"),
        "disabled-project-memory-marker",
    );
    rule(
        &project.join(".claude/rules/scoped.md"),
        "src/**",
        "ungated-project-rule-marker",
    );
    rule(
        &root.join("config/rules/user.md"),
        "src/**",
        "enabled-user-rule-marker",
    );
    let (url, server) = provider(vec![
        calls(vec![tool(
            "read",
            "Read",
            json!({"file_path":"src/deep/a.rs"}),
        )]),
        done(),
    ]);
    let output = cli(
        root,
        &url,
        &[
            "--setting-sources".into(),
            "user".into(),
            "--no-session-persistence".into(),
        ],
        false,
    );
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    assert!(text(&requests[1]).contains("enabled-user-rule-marker"));
    assert!(text(&requests[1]).contains("ungated-project-rule-marker"));
    assert!(!text(&requests[1]).contains("disabled-project-memory-marker"));
}

#[test]
fn bare_read_returns_real_file_content_without_lazy_instruction_attachments() {
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    rule(
        &project.join(".claude/rules/scoped.md"),
        "src/**",
        "bare-disabled-rule-marker",
    );
    let (url, server) = provider(vec![
        calls(vec![tool(
            "read",
            "Read",
            json!({"file_path":"src/deep/a.rs"}),
        )]),
        done(),
    ]);
    let output = cli(
        root,
        &url,
        &["--bare".into(), "--no-session-persistence".into()],
        false,
    );
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    assert!(
        result(&requests[1], "read")["content"]
            .as_str()
            .unwrap()
            .contains("native-target-body")
    );
    assert!(!text(&requests[1]).contains("bare-disabled-rule-marker"));
}

fn mcp_config(root: &Path) -> PathBuf {
    let config = root.join("mcp.json");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
    write(
        &config,
        &json!({"mcpServers":{"one":{
            "command":"python", "args":[script,"normal","one"],
        }}})
        .to_string(),
    );
    config
}

#[test]
fn mixed_toolsearch_references_and_instruction_siblings_survive_resume_without_metadata_loss() {
    for refs_first in [false, true] {
        let dir = support::tempdir();
        let root = dir.path();
        let project = initialize(root);
        let instruction = project.join(".claude/rules/resume.md");
        rule(&instruction, "src/**", "resume-rule-marker");
        let config = mcp_config(root);
        let read = tool("read", "Read", json!({"file_path":"src/deep/a.rs"}));
        let search = tool(
            "search",
            "ToolSearch",
            json!({"query":"select:mcp__one__fixture_echo"}),
        );
        let batch = if refs_first {
            vec![search, read]
        } else {
            vec![read, search]
        };
        let (url, server) = provider(vec![calls(batch), done(), done()]);
        let session = if refs_first {
            "bbbbbbbb-0000-4000-8000-000000000001"
        } else {
            "bbbbbbbb-0000-4000-8000-000000000002"
        };
        // This is the only run that registers the `one` server, so it is also
        // the only one that may grant its tool: the startup registry check
        // rejects a grant for an MCP tool the run never registered.
        let grant = vec!["--allowed-tools".into(), "mcp__one__fixture_echo".into()];
        let mut flags = grant.clone();
        flags.extend([
            "--mcp-config".into(),
            config.to_string_lossy().into_owned(),
            "--session-id".into(),
            session.into(),
        ]);
        let first = cli(root, &url, &flags, true);
        let mut resume_flags = grant;
        resume_flags.extend([
            "--mcp-config".into(),
            config.to_string_lossy().into_owned(),
            "--resume".into(),
            session.into(),
        ]);
        let second = cli(root, &url, &resume_flags, true);
        let requests = server.join().unwrap();
        success(&first);
        success(&second);
        let expected = reminder(&instruction, "resume-rule-marker");
        for (body, seam) in [(&requests[1], ""), (&requests[2], "\n")] {
            let blocks = result_batch(body, "search");
            let references = result(body, "search")["content"].as_array().unwrap();
            assert_eq!(
                references,
                &vec![json!({"type":"tool_reference","tool_name":"mcp__one__fixture_echo"})]
            );
            assert_fixture_read(result(body, "read"));
            let last_result = blocks
                .iter()
                .rposition(|block| block["type"] == "tool_result")
                .unwrap();
            // messages.ts joinTextAtSeam adds one LF to the preceding text block
            // when the resumed user prompt is merged. The reminder itself is identical.
            let wire_reminder = format!("{expected}{seam}");
            let attachment = blocks
                .iter()
                .position(|block| block["type"] == "text" && block["text"] == wire_reminder)
                .expect("ordered instruction sibling with the wire separator");
            assert!(
                attachment > last_result,
                "attachment must follow all tool results"
            );
            let boundaries: Vec<_> = blocks
                .iter()
                .enumerate()
                .filter(|(_, block)| block["type"] == "text" && block["text"] == "Tool loaded.")
                .map(|(i, _)| i)
                .collect();
            let [loaded] = boundaries.as_slice() else {
                panic!("expected a single tool-reference boundary: {boundaries:?}")
            };
            let loaded = *loaded;
            assert!(
                loaded > last_result && loaded < attachment,
                "source reference boundary is between results and instruction sibling"
            );
            assert_eq!(text(body).matches("resume-rule-marker").count(), 1);
        }
        let stored: Value = serde_json::from_slice(
            &fs::read(root.join(format!("config/data/sessions/{session}.json"))).unwrap(),
        )
        .unwrap();
        let logical = stored["rich_history"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().into_iter().flatten())
            .filter_map(|block| block.get("InstructionAttachment"))
            .collect::<Vec<_>>();
        assert_eq!(
            logical.len(),
            1,
            "raw logical attachment must retain metadata across requests/resume"
        );
        assert_eq!(logical[0]["path"], cli_path(&instruction));
        assert_eq!(logical[0]["content"], "resume-rule-marker");
        let serialized = stored["rich_history"].to_string();
        assert!(serialized.contains("ToolReferences"));
        assert!(!serialized.contains("As you answer the user's questions"));
        assert!(!serialized.contains("# currentDate"));
        assert!(
            serialized.contains("Whenever you read a file, you should consider"),
            "real Read tool results retain the independent cyber-risk reminder"
        );
        assert_eq!(serialized.matches("resume-rule-marker").count(), 1);
        assert_eq!(
            serialized
                .matches("Whenever you read a file, you should consider")
                .count(),
            1
        );
    }
}

/// Updated by lane r56-imgread, which broke it, and here is why the change is
/// not a weakening.
///
/// This test asserted `is_error == true` for a `Read` of a real PNG. That was
/// never a legacy claim: it pinned an ABSENCE, namely that Rust's `Read` had no
/// image arm and so fell through to `Workspace::read_utf8`, whose `read_to_string`
/// rejects a PNG's IEND bytes. `git log -1 -- ` on this file shows it was written
/// to fix an unrelated red, and the `is_error: true` it asserts is the text
/// reader's error, not an image rule.
///
/// The disproof is legacy's dispatch: `src/tools/FileReadTool/FileReadTool.ts:866`
/// is `if (IMAGE_EXTENSIONS.has(ext))` -> `readImageWithTokenBudget(...)` at
/// `:869`, which succeeds for a valid 1x1 PNG and whose
/// `mapToolResultToToolResultBlockParam` `case 'image'` (`:654-668`) returns
/// `{tool_use_id, type, content}` with **no `is_error` key at all**. Captured, not
/// inferred: `tests/golden/read_image_legacy_oracle.jsonl` row `tiny_png` has
/// `wire` = `{"tool_use_id":…,"type":"tool_result","content":[{type:image,…}]}`.
/// So once the image arm exists, `is_error == true` is the WRONG expectation, and
/// the assertion that survives is the one about markers.
///
/// The SECOND assertion is the valuable half and is untouched in substance: an
/// image read must not pull in a `paths:`-conditional *text* rule. That is exactly
/// the behaviour the image arm deliberately implements by NOT calling
/// `enqueue_instruction_read_target` (legacy does add images to
/// `nestedMemoryAttachmentTriggers` at `:870`, which feeds a different subsystem;
/// the decision is flagged in `read_image_result`'s comment and left to the
/// integrator). So this now pins the seam, which is a stronger claim than the one
/// it replaces.
#[test]
fn a_native_image_read_succeeds_without_triggering_conditional_text_rules() {
    use base64::Engine;
    let dir = support::tempdir();
    let root = dir.path();
    let project = initialize(root);
    fs::create_dir_all(project.join("assets")).unwrap();
    let png = base64::engine::general_purpose::STANDARD.decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9Zl1EAAAAASUVORK5CYII="
    ).unwrap();
    fs::write(project.join("assets/pixel.png"), png).unwrap();
    rule(
        &project.join(".claude/rules/image.md"),
        "assets/**",
        "unavailable-image-rule-marker",
    );
    let (url, server) = provider(vec![
        calls(vec![tool(
            "image",
            "Read",
            json!({"file_path":"assets/pixel.png"}),
        )]),
        done(),
    ]);
    let output = cli(root, &url, &["--no-session-persistence".into()], false);
    // Surface the CLI's own stderr before propagating a provider-thread panic:
    // joining first replaces "CLI failed: <reason>" with the bare timeout,
    // which sends the reader hunting for a socket bug that is not there.
    success(&output);
    let requests = server.join().unwrap();
    // The read SUCCEEDS now, and legacy's `case 'image'` omits the key entirely
    // on success — so assert the key is absent, not merely false, which is the
    // shape `ToolResult::success` maintains (`error_flag: None`).
    assert_eq!(
        result(&requests[1], "image").get("is_error"),
        None,
        "a successful image read must not carry is_error, and must not error: {}",
        result(&requests[1], "image")
    );
    assert!(
        !text(&requests[1]).contains("unavailable-image-rule-marker"),
        "an image read must not inject a conditional TEXT rule marker"
    );
}
