//! External-service loopback fixtures: no real account, no real provider, no
//! network egress outside `127.0.0.1`.
//!
//! Scope of this file, and what it does **not** claim:
//!
//! | service | exercised here | status |
//! |---|---|---|
//! | OAuth token refresh (`auth login --refresh-token`) | real `codeness.exe` → local mock `/v1/oauth/token`; request shape, 400 error text, 15 s timeout | wire-tested |
//! | admin requests + utilization (`/extra-usage`, Team non-billing) | real `codeness.exe -p "/extra-usage"` → local mock `/api/oauth/usage` and three `admin_requests` endpoints | wire-tested |
//! | voice STT | the `voice_stream` protocol client exists (`rust/voice`), but there is no microphone capture, so `/voice` still only toggles `voiceEnabled`; driven against a loopback listener that is never answered and never connected | wire-tested (no socket) / capture absent |
//! | teleport | both halves of the credential gate are driven through real `codeness.exe --teleport` (no bearer; bearer without an org UUID) and prove no socket is opened; the 401-is-one-attempt and 15 s legs are wire-tested in `rust/teleport.rs` against loopback, which a `tests/` target cannot reach (no `[lib]`, and the headless host hardcodes its base at `rust/main.rs:850`) | gate wire-tested, transport wire-tested in-module |
//! | remote MCP OAuth | `OAuthFetch` seam is driven by `rust/mcp.rs` in-module loopback tests | seam-tested in `rust/mcp.rs`, not re-driven here |
//!
//! Every process pins `CODENESS_CONFIG_DIR`, `HOME`, `USERPROFILE` and
//! `CLAUDE_CONFIG_DIR` to a temporary tree, scrubs provider/credential/proxy
//! variables, and points the OAuth API base at a dead loopback port. An
//! accidental fall-through therefore fails locally instead of reaching a real
//! service.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Loopback HTTP mock
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct RecordedRequest {
    head: String,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn request_line(&self) -> &str {
        self.head.lines().next().unwrap_or("")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then_some(value.trim())
        })
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The one recorded request whose path starts with `needle`. The startup
/// profile fetch (`rust/main.rs::populate_account_info_at_startup`) runs on its
/// own thread, so its arrival relative to the command's reads is not a
/// contract; legs are identified by path, never by arrival index.
fn request_with_path<'a>(requests: &'a [RecordedRequest], needle: &str) -> &'a RecordedRequest {
    requests
        .iter()
        .find(|request| {
            request
                .request_line()
                .split_whitespace()
                .nth(1)
                .is_some_and(|path| path.starts_with(needle))
        })
        .unwrap_or_else(|| panic!("no recorded request for {needle}"))
}

fn read_request(stream: &mut TcpStream) -> RecordedRequest {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let read = stream.read(&mut chunk).unwrap();
        assert!(read > 0, "connection closed before the request headers");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buffer.len() < header_end + content_length {
        let read = stream.read(&mut chunk).unwrap();
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    RecordedRequest {
        head,
        body: buffer[header_end..].to_vec(),
    }
}

/// A loopback server that answers a fixed script of `(status line, JSON body)`
/// replies and records every request. `Connection: close` forces one request
/// per connection, so request order is unambiguous.
struct MockServer {
    base_url: String,
    handle: Option<thread::JoinHandle<Vec<RecordedRequest>>>,
}

impl MockServer {
    fn start(replies: Vec<(&'static str, &'static str)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut requests = Vec::new();
            for (status_line, body) in replies {
                let mut accepted = None;
                while Instant::now() < deadline {
                    match listener.accept() {
                        Ok(connection) => {
                            accepted = Some(connection);
                            break;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("mock accept failed: {error}"),
                    }
                }
                let Some((mut stream, _)) = accepted else {
                    break;
                };
                requests.push(read_request(&mut stream));
                let response = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
            requests
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            handle: Some(handle),
        }
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn finish(mut self) -> Vec<RecordedRequest> {
        self.handle.take().unwrap().join().unwrap()
    }
}

/// Accept one connection and never answer, so the client's own timeout is what
/// ends the exchange. The thread is detached; the test process exits before it
/// wakes from the 30 s sleep.
fn hanging_endpoint() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer);
            thread::sleep(Duration::from_secs(30));
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// A loopback listener that is neither answered nor read, for verbs asserted to
/// make no external call at all. `MockServer` cannot make that claim: it blocks
/// its join until every scripted reply was served (or 30 s pass), so "no
/// request arrived" costs half a minute. Here connections simply queue in the
/// kernel accept backlog while the child runs; the test drains them *after* the
/// child exits, when no further connection can be opened, and counts them.
/// Nothing replies, so a client that did connect fails fast instead of hanging.
struct NoCallProbe {
    base_url: String,
    listener: TcpListener,
}

impl NoCallProbe {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            listener,
        }
    }

    /// Every connection the listener ever queued. Safe to call once the child
    /// process has exited, which is when the count becomes final.
    fn connections(&self) -> usize {
        let mut count = 0;
        while self.listener.accept().is_ok() {
            count += 1;
        }
        count
    }
}

