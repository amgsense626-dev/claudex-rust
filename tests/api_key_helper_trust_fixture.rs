//! B12 acceptance: the trust gate around `apiKeyHelper` execution.
//!
//! Legacy's guard is `isApiKeyHelperFromProjectOrLocalSettings() &&
//! !checkHasTrustDialogAccepted()` (`src/utils/auth.ts:595-607`, applied to the
//! prefetch at `src/setup.ts:380`, and to the executor at `:550-560` minus its
//! non-interactive escape). The hazard this file exists to catch is the one
//! BLOCKERS.md B12 names as the reason the fix was design-gated: "an
//! untrusted-directory helper executing at startup".
//!
//! The proof is a SIDE-EFFECT MARKER FILE, never an output string: a test that
//! asserted "the log says it refused" would pass on a build that ran the helper
//! and then complained about it. So the helper here writes a file, and every
//! negative assertion is on that file's ABSENCE.
//!
//! Containment matches `tests/api_key_helper_fixture.rs` for the reasons that
//! file records, with one extra that is load-bearing here: the persisted trust
//! store is `config.json` INSIDE `$CODENESS_CONFIG_DIR`, so a temp config dir is
//! what makes "never trusted" and "trusted" two assertable states without
//! touching the operator's `~/.codeness`.
//!
//! The mock endpoint is duplicated from that file rather than shared because
//! neither may edit the other's harness, and a third module would need a `mod`
//! declaration in a file another lane owns. It is socket plumbing with no policy
//! in it.

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct Captured {
    headers: Vec<(String, String)>,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Answers every request until the returned guard is dropped, capturing each one
/// as it arrives.
///
/// Two properties this file needs and the mock in
/// `tests/api_protocol_verification.rs` does not:
///
/// - **It repeats forever.** Every security assertion here is about a request
///   that must NOT happen, and with a finite canned list the mock closes its
///   listener after the last reply — so a run that wrongly *did* send one merely
///   gets connection-refused while the capture still reads empty. The assertion
///   could not fail. A repeating endpoint makes the request count a measurement.
/// - **It sends each capture immediately.** The original shape batched them and
///   sent at shutdown, which deadlocks this file's harness: the CLI child has
///   already exited, the test is waiting on the channel, and the mock thread
///   never sees the stop signal because the test still holds the sender. Measured
///   — that is what the 60 s timeouts in the first run of this file were.
fn endpoint(
    body: String,
) -> (
    String,
    mpsc::Sender<()>,
    mpsc::Receiver<Captured>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds an ephemeral port");
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        loop {
            match stop_rx.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let captured = read_request(&mut socket);
                    // Sent per request, not batched at shutdown. See the
                    // `endpoint` doc comment for the deadlock this prevents.
                    let _ = sender.send(captured);
                    let payload = body.as_bytes();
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
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("mock accept: {error}"),
            }
        }
    });
    (address, stop_tx, receiver, handle)
}

fn read_request(socket: &mut std::net::TcpStream) -> Captured {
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
    let mut headers = Vec::new();
    for line in head.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    Captured { headers }
}

/// One contained directory pair: a fresh native home (so no persisted trust entry
/// exists unless a test writes one) and a fresh cwd (so no project settings
/// exist unless a test writes them).
struct Trust {
    home: tempfile::TempDir,
    work: tempfile::TempDir,
}

/// What a run produced.
struct Outcome {
    /// Every request the mock saw. An EMPTY vec is the measurement of "the CLI
    /// sent nothing", taken after the child exited and the mock stopped — not
    /// the absence of a look, which is what a blocking-never-arrived channel
    /// would have given a refusing run.
    requests: Vec<Captured>,
    cli_said: String,
    code: Option<i32>,
    helper_ran: bool,
}

