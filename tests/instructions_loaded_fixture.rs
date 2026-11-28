//! Real CLI hook dispatch, with isolated settings and a loopback-only provider.
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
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
        builder.prefix("claudex-instructions-");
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

fn shell_literal(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        format!("'{}'", path.replace('\'', "''"))
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

fn initialize(root: &Path) {
    for name in ["config", "legacy", "home"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/instructions_loaded_hook_fixture.cjs");
    let command = format!(
        "{}node {}",
        if cfg!(windows) { "& " } else { "" },
        shell_literal(&script)
    );
    write(
        &root.join("config/settings.json"),
        &json!({
            "claudeMdExcludes": ["**/excluded.md"],
            "hooks": {
                "InstructionsLoaded": [{
                    "matcher": "session_start|include|compact",
                    "hooks": [{"type":"command", "command":command}],
                }],
            },
        })
        .to_string(),
    );
}

fn provider() -> (String, thread::JoinHandle<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "instruction fixture provider timed out"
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
        let request = serde_json::from_slice(&bytes[end..end + length]).unwrap();
        let response =
            json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}).to_string();
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        request
    });
    (url, server)
}

fn cli(root: &Path, url: &str, extra_env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    for name in ["PATH", "PATHEXT", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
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
        .env(
            "CLAUDEX_INSTRUCTIONS_FIXTURE_LOG",
            root.join("events.jsonl"),
        )
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        .env("API_TIMEOUT_MS", "1500")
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
            "--",
            "go",
        ]);
    for (name, value) in extra_env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "done");
    if !output.stderr.is_empty() {
        eprintln!(
            "instruction fixture successful CLI stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn event_for<'a>(events: &'a [Value], path: &Path) -> &'a Value {
    let path = path.to_string_lossy();
    events
        .iter()
        .find(|event| event["file_path"].as_str() == Some(path.as_ref()))
        .expect("missing instruction event for fixture file")
}

#[test]
fn instructions_loaded_cli_reports_actual_include_provenance_and_types() {
    let dir = fixture_dir();
    let root = dir.path();
    initialize(root);
    let user = root.join("config").join("CLAUDE.md");
    let local = root.join("CLAUDE.local.md");
    let parent = root.join("CLAUDE.md");
    let child = root.join("child.md");
    let grandchild = root.join("grandchild.md");
    write(&user, "private user fixture");
    write(&local, "private local fixture");
    write(
        &parent,
        "---\npaths: src/{a,b}/**\n---\nparent fixture\n@./child.md\n@./excluded.md",
    );
    write(&child, "child fixture\n@./grandchild.md");
    write(&grandchild, "grandchild fixture\n@./CLAUDE.md");
    write(&root.join("excluded.md"), "excluded fixture");
    write(
        &root.join(".claude/rules/scoped.md"),
        "---\npaths: src/**\n---\nconditional fixture",
    );
    let (url, server) = provider();
    let output = cli(root, &url, &[]);
    success(&output);
    let request = server.join().unwrap();
    let recorded = events(root);
    assert_eq!(
        recorded.len(),
        5,
        "unexpected instruction event count; successful CLI stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for (path, memory_type) in [(&user, "User"), (&local, "Local"), (&parent, "Project")] {
        let event = event_for(&recorded, path);
        assert_eq!(event["hook_event_name"], "InstructionsLoaded");
        assert_eq!(event["memory_type"], memory_type);
        assert_eq!(event["load_reason"], "session_start");
        assert!(event.get("parent_file_path").is_none());
        assert!(event.get("trigger_file_path").is_none());
        assert!(event.get("content").is_none());
        assert!(event["session_id"].is_string());
        assert!(event["cwd"].is_string());
        assert!(event["transcript_path"].is_string());
    }
    assert_eq!(
        event_for(&recorded, &parent)["globs"],
        json!(["src/a", "src/b"])
    );
    assert!(event_for(&recorded, &user).get("globs").is_none());
    for (path, including) in [(&child, &parent), (&grandchild, &child)] {
        let event = event_for(&recorded, path);
        assert_eq!(event["load_reason"], "include");
        assert_eq!(event["parent_file_path"], json!(including));
        assert_eq!(event["memory_type"], "Project");
        assert!(event.get("content").is_none());
    }
    let fixture_events: Vec<_> = recorded
        .iter()
        .filter_map(|event| event["file_path"].as_str())
        .collect();
    let parent_index = fixture_events
        .iter()
        .position(|path| *path == parent.to_string_lossy())
        .unwrap();
    let child_index = fixture_events
        .iter()
        .position(|path| *path == child.to_string_lossy())
        .unwrap();
    let grandchild_index = fixture_events
        .iter()
        .position(|path| *path == grandchild.to_string_lossy())
        .unwrap();
    assert!(parent_index < child_index && child_index < grandchild_index);
    let contents: Vec<String> = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| match message["content"].as_str() {
            // A system message's content is a string; a USER message's is legacy's
            // array of parts (`src/services/api/openaiCompat.ts:195-198`), which is
            // the shape this helper used to miss.
            Some(text) => Some(text.to_owned()),
            None => message["content"].as_array().map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect()
            }),
        })
        .collect();
    assert!(
        contents
            .iter()
            .any(|content| content.contains("parent fixture"))
    );
    assert!(
        contents
            .iter()
            .any(|content| content.contains("grandchild fixture"))
    );
}

#[test]
fn instructions_loaded_cli_hard_off_emits_no_events() {
    let dir = fixture_dir();
    initialize(dir.path());
    write(&dir.path().join("CLAUDE.md"), "not loaded");
    let (url, server) = provider();
    success(&cli(
        dir.path(),
        &url,
        &[("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")],
    ));
    server.join().unwrap();
    assert!(events(dir.path()).is_empty());
}

#[test]
fn instructions_loaded_cli_disable_all_hooks_still_loads_context_without_audits() {
    let dir = fixture_dir();
    initialize(dir.path());
    let settings_path = dir.path().join("config").join("settings.json");
    let mut settings: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    settings["disableAllHooks"] = json!(true);
    write(&settings_path, &settings.to_string());
    write(
        &dir.path().join("CLAUDE.md"),
        "disabled-audit-context-fixture",
    );
    let (url, server) = provider();
    success(&cli(dir.path(), &url, &[]));
    let request = server.join().unwrap();
    // A user message's `content` is legacy's ARRAY of parts
    // (`src/services/api/openaiCompat.ts:195-198`), always an array even for a
    // single text block; reading it with `as_str()` matched nothing.
    assert!(
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "user")
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter_map(|part| part["text"].as_str())
            .any(|text| text.contains("disabled-audit-context-fixture")),
        "{request}"
    );
    assert!(events(dir.path()).is_empty());
}

#[test]
fn instructions_loaded_cli_audit_hook_cannot_block_the_model() {
    let dir = fixture_dir();
    initialize(dir.path());
    write(&dir.path().join("CLAUDE.md"), "audit fixture");
    let (url, server) = provider();
    let output = cli(
        dir.path(),
        &url,
        &[("CLAUDEX_INSTRUCTIONS_FIXTURE_BLOCK", "true")],
    );
    success(&output);
    server.join().unwrap();
    let recorded = events(dir.path());
    assert_eq!(
        recorded.len(),
        1,
        "the audit hook must actually execute; successful CLI stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(recorded[0]["load_reason"], "session_start");
}