// ---------------------------------------------------------------------------
// Isolated process harness
// ---------------------------------------------------------------------------

fn isolated_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    home
}

/// Every variable that could redirect this process at a real service, a real
/// account file, or the operator's own home. Removed rather than trusted.
const SCRUBBED: &[&str] = &[
    "CLAUDE_CODE_OAUTH_TOKEN_URL",
    "CLAUDE_CODE_OAUTH_AUTHORIZE_URL",
    "CLAUDE_CODE_OAUTH_REDIRECT_URI",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_API_BASE_URL",
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
    "CLAUDE_CODE_OAUTH_SCOPES",
    "CLAUDE_CODE_OAUTH_CLIENT_ID",
    "CLAUDE_CODE_ORGANIZATION_UUID",
    "CLAUDE_CODE_ACCOUNT_UUID",
    "CLAUDE_CODE_USER_EMAIL",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "BROWSER",
    "DISABLE_EXTRA_USAGE_COMMAND",
    "DEBUG",
    "ANTHROPIC_LOG",
    "CLAUDE_CODE_DEBUG",
];

fn isolated_command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(home)
        .env("CODENESS_CONFIG_DIR", home.join("config"))
        .env("CLAUDE_CONFIG_DIR", home.join("legacy"))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        // A dead port: any unplanned profile/roles/API call fails locally.
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", "http://127.0.0.1:1")
        .env("DISABLE_AUTOUPDATER", "1");
    for name in SCRUBBED {
        command.env_remove(name);
    }
    command
}