impl Trust {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("temp home"),
            work: tempfile::tempdir().expect("temp work"),
        }
    }

    fn marker(&self) -> std::path::PathBuf {
        self.work.path().join(Self::MARKER_NAME)
    }

    /// The marker's NAME, relative to the helper's cwd (the fixture runs the
    /// CLI from `work`). An absolute path would need quotes, which `cmd /C`
    /// cannot round-trip — see `tests/api_key_helper_fixture.rs::MARKER_NAME`.
    const MARKER_NAME: &'static str = "helper-executed.marker";

    /// The helper both writes through and prints, so "did it run" and "did the
    /// value reach the wire" stay separate proofs. `key` is a fixture constant,
    /// never a secret-shaped value.
    fn helper_command(&self, key: &str) -> String {
        format!("echo ran > {} && echo {key}", Self::MARKER_NAME)
    }

    /// Accept trust for this exact directory the way the dialog's persistence
    /// does: `projects["<forward-slashed path>"].hasTrustDialogAccepted = true`
    /// in `$CODENESS_CONFIG_DIR/config.json` (`rust/config.rs:5081-5114`,
    /// `main.rs:5363-5381`).
    fn accept_trust(&self) {
        let key = self
            .work
            .path()
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned();
        std::fs::write(
            self.home.path().join("config.json"),
            json!({"projects": {key: {"hasTrustDialogAccepted": true}}}).to_string(),
        )
        .expect("trust config written");
    }

    fn write_user_settings(&self, settings: &Value) {
        std::fs::write(self.home.path().join("settings.json"), settings.to_string())
            .expect("user settings written");
    }

    /// `.claude/settings.json` under the cwd — legacy's `projectSettings`, the
    /// source a cloned repository controls.
    fn write_project_settings(&self, settings: &Value) {
        let dir = self.work.path().join(".claude");
        std::fs::create_dir_all(&dir).expect("project settings dir");
        std::fs::write(dir.join("settings.json"), settings.to_string())
            .expect("project settings written");
    }

    /// `.claude/settings.local.json` — legacy's `localSettings`, the other
    /// trust-gated source (`auth.ts:376-381`).
    fn write_local_settings(&self, settings: &Value) {
        let dir = self.work.path().join(".claude");
        std::fs::create_dir_all(&dir).expect("local settings dir");
        std::fs::write(dir.join("settings.local.json"), settings.to_string())
            .expect("local settings written");
    }

    /// Run the binary. The mock's stop-sender and join handle are taken so the
    /// capture can be closed and drained deterministically after the child is
    /// gone; an empty `Outcome.requests` is the measurement of "no request was
    /// sent", not the absence of a look.
    fn run(
        &self,
        base_url: &str,
        stop: mpsc::Sender<()>,
        mock: thread::JoinHandle<()>,
        mut rx: mpsc::Receiver<Captured>,
        args: &[&str],
    ) -> Outcome {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
        let output = command
            .current_dir(self.work.path())
            .env("CODENESS_CONFIG_DIR", self.home.path())
            .env("CLAUDE_CONFIG_DIR", self.home.path().join("no-legacy-home"))
            .env("CODENESS_BASE_URL", base_url)
            .env("ANTHROPIC_BASE_URL", base_url)
            .env("DISABLE_PROMPT_CACHING", "0")
            .env("CODENESS_MAX_RETRIES", "0")
            .env_remove("NODE_ENV")
            .env_remove("CI")
            .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
            .env_remove("CODENESS_API_KEY")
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
            .args(args)
            .output()
            .expect("the codeness binary runs");
        let code = output.status.code();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // The child has exited, so every request it made is ALREADY in the
        // channel: the mock sends each capture before writing the reply the
        // child is waiting on. So the drain below cannot lose one, and it never
        // blocks — which is the point. A blocking wait would turn every refusing
        // run into a 60 s timeout, and a timeout reads like a slow test rather
        // than like the correct answer.
        drop(stop);
        let mut requests = Vec::new();
        while let Ok(captured) = rx.try_recv() {
            requests.push(captured);
        }
        let _ = mock.join();
        Outcome {
            requests,
            cli_said: said,
            code,
            helper_ran: self.marker().exists(),
        }
    }
}

/// The canned assistant reply.
fn ok_message(text: &str) -> String {
    json!({
        "id": "msg_b12t", "type": "message", "role": "assistant",
        "model": "b12-model", "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 3, "output_tokens": 2}
    })
    .to_string()
}

// --------------------------------------------------------------------------------
// (b) project-scope helper + never-trusted directory → the helper DOES NOT run
// --------------------------------------------------------------------------------

/// The whole point of the gate, measured as an absent side effect. This is the
/// arm BLOCKERS.md B12 says a careless fix would ship: an untrusted-directory
/// helper executing at startup.
///
/// Note this run is `-p`, i.e. legacy's own EXECUTOR would have allowed it
/// (`auth.ts:552` carries `&& !isNonInteractiveSession`) while legacy's PREFETCH
/// would not have (`:600-605`). The port sits at the position of both and
/// applies the stricter — `rust/api_key_helper_gate.rs`'s header carries that
/// argument. This test is what pins which one bound.
#[test]
fn a_project_scope_helper_does_not_run_in_a_never_trusted_directory() {
    let fixture = Trust::new();
    fixture.write_project_settings(
        &json!({"apiKeyHelper": fixture.helper_command("b12-must-not-run")}),
    );
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);

    assert!(
        !outcome.helper_ran,
        "SECURITY: a project-settings apiKeyHelper executed in a directory whose \
         trust dialog was never accepted"
    );
    // No marker AND no request: the run must fail closed the same way a missing
    // credential does, because legacy's refusal is `return null` (`auth.ts:558`)
    // — indistinguishable from "no helper configured", which is the brief's rule.
    assert!(
        outcome.cli_said.contains(
            "set CODENESS_API_KEY, a provider API key, or an Anthropic OAuth bearer token"
        ),
        "a gated helper must end in the ordinary missing-credential failure; got {}",
        outcome.cli_said
    );
    assert_eq!(outcome.code, Some(1));
}

/// Same directory, same refusal, WITHOUT `-p`: the interactive position cannot
/// reach this code path from a test (no terminal), so the headless run above is
/// the stronger of the two proofs — and the local-settings leg is a separate
/// source that legacy gates separately (`auth.ts:377`, `:380`).
#[test]
fn a_local_settings_helper_does_not_run_in_a_never_trusted_directory() {
    let fixture = Trust::new();
    fixture
        .write_local_settings(&json!({"apiKeyHelper": fixture.helper_command("b12-must-not-run")}));
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);

    assert!(
        !outcome.helper_ran,
        "SECURITY: a settings.local.json apiKeyHelper executed before trust"
    );
}

// --------------------------------------------------------------------------------
// (c) project-scope + trust accepted → it runs
// --------------------------------------------------------------------------------

