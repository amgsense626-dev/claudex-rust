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

fn fixture_dir() -> tempfile::TempDir {
    #[cfg(windows)]
    {
        let drive = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .last()
            .unwrap();
        // Fall back through every outside-checkout candidate, in order:
        // the drive root, E:\agent\tmp, the user temp dir. The first that
        // actually creates wins — the fixture must land outside the checkout
        // so no repository ancestor is in the memory walk. Only when every
        // candidate fails do we reach tempfile::tempdir().
        let mut builder = tempfile::Builder::new();
        builder.prefix("claudex-context-");
        for candidate in [
            drive.to_path_buf(),
            Path::new(r"E:\agent\tmp").to_path_buf(),
            Path::new(r"C:\Users\Administrator\AppData\Local\Temp").to_path_buf(),
        ] {
            if let Ok(dir) = builder.tempdir_in(&candidate) {
                return dir;
            }
        }
        return tempfile::tempdir().unwrap();
    }
    #[cfg(not(windows))]
    tempfile::tempdir().unwrap()
}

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
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CLAUDEX_CONFIG_DIR", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("legacy"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("CLAUDEX_API_KEY", "fixture-only")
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
        .args(["--", "go"]);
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

/// The `<system-reminder>` text of each request message.
///
/// A user message's `content` is an ARRAY of parts, not a string: legacy's
/// `convertAnthropicRequestToOpenAI` pushes
/// `mapAnthropicUserBlocksToOpenAIContent`'s result, which is always an array even
/// for a single text block (`src/services/api/openaiCompat.ts:195-198`). This
/// helper used to read `message["content"].as_str()` — the port's own earlier,
/// non-legacy shape — so every look-up returned `None` and `meta` came back EMPTY.
/// Its assertions then failed as "the reminder is missing" rather than "the helper
/// is looking in the wrong place", which is how the wrong shape survived.
///
/// The array form is REQUIRED rather than accepted alongside the string form, so a
/// regression to the old shape fails loudly here instead of silently matching
/// nothing. Measured evidence for the shape: the `chat` key of
/// `tests/golden/tool_search_adapter_oracle.jsonl`.
fn meta(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| {
            message["content"].as_array().map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<String>()
            })
        })
        .filter(|text| text.starts_with("<system-reminder>\n"))
        .collect()
}

fn initialize(root: &Path) {
    for name in ["config", "legacy", "home"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
}

#[test]
fn source_order_exclusions_and_request_only_resume_are_public() {
    let dir = fixture_dir();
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
    let (url, server) = provider(2);
    success(&cli(
        dir.path(),
        &url,
        &["--session-id", "c2d3e4f5-6071-4b8c-9d0e-1f2a3b4c5d6e"],
        &[],
    ));
    success(&cli(
        dir.path(),
        &url,
        &["--resume", "c2d3e4f5-6071-4b8c-9d0e-1f2a3b4c5d6e"],
        &[],
    ));
    let requests = server.join().unwrap();
    for request in &requests {
        let texts = meta(request);
        assert_eq!(texts.len(), 1);
        let text = &texts[0];
        assert!(text.contains("include-marker"));
        assert!(!text.contains("excluded-marker"));
        assert!(text.find("legacy-marker").unwrap() < text.find("user-marker").unwrap());
        assert!(text.find("user-marker").unwrap() < text.find("project-marker").unwrap());
        assert!(text.contains("# currentDate\nToday's date is "));
        assert_eq!(request["messages"][0]["content"], "Fixture system");
    }
    let stored: Value = serde_json::from_slice(
        &fs::read(
            dir.path()
                .join("config/data/sessions/c2d3e4f5-6071-4b8c-9d0e-1f2a3b4c5d6e.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(!stored.to_string().contains("system-reminder"));
    assert!(!stored.to_string().contains("include-marker"));
}

#[test]
fn outside_project_includes_require_the_recorded_approval() {
    let dir = fixture_dir();
    let outside = fixture_dir();
    initialize(dir.path());
    let secret = outside.path().join("outside.md");
    write(&secret, "outside-fake-secret");
    write(
        &dir.path().join("CLAUDE.md"),
        &format!(
            "project-marker\n@{}",
            secret.display().to_string().replace('\\', "/")
        ),
    );
    let (url, server) = provider(1);
    success(&cli(dir.path(), &url, &["--no-session-persistence"], &[]));
    assert!(!meta(&server.join().unwrap()[0])[0].contains("outside-fake-secret"));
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
    assert!(meta(&server.join().unwrap()[0])[0].contains("outside-fake-secret"));
}

#[test]
fn bare_explicit_roots_source_selection_and_hard_off_are_distinct() {
    let dir = fixture_dir();
    let extra = fixture_dir();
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
        let context = meta(&requests[0]);
        assert_eq!(context.len(), 1);
        for marker in ["project-marker", "user-marker", "extra-marker"] {
            assert_eq!(
                context[0].contains(marker),
                expected.contains(&marker),
                "{marker}"
            );
        }
        assert!(context[0].contains("# currentDate"));
    }
}

#[test]
fn code_examples_and_brace_exclusions_do_not_load_hidden_files() {
    let dir = fixture_dir();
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
    let texts = meta(&requests[0]);
    let text = &texts[0];
    assert!(!text.contains("code-hidden-marker"));
    assert!(!text.contains("private-rule-marker"));
    assert!(!text.contains("secret-rule-marker"));
    assert!(text.contains("public-rule-marker"));
}
