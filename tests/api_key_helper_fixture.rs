//! B12 acceptance: `apiKeyHelper` is a credential SOURCE, not a label.
//!
//! Every test here drives the real binary in a child process, because the thing
//! under test is a spawn. Nothing asserts on the helper's value in a failure
//! message — the expected key is a fixture constant compared by value, and the
//! "did it run" proof is a separate marker file the helper writes.
//!
//! ## Containment
//!
//! - Both base-URL names are pinned to a loopback mock (`CLAUDEX_BASE_URL` and
//!   `ANTHROPIC_BASE_URL`), because `applyPersistedCustomApiEndpointEnv`
//!   (`src/utils/managedEnv.ts:204-214`, ported at `rust/config.rs:1738`) DELETES
//!   `ANTHROPIC_BASE_URL` before provider resolution, so the legacy name alone is
//!   not a guard — the same hazard `tests/api_protocol_verification.rs:286-296`
//!   records, mirrored deliberately.
//! - `CLAUDEX_CONFIG_DIR` points at a fresh temp home, so the run reads no
//!   operator settings and — because the persisted trust store is `config.json`
//!   inside that same home — finds no trust entry either. `CLAUDE_CONFIG_DIR`
//!   points at a path that does not exist, so the legacy `~/.doge` leg of the
//!   merged chain contributes nothing.
//! - Every credential variable is REMOVED rather than set-empty. The chain's
//!   truthiness checks want content, and an inherited value from the developer's
//!   shell would satisfy the chain before the helper is consulted, silently
//!   turning a "the helper works" test into a "the helper is ignored" test.
//! - `NODE_ENV` is removed for two independent reasons: `rust/context.rs:32`
//!   suppresses injected meta-context under it, and the CI/test arm of
//!   `anthropic_api_key_with_source` (`auth.ts:269-301`) THROWS before the helper
//!   is ever consulted.

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// A captured request's headers (lower-cased) plus the parsed body.
#[derive(Debug, Clone)]
struct Captured {
    request_line: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A loopback endpoint that answers EVERY request until the guard is dropped.
///
/// Deliberately not the finite-list mock of `tests/api_protocol_verification.rs`:
/// half of this file's assertions are "the CLI never sent a request", and with a
/// finite canned list the listener closes after the last reply, so a run that
/// wrongly DID send one gets connection-refused while the capture still reads
/// empty — the assertion could not fail. A repeating endpoint makes the request
/// count a real measurement.
fn endpoint(
    reply: Reply,
) -> (
    String,
    mpsc::Sender<()>,
    mpsc::Receiver<Vec<Captured>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut captured: Vec<Captured> = Vec::new();
        loop {
            match stop_rx.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let (head, body_json) = read_request(&mut socket);
                    captured.push(parse_captured(&head, &body_json));
                    write_reply(&mut socket, &reply);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("mock accept: {error}"),
            }
        }
        let _ = sender.send(captured);
    });
    (address, stop_tx, receiver, handle)
}

/// On Windows an accepted socket inherits the listening socket's non-blocking
/// mode, so the first read returns WSAEWOULDBLOCK; flip it here (the same fix
/// `tests/api_protocol_verification.rs:166` records).
fn read_request(socket: &mut std::net::TcpStream) -> (String, String) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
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

fn parse_captured(head: &str, body_json: &str) -> Captured {
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let body = serde_json::from_str(body_json)
        .unwrap_or_else(|error| panic!("the CLI sent a body that is not JSON ({error})"));
    Captured {
        request_line,
        headers,
        body,
    }
}

struct Reply {
    body: String,
}

impl Reply {
    fn ok_message(text: &str) -> Self {
        Self {
            body: json!({
                "id": "msg_b12", "type": "message", "role": "assistant",
                "model": "b12-model",
                "content": [{"type": "text", "text": text}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 2}
            })
            .to_string(),
        }
    }
}