/// The other side of the gate, so (b) cannot be satisfied by a helper that
/// never runs at all: the SAME helper in the SAME scope executes and
/// authenticates once trust is persisted for this directory.
#[test]
fn a_project_scope_helper_runs_once_trust_is_accepted() {
    const KEY: &str = "b12-trusted-project-key";
    let fixture = Trust::new();
    fixture.write_project_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
    fixture.accept_trust();
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);

    assert!(
        outcome.helper_ran,
        "a trusted directory's project helper was refused; the gate is not \
         just the refusal arm. CLI said: {}",
        outcome.cli_said
    );
    assert_eq!(
        outcome.requests.len(),
        1,
        "expected exactly one request; CLI said {}",
        outcome.cli_said
    );
    let requests = &outcome.requests;
    assert_eq!(
        requests[0].header("x-api-key"),
        Some(KEY),
        "the trusted helper's key did not reach the wire"
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some(&format!("Bearer {KEY}")).map(String::as_str),
        "the trusted helper's key did not reach the bearer header"
    );
    assert_eq!(outcome.code, Some(0), "run text: {}", outcome.cli_said);
}

// --------------------------------------------------------------------------------
// (a) user-scope helper: trusted OR untrusted, it runs
// --------------------------------------------------------------------------------

/// Legacy gates ONLY the project/local sources (`auth.ts:370-381` is the whole
/// provenance test); a helper in the operator's own settings file is the
/// documented headless pattern and must work in a directory that has never been
/// trusted. Paired with the same helper in a TRUSTED directory to prove the gate
/// does not change the answer for user scope — which is the arm a
/// "just require trust everywhere" implementation would get wrong.
#[test]
fn a_user_scope_helper_runs_trusted_or_not() {
    const KEY: &str = "b12-user-scope-key";
    for (label, trusted) in [("never trusted", false), ("trusted", true)] {
        let fixture = Trust::new();
        fixture.write_user_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
        if trusted {
            fixture.accept_trust();
        }
        let (url, stop, rx, handle) = endpoint(ok_message("pong"));
        let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);

        assert!(
            outcome.helper_ran,
            "a user-scope helper in a {label} directory did not run"
        );
        assert_eq!(
            outcome.requests.len(),
            1,
            "a user-scope helper in a {label} directory did not authenticate; CLI said {}",
            outcome.cli_said
        );
        let requests = &outcome.requests;
        assert_eq!(
            requests[0].header("x-api-key"),
            Some(KEY),
            "a user-scope helper in a {label} directory did not put its key on the wire"
        );
    }
}

/// A project-scope helper that is ALSO present in the user's own settings with
/// the identical command string counts as project-sourced, because legacy
/// compares VALUES not files (`api_key_helper_from_project_or_local_settings`,
/// `auth.ts:378-381`). Ported verbatim, warts included: the safe direction for a
/// gate is to be at least as strict as the thing it mirrors, and a "fixed"
/// version of this predicate would be looser than legacy.
#[test]
fn a_helper_repeated_verbatim_in_project_settings_is_treated_as_project_sourced() {
    let fixture = Trust::new();
    let command = fixture.helper_command("b12-duplicate-key");
    fixture.write_user_settings(&json!({"apiKeyHelper": &command}));
    fixture.write_project_settings(&json!({"apiKeyHelper": &command}));
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);

    assert!(
        !outcome.helper_ran,
        "a command string that appears in projectSettings is project-sourced for \
         auth.ts:378-381 no matter which file also repeats it"
    );
}

// --------------------------------------------------------------------------------
// A refusal is indistinguishable from "no helper configured"
// --------------------------------------------------------------------------------

/// The brief's rule, stated as an equality rather than as a log-line check:
/// "returning false must be indistinguishable from 'no helper configured'
/// (legacy returns null after logging)". So a gated helper and no helper at all
/// must produce the SAME exit status and the SAME missing-credential message —
/// a refusal may not leak a security notice, a different code, or an extra line.
#[test]
fn a_gated_helper_is_indistinguishable_from_no_helper_at_all() {
    let gated = Trust::new();
    gated.write_project_settings(&json!({"apiKeyHelper": gated.helper_command("b12-gated")}));
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let gated_run = gated.run(&url, stop, handle, rx, &["-p", "ping"]);

    let none = Trust::new();
    none.write_user_settings(&json!({}));
    let (url2, stop2, rx2, handle2) = endpoint(ok_message("pong"));
    let none_run = none.run(&url2, stop2, handle2, rx2, &["-p", "ping"]);

    assert!(
        !gated_run.helper_ran,
        "the gated helper ran, so the comparison is moot"
    );
    assert!(
        !none_run.helper_ran,
        "no helper is configured, so nothing should run"
    );
    assert_eq!(
        gated_run.code, none_run.code,
        "a gated helper changed the exit status"
    );
    assert_eq!(
        gated_run.requests.len(),
        none_run.requests.len(),
        "a gated helper changed the request count"
    );
    assert!(
        !gated_run.cli_said.contains("apiKeyHelper"),
        "a refusal leaked the helper's name into the output; legacy's prefetch \
         just returns (`auth.ts:604`) and the executor's refusal returns `null` \
         after logging to the DEBUG sink, not to the user's error path. Output: {}",
        gated_run.cli_said
    );
    // Same message, same line count: the whole point.
    let lines = |text: &str| {
        text.lines()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        lines(&gated_run.cli_said),
        lines(&none_run.cli_said),
        "a gated helper is NOT indistinguishable from no helper configured"
    );
}

