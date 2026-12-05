//! Session storage for a noninteractive CLI run, with no dependency on a scheduler or host profile.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

const ID: &str = "12345678-1234-4234-8234-123456789abc";
const PROMPT: &str = "round 84 session probe";
const REPLY: &str = "round 84 loopback reply";
const OLD: &str = r#"{"version":2,"id":"previous","created_at":1,"updated_at":1,"messages":[{"role":"user","content":"previous run"}],"metadata":{},"checkpoints":[]}"#;

struct Fixture {
    root: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("user profile");
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::create_dir(root.path().join("tmp")).unwrap();
        seed_session(&home.join(".codeness"));
        Self { root, home, work }
    }

    fn default_root(&self) -> PathBuf {
        self.home.join(".codeness")
    }

    fn run(&self, config: Option<&Path>) -> (Output, Vec<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut cli = Command::new(env!("CARGO_BIN_EXE_codeness"));
        cli.env_clear();
        if let Some(windows) = std::env::var_os("SystemRoot") {
            cli.env("SystemRoot", &windows)
                .env("WINDIR", &windows)
                .env("PATH", Path::new(&windows).join("System32"));
        }
        cli.current_dir(&self.work)
            .stdin(Stdio::null())
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("APPDATA", self.home.join("AppData/Roaming"))
            .env("LOCALAPPDATA", self.home.join("AppData/Local"))
            .env("TMP", self.root.path().join("tmp"))
            .env("TEMP", self.root.path().join("tmp"))
            .env("CLAUDE_CONFIG_DIR", self.root.path().join("legacy"))
            .env("USER_TYPE", "ant")
            .env(
                "CLAUDE_CODE_MANAGED_SETTINGS_PATH",
                self.root.path().join("policy"),
            )
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
            .env("CODENESS_API_KEY", "loopback-fixture-key")
            .env("CODENESS_BASE_URL", &url)
            .env("ANTHROPIC_BASE_URL", &url)
            .env("OPENAI_BASE_URL", &url)
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .env("NO_PROXY", "127.0.0.1")
            .env("CODENESS_MAX_RETRIES", "0")
            .env("API_TIMEOUT_MS", "15000")
            .args([
                "--api-format",
                "openai",
                "--base-url",
                &url,
                "--model",
                "fixture",
            ])
            .args([
                "--strict-mcp-config",
                "--tools",
                "",
                "--session-id",
                ID,
                "-p",
                PROMPT,
            ]);
        if let Some(config) = config {
            cli.env("CODENESS_CONFIG_DIR", config);
        }

        thread::scope(|scope| {
            let (stop, stopping) = mpsc::channel::<()>();
            let provider = scope.spawn(move || {
                let mut requests = Vec::new();
                loop {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            if let Some(body) = serve(socket) {
                                requests.push(body);
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            if stopping.recv_timeout(Duration::from_millis(5))
                                != Err(mpsc::RecvTimeoutError::Timeout)
                            {
                                return requests;
                            }
                        }
                        Err(e) => panic!("accepting a loopback request: {e}"),
                    }
                }
            });
            let output = cli.output().expect("run the Cargo-built codeness");
            drop(stop);
            (output, provider.join().unwrap())
        })
    }
}

fn serve(mut socket: TcpStream) -> Option<Value> {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    let mut length = 0;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return None,
            Ok(_) if line == "\r\n" => break,
            Ok(_) => {
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                return None;
            }
            Err(e) => panic!("reading a loopback request: {e}"),
        }
    }
    if length == 0 {
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .unwrap();
        return None;
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let reply = json!({"choices":[{"message":{"role":"assistant","content":REPLY},"finish_reason":"stop"}]}).to_string();
    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
    Some(serde_json::from_slice(&body).unwrap())
}

fn seed_session(root: &Path) {
    let dir = root.join("data/sessions");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("previous.json"), OLD).unwrap();
}

fn assert_only_previous_session(root: &Path) {
    let dir = root.join("data/sessions");
    let entries: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(
        entries,
        [dir.join("previous.json")],
        "unexpected fallback write"
    );
    assert_eq!(fs::read_to_string(&entries[0]).unwrap(), OLD);
}

fn assert_saved(run: (Output, Vec<Value>), root: &Path) {
    let (output, requests) = run;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), REPLY);
    let sent_prompt = |m: &Value| {
        let content = &m["content"];
        m["role"] == "user"
            && (content == PROMPT
                || content.as_array().is_some_and(|blocks| {
                    blocks
                        .iter()
                        .any(|b| b["type"] == "text" && b["text"] == PROMPT)
                }))
    };
    assert!(
        requests.iter().any(|body| body["model"] == "fixture"
            && body["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(sent_prompt))),
        "expected the prompt on the loopback provider ({} requests)",
        requests.len()
    );
    let dir = root.join("data/sessions");
    let session: Value =
        serde_json::from_slice(&fs::read(dir.join(format!("{ID}.json"))).unwrap()).unwrap();
    assert_eq!(session["id"], ID);
    let messages = session["messages"].as_array().unwrap();
    for (role, text) in [("user", PROMPT), ("assistant", REPLY)] {
        assert!(
            messages
                .iter()
                .any(|m| m["role"] == role && m["content"] == text),
            "{messages:?}"
        );
    }
    assert_eq!(fs::read_to_string(dir.join("previous.json")).unwrap(), OLD);
}

#[test]
fn default_native_session_store_is_under_the_isolated_profile() {
    let f = Fixture::new();
    assert_saved(f.run(None), &f.default_root());
}

#[test]
fn explicit_writable_config_owns_the_new_session_not_the_default_store() {
    let f = Fixture::new();
    let config = f.root.path().join("explicit config");
    seed_session(&config);
    assert_saved(f.run(Some(&config)), &config);
    assert_only_previous_session(&f.default_root());
}

#[test]
fn unusable_session_store_reports_its_path_without_fallback_or_data_loss() {
    let f = Fixture::new();
    let config = f.root.path().join("blocked config");
    fs::create_dir_all(config.join("data")).unwrap();
    let blocker = config.join("data").join("sessions");
    fs::write(&blocker, b"not a directory; keep these bytes").unwrap();

    let (output, requests) = f.run(Some(&config));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "blocked session storage must fail"
    );
    assert!(
        stderr.contains("could not create session directory")
            && stderr.contains(&*blocker.to_string_lossy()),
        "{stderr}"
    );
    assert!(
        requests.is_empty(),
        "storage should fail before the provider call"
    );
    assert_eq!(
        fs::read(blocker).unwrap(),
        b"not a directory; keep these bytes"
    );
    assert_only_previous_session(&f.default_root());
    assert!(
        !f.root.path().join("legacy/projects").exists(),
        "no legacy transcript on failure"
    );
}
