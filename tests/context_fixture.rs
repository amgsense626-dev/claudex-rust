//! CLI context must be request-only and must respect instruction read policy.
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

mod support;

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn provider(turns: usize) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..turns {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "context provider request timed out"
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
            let reply = json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]})
                .to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        requests
    });
    (url, server)
}

fn cli(root: &Path, url: &str, flags: &[&str], env: &[(&str, &str)]) -> Output {
    cli_prompt(root, url, flags, env, "go")
}

fn cli_prompt(
    root: &Path,
    url: &str,
    flags: &[&str],
    env: &[(&str, &str)],
    prompt: &str,
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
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
        .env("API_TIMEOUT_MS", "1500")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            url,
            "--model",
            "fixture",
            "--system-prompt",
            "Fixture system",
            "-p",
        ])
        .args(flags)
        .args(["--", prompt]);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
}

const CONTEXT: &str = "As you answer the user's questions, you can use the following context:";
const SKILLS: &str = "The following skills are available for use with the Skill tool:";
fn user_text_blocks(request: &Value) -> impl Iterator<Item = &str> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| {
            message["content"]
                .as_array()
                .expect("Chat user content is an array of parts")
        })
        .filter(|part| part["type"] == "text")
        .map(|part| part["text"].as_str().unwrap())
}

fn reminders<'a>(request: &'a Value, heading: &str) -> Vec<&'a str> {
    user_text_blocks(request)
        .filter_map(|text| text.strip_prefix("<system-reminder>\n"))
        .filter(|text| text.starts_with(heading))
        .map(|text| {
            text.trim_end_matches('\n')
                .strip_suffix("\n</system-reminder>")
                .expect("complete reminder block")
        })
        .collect()
}

fn context(request: &Value) -> &str {
    let all = reminders(request, CONTEXT);
    assert_eq!(all.len(), 1, "expected one conversation context block");
    let text = all[0];
    assert_eq!(
        text.lines().filter(|line| *line == "# currentDate").count(),
        1
    );
    assert!(text.contains("# currentDate\nToday's date is "));
    text
}

// A duplicate remains a failure even when the two reminders share a text block.
fn one_reminder<'a>(request: &'a Value, heading: &str) -> Result<&'a str, usize> {
    let prefix = format!("<system-reminder>\n{heading}");
    let count = user_text_blocks(request)
        .map(|text| text.matches(&prefix).count())
        .sum();
    let found = reminders(request, heading);
    if count == 1 && found.len() == 1 {
        Ok(found[0])
    } else {
        Err(count)
    }
}