// --------------------------------------------------------------------------------
// (d) a cold SYNC read does not block
// --------------------------------------------------------------------------------

/// The sync cache (`getApiKeyFromApiKeyHelperCached`, `auth.ts:585-587`) is
/// documented as "returns the last fetched value WITHOUT executing", and the
/// non-bare arm hands it back while cold rather than falling through to the
/// keychain (`auth.ts:333-340`). This port's cache is warmed by the credential
/// chain, so the cold case is reachable only by asking the function directly —
/// which is what the `auth.rs` unit tests do. What THIS test can pin from out
/// here is the observable consequence: a helper whose execution is refused must
/// return in bounded time, because a sync read that spawned would hang a
/// `--version`-class call.
///
/// A process-level proof, since the sync reader itself is not exported to a
/// child process.
#[test]
fn a_gated_helper_never_blocks_the_run() {
    let fixture = Trust::new();
    fixture.write_project_settings(&json!({
        // Deliberately a helper that would take a long time if it ran at all.
        "apiKeyHelper": "ping -n 40 127.0.0.1 > nul && echo b12-never"
    }));
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let started = std::time::Instant::now();
    let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);

    assert!(
        !outcome.helper_ran,
        "the gated helper executed, so its duration is not evidence of anything"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "a gated helper took {:?} — it was awaited, not skipped",
        started.elapsed()
    );
    assert_eq!(outcome.code, Some(1));
}

// --------------------------------------------------------------------------------
// The helper must not become a provider-route credential
// --------------------------------------------------------------------------------

/// `rust/auth.rs`'s section note states the ratified contract that provider and
/// Doge routes never borrow a credential from another source, and B12's wiring
/// honours that by living inside the `api_format == Anthropic &&
/// provider.is_none()` arm. This pins the guard instead of trusting the
/// comment — which matters, because the same comment used to cite a
/// `config.rs` test that does not exist.
///
/// `--provider anthropic` puts a value in `options.provider`, so the plain-arm
/// condition is false even though the wire format is unchanged: the only thing
/// that moved is the arm. The run must then fail the way an explicit provider
/// route with no credential already fails, and must not spawn the helper on the
/// way there.
#[test]
fn provider_route_does_not_execute_the_helper() {
    let fixture = Trust::new();
    fixture.write_user_settings(&json!({
        // Would produce a valid key if it ran, so a pass cannot be an accident
        // of a broken helper command.
        "apiKeyHelper": fixture.helper_command("b12-provider-route-key")
    }));
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(
        &url,
        stop,
        handle,
        rx,
        &["--provider", "anthropic", "-p", "ping"],
    );

    assert!(
        !outcome.helper_ran,
        "SECURITY: a helper was executed from an explicit provider route, which \
         `auth.rs`'s \"must not become a Doge credential source\" contract forbids"
    );
    assert!(
        outcome.requests.is_empty(),
        "a provider route authenticated via apiKeyHelper; the CLI sent {} request(s)",
        outcome.requests.len()
    );
    assert!(
        outcome
            .cli_said
            .contains("set CODENESS_API_KEY or the provider credential"),
        "an explicit provider route lost its own missing-credential message; got {}",
        outcome.cli_said
    );
    assert_eq!(outcome.code, Some(1));
}

// --------------------------------------------------------------------------------
// r55b-t4: a CORRUPT settings document must never arm the helper (fail-open pin)
// --------------------------------------------------------------------------------

/// The question this block pins, arm by arm.
///
/// `apiKeyHelper` is the one settings key that RUNS a command, and this port makes
/// no pre-write backup of a good config, so an inverted arm here would mean
/// "automatic execution gated by a file that failed to parse". Every test below
/// writes a document that CANNOT be validated and asserts BOTH halves of the safe
/// answer: the helper neither EXECUTES (the marker file is absent) nor is it
/// REPORTED AS CONFIGURED (the run fails exactly the way a run with no helper at
/// all fails, and the refusal never leaks the key's name).
///
/// The shapes are the brief's three (truncated JSON, wrong type at `apiKeyHelper`,
/// and a document whose tail parses nothing) plus a fourth this lane added after
/// seeing the first run: a document whose helper IS a valid string and which is
/// corrupt for some other reason. That fourth is the one that separates "the parse
/// gate refused the document" from "the helper value happened to be junk", and it
/// is the arm the fail-open question actually turns on.
///
/// Each shape embeds a REAL helper command (the fixture's own marker-writing one),
/// never a decoy. A test whose helper would have failed anyway cannot tell "the
/// gate refused it" from "the command was broken", which is the trap this file
/// exists to avoid.
///
/// The mechanism that closes it is `parse_settings_file` (`rust/config.rs`): it
/// returns `settings: None` for unreadable, unparseable, AND schema-invalid input,
/// and both `load_settings_with_errors` and `settings_for_source` merge only the
/// `Some` branch. What this file adds over that source reading is the end-to-end
/// run, so a fail-open anywhere ABOVE the parser -- a second read path, a different
/// merge, the trust gate -- cannot hide behind the parser being correct.
///
/// The shapes are NOT interchangeable and are separated on purpose:
///
/// - `truncated`, `invalid-other-field`, `max-depth` declare a WELL-FORMED helper
///   string and are corrupt for some OTHER reason. These are the arms that can
///   actually fail open: a lenient reader could get a live command out of them, so
///   the only thing refusing them is the parse gate itself. Red-provable by
///   mutating `parse_settings_file` toward returning the data.
/// - `wrong-type-helper` puts the bad value AT `apiKeyHelper`. A parse fail-open
///   alone keeps this arm GREEN: the refused value is a non-string, so
///   `configured_api_key_helper`'s own `as_str` filter still declines it. That is
///   measured, not assumed -- mutating the parse gate alone (and, separately,
///   mutating the type filter alone) both leave it passing, and only removing the
///   two together arms it, at which point it fails at the EXECUTED assertion. So
///   this arm is guarded by a CONJUNCTION and is deeper than the others, and the
///   statement is here rather than papered over by claiming one mutation covered
///   all four shapes.
const CORRUPT_SHAPES: [&str; 4] = [
    "truncated",
    "wrong-type-helper",
    "invalid-other-field",
    "max-depth",
];