fn stderr_lossy(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout_lossy(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

// ---------------------------------------------------------------------------
// OAuth token refresh (remote OAuth wire path)
// ---------------------------------------------------------------------------

#[test]
fn oauth_refresh_posts_legacy_fields_to_the_configured_endpoint_and_persists_the_rotated_token() {
    let home = isolated_home();
    let server = MockServer::start(vec![(
        "200 OK",
        r#"{"access_token":"fixture-access","refresh_token":"fixture-rotated","expires_in":3600,"scope":"user:inference"}"#,
    )]);
    let output = isolated_command(home.path())
        .env(
            "CLAUDE_CODE_OAUTH_TOKEN_URL",
            server.endpoint("/v1/oauth/token"),
        )
        .env("CLAUDE_CODE_OAUTH_CLIENT_ID", "fixture-client")
        .env("CLAUDE_CODE_OAUTH_SCOPES", "user:inference")
        .args(["auth", "login", "--refresh-token", "fixture-refresh"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        stderr_lossy(&output)
    );
    assert_eq!(stdout_lossy(&output), "Login successful.\n");

    let requests = server.finish();
    assert_eq!(requests.len(), 1, "one token exchange, no profile call");
    let request = &requests[0];
    assert_eq!(
        request.request_line(),
        "POST /v1/oauth/token HTTP/1.1",
        "head: {}",
        request.head
    );
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        request.json(),
        json!({
            "grant_type": "refresh_token",
            "refresh_token": "fixture-refresh",
            "client_id": "fixture-client",
            "scope": "user:inference",
        })
    );

    let stored = std::fs::read_to_string(home.path().join("config/oauth.json")).unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(
        stored["codenessCredential"]["protection"],
        "dpapi-current-user"
    );
    assert!(!stored.to_string().contains("fixture-access"), "{stored}");
    assert!(!stored.to_string().contains("fixture-rotated"), "{stored}");
    assert!(
        !stored.to_string().contains("fixture-refresh"),
        "the exchanged refresh token must not be persisted: {stored}"
    );
}

#[test]
fn oauth_refresh_surfaces_the_endpoint_error_description_and_persists_nothing() {
    let home = isolated_home();
    let server = MockServer::start(vec![(
        "400 Bad Request",
        r#"{"error":"invalid_grant","error_description":"Refresh token revoked by fixture"}"#,
    )]);
    let output = isolated_command(home.path())
        .env(
            "CLAUDE_CODE_OAUTH_TOKEN_URL",
            server.endpoint("/v1/oauth/token"),
        )
        .env("CLAUDE_CODE_OAUTH_CLIENT_ID", "fixture-client")
        .env("CLAUDE_CODE_OAUTH_SCOPES", "user:inference")
        .args(["auth", "login", "--refresh-token", "fixture-refresh"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr_lossy(&output).contains(
            "OAuth token refresh failed (400 Bad Request): Refresh token revoked by fixture"
        ),
        "stderr: {}",
        stderr_lossy(&output)
    );
    assert!(
        !home.path().join("config/oauth.json").exists(),
        "a rejected exchange must not write credentials"
    );
    assert_eq!(server.finish().len(), 1);
}

#[test]
fn oauth_refresh_reports_the_error_field_when_the_endpoint_sends_no_description() {
    let home = isolated_home();
    let server = MockServer::start(vec![("400 Bad Request", r#"{"error":"invalid_client"}"#)]);
    let output = isolated_command(home.path())
        .env(
            "CLAUDE_CODE_OAUTH_TOKEN_URL",
            server.endpoint("/v1/oauth/token"),
        )
        .env("CLAUDE_CODE_OAUTH_CLIENT_ID", "fixture-client")
        .env("CLAUDE_CODE_OAUTH_SCOPES", "user:inference")
        .args(["auth", "login", "--refresh-token", "fixture-refresh"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr_lossy(&output)
            .contains("OAuth token refresh failed (400 Bad Request): invalid_client"),
        "the `error` field is the fallback when `error_description` is absent: {}",
        stderr_lossy(&output)
    );
    assert!(
        !home.path().join("config/oauth.json").exists(),
        "a rejected exchange must not write credentials"
    );
    assert_eq!(server.finish().len(), 1);
}

#[test]
fn oauth_refresh_times_out_instead_of_hanging_or_falling_back_to_production() {
    let home = isolated_home();
    let endpoint = hanging_endpoint();
    let started = Instant::now();
    let output = isolated_command(home.path())
        .env(
            "CLAUDE_CODE_OAUTH_TOKEN_URL",
            format!("{endpoint}/v1/oauth/token"),
        )
        .env("CLAUDE_CODE_OAUTH_CLIENT_ID", "fixture-client")
        .env("CLAUDE_CODE_OAUTH_SCOPES", "user:inference")
        .args(["auth", "login", "--refresh-token", "fixture-refresh"])
        .output()
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr_lossy(&output).contains("OAuth token refresh request failed"),
        "stderr: {}",
        stderr_lossy(&output)
    );
    assert!(
        elapsed >= Duration::from_secs(10),
        "the 15 s client timeout should have elapsed, not an instant refusal: {elapsed:?}"
    );
    assert!(
        !home.path().join("config/oauth.json").exists(),
        "a timed-out exchange must not write credentials"
    );
}

#[test]
fn oauth_refresh_refuses_cleartext_non_loopback_endpoints_before_sending_a_token() {
    let home = isolated_home();
    let output = isolated_command(home.path())
        .env(
            "CLAUDE_CODE_OAUTH_TOKEN_URL",
            "http://oauth.example.test/v1/oauth/token",
        )
        .env("CLAUDE_CODE_OAUTH_CLIENT_ID", "fixture-client")
        .env("CLAUDE_CODE_OAUTH_SCOPES", "user:inference")
        .args(["auth", "login", "--refresh-token", "fixture-refresh"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr_lossy(&output)
            .contains("OAuth token URL must use HTTPS (HTTP is allowed only for localhost)"),
        "stderr: {}",
        stderr_lossy(&output)
    );
    assert!(!home.path().join("config/oauth.json").exists());
}

// ---------------------------------------------------------------------------
// Admin requests (Team non-billing `/extra-usage` branch)
// ---------------------------------------------------------------------------

fn write_team_oauth_record(home: &Path) {
    let record = json!({
        "access_token": "fixture-admin-access",
        "refresh_token": "fixture-admin-refresh",
        // Far future: `resolve_access_token` must not attempt a refresh.
        "expires_at": 4_102_444_800u64,
        "scopes": ["user:profile", "user:inference"],
        "subscription_type": "team",
        "account": {
            "accountUuid": "acc-fixture",
            "emailAddress": "fixture@example.test",
            "organizationUuid": "org-fixture",
            "organizationRole": "user",
            "billingType": "stripe_subscription",
            "subscriptionType": "team"
        }
    });
    std::fs::write(
        home.join("config/oauth.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}

#[test]
fn extra_usage_admin_branch_calls_the_legacy_admin_request_endpoints() {
    let home = isolated_home();
    write_team_oauth_record(home.path());
    let server = MockServer::start(vec![
        // Bootstrap's account refresh runs before slash dispatch; `{}` keeps it
        // from deriving an account and adding a roles request.
        ("200 OK", "{}"),
        ("200 OK", r#"{"extra_usage":{"is_enabled":false}}"#),
        ("200 OK", r#"{"is_allowed":true}"#),
        ("200 OK", "[]"),
        ("200 OK", r#"{"id":"req-fixture","status":"pending"}"#),
    ]);
    let output = isolated_command(home.path())
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", server.base_url.as_str())
        .args(["-p", "/extra-usage"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output).contains("Request sent to your admin to enable extra usage."),
        "stdout: {}",
        stdout_lossy(&output)
    );

    let requests = server.finish();
    let paths: Vec<&str> = requests
        .iter()
        .map(|request| request.request_line().split_whitespace().nth(1).unwrap())
        .collect();
    assert_eq!(
        paths.len(),
        5,
        "profile + usage + eligibility + me + create POST: {paths:?}"
    );
    // The startup profile fetch runs on its own thread
    // (`rust/main.rs::populate_account_info_at_startup`), so its position
    // relative to the usage read is not a contract — the admin legs are. Look
    // each leg up by the path it asks for: a script-order mock still hands its
    // first two replies to whichever of the two arrives first, and both bodies
    // keep this flow on the "enable extra usage" branch.
    let profile = request_with_path(&requests, "/api/oauth/profile");
    let usage = request_with_path(&requests, "/api/oauth/usage");
    for request in [profile, usage] {
        assert_eq!(
            request.request_line().split_whitespace().next(),
            Some("GET")
        );
        assert_eq!(
            request.header("authorization"),
            Some("Bearer fixture-admin-access")
        );
        assert_eq!(request.header("x-organization-uuid"), None);
    }
    // `oauth_headers` (`api.ts:276-282`, `api.rs:7678-7683`) is the only
    // `anthropic-version` source here, so each admin leg must carry it.
    for request in [
        request_with_path(
            &requests,
            "/api/oauth/organizations/org-fixture/admin_requests/eligibility",
        ),
        request_with_path(
            &requests,
            "/api/oauth/organizations/org-fixture/admin_requests/me",
        ),
    ] {
        assert_eq!(
            request.request_line().split_whitespace().next(),
            Some("GET")
        );
        assert_eq!(
            request.header("authorization"),
            Some("Bearer fixture-admin-access")
        );
        assert_eq!(request.header("x-organization-uuid"), Some("org-fixture"));
        assert!(
            request
                .header("anthropic-version")
                .is_some_and(|value| value.eq_ignore_ascii_case("2023-06-01")),
            "eligibility/me leg is missing anthropic-version:2023-06-01: {}",
            request.request_line()
        );
    }
    let create = requests
        .iter()
        .find(|request| {
            request
                .request_line()
                .starts_with("POST /api/oauth/organizations/org-fixture/admin_requests ")
        })
        .unwrap_or_else(|| panic!("no create POST among {paths:?}"));
    assert_eq!(
        create.request_line(),
        "POST /api/oauth/organizations/org-fixture/admin_requests HTTP/1.1"
    );
    assert_eq!(
        create.header("authorization"),
        Some("Bearer fixture-admin-access")
    );
    assert_eq!(create.header("x-organization-uuid"), Some("org-fixture"));
    assert!(
        create
            .header("anthropic-version")
            .is_some_and(|value| value.eq_ignore_ascii_case("2023-06-01")),
        "create POST is missing anthropic-version:2023-06-01: {}",
        create.request_line()
    );
    assert_eq!(
        create.json(),
        json!({"request_type": "limit_increase", "details": null})
    );
}

/// A non-admin team member who already has an open request must be answered
/// from the second endpoint without a create POST — the early-exit text.
#[test]
fn extra_usage_admin_branch_stops_when_a_request_already_exists() {
    let home = isolated_home();
    write_team_oauth_record(home.path());
    let server = MockServer::start(vec![
        ("200 OK", "{}"),
        ("200 OK", r#"{"extra_usage":{"is_enabled":false}}"#),
        ("200 OK", r#"{"is_allowed":true}"#),
        ("200 OK", r#"[{"id":"req-open","status":"pending"}]"#),
    ]);
    let output = isolated_command(home.path())
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", server.base_url.as_str())
        .args(["-p", "/extra-usage"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output)
            .contains("You have already submitted a request for extra usage to your admin."),
        "stdout: {}",
        stdout_lossy(&output)
    );
    assert_eq!(
        server.finish().len(),
        4,
        "profile + usage + eligibility + me; no create POST after an open request"
    );
}

/// A failed create POST is swallowed into legacy's contact-admin sentence —
/// the branch's documented fallback, not an exit error.
#[test]
fn extra_usage_admin_branch_falls_back_to_the_contact_admin_text() {
    let home = isolated_home();
    write_team_oauth_record(home.path());
    let server = MockServer::start(vec![
        ("200 OK", "{}"),
        ("200 OK", r#"{"extra_usage":{"is_enabled":false}}"#),
        ("200 OK", r#"{"is_allowed":true}"#),
        ("200 OK", "[]"),
        ("500 Internal Server Error", r#"{"error":"boom"}"#),
    ]);
    let output = isolated_command(home.path())
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", server.base_url.as_str())
        .args(["-p", "/extra-usage"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output).contains("Please contact your admin to manage extra usage settings."),
        "stdout: {}",
        stdout_lossy(&output)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 5);
    let create = requests
        .iter()
        .find(|request| {
            request
                .request_line()
                .starts_with("POST /api/oauth/organizations/org-fixture/admin_requests ")
        })
        .expect("the create POST is the leg whose 500 becomes the contact-admin text");
    assert_eq!(
        create.json(),
        json!({"request_type": "limit_increase", "details": null}),
        "the failing leg must still post legacy's body"
    );
}

/// Eligibility is the second of the three admin legs, and a deny answer ends
/// the flow there: no `/me` read and no create POST follow it. Pinned at the
/// wire so a call-order regression cannot pass as "still three requests".
#[test]
fn extra_usage_admin_branch_stops_after_eligibility_denies_the_request() {
    let home = isolated_home();
    write_team_oauth_record(home.path());
    let server = MockServer::start(vec![
        ("200 OK", "{}"),
        ("200 OK", r#"{"extra_usage":{"is_enabled":false}}"#),
        ("200 OK", r#"{"is_allowed":false}"#),
    ]);
    let output = isolated_command(home.path())
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", server.base_url.as_str())
        .args(["-p", "/extra-usage"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output).contains("Please contact your admin to manage extra usage settings."),
        "stdout: {}",
        stdout_lossy(&output)
    );
    let requests = server.finish();
    let paths: Vec<&str> = requests
        .iter()
        .map(|request| request.request_line().split_whitespace().nth(1).unwrap())
        .collect();
    // The startup profile fetch runs on its own thread
    // (`rust/main.rs::populate_account_info_at_startup`), so its position
    // relative to the usage read is not a contract; the admin legs are.
    assert_eq!(
        paths.len(),
        3,
        "a denied eligibility answer must stop before `/me` and the create POST: {paths:?}"
    );
    assert!(
        paths.contains(&"/api/oauth/profile"),
        "the profile leg is missing: {paths:?}"
    );
    let index = |needle: &str| {
        paths
            .iter()
            .position(|path| *path == needle)
            .unwrap_or_else(|| panic!("missing {needle}: {paths:?}"))
    };
    assert!(
        index("/api/oauth/usage")
            < index(
                "/api/oauth/organizations/org-fixture/admin_requests/eligibility?request_type=limit_increase"
            ),
        "usage must be read before eligibility: {paths:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.request_line().starts_with("POST")),
        "no create POST after a denial"
    );
}

/// Only a literal `false` is a denial. A failed eligibility *read* is not one:
/// `extra_usage_admin_flow` keeps the request in the `if let Ok(..)` arm, so a
/// 5xx falls through to `/me` and the create POST. Pinned because the opposite
/// reading (treat a broken check as "not allowed") would silently turn an
/// availability outage into "please contact your admin" with nothing sent.
#[test]
fn extra_usage_admin_branch_continues_when_the_eligibility_check_fails() {
    let home = isolated_home();
    write_team_oauth_record(home.path());
    let server = MockServer::start(vec![
        ("200 OK", "{}"),
        ("200 OK", r#"{"extra_usage":{"is_enabled":false}}"#),
        (
            "500 Internal Server Error",
            r#"{"error":"eligibility down"}"#,
        ),
        ("200 OK", "[]"),
        (
            "200 OK",
            r#"{"id":"req-after-failed-eligibility","status":"pending"}"#,
        ),
    ]);
    let output = isolated_command(home.path())
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", server.base_url.as_str())
        .args(["-p", "/extra-usage"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output).contains("Request sent to your admin to enable extra usage."),
        "stdout: {}",
        stdout_lossy(&output)
    );
    let requests = server.finish();
    let paths: Vec<&str> = requests
        .iter()
        .map(|request| request.request_line().split_whitespace().nth(1).unwrap())
        .collect();
    // `profile` is fetched concurrently at startup, so only the admin legs'
    // order is a contract (`rust/api.rs` extra-usage flow).
    assert_eq!(
        paths.len(),
        5,
        "a failed eligibility read must not skip the remaining legs: {paths:?}"
    );
    assert!(
        paths.contains(&"/api/oauth/profile"),
        "the profile leg is missing: {paths:?}"
    );
    let index = |needle: &str| {
        paths
            .iter()
            .position(|path| *path == needle)
            .unwrap_or_else(|| panic!("missing {needle}: {paths:?}"))
    };
    assert!(
        index("/api/oauth/usage")
            < index(
                "/api/oauth/organizations/org-fixture/admin_requests/eligibility?request_type=limit_increase"
            ),
        "usage must be read before eligibility: {paths:?}"
    );
    assert!(
        index(
            "/api/oauth/organizations/org-fixture/admin_requests/eligibility?request_type=limit_increase"
        ) < index(
            "/api/oauth/organizations/org-fixture/admin_requests/me?request_type=limit_increase&statuses=pending&statuses=dismissed"
        ),
        "eligibility must precede `/me`: {paths:?}"
    );
    assert!(
        index(
            "/api/oauth/organizations/org-fixture/admin_requests/me?request_type=limit_increase&statuses=pending&statuses=dismissed"
        ) < index("/api/oauth/organizations/org-fixture/admin_requests"),
        "`/me` must precede the create POST: {paths:?}"
    );
    assert!(
        requests[4]
            .request_line()
            .starts_with("POST /api/oauth/organizations/org-fixture/admin_requests"),
        "{}",
        requests[4].request_line()
    );
}

/// The denial test above is the `false` arm; this is the neighbouring arm that
/// must *not* deny. `is_allowed` is read with `as_bool`, so a stringified
/// `"false"` (a shape a JSON-in-JSON regression would produce) is not a denial
/// and the flow continues. Pins the strictness of the read rather than
/// inventing coercion.
#[test]
fn extra_usage_admin_branch_treats_only_a_literal_false_as_a_denial() {
    let home = isolated_home();
    write_team_oauth_record(home.path());
    let server = MockServer::start(vec![
        ("200 OK", "{}"),
        ("200 OK", r#"{"extra_usage":{"is_enabled":false}}"#),
        ("200 OK", r#"{"is_allowed":"false"}"#),
        ("200 OK", "[]"),
        ("200 OK", r#"{"id":"req-string-false","status":"pending"}"#),
    ]);
    let output = isolated_command(home.path())
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", server.base_url.as_str())
        .args(["-p", "/extra-usage"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output).contains("Request sent to your admin to enable extra usage."),
        "only a boolean `false` is a denial: {}",
        stdout_lossy(&output)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 5);
    assert!(
        requests[4]
            .request_line()
            .starts_with("POST /api/oauth/organizations/org-fixture/admin_requests"),
        "{}",
        requests[4].request_line()
    );
}

// ---------------------------------------------------------------------------
// Voice (`/voice`) — the only verifiable half of a feature with no STT client
// ---------------------------------------------------------------------------

/// A stored account whose scopes deliberately omit `user:inference`.
/// `should_use_claude_ai_auth` therefore stays false, so the startup account
/// populate (`auth::populate_account_info_at_startup`) skips its
/// `/api/oauth/profile` GET and the whole run is connection-free — which is
/// what lets the test below read a zero connection count as evidence rather
/// than as a race the child won. The bearer still resolves (`expires_at` is far
/// future), and that is the only thing `/voice`'s subscriber gate reads.
fn write_voice_oauth_record(home: &Path) {
    let record = json!({
        "access_token": "fixture-voice-access",
        "refresh_token": "fixture-voice-refresh",
        "expires_at": 4_102_444_800u64,
        "scopes": ["user:profile"],
        "subscription_type": "max",
        "account": {
            "accountUuid": "acc-voice",
            "emailAddress": "voice@example.test",
            "organizationUuid": "org-voice",
            "organizationRole": "user",
            "billingType": "stripe_subscription",
            "subscriptionType": "max"
        }
    });
    std::fs::write(
        home.join("config/oauth.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}

/// The user-source settings document the CLI writes. Both spellings are
/// checked because the harness pins `CODENESS_CONFIG_DIR` to `home/config`,
/// while a resolution regression would land it at the `HOME` root instead; a
/// missing file is reported with every candidate path.
fn read_user_settings(home: &Path) -> Value {
    let candidates = [
        home.join("config/settings.json"),
        home.join("settings.json"),
    ];
    let path = candidates
        .iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("/voice wrote no user settings; tried {candidates:?}"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `/voice` flips `voiceEnabled` and names the gap; the tenth wave landed the
/// `voice_stream` protocol client (`rust/voice`), so the gap is now microphone
/// capture, not the client. This pins that verifiable surface at the process
/// boundary — the confirmation text, the persisted setting, and the *absence*
/// of a network call (the toggle still records nothing, so it must not open a
/// socket). The base URL is a listener that is never answered, so an STT
/// upload behind the toggle would either connect (count > 0) or block; the run
/// completes with zero connections. `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`
/// also switches off the fire-and-forget MCP-registry warm, so the process is
/// local end to end.
#[test]
fn voice_toggle_persists_the_setting_and_opens_no_socket() {
    let home = isolated_home();
    write_voice_oauth_record(home.path());
    let probe = NoCallProbe::start();

    let enable = isolated_command(home.path())
        .env("CODENESS_VOICE_ALLOWED", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", probe.base_url.as_str())
        .args(["-p", "/voice"])
        .output()
        .unwrap();
    assert_eq!(
        enable.status.code(),
        Some(0),
        "stderr: {}",
        stderr_lossy(&enable)
    );
    let enabled_stdout = stdout_lossy(&enable);
    assert!(
        enabled_stdout.starts_with("Voice mode enabled."),
        "stdout: {enabled_stdout}"
    );
    assert!(
        enabled_stdout.contains("Hold alt+k to record."),
        "the confirmation must name the push-to-talk chord: {enabled_stdout}"
    );
    assert!(
        !enabled_stdout.contains("no microphone capture"),
        "capture is implemented in this wave; the old disclaimer must be gone: {enabled_stdout}"
    );
    assert_eq!(
        read_user_settings(home.path())["voiceEnabled"],
        json!(true),
        "enabling must persist the setting"
    );

    let disable = isolated_command(home.path())
        .env("CODENESS_VOICE_ALLOWED", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", probe.base_url.as_str())
        .args(["-p", "/voice"])
        .output()
        .unwrap();
    assert_eq!(
        disable.status.code(),
        Some(0),
        "stderr: {}",
        stderr_lossy(&disable)
    );
    let disabled_stdout = stdout_lossy(&disable);
    assert!(
        disabled_stdout.contains("Voice mode disabled."),
        "stdout: {disabled_stdout}"
    );
    assert!(
        !disabled_stdout.contains("Voice mode enabled"),
        "the second run must flip the toggle, not repeat the first: {disabled_stdout}"
    );
    assert_eq!(
        read_user_settings(home.path())["voiceEnabled"],
        json!(false),
        "the second run must flip the setting back"
    );

    assert_eq!(
        probe.connections(),
        0,
        "`/voice` opened a connection to {}; this build has no STT client, so the \
         toggle must stay purely local",
        probe.base_url
    );
}

// ---------------------------------------------------------------------------
// Teleport: the credential gate at the process boundary, then the transport
// ---------------------------------------------------------------------------

/// The first half of the teleport credential gate. `--teleport`
/// resolves credentials from the persisted account, and `run_headless_teleport`
/// checks the bearer and the org UUID *before* it touches the transport, so an
/// unauthenticated run exits 1 with legacy's message instead of sending a
/// request to the production base it hardcodes. That fail-closed order is what
/// keeps the rest of this section off the network.
#[test]
fn teleport_refuses_without_credentials_before_any_request() {
    let home = isolated_home();
    let output = isolated_command(home.path())
        .args(["--teleport", "s_fixture"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stderr_lossy(&output).contains(
            "Error: Claude Code web sessions require authentication with a Claude.ai account. \
             API key authentication is not sufficient. Please run /login to authenticate, or \
             check your authentication status with /status."
        ),
        "stderr: {}",
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output).trim().is_empty(),
        "a refused teleport prints nothing on stdout: {}",
        stdout_lossy(&output)
    );
}

// ---------------------------------------------------------------------------
// Teleport transport: why the 401/15 s legs are wire-tested one module away
// ---------------------------------------------------------------------------
//
// 暗雷提示 — do not "fix" the gap below by adding a loopback test to this file,
// and do not re-add the `include_str!` greps that used to live here as a
// `#[test]`. Both routes are closed, and the wire evidence they stood in for
// now exists for real, in `rust/teleport.rs`:
//
//   * `tests::real_transport_fails_a_401_after_exactly_one_request_within_the_bound`
//     (`:6126`) drives the production `TeleportClient` over a real loopback
//     listener, answers `401 Unauthorized`, waits past the 2 s first retry
//     backoff and asserts exactly one request, the legacy
//     "Session expired. Please run /login to sign in again." text, the bearer
//     and org headers on the wire, and `elapsed < TELEPORT_REQUEST_TIMEOUT`.
//   * `tests::real_transport_times_out_within_the_client_bound` (`:6182`)
//     accepts the request and answers nothing; the client-only 1 s bound
//     (a `cfg(test)` constructor — `TELEPORT_REQUEST_TIMEOUT` itself is a
//     `const`, not injectable) trips after one attempt.
//
// Neither can be copied here, and the reasons are structural:
//   * `Cargo.toml` declares `[[bin]] codeness` and no `[lib]`, so an
//     integration target cannot name `crate::teleport` or `fetch_session`.
//     Same wall, same argument as `tests/mcp_large_output_fixture.rs:7-22`.
//   * `#[path = "../rust/teleport.rs"] mod teleport;` does not compile: the
//     module reaches `crate::api`, `crate::session`, `crate::tools`, and (its
//     own tests) `crate::files_api` / `crate::test_support`, none of which a
//     test crate has; the test crate also compiles with `cfg(test)` on, so all
//     72 of that module's unit tests would be collected into this binary.
//   * even a callable `fetch_session` would not make `--teleport` loopback-able:
//     the only process entry point, `run_teleport_headless` (`rust/main.rs:850`),
//     passes `teleport::PROD_BASE_API_URL`. The one caller that honours
//     `CLAUDE_CODE_OAUTH_API_BASE_URL` (`commands::fetch_teleport_resume_rows`)
//     is reached only from the interactive session picker's Teleport key
//     (`rust/tty.rs:9218`), which a process fixture cannot press.
//
// The greps, kept verbatim as the tripwire they were (each line is one of the
// old assertions — re-add the test if the transport ever comes back into reach):
//   * `pub const TELEPORT_REQUEST_TIMEOUT: Duration = Duration::from_millis(15_000);`
//   * `let client = reqwest::blocking::Client::builder() .timeout(TELEPORT_REQUEST_TIMEOUT) .build()?;`
//   * `fetch_session` body: one `.send(`, no `axios_get_with_retry`, no `with_timeout`
//   * `fetch_session_result`: `if status == 401 {` → "Session expired. Please run /login to sign in again."
//   * `from_status`: `status >= 500` → server, else `TransportErrorKind::ClientStatus(status)`
//   * `is_transient_network_error`: `ClientStatus(_) | TransportErrorKind::NotAxiosError => false`
//   * `run_teleport_headless`: `base_api_url: teleport::PROD_BASE_API_URL`, no `CLAUDE_CODE_OAUTH_API_BASE_URL`
//
// Unlock: a `[lib]` target that exposes `teleport`, or a base override on the
// headless host. Either one turns the first bullet into a ~30-line test here.

/// The second half of the same gate (`teleport.tsx:450`, `prepareApiRequest`):
/// a bearer alone is not enough — without an organization UUID the CLI still
/// refuses before `fetch_session`, and the refusal opens no socket at all. The
/// bearer comes from `CLAUDE_CODE_OAUTH_TOKEN`
/// (`SlashState::with_resolved_credentials` → `environment_bearer`), the one
/// credential source the gate reads without an account record; an isolated home
/// resolves no org UUID, and the profile-network fallback that could invent one
/// is deferred in this port.
#[test]
fn teleport_refuses_a_missing_org_uuid_before_any_request() {
    let home = isolated_home();
    let probe = NoCallProbe::start();
    let output = isolated_command(home.path())
        .env("CLAUDE_CODE_OAUTH_TOKEN", "fixture-token")
        .env("CLAUDE_CODE_OAUTH_API_BASE_URL", probe.base_url.as_str())
        .args(["--teleport", "s_fixture"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {}\nstderr: {}",
        stdout_lossy(&output),
        stderr_lossy(&output)
    );
    assert!(
        stderr_lossy(&output)
            .contains("Unable to get organization UUID for constructing session URL"),
        "stderr: {}",
        stderr_lossy(&output)
    );
    assert!(
        stdout_lossy(&output).trim().is_empty(),
        "a refused teleport prints nothing on stdout: {}",
        stdout_lossy(&output)
    );
    assert_eq!(
        probe.connections(),
        0,
        "the gate must answer before the transport is handed a base: {} was opened",
        probe.base_url
    );
}

// ---------------------------------------------------------------------------
// Remaining external services: explicit seam-only disclosures
// ---------------------------------------------------------------------------
//
// OAuth refresh retry: there is none to mock. Both refresh entry points —
// `auth login --refresh-token` and the stored-credential refresh
// (`auth::refresh_stored_oauth`) — make exactly one 15 s token POST. A failure
// is surfaced (login) or turned into the provider's own 401 (stored path). The
// stored path's only second look is a *storage re-read* after a failed
// exchange, to adopt a token another process already rotated; that is race
// recovery, not a network retry, and no CLI verb exposes it, so a fourth arm
// here would assert nothing the wire can show.
// voice STT: there is no client to mock, only a negative to assert. `/voice`
// flips `voiceEnabled` and prints the gap sentence; the test above pins both and
// proves no socket is opened. There is no endpoint, payload or auth header to
// check because capture/STT (`src/commands/voice/voice.ts:57-112`) is unported —
// enabling the setting must not pretend otherwise.
//
// teleport: both halves of the credential gate are driven through the real
// binary — no bearer (`teleport_refuses_without_credentials_before_any_request`)
// and bearer-without-org-UUID
// (`teleport_refuses_a_missing_org_uuid_before_any_request`) — and both prove no
// socket is opened. The transport's own wire contract (a 401 costs exactly one
// request; the 15 s client bound trips) is wire-tested in `rust/teleport.rs`
// against loopback, next to the Files API uploader and the 2/4/8/16 s retry
// schedule; see the 暗雷 block above for why it cannot be driven from this
// target. Driving it end-to-end would need a real git repository, a session id
// and a base override that does not exist.
//
// remote MCP OAuth: `rust/mcp.rs` drives `OAuthFetch` against a loopback
// listener in-module (discovery, token exchange, refresh). Re-driving it from
// here would duplicate those assertions through a CLI surface that does not
// expose the MCP OAuth flow.