#[test]
fn ide_selection_coexists_with_one_skills_listing_and_one_markdown_context() {
    use tungstenite::handshake::server::{Request, Response};
    let dir = support::tempdir();
    let root = dir.path();
    initialize(root);
    write(&root.join("CLAUDE.md"), "IDE-PROJECT-RULE");
    let selected_file = root.join("selection.txt");
    write(
        &selected_file,
        "disk contents stay out of the IDE selection",
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = root.join("ide.json");
    write(&config, &json!({"mcpServers":{"ide":{"type":"ws-ide","ideName":"fixture IDE","url": format!("ws://{}", listener.local_addr().unwrap())}}}).to_string());
    let selection = json!({"jsonrpc":"2.0","method":"selection_changed","params":{
        "filePath":selected_file,"text":"IDE-SELECTED-TEXT", "selection":{"start":{"line":2,"character":0},"end":{"line":2,"character":17}}}});
    let ide = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(err) => panic!("fixture IDE did not connect: {err}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let mut ws = tungstenite::accept_hdr(socket, |_: &Request, mut response: Response| {
            response
                .headers_mut()
                .insert("Sec-WebSocket-Protocol", "mcp".parse().unwrap());
            Ok(response)
        })
        .unwrap();
        let mut sent = false;
        while let Ok(tungstenite::Message::Text(frame)) = ws.read() {
            let frame: Value = serde_json::from_str(&frame).unwrap();
            let Some(id) = frame.get("id") else { continue };
            let result = match frame["method"].as_str().unwrap() {
                "initialize" => {
                    ws.send(tungstenite::Message::Text(selection.to_string().into()))
                        .unwrap();
                    sent = true;
                    json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"ide","version":"fixture"}})
                }
                "tools/list" => json!({"tools":[]}),
                "tools/call" => json!({"content":[]}),
                other => panic!("unexpected IDE request: {other}"),
            };
            ws.send(tungstenite::Message::Text(
                json!({"jsonrpc":"2.0","id":id,"result":result})
                    .to_string()
                    .into(),
            ))
            .unwrap();
        }
        assert!(sent, "IDE selection notification was not sent");
    });
    let (url, server) = provider(1);
    success(&cli(
        root,
        &url,
        &[
            "--no-session-persistence",
            "--strict-mcp-config",
            "--mcp-config",
            config.to_str().unwrap(),
        ],
        &[],
    ));
    ide.join().unwrap();
    let mut request = server.join().unwrap().pop().unwrap();
    let expected = format!(
        "The user selected the lines 2 to 2 from {}:\nIDE-SELECTED-TEXT\n\nThis may or may not be related to the current task.",
        selected_file.display()
    );
    assert_eq!(
        one_reminder(&request, "The user selected the lines ").unwrap(),
        expected
    );
    assert!(reminders(&request, "The user opened the file ").is_empty());
    assert_eq!(context(&request).matches("IDE-PROJECT-RULE").count(), 1);
    assert!(one_reminder(&request, SKILLS).is_ok());
    assert!(
        !request["messages"]
            .to_string()
            .contains("disk contents stay out")
    );

    let parts = request["messages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|m| m["role"] == "user")
        .unwrap()["content"]
        .as_array_mut()
        .unwrap();
    let listing = parts
        .iter()
        .find(|b| {
            b["text"]
                .as_str()
                .is_some_and(|s| s.starts_with(&format!("<system-reminder>\n{SKILLS}")))
        })
        .unwrap()
        .clone();
    parts.push(listing);
    assert_eq!(one_reminder(&request, SKILLS), Err(2));
    assert!(one_reminder(&request, CONTEXT).is_ok());
    assert_eq!(
        one_reminder(&request, "The user selected the lines ").unwrap(),
        expected
    );
}