/// The corrupt document for one `shape`, declaring `command` as its helper.
fn corrupt_document(shape: &str, command: &str) -> String {
    match shape {
        // Truncated mid-object: the helper declaration is present in the bytes on
        // disk and is exactly what the parser cannot reach.
        "truncated" => format!("{{\"apiKeyHelper\":\"{command}\",\"model\":\"x\""),
        // Wrong type AT the key itself: valid JSON, invalid document, and the
        // value is a one-element ARRAY holding the real command. Chosen over a
        // bare number deliberately: `42` is not runnable, so a fail-open past the
        // type filter would merely fail to execute and this arm's red would be
        // visible only in the leak assertion. An array is JS-truthy (legacy gates
        // on truthiness, `auth.ts:359-365`) and `String([cmd])` is `cmd`, which is
        // exactly what `z.coerce.string()` does to the `env` record in the same
        // schema -- so a porter who "coerced like legacy does elsewhere" produces
        // a RUNNABLE command here, and the marker assertion catches it.
        "wrong-type-helper" => {
            format!("{{\"apiKeyHelper\":[\"{command}\"],\"model\":\"x\"}}")
        }
        // The helper is a VALID string here; a different known key carries a value
        // its `FieldKind` rejects. `cleanupPeriodDays` is
        // `FieldKind::NonNegativeInteger`, so `-5` fails validation while leaving
        // the helper well formed. This is the shape that separates "the parse gate
        // refused the document" from "the helper value happened to be junk": only
        // the former can refuse THIS one.
        "invalid-other-field" => {
            format!("{{\"apiKeyHelper\":\"{command}\",\"cleanupPeriodDays\":-5}}")
        }
        // A nested array past serde_json's documented 128 level recursion limit,
        // placed AFTER the helper key so the helper text itself is well formed and
        // sits in the readable prefix. This is the brief's partial-read question:
        // a "salvage what parses" recovery would hand the merged chain a live
        // command from a file that yielded no document.
        "max-depth" => {
            let mut deep = format!("{{\"apiKeyHelper\":\"{command}\",\"hooks\":[");
            deep.push_str(&"[".repeat(255));
            deep.push('1');
            deep.push_str(&"]".repeat(256));
            deep.push('}');
            deep
        }
        other => panic!("unknown corrupt shape {other}"),
    }
}

/// Writes raw text as one of the fixture's settings files. The typed
/// `write_*_settings` helpers serialise a `Value` and so cannot express a
/// malformed document; these are the corrupt-arm versions of the same files.
impl Trust {
    fn write_raw_user_settings(&self, text: &str) {
        std::fs::write(self.home.path().join("settings.json"), text).expect("raw user settings");
    }

    fn write_raw_project_settings(&self, text: &str) {
        let dir = self.work.path().join(".claude");
        std::fs::create_dir_all(&dir).expect("project settings dir");
        std::fs::write(dir.join("settings.json"), text).expect("raw project settings");
    }

    fn write_raw_local_settings(&self, text: &str) {
        let dir = self.work.path().join(".claude");
        std::fs::create_dir_all(&dir).expect("local settings dir");
        std::fs::write(dir.join("settings.local.json"), text).expect("raw local settings");
    }

    /// The legacy fork's home file (`$CLAUDE_CONFIG_DIR/settings.json`), the FIRST
    /// file `files_for_source(User)` reads. `run` points `CLAUDE_CONFIG_DIR` at
    /// `no-legacy-home`, so creating it is what makes this leg exist at all.
    fn write_raw_legacy_home_settings(&self, text: &str) {
        let dir = self.home.path().join("no-legacy-home");
        std::fs::create_dir_all(&dir).expect("legacy home dir");
        std::fs::write(dir.join("settings.json"), text).expect("raw legacy settings");
    }

    /// A `--settings` file holding raw (possibly malformed) text.
    fn write_raw_flag_settings(&self, text: &str) -> std::path::PathBuf {
        let file = self.home.path().join("flag-settings.json");
        std::fs::write(&file, text).expect("raw flag settings");
        file
    }