fn write_reply(socket: &mut std::net::TcpStream, reply: &Reply) {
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

/// One CLI run. Both streams are kept as text so a failure can be quoted —
/// the assertions that involve a credential compare it, they never print it.
struct Run {
    stdout: String,
    stderr: String,
    code: Option<i32>,
    elapsed: Duration,
}

impl Run {
    fn both(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// A contained home/work pair, the marker path, and the argv every test shares.
struct Fixture {
    home: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("temp home"),
            work: tempfile::tempdir().expect("temp work"),
        }
    }

    fn marker(&self) -> std::path::PathBuf {
        self.work.path().join(Self::MARKER_NAME)
    }

    /// The native user settings file (`$CLAUDEX_CONFIG_DIR/settings.json`) —
    /// legacy's `userSettings` source, which the gate never restricts.
    fn write_user_settings(&self, settings: &Value) {
        std::fs::write(self.home.path().join("settings.json"), settings.to_string())
            .expect("user settings written");
    }

    /// Project settings are cwd-relative (`.claude/settings.json`), which is the
    /// source a cloned repository controls and the only one legacy trust-gates
    /// (`auth.ts:370-381`, `:550`, `:600`).
    fn write_project_settings(&self, settings: &Value) {
        let dir = self.work.path().join(".claude");
        std::fs::create_dir_all(&dir).expect("project settings dir");
        std::fs::write(dir.join("settings.json"), settings.to_string())
            .expect("project settings written");
    }

    fn write_local_settings(&self, settings: &Value) {
        let dir = self.work.path().join(".claude");
        std::fs::create_dir_all(&dir).expect("local settings dir");
        std::fs::write(dir.join("settings.local.json"), settings.to_string())
            .expect("local settings written");
    }

    /// The persisted-trust store: `config.json` in the native home, keyed by the
    /// forward-slashed project path exactly as
    /// `config::normalize_path_for_config_key` /
    /// `project_path_for_config` compute it (`rust/config.rs:5062-5077`).
    fn mark_cwd_trusted(&self) {
        let key = self
            .work
            .path()
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned();
        let config = json!({"projects": {key: {"hasTrustDialogAccepted": true}}});
        std::fs::write(self.home.path().join("config.json"), config.to_string())
            .expect("trust config written");
    }

    /// The marker's NAME, relative to the helper's own cwd — which the fixture
    /// pins by running the CLI from `work`.
    ///
    /// Not an absolute path: that would need quoting inside the configured
    /// command string, and a `"` there does not survive `cmd /C` (Rust escapes
    /// it as `\"`, which `cmd` reads as literal text), so the helper exits 1 for
    /// a reason unrelated to the behaviour under test. Measured, not assumed:
    /// the first draft of this file used the absolute form and every helper arm
    /// failed with `apiKeyHelper failed: exited 1`.
    const MARKER_NAME: &'static str = "helper-ran.marker";

    /// A helper command that (1) creates the marker to prove execution and
    /// (2) prints `key` as the credential.
    /// Populate the fixture's legacy-home leg. `run_with_env` points
    /// `CLAUDE_CONFIG_DIR` at `no-legacy-home` — a path that deliberately does
    /// not exist for every other test, because a real `~/.doge` must not leak in
    /// — so writing its `settings.json` is what makes a legacy-fork user file
    /// present to the settings chain (it is the FIRST file
    /// `files_for_source(SettingSource::User)` reads, `rust/config.rs:2339-2351`).
    fn write_legacy_home_settings(&self, settings: &Value) {
        let dir = self.home.path().join("no-legacy-home");
        std::fs::create_dir_all(&dir).expect("legacy home dir");
        std::fs::write(dir.join("settings.json"), settings.to_string())
            .expect("legacy settings written");
    }

    fn helper_command(&self, key: &str) -> String {
        format!("echo ran > {} && echo {key}", Self::MARKER_NAME)
    }

    fn marker_was_written(&self) -> bool {
        self.marker().exists()
    }

    /// Run the real binary with only the containment env, plus `extra_args`.
    fn run(&self, base_url: &str, extra_args: &[&str]) -> Run {
        self.run_with_env(base_url, &[], extra_args)
    }

    fn run_with_env(&self, base_url: &str, extra_env: &[(&str, &str)], extra_args: &[&str]) -> Run {
        let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
        command
            .current_dir(self.work.path())
            .env("CLAUDEX_CONFIG_DIR", self.home.path())
            .env("CLAUDE_CONFIG_DIR", self.home.path().join("no-legacy-home"))
            .env("CLAUDEX_BASE_URL", base_url)
            .env("ANTHROPIC_BASE_URL", base_url)
            .env("DISABLE_PROMPT_CACHING", "0")
            .env("CLAUDEX_MAX_RETRIES", "0")
            .env_remove("NODE_ENV")
            .env_remove("CI")
            .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
            .env_remove("CLAUDEX_API_KEY")
            .env_remove("DOGE_API_KEY")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_CUSTOM_HEADERS")
            .env_remove("CLAUDE_CODE_API_KEY_HELPER_TTL_MS")
            .args([
                "--api-format",
                "anthropic",
                "--model",
                "claude-opus-5",
                "--output-format",
                "json",
                "--no-session-persistence",
                "--tools",
                "",
            ])
            .args(extra_args);
        for (name, value) in extra_env {
            command.env(name, value);
        }
        let started = Instant::now();
        let output = command.output().expect("the claudex binary runs");
        Run {
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            code: output.status.code(),
            elapsed: started.elapsed(),
        }
    }
}

fn take_requests(receiver: mpsc::Receiver<Vec<Captured>>) -> Vec<Captured> {
    receiver
        .recv_timeout(Duration::from_secs(60))
        .expect("the mock never received a request from the CLI")
}

// --------------------------------------------------------------------------------
// (a) user-scope helper: executes, and its value reaches the request
// --------------------------------------------------------------------------------

/// The B12 bug state was a startup bail with the helper never consulted, so this
/// is the test that pins the fix: a `userSettings` helper is the ONLY credential
/// and the run must reach the wire carrying the helper's value.
///
/// Header placement is legacy's, BOTH of them: `client.ts:319-321` passes
/// `getAnthropicApiKey()` — which reads the warmed cache at `auth.ts:338` — as
/// `apiKey:`, and the Anthropic SDK sends that as `x-api-key`; `client.ts:352-362`
/// separately sets `Authorization: Bearer <the awaited helper value>`. So one
/// helper value must appear twice, and neither may be a placeholder.
#[test]
fn user_scope_helper_is_the_only_credential_and_reaches_both_auth_headers() {
    const KEY: &str = "b12-user-scope-key";
    let fixture = Fixture::new();
    fixture.write_user_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run(&url, &["-p", "ping"]);
    drop(stop);
    let requests = take_requests(rx);
    let _ = handle.join();

    assert!(
        fixture.marker_was_written(),
        "the helper never ran; the CLI said: {}",
        run.stderr.trim()
    );
    assert_eq!(
        requests.len(),
        1,
        "expected exactly one request; stdout was {}",
        run.stdout
    );
    let request = &requests[0];
    assert!(
        request.request_line.contains("/v1/messages"),
        "request line was {}",
        request.request_line
    );
    assert_eq!(
        request.header("x-api-key"),
        Some(KEY),
        "x-api-key did not carry the helper's value"
    );
    assert_eq!(
        request.header("authorization"),
        Some(&format!("Bearer {KEY}")).map(String::as_str),
        "Authorization did not carry the helper's value as a bearer token"
    );
    assert_eq!(run.code, Some(0), "run stderr: {}", run.stderr.trim());
}

/// The trust-gate rules under test say nothing about a USER-scope helper, but
/// legacy's non-bare arm also has to keep reporting provenance for `system/init`
/// (`main.rs:3533`). This pins that the label is `apiKeyHelper` and not `none`,
/// which is what a chain that resolved the credential but never labeled it would
/// have produced.
#[test]
fn user_scope_helper_reports_its_provenance_on_the_wire_init() {
    const KEY: &str = "b12-provenance-key";
    let fixture = Fixture::new();
    fixture.write_user_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    // `--output-format stream-json` is what emits `system/init`, and under `-p`
    // clap requires `--verbose` with it ("When using --print,
    // --output-format=stream-json requires --verbose") — measured: without the
    // flag the run dies in argument parsing and the helper never runs, which is
    // a test-harness failure masquerading as a provenance failure.
    let run = fixture.run(
        &url,
        &["--verbose", "--output-format", "stream-json", "-p", "ping"],
    );
    drop(stop);
    let _ = take_requests(rx);
    let _ = handle.join();

    assert!(fixture.marker_was_written(), "the helper never ran");
    let init = run
        .stdout
        .lines()
        .find(|line| line.contains("\"subtype\":\"init\""))
        .unwrap_or_else(|| panic!("no system/init line in {}", run.stdout));
    let parsed: Value = serde_json::from_str(init).expect("init line is JSON");
    assert_eq!(
        parsed.get("apiKeySource").and_then(Value::as_str),
        Some("apiKeyHelper"),
        "the init envelope reported the wrong credential provenance"
    );
}

// --------------------------------------------------------------------------------
// (e) helper failure behaves like no key
// --------------------------------------------------------------------------------

/// A helper that exits non-zero must not crash, must not invent a key, and must
/// end in the same loud startup failure every other missing credential gets.
#[test]
fn a_failing_helper_ends_in_the_startup_bail_with_no_request_and_no_invented_key() {
    let fixture = Fixture::new();
    fixture.write_user_settings(&json!({
        "apiKeyHelper": format!(
            "echo ran > {} && echo oops >&2 && exit 3",
            Fixture::MARKER_NAME
        )
    }));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run(&url, &["-p", "ping"]);
    drop(stop);
    // No request is expected, so the capture is drained by dropping the sender
    // and NOT by `take_requests` (which would panic on a clean refusal).
    drop(rx);
    let _ = handle.join();

    assert!(fixture.marker_was_written(), "the helper was never invoked");
    let text = run.both();
    assert!(
        text.contains("apiKeyHelper failed"),
        "the helper's own failure was not surfaced; output was {text}"
    );
    assert!(
        text.contains(
            "set CLAUDEX_API_KEY, a provider API key, or an Anthropic OAuth bearer token"
        ),
        "the missing-credential bail was not reported; output was {text}"
    );
    assert_eq!(run.code, Some(1), "a failed helper must exit 1, not crash");
    assert!(
        !text.contains("panicked"),
        "a failed helper panicked the process"
    );
    // Legacy's failure sentinel is a single space (`auth.ts:533`); it must never
    // be laundered into a credential.
    assert!(
        !text.contains("Bearer  ") && !text.contains("claudex: \n"),
        "the single-space failure sentinel leaked into the output"
    );
}

/// A slow helper is awaited (legacy AWAITs it at `client.ts:358` for exactly
/// this case) and the run still terminates inside a bounded time.
#[test]
fn a_slow_helper_is_awaited_and_the_run_terminates() {
    const KEY: &str = "b12-slow-key";
    let fixture = Fixture::new();
    // `ping -w 1000 -n 3` costs ~2 s. `-w 1000` is the per-reply timeout and is
    // LOAD-BEARING, measured on this host: a bare `ping -n 3 127.0.0.1` exits 1
    // with `PING: transmit failed. General failure` when spawned from a child
    // `cmd` (the ICMP socket is not available to it, though it is to the
    // developer's shell), so the `&&` chain never ran and this test failed for a
    // reason that had nothing to do with the helper being awaited. With `-w` the
    // process still spends its full ~2 s waiting for replies it never gets and
    // exits 0, so the delay survives and the chain runs. Verified by direct
    // spawn: `ping -w 1000 -n 3 … > nul & echo KEY` → code 0, elapsed 2.06 s.
    fixture.write_user_settings(&json!({
        "apiKeyHelper": format!(
            "ping -w 1000 -n 3 127.0.0.1 > nul & echo ran > {} & echo {KEY}",
            Fixture::MARKER_NAME
        )
    }));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run(&url, &["-p", "ping"]);
    drop(stop);
    let requests = take_requests(rx);
    let _ = handle.join();

    assert!(
        fixture.marker_was_written(),
        "the slow helper was not awaited"
    );
    assert_eq!(
        requests.len(),
        1,
        "the awaited helper's key never reached the wire; stderr: {}",
        run.stderr.trim()
    );
    assert_eq!(
        requests[0].header("x-api-key"),
        Some(KEY),
        "x-api-key did not carry the awaited helper's value"
    );
    assert!(
        run.elapsed < Duration::from_secs(90),
        "the run outlived any reasonable helper deadline: {:?}",
        run.elapsed
    );
}

// --------------------------------------------------------------------------------
// (f) bare mode honors ONLY the --settings source
// --------------------------------------------------------------------------------

/// `auth.ts:240` + `:359-362`: in bare mode the helper is read from the
/// `flagSettings` source and nothing else, so a user-scope helper is invisible.
#[test]
fn bare_mode_ignores_a_user_scope_helper() {
    let fixture = Fixture::new();
    fixture.write_user_settings(&json!({"apiKeyHelper": fixture.helper_command("b12-bare-leak")}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run(&url, &["--bare", "-p", "ping"]);
    drop(stop);
    drop(rx);
    let _ = handle.join();

    assert!(
        !fixture.marker_was_written(),
        "bare mode executed a user-scope helper, which auth.ts:360-362 forbids"
    );
    assert!(
        run.both().contains("set CLAUDEX_API_KEY"),
        "bare mode with no credential should report the missing credential; got {}",
        run.both()
    );
}

/// The same mode with the helper supplied through `--settings` DOES run:
/// `getConfiguredApiKeyHelper()` reads `flagSettings` in bare mode, and this
/// port attaches that flag to the path set the helper read uses
/// (`config.rs`, `SettingsPaths::resolve_with_settings`).
#[test]
fn bare_mode_runs_a_helper_from_the_settings_flag() {
    const KEY: &str = "b12-flag-key";
    let fixture = Fixture::new();
    let flag_file = fixture.home.path().join("flag-settings.json");
    std::fs::write(
        &flag_file,
        json!({"apiKeyHelper": fixture.helper_command(KEY)}).to_string(),
    )
    .expect("flag settings written");
    let flag_path = flag_file.to_string_lossy().to_string();
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run(&url, &["--bare", "--settings", &flag_path, "-p", "ping"]);
    drop(stop);
    let requests = take_requests(rx);
    let _ = handle.join();

    assert!(
        fixture.marker_was_written(),
        "a --settings helper must run in bare mode; CLI said {}",
        run.both()
    );
    assert_eq!(
        requests.len(),
        1,
        "the bare-mode helper key never reached the wire"
    );
    assert_eq!(requests[0].header("x-api-key"), Some(KEY));
}

// --------------------------------------------------------------------------------
// Chain order and no-regression
// --------------------------------------------------------------------------------

/// Legacy's client sets `Authorization` from
/// `ANTHROPIC_AUTH_TOKEN || await getApiKeyFromApiKeyHelper(...)`
/// (`client.ts:356-358`), and its key chain
/// (`getAnthropicApiKeyWithSource`, `auth.ts:302-341`) reaches the helper only
/// AFTER the env/stored key arms. So an explicit credential must satisfy the
/// chain without ever spawning the helper — otherwise every user with both pays a
/// process per session for nothing.
#[test]
fn an_environment_credential_short_circuits_the_helper() {
    const KEY: &str = "b12-env-credential";
    let fixture = Fixture::new();
    fixture
        .write_user_settings(&json!({"apiKeyHelper": fixture.helper_command("b12-must-not-run")}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run_with_env(&url, &[("CLAUDEX_API_KEY", KEY)], &["-p", "ping"]);
    drop(stop);
    let requests = take_requests(rx);
    let _ = handle.join();

    assert_eq!(requests.len(), 1, "the env credential did not authenticate");
    assert_eq!(
        requests[0].header("x-api-key"),
        Some(KEY),
        "the env credential was not the one sent"
    );
    assert!(
        !fixture.marker_was_written(),
        "a helper ran even though an explicit credential satisfied the chain"
    );
    assert_eq!(run.code, Some(0));
}

/// `client.ts:357` is
/// `process.env.ANTHROPIC_AUTH_TOKEN || await getApiKeyFromApiKeyHelper(…)`, and
/// `client.ts:321` passes `getAnthropicApiKey()` as `apiKey:` — TWO independent
/// reads, so with both configured the env variable owns `Authorization` while
/// the helper still owns `x-api-key`. Collapsing that to "whichever the chain
/// picked" would silently break an operator running a helper behind a gateway
/// token, and dropping `ANTHROPIC_AUTH_TOKEN` entirely would send the helper
/// value where the gateway expects its own.
#[test]
fn anthropic_auth_token_wins_the_bearer_header_while_the_helper_keeps_x_api_key() {
    const TOKEN: &str = "b12-gateway-auth-token";
    const KEY: &str = "b12-helper-key";
    let fixture = Fixture::new();
    fixture.write_user_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run_with_env(&url, &[("ANTHROPIC_AUTH_TOKEN", TOKEN)], &["-p", "ping"]);
    drop(stop);
    let requests = take_requests(rx);
    let _ = handle.join();

    assert!(
        fixture.marker_was_written(),
        "an `ANTHROPIC_AUTH_TOKEN` must not suppress the helper: legacy's `apiKey` \
         read is independent (`client.ts:321`). CLI said {}",
        run.stderr.trim()
    );
    assert_eq!(requests.len(), 1, "expected exactly one request");
    assert_eq!(
        requests[0].header("x-api-key"),
        Some(KEY),
        "the helper stopped owning x-api-key once ANTHROPIC_AUTH_TOKEN was set"
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some(&format!("Bearer {TOKEN}")).map(String::as_str),
        "ANTHROPIC_AUTH_TOKEN did not win the Authorization header"
    );
    assert_eq!(run.code, Some(0), "run text: {}", run.stderr.trim());
}

/// `--tools ""` (used by every fixture run) removes tools but not the model
/// turn, so these tests exercise the credential path and nothing else. Pinned
/// rather than assumed: with an empty `apiKeyHelper` STRING (not configured —
/// `auth.ts` truthiness, ported at `rust/auth.rs:1484`) a normal run still works.
#[test]
fn a_run_with_no_helper_configured_is_unaffected() {
    const KEY: &str = "b12-no-helper";
    let fixture = Fixture::new();
    fixture.write_user_settings(&json!({"apiKeyHelper": ""}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run_with_env(&url, &[("CLAUDEX_API_KEY", KEY)], &["-p", "ping"]);
    drop(stop);
    let requests = take_requests(rx);
    let _ = handle.join();

    assert_eq!(requests.len(), 1);
    assert!(
        !fixture.marker_was_written(),
        "an empty apiKeyHelper string must not be treated as configured"
    );
    assert!(
        run.stdout.contains("\"is_error\":false"),
        "a normal run regressed: {}",
        run.stderr
    );
}

// --------------------------------------------------------------------------------
// (g) the fork's own contract: a helper declared ONLY in the legacy home never runs
// --------------------------------------------------------------------------------

/// CLAUDE.md states the Rust CLI "uses `~/.claudex` and never reads old
/// credentials automatically". Legacy's settings chain DOES include the legacy
/// home's user file, so plain parity would execute a helper declared there — and
/// the B12 merge (4388/0/2 gate) did exactly that, which its report escalated as
/// an orchestrator call rather than deciding silently. The guard is
/// `configured_api_key_helper` + `native_declares_helper`: an effective helper
/// that NO native file declares is treated as not configured.
///
/// The price, stated rather than hidden: a user whose only credential is a
/// `~/.doge` `apiKeyHelper` gets the same startup bail as a user with no
/// credential at all, where legacy would have run the command. Parity and this
/// fork's credential contract cannot both hold, and the ratified lane-12
/// precedent in `docs/rust-rewrite/PROGRESS.md` is that the guard wins.
#[test]
fn a_helper_declared_only_in_the_legacy_home_does_not_execute() {
    const KEY: &str = "b12-legacy-home-key";
    let fixture = Fixture::new();
    fixture.write_legacy_home_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run(&url, &["-p", "ping"]);
    drop(stop);
    let _ = handle.join();

    assert!(
        !fixture.marker_was_written(),
        "the legacy home's helper EXECUTED — the fork's contract is broken. CLI said: {}",
        run.stderr.trim()
    );
    assert_eq!(
        run.code,
        Some(1),
        "expected the no-credential startup bail; stdout={} stderr={}",
        run.stdout.trim(),
        run.stderr.trim()
    );
    assert!(
        run.stderr.contains("set CLAUDEX_API_KEY"),
        "expected the documented startup bail, got: {}",
        run.stderr.trim()
    );
}

/// The guard removes a SOURCE, not the capability: the identical command
/// declared in the native user file still runs even when the legacy home also
/// declares it, because `native_declares_helper` matches on the effective value
/// across every non-legacy file. Without this test, the previous one could be
/// satisfied by a gate that simply refused every helper.
#[test]
fn the_same_helper_declared_natively_alongside_the_legacy_home_still_executes() {
    const KEY: &str = "b12-native-and-legacy-key";
    let fixture = Fixture::new();
    let helper = fixture.helper_command(KEY);
    fixture.write_legacy_home_settings(&json!({"apiKeyHelper": helper}));
    fixture.write_user_settings(&json!({"apiKeyHelper": helper}));
    let (url, stop, rx, handle) = endpoint(Reply::ok_message("pong"));
    let run = fixture.run(&url, &["-p", "ping"]);
    drop(stop);
    let requests = take_requests(rx);
    let _ = handle.join();

    assert!(
        fixture.marker_was_written(),
        "a natively declared helper was refused; the guard is too wide. CLI said: {}",
        run.stderr.trim()
    );
    assert_eq!(
        requests[0].header("x-api-key"),
        Some(KEY),
        "the native helper's value did not reach the wire"
    );
}