fn initialize(root: &Path) {
    for name in ["config", "legacy", "home", "tmp"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
}

#[test]
fn source_order_exclusions_and_request_only_resume_are_public() {
    let dir = support::tempdir();
    initialize(dir.path());
    write(&dir.path().join("legacy/CLAUDE.md"), "legacy-marker");
    write(&dir.path().join("config/CLAUDE.md"), "user-marker");
    write(
        &dir.path().join("CLAUDE.md"),
        "project-marker\n@./inside.md",
    );
    write(&dir.path().join("inside.md"), "include-marker");
    write(
        &dir.path().join(".claude/rules/ignored.md"),
        "excluded-marker",
    );
    write(
        &dir.path().join("config/settings.json"),
        r#"{"claudeMdExcludes":["**/ignored.md"]}"#,
    );
    let id = "c2d3e4f5-6071-4b8c-9d0e-1f2a3b4c5d6e";
    let (url, server) = provider(4);
    success(&cli_prompt(
        dir.path(),
        &url,
        &["--session-id", id],
        &[],
        "first",
    ));
    success(&cli_prompt(
        dir.path(),
        &url,
        &["--resume", id],
        &[],
        "second",
    ));
    let compact = cli_prompt(
        dir.path(),
        &url,
        &["--resume", id],
        &[],
        "/compact retain context fixture",
    );
    assert!(
        compact.status.success(),
        "{}",
        String::from_utf8_lossy(&compact.stderr)
    );
    assert!(
        String::from_utf8_lossy(&compact.stdout).contains("Compacted conversation: summarized")
    );
    success(&cli_prompt(
        dir.path(),
        &url,
        &["--resume", id],
        &[],
        "after compact",
    ));
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[2]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("for context compaction")
    );
    for label in [CONTEXT, SKILLS, "include-marker"] {
        assert!(
            !requests[2]["messages"].to_string().contains(label),
            "summary request unexpectedly contains {label}"
        );
    }
    for request in [&requests[0], &requests[1], &requests[3]] {
        let text = context(request);
        assert_eq!(reminders(request, SKILLS).len(), 1);
        let skill_blocks = user_text_blocks(request)
            .filter(|block| block.contains(SKILLS))
            .collect::<Vec<_>>();
        assert_eq!(
            skill_blocks.len(),
            1,
            "skills heading may be in only one user text block"
        );
        assert_eq!(
            skill_blocks[0].matches(SKILLS).count(),
            1,
            "same-type duplicate in the same block must fail"
        );
        for marker in [
            "legacy-marker",
            "user-marker",
            "project-marker",
            "include-marker",
            "# claudeMd",
        ] {
            assert_eq!(text.matches(marker).count(), 1, "context: {marker}");
            assert_eq!(
                user_text_blocks(request)
                    .map(|p| p.matches(marker).count())
                    .sum::<usize>(),
                1,
                "whole request: {marker}"
            );
        }
        assert!(!request["messages"].to_string().contains("excluded-marker"));
        assert!(text.find("legacy-marker").unwrap() < text.find("user-marker").unwrap());
        assert!(text.find("user-marker").unwrap() < text.find("project-marker").unwrap());
        assert!(text.contains("# currentDate\nToday's date is "));
        assert_eq!(request["messages"][0]["content"], "Fixture system");
    }
    // Compacting evicted the first turn's attachment transcript; the full check below
    // runs separately so request-only bytes cannot hide in a persisted session.
    // The session remains resumable above and every later request rebuilt context.
    let stored: Value = serde_json::from_slice(
        &fs::read(
            dir.path()
                .join("config/data/sessions/c2d3e4f5-6071-4b8c-9d0e-1f2a3b4c5d6e.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let serialized = stored.to_string();
    for request_only in [
        CONTEXT,
        "# currentDate",
        "# claudeMd",
        "include-marker",
        "legacy-marker",
        "user-marker",
        "project-marker",
    ] {
        assert!(
            !serialized.contains(request_only),
            "request context persisted: {request_only}"
        );
    }
    assert!(!stored["messages"].to_string().contains("<system-reminder>"));
    let rich = stored["rich_history"].as_array().unwrap();
    let listings: Vec<_> = rich
        .iter()
        .filter(|m| m["isMeta"] == true && m["role"] == "user")
        .flat_map(|m| m["content"].as_array().unwrap())
        .filter_map(|b| b["Text"].as_str())
        .filter(|text| text.starts_with(&format!("<system-reminder>\n{SKILLS}\n")))
        .collect();
    assert_eq!(
        listings.len(),
        1,
        "one separately typed skill-listing attachment"
    );
    assert_eq!(serialized.matches("<system-reminder>").count(), 1);
    assert!(
        stored["transcript"]
            .to_string()
            .contains("compact_boundary")
    );
}

#[test]
fn outside_project_includes_require_the_recorded_approval() {
    let dir = support::tempdir();
    let outside = support::tempdir();
    initialize(dir.path());
    write(&outside.path().join("outside.md"), "outside-fake-secret");
    // Both directories are siblings under the shared root. Keep the host path
    // (which may contain Markdown syntax) out of the @include token.
    let sibling = outside.path().file_name().unwrap().to_str().unwrap();
    write(
        &dir.path().join("CLAUDE.md"),
        &format!("project-marker\n@../{sibling}/outside.md"),
    );
    let (url, server) = provider(1);
    success(&cli(dir.path(), &url, &["--no-session-persistence"], &[]));
    assert!(!context(&server.join().unwrap()[0]).contains("outside-fake-secret"));
    let mut global = json!({"projects":{}});
    // The key is legacy's normalised form: forward slashes, and the canonical git
    // root rather than the cwd (`src/utils/config.ts:1625-1637`,
    // `src/utils/path.ts:149-155`). This temp dir is not inside a repository, so
    // the git root IS this directory and only the separators differ. Pinned here
    // as a black-box expectation on purpose: the fixture must not call the Rust
    // helper it is testing, or a change to that helper could not fail this test.
    global["projects"][&dir.path().to_string_lossy().replace('\\', "/")] =
        json!({"hasClaudeMdExternalIncludesApproved":true});
    write(&dir.path().join("legacy/.claude.json"), &global.to_string());
    let (url, server) = provider(1);
    success(&cli(dir.path(), &url, &["--no-session-persistence"], &[]));
    assert!(context(&server.join().unwrap()[0]).contains("outside-fake-secret"));
}

#[test]
fn bare_explicit_roots_source_selection_and_hard_off_are_distinct() {
    let dir = support::tempdir();
    let extra = support::tempdir();
    initialize(dir.path());
    write(&dir.path().join("CLAUDE.md"), "project-marker");
    write(&dir.path().join("config/CLAUDE.md"), "user-marker");
    write(&extra.path().join("CLAUDE.md"), "extra-marker");
    let extra = extra.path().to_string_lossy().into_owned();
    for (flags, env, expected) in [
        (vec!["--bare", "--no-session-persistence"], vec![], vec![]),
        (
            vec!["--bare", "--no-session-persistence", "--add-dir", &extra],
            vec![("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD", "true")],
            vec!["extra-marker"],
        ),
        (
            vec!["--setting-sources", "user", "--no-session-persistence"],
            vec![],
            vec!["user-marker"],
        ),
        (
            vec!["--bare", "--no-session-persistence", "--add-dir", &extra],
            vec![
                ("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD", "true"),
                ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true"),
            ],
            vec![],
        ),
    ] {
        let (url, server) = provider(1);
        success(&cli(dir.path(), &url, &flags, &env));
        let requests = server.join().unwrap();
        let text = context(&requests[0]);
        for marker in ["project-marker", "user-marker", "extra-marker"] {
            assert_eq!(
                text.matches(marker).count(),
                usize::from(expected.contains(&marker)),
                "{marker}"
            );
        }
        assert_eq!(
            text.lines().filter(|line| *line == "# claudeMd").count(),
            usize::from(!expected.is_empty())
        );
    }
}

#[test]
fn code_examples_and_brace_exclusions_do_not_load_hidden_files() {
    let dir = support::tempdir();
    initialize(dir.path());
    write(&dir.path().join("hidden.md"), "code-hidden-marker");
    write(
        &dir.path().join("CLAUDE.md"),
        "public-marker\n\n`example @./hidden.md tail`\n\n    @./hidden.md\n\n```\n@./hidden.md\n```\n",
    );
    for name in ["private", "secret", "public"] {
        write(
            &dir.path().join(format!(".claude/rules/{name}.md")),
            &format!("{name}-rule-marker"),
        );
    }
    write(
        &dir.path().join("config/settings.json"),
        r#"{"claudeMdExcludes":["**/{private,secret}.md"]}"#,
    );
    let (url, server) = provider(1);
    success(&cli(dir.path(), &url, &["--no-session-persistence"], &[]));
    let requests = server.join().unwrap();
    let text = context(&requests[0]);
    assert!(!text.contains("code-hidden-marker"));
    assert!(!text.contains("private-rule-marker"));
    assert!(!text.contains("secret-rule-marker"));
    assert!(text.contains("public-rule-marker"));
}