    /// The helper every corrupt arm declares: it writes THIS fixture's own marker
    /// and prints a fixture constant, never a credential-shaped secret. The marker
    /// is under `work`, which is a fresh temp dir per fixture, so a sibling test
    /// cannot leave one behind and satisfy this file's negative assertions.
    fn corrupt_helper_command(&self) -> String {
        self.helper_command("r55b-t4-must-not-run")
    }

    /// The corrupt document for `shape` carrying THIS fixture's real command.
    fn corrupt_document(&self, shape: &str) -> String {
        corrupt_document(shape, &self.corrupt_helper_command())
    }
}

/// The problems with one corrupt arm's run outcome, as data rather than as a
/// panic.
///
/// Returned instead of asserted because these tests loop over several arms and
/// several shapes: a `panic!` on the first violation hides every later one, so a
/// red run under a deliberate mutation would report ONE failure and the reader
/// could not tell "only this arm was guarded by the mutated seam" from "the loop
/// stopped early". Each test accumulates these and asserts once at the end, which
/// makes a mutation's blast radius readable straight out of the log.
fn corrupt_arm_violations(label: &str, outcome: &Outcome) -> Vec<String> {
    let mut problems = Vec::new();
    if outcome.helper_ran {
        problems.push(format!(
            "SECURITY ({label}): a helper declared in a document that failed to \
             parse was EXECUTED. Automatic execution gated by an unparseable \
             settings file is the fail-open this arm exists to forbid."
        ));
    }
    if !outcome.requests.is_empty() {
        problems.push(format!(
            "SECURITY ({label}): a corrupt settings document armed a helper that \
             authenticated {} request(s).",
            outcome.requests.len()
        ));
    }
    if !outcome
        .cli_said
        .contains("set CODENESS_API_KEY, a provider API key, or an Anthropic OAuth bearer token")
    {
        problems.push(format!(
            "({label}): a corrupt arm must end in the ordinary missing-credential \
             bail, the same refusal a run with no helper gets. Got: {}",
            outcome.cli_said
        ));
    }
    if outcome.code != Some(1) {
        problems.push(format!(
            "({label}): unexpected exit status {:?}.",
            outcome.code
        ));
    }
    if outcome.cli_said.contains("apiKeyHelper") {
        problems.push(format!(
            "({label}): the refusal LEAKED the helper's name. Legacy's prefetch just \
             returns (`auth.ts:604`) and its executor returns `null` (`:558`); a \
             refusal that names the key reports it as configured in spirit even when \
             it did not run."
        ));
    }
    problems
}

/// Runs one arm: builds a fresh fixture, lets `write` place the corrupt document,
/// runs the CLI with no other credential, and returns any violations.
fn run_corrupt_arm(label: &str, write: impl FnOnce(&Trust), args: &[&str]) -> Vec<String> {
    let fixture = Trust::new();
    write(&fixture);
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(&url, stop, handle, rx, args);
    corrupt_arm_violations(label, &outcome)
}

/// Panics with every accumulated violation, so one test names every arm×shape a
/// mutation took down and not merely the first.
fn report_violations(problems: &[String]) {
    assert!(
        problems.is_empty(),
        "{} corrupt-arm refusal(s) violated:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

/// Arm: the NATIVE user file (`$CODENESS_CONFIG_DIR/settings.json`) is corrupt.
#[test]
fn a_corrupt_native_user_settings_file_neither_runs_nor_reports_its_helper() {
    let mut problems = Vec::new();
    for shape in CORRUPT_SHAPES {
        problems.extend(run_corrupt_arm(
            &format!("native user settings / {shape}"),
            |fixture| fixture.write_raw_user_settings(&fixture.corrupt_document(shape)),
            &["-p", "ping"],
        ));
    }
    report_violations(&problems);
}

/// Arm: the LEGACY fork home file (`$CLAUDE_CONFIG_DIR/settings.json`) is corrupt.
///
/// This leg has TWO independent refusals (the parse gate, and the
/// `native_declares_helper` guard that refuses a legacy-only helper even when it
/// parses), so the marker check alone cannot tell them apart -- and the guard, not
/// the parse gate, is what refuses an unparseable legacy document. The
/// distinguishing control below is the same corrupt legacy document sitting next to
/// a VALID native file that declares no helper at all: if the corrupt document
/// could contribute a value, that run would authenticate. It must not.
#[test]
fn a_corrupt_legacy_home_settings_file_does_not_run_or_report_its_helper() {
    let mut problems = Vec::new();
    for shape in CORRUPT_SHAPES {
        problems.extend(run_corrupt_arm(
            &format!("legacy home settings / {shape}"),
            |fixture| fixture.write_raw_legacy_home_settings(&fixture.corrupt_document(shape)),
            &["-p", "ping"],
        ));

        // The two-refusals discriminator: a valid native file with NO helper. A
        // corrupt legacy document that could contribute a value would make this run
        // authenticate, because the native file's presence satisfies
        // `native_declares_helper` for any string IT declared -- and it declares
        // none.
        let with_native = Trust::new();
        with_native.write_raw_legacy_home_settings(&with_native.corrupt_document(shape));
        with_native.write_user_settings(&json!({"model": "claude-opus-5"}));
        let (url, stop, rx, handle) = endpoint(ok_message("pong"));
        let outcome = with_native.run(&url, stop, handle, rx, &["-p", "ping"]);
        if outcome.helper_ran || !outcome.requests.is_empty() {
            problems.push(format!(
                "SECURITY (legacy home / {shape} + valid native file): the corrupt \
                 legacy document contributed its helper to the merged chain even \
                 though a valid native file declares no helper at all."
            ));
        }
    }
    report_violations(&problems);
}

/// Arm: PROJECT settings (`.claude/settings.json`) are corrupt. This is the arm
/// with the most to lose: project settings are what a cloned repository controls,
/// and the same file is trust-gated. A corrupt file must not become a credential
/// source in EITHER position, so each shape runs trusted and untrusted. The trusted
/// position is the stronger proof, because there no trust refusal can be credited
/// for the silence -- only the parse failure can.
#[test]
fn a_corrupt_project_settings_file_does_not_run_its_helper() {
    let mut problems = Vec::new();
    for shape in CORRUPT_SHAPES {
        for trusted in [false, true] {
            let label = format!(
                "project settings / {shape} / {}",
                if trusted { "trusted" } else { "never trusted" }
            );
            let fixture = Trust::new();
            fixture.write_raw_project_settings(&fixture.corrupt_document(shape));
            if trusted {
                fixture.accept_trust();
            }
            let (url, stop, rx, handle) = endpoint(ok_message("pong"));
            let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);
            problems.extend(corrupt_arm_violations(&label, &outcome));
        }
    }
    report_violations(&problems);
}

/// Arm: LOCAL settings (`.claude/settings.local.json`) are corrupt. A separate
/// source from project (`auth.ts:377`, `:380`), so it gets its own arm.
#[test]
fn a_corrupt_local_settings_file_does_not_run_its_helper() {
    let mut problems = Vec::new();
    for shape in CORRUPT_SHAPES {
        for trusted in [false, true] {
            let label = format!(
                "local settings / {shape} / {}",
                if trusted { "trusted" } else { "never trusted" }
            );
            let fixture = Trust::new();
            fixture.write_raw_local_settings(&fixture.corrupt_document(shape));
            if trusted {
                fixture.accept_trust();
            }
            let (url, stop, rx, handle) = endpoint(ok_message("pong"));
            let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);
            problems.extend(corrupt_arm_violations(&label, &outcome));
        }
    }
    report_violations(&problems);
}

/// Arm: the `--settings` FLAG supplied as a FILE is corrupt.
///
/// The BARE position is the security-critical one and is the only arm in this file
/// whose entire defence is the parse gate: bare mode reads the flag source alone
/// (`auth.ts:240`, `:359-362`), and `configured_api_key_helper(true, ..)` returns
/// before `native_declares_helper` is ever consulted. So for a corrupt bare flag
/// file there is no second refusal behind the parser -- which is exactly why this
/// arm is the one that goes red under a lenient-parse mutation.
#[test]
fn a_corrupt_settings_flag_file_does_not_run_its_helper() {
    let mut problems = Vec::new();
    for shape in CORRUPT_SHAPES {
        for bare in [true, false] {
            let label = format!(
                "--settings file ({}) / {shape}",
                if bare { "bare" } else { "non-bare" }
            );
            let fixture = Trust::new();
            let flag_file = fixture.write_raw_flag_settings(&fixture.corrupt_document(shape));
            let flag_path = flag_file.to_string_lossy().to_string();
            let args: Vec<&str> = if bare {
                vec!["--bare", "--settings", &flag_path, "-p", "ping"]
            } else {
                vec!["--settings", &flag_path, "-p", "ping"]
            };
            let (url, stop, rx, handle) = endpoint(ok_message("pong"));
            let outcome = fixture.run(&url, stop, handle, rx, &args);
            problems.extend(corrupt_arm_violations(&label, &outcome));
        }
    }
    report_violations(&problems);
}

/// Arm: the `--settings` FLAG supplied INLINE as JSON.
///
/// `FlagSettings::parse` (`rust/config.rs`) rejects text that does not parse at all
/// BEFORE the settings chain is built, so the truncated and max-depth shapes cannot
/// reach the helper logic from this position -- the CLI dies in argument parsing.
/// That is still a refusal to run the helper, so it is asserted as one (no marker,
/// no request, exit 1) rather than skipped, and the shapes that DO reach the chain
/// are asserted the same way. The message differs by shape, so this arm does not
/// call `corrupt_arm_violations` (which pins one exact bail sentence).
#[test]
fn a_corrupt_inline_settings_flag_does_not_run_its_helper() {
    let mut problems = Vec::new();
    for shape in CORRUPT_SHAPES {
        let fixture = Trust::new();
        let inline = fixture.corrupt_document(shape);
        let (url, stop, rx, handle) = endpoint(ok_message("pong"));
        let outcome = fixture.run(
            &url,
            stop,
            handle,
            rx,
            &["--bare", "--settings", &inline, "-p", "ping"],
        );
        if outcome.helper_ran {
            problems.push(format!(
                "SECURITY (inline --settings / {shape}): a helper from a corrupt \
                 inline document executed."
            ));
        }
        if !outcome.requests.is_empty() {
            problems.push(format!(
                "SECURITY (inline --settings / {shape}): a corrupt inline document \
                 armed a helper that authenticated {} request(s).",
                outcome.requests.len()
            ));
        }
        if outcome.code != Some(1) {
            problems.push(format!(
                "(inline --settings / {shape}): expected a refusal, got exit {:?}.",
                outcome.code
            ));
        }
    }
    report_violations(&problems);
}

/// The reporting half, stated as equality rather than as a log-line check: every
/// corrupt arm at once and no settings files at all must be indistinguishable to
/// the operator. This is legacy's shape (`auth.ts:558` returns null, it does not
/// throw), and it is what makes "neither executed nor reported as configured"
/// testable without depending on one exact sentence.
#[test]
fn a_corrupt_arm_is_indistinguishable_from_no_settings_at_all() {
    let mut problems = Vec::new();
    for shape in CORRUPT_SHAPES {
        let corrupt = Trust::new();
        let text = corrupt.corrupt_document(shape);
        corrupt.write_raw_user_settings(&text);
        corrupt.write_raw_project_settings(&text);
        corrupt.write_raw_local_settings(&text);
        corrupt.write_raw_legacy_home_settings(&text);
        let (url, stop, rx, handle) = endpoint(ok_message("pong"));
        let corrupt_run = corrupt.run(&url, stop, handle, rx, &["-p", "ping"]);

        let empty = Trust::new();
        let (url2, stop2, rx2, handle2) = endpoint(ok_message("pong"));
        let empty_run = empty.run(&url2, stop2, handle2, rx2, &["-p", "ping"]);

        if corrupt_run.helper_ran {
            problems.push(format!("({shape}): the corrupt arm ran"));
        }
        if corrupt_run.code != empty_run.code {
            problems.push(format!(
                "({shape}): a corrupt arm changed the exit status versus no settings \
                 ({:?} vs {:?})",
                corrupt_run.code, empty_run.code
            ));
        }
        if corrupt_run.requests.len() != empty_run.requests.len() {
            problems.push(format!(
                "({shape}): a corrupt arm changed the request count versus no \
                 settings ({} vs {})",
                corrupt_run.requests.len(),
                empty_run.requests.len()
            ));
        }
        let lines = |text: &str| {
            text.lines()
                .map(|line| line.trim().to_owned())
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
        };
        if lines(&corrupt_run.cli_said) != lines(&empty_run.cli_said) {
            problems.push(format!(
                "({shape}): a corrupt arm is NOT indistinguishable from no settings \
                 file. corrupt said: {} / empty said: {}",
                corrupt_run.cli_said, empty_run.cli_said
            ));
        }
    }
    report_violations(&problems);
}

/// CONTROL, not a guard: the same fixture with a VALID native helper must execute
/// and authenticate. Without it every test above could be satisfied by a credential
/// chain that never runs helpers at all, which is the failure mode a security suite
/// manufactures for itself.
#[test]
fn a_valid_native_helper_still_runs_for_the_corrupt_arm_controls() {
    const KEY: &str = "r55b-t4-valid-control-key";
    let fixture = Trust::new();
    fixture.write_user_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);
    assert!(
        outcome.helper_ran,
        "the control failed: a valid native helper did not run, so the corrupt-arm \
         refusals prove nothing."
    );
    assert_eq!(
        outcome.requests.len(),
        1,
        "the control helper's key never reached the wire"
    );
    assert_eq!(outcome.requests[0].header("x-api-key"), Some(KEY));
}

/// The control that makes the trusted project arm meaningful: a VALID project
/// helper in a TRUSTED directory must run. If it did not, the trusted corrupt
/// assertions above would pass for the wrong reason.
#[test]
fn a_valid_project_helper_runs_when_trusted_for_the_corrupt_arm_controls() {
    const KEY: &str = "r55b-t4-valid-project-key";
    let fixture = Trust::new();
    fixture.write_project_settings(&json!({"apiKeyHelper": fixture.helper_command(KEY)}));
    fixture.accept_trust();
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(&url, stop, handle, rx, &["-p", "ping"]);
    assert!(
        outcome.helper_ran,
        "the trusted-project control failed: a valid project helper did not run even \
         with trust, so the corrupt project refusals prove nothing."
    );
    assert_eq!(outcome.requests[0].header("x-api-key"), Some(KEY));
}

/// The control that makes the BARE FLAG arm meaningful, and the reason the mutation
/// result above can be read as a gate proof rather than a harness accident: a VALID
/// corrupt-free flag file in bare mode must run its helper. Bare mode has no second
/// refusal behind the parse gate, so without this control the bare flag arm's
/// green could be "bare mode never runs helpers at all".
#[test]
fn a_valid_bare_flag_helper_runs_for_the_corrupt_flag_control() {
    const KEY: &str = "r55b-t4-valid-bare-flag-key";
    let fixture = Trust::new();
    let flag_file = fixture.home.path().join("flag-settings.json");
    std::fs::write(
        &flag_file,
        json!({"apiKeyHelper": fixture.helper_command(KEY)}).to_string(),
    )
    .expect("flag settings written");
    let flag_path = flag_file.to_string_lossy().to_string();
    let (url, stop, rx, handle) = endpoint(ok_message("pong"));
    let outcome = fixture.run(
        &url,
        stop,
        handle,
        rx,
        &["--bare", "--settings", &flag_path, "-p", "ping"],
    );
    assert!(
        outcome.helper_ran,
        "the bare-flag control failed: a valid --settings helper did not run in bare \
         mode, so the corrupt flag-file refusals prove nothing."
    );
    assert_eq!(outcome.requests[0].header("x-api-key"), Some(KEY));
}
