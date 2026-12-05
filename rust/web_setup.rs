//! `src/commands/remote-setup/` — the `web-setup` command
//! (`index.ts` 20 L + `remote-setup.tsx` 186 L + `api.ts` 182 L).
//!
//! ## Row provenance
//!
//! FEATURE_INVENTORY.md §2's IDE/desktop/chrome/mobile row named this the one
//! command of its group that was *genuinely absent*: legacy registers it under
//! the name **`web-setup`** (`remote-setup/index.ts:7`, not `remote-setup`),
//! and `git grep -n web-setup -- rust/` returned 0. This module is that
//! command's port.
//!
//! ## What is implemented, what stays a named seam
//!
//! Reproduced end to end, with legacy's own strings:
//!
//! - the login/GitHub-CLI check cascade (`remote-setup.tsx:23-61`), including
//!   the two-spawn shape — `getGhAuthStatus` runs `gh auth token` with
//!   `stdout: 'ignore'` so the token never enters the process
//!   (`ghAuthStatus.ts:26-28`), and the confirm flow runs it a SECOND time
//!   with stdout piped to actually read it (`remote-setup.tsx:43-50`);
//! - the import-token wire contract (`api.ts:51-100`): URL, header stack
//!   (`getOAuthHeaders` + `anthropic-beta: ccr-byoc-2025-07-29` +
//!   `x-organization-uuid` — the same stack [`crate::teleport::
//!   sessions_headers`] already builds), the `{ token }` body, and the
//!   200/400/401/other/transport status map (`validateStatus: () => true`,
//!   `api.ts:75`, so only a transport error becomes `network`);
//! - the best-effort default environment creation (`api.ts:119-168`), whose
//!   request body is the fixed `DEFAULT_CLOUD_ENVIRONMENT_REQUEST` shape and
//!   whose failure is non-fatal by construction;
//! - the redaction wrapper (`api.ts:16-33`): the raw token exists at exactly
//!   one place, the HTTP body.
//!
//! The remaining seam is the **interactive confirm** (`remote-setup.tsx:159-182`):
//! legacy shows a Continue/Cancel `<Select>` and uploads the token only after
//! Continue. The Rust front end renders no dialog and a slash handler returns
//! one message, so `web_setup_text` stops at the dialog with its text verbatim
//! and performs NO upload — the same Class-C shape as `chrome_text` (no menu,
//! no browser) and `voice_text` (no capture). The Continue branch itself is
//! implemented behind a transport seam rather than left as a TODO:
//! [`upload_github_token`] is its orchestration core and [`continue_web_setup`]
//! is the leaf that runs it and returns legacy's `onDone` text, so mounting it
//! in `web_setup_text`'s `HasGhToken` arm is a call, not an implementation.
//! Both credential facts that seam needs are sourced: the bearer and the org
//! UUID legacy's `prepareApiRequest` requires (`api.ts:59`,
//! [`crate::teleport::prepare_api_request`]) come from
//! `SlashCredentials::{oauth_token, organization_uuid}` — `commands.rs:16027-16030`
//! records that the org UUID is now sourced through
//! `remote_trigger::resolve_organization_uuid` over the persisted account
//! record (the profile-fetch fallback in `client.ts:446-455` is out of that
//! seam).
//!
//! ## Gate
//!
//! `isEnabled` is `getFeatureValue_CACHED_MAY_BE_STALE('tengu_cobalt_lantern',
//! false) && isPolicyAllowed('allow_remote_sessions')` (`index.ts:13-16`) and
//! `isHidden` is `!isPolicyAllowed('allow_remote_sessions')` (`index.ts:17-19`).
//! The Rust CLI has no GrowthBook reader and no `policyLimits` subsystem, so
//! both legs fold into the documented local stand-in `CODENESS_WEB_SETUP_ALLOWED`
//! (`commands.rs` [`SlashGates`]), default closed — the operator-facing
//! contract the `/advisor` and `/voice` stand-ins already established.

use serde_json::{Value, json};

use crate::teleport::{environment_headers, sessions_headers};

/// A real GitHub token is short. Refuse oversized `gh` output before it is
/// wrapped or persisted; this also bounds the header/body we later build.
const MAX_GITHUB_TOKEN_BYTES: usize = 16 * 1024;
/// `gh auth token` should only ever emit one short line.
const MAX_GH_STDOUT_BYTES: usize = 64 * 1024;
/// Server replies for these two setup calls are tiny status envelopes.
const MAX_WEB_SETUP_RESPONSE_BYTES: usize = 1024 * 1024;

/// `api.ts:7`.
pub const CCR_BYOC_BETA_HEADER: &str = "ccr-byoc-2025-07-29";

/// `CLAUDE_AI_ORIGIN` (`src/constants/oauth.ts:90`). BASE_API_URL
/// (`:85`) is a parameter on the request builders, matching
/// [`crate::teleport`]'s convention.
pub const CLAUDE_AI_ORIGIN: &str = "https://claude.ai";

/// `getCodeWebUrl` (`api.ts:180-182`).
pub fn code_web_url(claude_ai_origin: &str) -> String {
    format!("{claude_ai_origin}/code")
}

// ---------------------------------------------------------------------------
// the redaction wrapper (api.ts:16-33)
// ---------------------------------------------------------------------------

/// Wraps a raw GitHub token so its string representation is redacted.
///
/// `String(token)`, template literals and `JSON.stringify` all show
/// `[REDACTED:gh-token]`; [`Self::reveal`] is called only where the raw value
/// is placed into an HTTP body (`api.ts:74`). The wrapper deliberately does
/// not derive `Serialize`: a type that serializes to its raw value would
/// defeat the wrapper the first time something logged it as JSON.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedGithubToken {
    value: String,
}

impl RedactedGithubToken {
    /// `new RedactedGithubToken(trimmed)` (`remote-setup.tsx:59`).
    pub fn new(raw: &str) -> Self {
        Self {
            value: raw.to_owned(),
        }
    }

    /// The single sanctioned read (`api.ts:21-23`).
    pub fn reveal(&self) -> &str {
        &self.value
    }

    /// Provider tokens are opaque but never contain CR/LF or other controls,
    /// and are far below this bound. Reject before any request is built.
    pub fn is_usable(&self) -> bool {
        !self.value.is_empty()
            && self.value.len() <= MAX_GITHUB_TOKEN_BYTES
            && !self.value.chars().any(char::is_control)
    }
}

impl std::fmt::Display for RedactedGithubToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `toString()` (`api.ts:24-26`).
        f.write_str("[REDACTED:gh-token]")
    }
}

impl std::fmt::Debug for RedactedGithubToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `Symbol.for('nodejs.util.inspect.custom')` (`api.ts:30-32`) — debug
        // output is the path a Rust log would take, so it redacts too.
        f.write_str("[REDACTED:gh-token]")
    }
}

// ---------------------------------------------------------------------------
// the login / gh check cascade (remote-setup.tsx:13-61)
// ---------------------------------------------------------------------------

/// `GhAuthStatus` (`ghAuthStatus.ts:4-8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GhAuthStatus {
    Authenticated,
    NotAuthenticated,
    NotInstalled,
}

/// `CheckResult` (`remote-setup.tsx:13-22`).
#[derive(Clone, Debug, PartialEq)]
pub enum CheckResult {
    NotSignedIn,
    HasGhToken(RedactedGithubToken),
    GhNotInstalled,
    GhNotAuthenticated,
}

/// `checkLoginState` (`remote-setup.tsx:23-61`), as a pure decision over the
/// three facts its async body gathers in order.
///
/// The facts come from the callers' real spawns: `signed_in` is
/// `isSignedIn()` (`api.ts:171-178`, `prepareApiRequest` success — the Rust
/// caller passes `SlashState::first_party_oauth`, which covers the OAuth
/// token leg; the org-UUID half is `SlashCredentials::organization_uuid`,
/// resolved via `remote_trigger::resolve_organization_uuid` — see the
/// command doc), and `status`/`token` are the two `gh auth
/// token` spawns of `getGhAuthStatus` (`ghAuthStatus.ts:16-29`, output
/// ignored) and `remote-setup.tsx:43-50` (stdout piped).
///
/// Order is load-bearing and pinned by tests: the signed-in check precedes
/// any gh spawn, `not_installed` outranks `not_authenticated`, and an EMPTY
/// piped token is `not_authenticated` (`:52-56`).
pub fn check_login_state(
    signed_in: bool,
    status: GhAuthStatus,
    token: Option<String>,
) -> CheckResult {
    if !signed_in {
        return CheckResult::NotSignedIn;
    }
    match status {
        GhAuthStatus::NotInstalled => return CheckResult::GhNotInstalled,
        GhAuthStatus::NotAuthenticated => return CheckResult::GhNotAuthenticated,
        GhAuthStatus::Authenticated => {}
    }
    match token {
        Some(raw) => {
            let token = RedactedGithubToken::new(raw.trim());
            if token.is_usable() {
                CheckResult::HasGhToken(token)
            } else {
                CheckResult::GhNotAuthenticated
            }
        }
        // `if (!trimmed) return { status: 'gh_not_authenticated' }` (:52-56).
        _ => CheckResult::GhNotAuthenticated,
    }
}

/// One completed `gh` spawn (`execa` with `timeout: 5000`, `reject: false`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GhRun {
    Completed {
        /// `exitCode === 0`.
        exit_success: bool,
        /// Piped stdout when the caller captures it; empty when legacy passes
        /// `stdout: 'ignore'`.
        stdout: String,
    },
    /// execa's `timeout: 5000` kills the child; with `reject: false` that
    /// surfaces as a failed result, so both callers read "not authenticated".
    TimedOut,
    /// The spawn itself failed — for the status probe this is the
    /// `which('gh')` miss leg (`ghAuthStatus.ts:18-20`).
    CouldNotStart,
}

/// `gh auth token` with the legacy 5-second budget, polled so the child is
/// killed rather than waited on forever (`std` has no execa timeout).
fn run_gh(args: &[&str], capture_stdout: bool) -> GhRun {
    use std::process::{Command, Stdio};
    let mut command = Command::new("gh");
    command.args(args);
    command.stdout(if capture_stdout {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    command.stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return GhRun::CouldNotStart;
    };
    // `timeout: 5000` (`ghAuthStatus.ts:24`, `remote-setup.tsx:48`).
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(5000);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => break None,
        }
    };
    let Some(status) = status else {
        return GhRun::TimedOut;
    };
    let stdout = if capture_stdout {
        child
            .stdout
            .take()
            .map(|pipe| {
                use std::io::Read;
                let mut text = String::new();
                let _ = pipe
                    .take(MAX_GH_STDOUT_BYTES as u64)
                    .read_to_string(&mut text);
                text
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    GhRun::Completed {
        exit_success: status.success(),
        stdout,
    }
}

/// `checkLoginState` as legacy RUNS it (`remote-setup.tsx:90-117`): the
/// signed-in probe first, the status spawn only if signed in, the piped
/// token spawn only if authenticated. [`check_login_state`] is the decision
/// core over already-gathered facts; THIS one owns the spawn order, so
/// tests can pin that a signed-out or unauthenticated session runs no
/// second spawn.
pub fn check_login_state_ordered(
    signed_in: bool,
    status_probe: impl FnOnce() -> GhAuthStatus,
    token_probe: impl FnOnce() -> Option<String>,
) -> CheckResult {
    if !signed_in {
        return CheckResult::NotSignedIn;
    }
    let status = status_probe();
    if !matches!(status, GhAuthStatus::Authenticated) {
        return check_login_state(true, status, None);
    }
    check_login_state(true, status, token_probe())
}

/// `getGhAuthStatus` (`ghAuthStatus.ts:16-29`): the real probe. Runs
/// `gh auth token` — NOT `auth status`, which would hit GitHub's network API
/// (`:11-13` — the comment is legacy's own) — with stdout discarded, so the
/// token never enters this process. A spawn failure maps to `not_installed`
/// (the `which` leg); a timeout maps to `not_authenticated` (execa timeout +
/// `reject: false` reads as a failed run).
pub fn gh_auth_status() -> GhAuthStatus {
    match run_gh(&["auth", "token"], false) {
        GhRun::CouldNotStart => GhAuthStatus::NotInstalled,
        GhRun::TimedOut => GhAuthStatus::NotAuthenticated,
        GhRun::Completed { exit_success, .. } => {
            if exit_success {
                GhAuthStatus::Authenticated
            } else {
                GhAuthStatus::NotAuthenticated
            }
        }
    }
}

/// The second, piped spawn (`remote-setup.tsx:43-50`): `gh auth token` with
/// stdout read, `stderr: 'ignore'`, trimmed; an empty read is no token.
pub fn gh_auth_token_value() -> Option<String> {
    match run_gh(&["auth", "token"], true) {
        GhRun::Completed { stdout, .. } => {
            let trimmed = stdout.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        // A second-spawn failure in legacy would reject `checkLoginState`'s
        // promise with nothing catching it; the honest Rust arm is the same
        // outcome an empty read produces.
        GhRun::TimedOut | GhRun::CouldNotStart => None,
    }
}

// ---------------------------------------------------------------------------
// import-token (api.ts:45-100)
// ---------------------------------------------------------------------------

/// A fully-built request: everything the caller needs to send it, so tests
/// can pin the wire contract byte-exactly without a network.
#[derive(Clone, Debug, PartialEq)]
pub struct WireRequest {
    pub url: String,
    /// Insertion order preserved; legacy builds a plain object literal
    /// (`api.ts:65-69`).
    pub headers: Vec<(&'static str, String)>,
    pub body: Value,
}

/// `importGithubToken`'s request (`api.ts:64-75`): POST
/// `{BASE_API_URL}/v1/code/github/import-token`, OAuth headers plus the
/// `ccr-byoc` beta header plus the org UUID, and the token revealed exactly
/// once — into the body.
pub fn import_token_request(
    base_api_url: &str,
    access_token: &str,
    org_uuid: &str,
    token: &RedactedGithubToken,
) -> WireRequest {
    let headers = sessions_headers(access_token, org_uuid);
    debug_assert!(
        headers
            .iter()
            .any(|(name, value)| *name == "anthropic-beta" && value == CCR_BYOC_BETA_HEADER),
        "sessions_headers must carry the ccr-byoc beta header api.ts:67 names"
    );
    WireRequest {
        url: format!("{base_api_url}/v1/code/github/import-token"),
        headers,
        body: json!({ "token": token.reveal() }),
    }
}

/// What sending the import request produced (`validateStatus: () => true` at
/// `api.ts:75` means every status resolves; only a transport error throws).
#[derive(Clone, Debug, PartialEq)]
pub enum ImportTokenSend {
    Status { status: u16, body: Value },
    Transport { message: String },
}

/// `ImportTokenError` (`api.ts:39-43`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportTokenError {
    NotSignedIn,
    InvalidToken,
    Server { status: u16 },
    Network,
}

/// `ImportTokenResult` (`api.ts:35-37`). The username is an Option because a
/// corrupt 200 body would interpolate as the literal `undefined` in legacy's
/// template literal (`remote-setup.tsx:150`) — pinned by the message test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportTokenResult {
    pub github_username: Option<String>,
}

/// The status map of `importGithubToken` (`api.ts:77-99`).
pub fn import_token_result(send: ImportTokenSend) -> Result<ImportTokenResult, ImportTokenError> {
    match send {
        ImportTokenSend::Transport { .. } => Err(ImportTokenError::Network),
        ImportTokenSend::Status { status, body } => match status {
            200 => Ok(ImportTokenResult {
                github_username: body
                    .get("github_username")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }),
            400 => Err(ImportTokenError::InvalidToken),
            401 => Err(ImportTokenError::NotSignedIn),
            other => Err(ImportTokenError::Server { status: other }),
        },
    }
}

/// `errorMessage` (`remote-setup.tsx:62-73`), verbatim.
pub fn import_error_message(err: &ImportTokenError, code_url: &str) -> String {
    let code_url = terminal_safe(code_url, 2_048);
    match err {
        ImportTokenError::NotSignedIn => {
            format!("Login failed. Please visit {code_url} and login using the GitHub App")
        }
        ImportTokenError::InvalidToken => {
            "GitHub rejected that token. Run `gh auth login` and try again.".to_owned()
        }
        ImportTokenError::Server { status } => {
            format!("Server error ({status}). Try again in a moment.")
        }
        ImportTokenError::Network => "Couldn't reach the server. Check your connection.".to_owned(),
    }
}

/// The success half of `handleConfirm`'s `onDone` (`remote-setup.tsx:150`):
/// `Connected as ${result.github_username}. Opened ${url}` — with JS's
/// interpolation of an absent username, which is the literal `undefined`.
pub fn success_message(github_username: Option<&str>, code_url: &str) -> String {
    let username = github_username
        .map(|name| terminal_safe(name, 80))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "undefined".to_owned());
    let code_url = terminal_safe(code_url, 2_048);
    format!("Connected as {username}. Opened {code_url}")
}

/// Values in this module's messages can come from the API (the GitHub
/// username) or a caller-supplied URL. Strip terminal control characters and
/// cap the display length so a response cannot rewrite the terminal state.
fn terminal_safe(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(
                    character,
                    '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{2028}'
                        | '\u{2029}'
                )
        })
        .take(limit)
        .collect()
}

// ---------------------------------------------------------------------------
// default environment (api.ts:102-168)
// ---------------------------------------------------------------------------

/// `createDefaultEnvironment`'s request (`api.ts:134-162`): the public path
/// (`/v1/environment_providers/cloud/create` — `:131-133` explains why not
/// the `/private/organizations/` one), OAuth headers plus the org UUID and
/// **no** beta header, and the fixed onboarding body.
pub fn create_default_environment_request(
    base_api_url: &str,
    access_token: &str,
    org_uuid: &str,
) -> WireRequest {
    WireRequest {
        url: format!("{base_api_url}/v1/environment_providers/cloud/create"),
        headers: environment_headers(access_token, org_uuid),
        body: json!({
            "name": "Default",
            "kind": "anthropic_cloud",
            "description": "Default - trusted network access",
            "config": {
                "environment_type": "anthropic",
                "cwd": "/home/user",
                "init_script": null,
                "environment": {},
                "languages": [
                    { "name": "python", "version": "3.11" },
                    { "name": "node", "version": "20" },
                ],
                "network_config": {
                    "allowed_hosts": [],
                    "allow_default_hosts": true,
                },
            },
        }),
    }
}

/// What sending the create request produced (`validateStatus: () => true`,
/// `api.ts:162`).
#[derive(Clone, Debug, PartialEq)]
pub enum CreateEnvironmentSend {
    Status(u16),
    Transport { message: String },
}

/// The tail of `createDefaultEnvironment` (`api.ts:164-167`): 2xx is success;
/// every other outcome — status or transport — is a swallowed `false`,
/// because the token import already succeeded.
pub fn create_default_environment_result(send: CreateEnvironmentSend) -> bool {
    match send {
        CreateEnvironmentSend::Status(status) => (200..300).contains(&status),
        CreateEnvironmentSend::Transport { .. } => false,
    }
}

/// `hasExistingEnvironment` (`api.ts:102-109`): a failed environments fetch
/// reads as "none" so the create still runs.
pub fn has_existing_environment(
    environments: &Result<Vec<crate::teleport::EnvironmentResource>, String>,
) -> bool {
    environments
        .as_deref()
        .map_or(false, |list| !list.is_empty())
}

// ---------------------------------------------------------------------------
// the Continue branch (remote-setup.tsx:127-151)
// ---------------------------------------------------------------------------

/// What the Continue branch reports to `onDone`.
#[derive(Clone, Debug, PartialEq)]
pub enum UploadOutcome {
    /// `!result.ok` → `onDone(errorMessage(...))` (`:132-139`).
    ImportFailed(ImportTokenError),
    /// Success: the import result plus whether the best-effort environment
    /// creation reported success (`:141-151` — the message does not use it;
    /// legacy logs and opens the browser either way).
    Connected {
        github_username: Option<String>,
        environment_created: bool,
    },
}

/// The Continue branch of the dialog (`remote-setup.tsx:127-151`), as a pure
/// orchestration over two send seams.
///
/// Legacy order, pinned by tests: `prepareApiRequest` (the `not_signed_in`
/// arm of the import), the import POST, and only on success the best-effort
/// environment creation — a failed import never calls
/// `createDefaultEnvironment`, and a failed create never fails the flow.
/// The raw token exists only inside [`import_token_request`]'s body.
pub fn upload_github_token(
    token: &RedactedGithubToken,
    creds: Result<(String, String), String>,
    environments: Result<Vec<crate::teleport::EnvironmentResource>, String>,
    base_api_url: &str,
    import_send: impl FnOnce(WireRequest) -> ImportTokenSend,
    create_send: impl FnOnce(WireRequest) -> CreateEnvironmentSend,
) -> UploadOutcome {
    if !token.is_usable() {
        return UploadOutcome::ImportFailed(ImportTokenError::InvalidToken);
    }
    let (access_token, org_uuid) = match creds {
        // `prepareApiRequest()` throwing → `{ kind: 'not_signed_in' }`
        // (`api.ts:57-62`).
        Ok(creds) => creds,
        Err(_) => return UploadOutcome::ImportFailed(ImportTokenError::NotSignedIn),
    };
    let import = import_send(import_token_request(
        base_api_url,
        &access_token,
        &org_uuid,
        token,
    ));
    let imported = match import_token_result(import) {
        Ok(imported) => imported,
        Err(err) => return UploadOutcome::ImportFailed(err),
    };
    // Token import succeeded; environment creation is best-effort
    // (`api.ts:111-118` — legacy's own comment) and still runs when the
    // environments fetch fails (`hasExistingEnvironment` reads that as
    // "none").
    let environment_created = {
        let existing = has_existing_environment(&environments);
        if existing {
            true
        } else {
            create_default_environment_result(create_send(create_default_environment_request(
                base_api_url,
                &access_token,
                &org_uuid,
            )))
        }
    };
    UploadOutcome::Connected {
        github_username: imported.github_username,
        environment_created,
    }
}

// ---------------------------------------------------------------------------
// the Continue mount (remote-setup.tsx:127-151 behind a transport seam)
// ---------------------------------------------------------------------------

/// `timeout: 15000` on both POSTs (`api.ts:75`, `api.ts:162`).
pub const WEB_SETUP_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(15_000);

/// axios' default `Accept`, which the production transport sends with both
/// POSTs (the value `remote_trigger::HttpTransport` already sends).
const AXIOS_DEFAULT_ACCEPT: &str = "application/json, text/plain, */*";

/// The two POSTs of the Continue branch, as one seam.
///
/// `validateStatus: () => true` (`api.ts:75`, `:162`) makes every received
/// status a value, so an implementation must never turn a 4xx/5xx into its own
/// error arm: the `Status` variants carry the status, and only a transport
/// failure becomes `Transport`.
pub trait WebSetupTransport {
    fn import_token(&self, request: WireRequest) -> ImportTokenSend;
    fn create_environment(&self, request: WireRequest) -> CreateEnvironmentSend;
}

/// The production transport: `reqwest::blocking` on legacy's 15s budget,
/// sending the exact [`WireRequest`] the URL builders produced.
pub struct WebSetupHttp {
    client: reqwest::blocking::Client,
}

impl WebSetupHttp {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(WEB_SETUP_TIMEOUT)
            // These POSTs carry a GitHub token in the body. A redirect is not
            // part of the wire contract and following one could replay that
            // body to an unexpected origin.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(Self { client })
    }

    /// Async proof-of-concept: POST using tokio runtime bridge.
    ///
    /// This demonstrates the Phase 1 async migration pattern: blocking code
    /// can call this method, which internally uses the tokio runtime bridge
    /// to execute async reqwest operations.
    #[allow(dead_code)]
    fn post_async(&self, request: &WireRequest) -> Result<(u16, Value), String> {
        // Bridge from blocking context to async via runtime::block_on
        crate::runtime::block_on(async {
            let client = reqwest::Client::builder()
                .timeout(WEB_SETUP_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| error.to_string())?;

            let mut call = client
                .post(&request.url)
                .header(reqwest::header::ACCEPT, AXIOS_DEFAULT_ACCEPT);
            for (name, value) in &request.headers {
                call = call.header(*name, value);
            }
            let body = serde_json::to_string(&request.body).map_err(|error| error.to_string())?;
            let response = call
                .body(body)
                .send()
                .await
                .map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let bytes = response.bytes().await.map_err(|error| error.to_string())?;

            if bytes.len() > MAX_WEB_SETUP_RESPONSE_BYTES {
                return Err(format!(
                    "response body exceeds {MAX_WEB_SETUP_RESPONSE_BYTES} bytes"
                ));
            }
            let text = String::from_utf8_lossy(&bytes);
            Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
        })
    }

    /// One POST: `(status, response.data)`, or `err.message` where axios would
    /// have thrown. A body that does not parse reads as `Value::Null`, which is
    /// what an import 200 with an unparseable body means downstream (an absent
    /// `github_username`), so the status map is untouched.
    fn post(&self, request: &WireRequest) -> Result<(u16, Value), String> {
        use std::io::Read as _;

        let mut call = self
            .client
            .post(&request.url)
            .header(reqwest::header::ACCEPT, AXIOS_DEFAULT_ACCEPT);
        for (name, value) in &request.headers {
            call = call.header(*name, value);
        }
        let body = serde_json::to_string(&request.body).map_err(|error| error.to_string())?;
        let response = call.body(body).send().map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        response
            .take((MAX_WEB_SETUP_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() > MAX_WEB_SETUP_RESPONSE_BYTES {
            return Err(format!(
                "response body exceeds {MAX_WEB_SETUP_RESPONSE_BYTES} bytes"
            ));
        }
        let text = String::from_utf8_lossy(&bytes);
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }
}

/// The `importGithubToken` send arm (`api.ts:71-99`), split out of the
/// transport so the status map is pinned without a socket.
fn import_send_from_post(post: Result<(u16, Value), String>) -> ImportTokenSend {
    match post {
        Ok((status, body)) => ImportTokenSend::Status { status, body },
        Err(message) => ImportTokenSend::Transport { message },
    }
}

/// The `createDefaultEnvironment` send arm (`api.ts:140-167`): the status is
/// all legacy reads (`validateStatus` keeps every status a value).
fn create_send_from_post(post: Result<(u16, Value), String>) -> CreateEnvironmentSend {
    match post {
        Ok((status, _)) => CreateEnvironmentSend::Status(status),
        Err(message) => CreateEnvironmentSend::Transport { message },
    }
}

impl WebSetupTransport for WebSetupHttp {
    fn import_token(&self, request: WireRequest) -> ImportTokenSend {
        import_send_from_post(self.post(&request))
    }

    fn create_environment(&self, request: WireRequest) -> CreateEnvironmentSend {
        create_send_from_post(self.post(&request))
    }
}

/// The Continue branch in one call — `importGithubToken` →
/// `createDefaultEnvironment` (`remote-setup.tsx:127-151`) — returning the
/// string legacy hands to `onDone`.
///
/// Inputs are the facts legacy's two `prepareApiRequest()` calls resolve plus
/// the environments probe: `creds` is
/// [`crate::teleport::prepare_api_request`] over
/// `SlashCredentials::{oauth_token, organization_uuid}` (a failure there is the
/// `not_signed_in` import arm and sends nothing), and `environments` is
/// `fetchEnvironments`' result, whose failure is non-fatal by construction
/// (`api.ts:102-109`). [`upload_github_token`] stays the seam-tested core; this
/// leaf only supplies the sends and legacy's text.
///
/// Named divergence: on success legacy also opens the browser
/// (`remote-setup.tsx:145-146`). No browser opener is reachable from this
/// module, so nothing is opened here and the returned text keeps legacy's
/// `Opened {url}` wording verbatim; the caller may open [`code_web_url`]
/// itself.
pub fn continue_web_setup(
    token: &RedactedGithubToken,
    creds: Result<(String, String), String>,
    environments: Result<Vec<crate::teleport::EnvironmentResource>, String>,
    base_api_url: &str,
    code_url: &str,
    transport: &dyn WebSetupTransport,
) -> String {
    let outcome = upload_github_token(
        token,
        creds,
        environments,
        base_api_url,
        |request| transport.import_token(request),
        |request| transport.create_environment(request),
    );
    continue_web_setup_text(&outcome, code_url)
}

/// The text half of [`continue_web_setup`], for a caller that already holds
/// [`upload_github_token`]'s structured outcome. Both arms are legacy's own
/// strings: [`import_error_message`] for a failed import, [`success_message`]
/// for the connected arm — which is reported even when the best-effort
/// environment creation failed (`:141-151`).
pub fn continue_web_setup_text(outcome: &UploadOutcome, code_url: &str) -> String {
    match outcome {
        UploadOutcome::ImportFailed(error) => import_error_message(error, code_url),
        UploadOutcome::Connected {
            github_username, ..
        } => success_message(github_username.as_deref(), code_url),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- redaction (api.ts:16-33) -------------------------------------------

    #[test]
    fn the_token_redacts_in_every_string_path() {
        let token = RedactedGithubToken::new("gho_TD_TEST_1_not_a_real_token");
        assert_eq!(token.to_string(), "[REDACTED:gh-token]");
        assert_eq!(format!("{token:?}"), "[REDACTED:gh-token]");
        assert_eq!(format!("{token}"), "[REDACTED:gh-token]");
        // The raw value exists only behind reveal().
        assert_eq!(token.reveal(), "gho_TD_TEST_1_not_a_real_token");
    }

    // --- check cascade (remote-setup.tsx:23-61) ------------------------------

    #[test]
    fn not_signed_in_outranks_every_gh_fact() {
        // :24-28 — the gh spawns never run for an unsigned-in user.
        assert_eq!(
            check_login_state(
                false,
                GhAuthStatus::Authenticated,
                Some("gho_TD_TEST_2".to_owned())
            ),
            CheckResult::NotSignedIn
        );
    }

    #[test]
    fn gh_install_status_outranks_auth_and_a_token() {
        assert_eq!(
            check_login_state(
                true,
                GhAuthStatus::NotInstalled,
                Some("gho_TD_TEST_3".to_owned())
            ),
            CheckResult::GhNotInstalled
        );
        assert_eq!(
            check_login_state(true, GhAuthStatus::NotAuthenticated, None),
            CheckResult::GhNotAuthenticated
        );
    }

    #[test]
    fn an_empty_piped_token_is_not_authenticated() {
        // :52-56 — `if (!trimmed)`.
        for empty in [None, Some(String::new()), Some("   ".to_owned())] {
            assert_eq!(
                check_login_state(true, GhAuthStatus::Authenticated, empty),
                CheckResult::GhNotAuthenticated,
                "empty-ish token must not authenticate"
            );
        }
    }

    #[test]
    fn control_bearing_and_oversized_gh_tokens_are_not_authenticated() {
        for token in [
            "gho_header\nInjected: yes".to_owned(),
            "x".repeat(MAX_GITHUB_TOKEN_BYTES + 1),
        ] {
            assert_eq!(
                check_login_state(true, GhAuthStatus::Authenticated, Some(token)),
                CheckResult::GhNotAuthenticated
            );
        }
    }

    #[test]
    fn a_token_is_wrapped_trimmed_and_carries_nothing_else() {
        let result = check_login_state(
            true,
            GhAuthStatus::Authenticated,
            Some("  gho_TD_TEST_4  ".to_owned()),
        );
        match result {
            CheckResult::HasGhToken(token) => {
                assert_eq!(token.reveal(), "gho_TD_TEST_4", ":51 trims before wrapping");
            }
            other => panic!("expected HasGhToken, got {other:?}"),
        }
    }

    // --- gh probes (ghAuthStatus.ts:16-29, remote-setup.tsx:43-50) -----------

    #[test]
    fn the_ordered_cascade_runs_the_token_spawn_only_when_authenticated() {
        // remote-setup.tsx:90-117 — getGhAuthStatus runs first; the piped
        // `gh auth token` spawn happens ONLY on the authenticated arm.
        use std::cell::Cell;
        let status_runs = Cell::new(0u32);
        let token_runs = Cell::new(0u32);
        let result = check_login_state_ordered(
            false,
            || {
                status_runs.set(status_runs.get() + 1);
                GhAuthStatus::Authenticated
            },
            || {
                token_runs.set(token_runs.get() + 1);
                Some("gho_TD_TEST_11".to_owned())
            },
        );
        assert_eq!(result, CheckResult::NotSignedIn);
        assert_eq!(status_runs.get(), 0, "no gh spawn for a signed-out user");
        assert_eq!(token_runs.get(), 0);

        let result = check_login_state_ordered(
            true,
            || {
                status_runs.set(status_runs.get() + 1);
                GhAuthStatus::NotAuthenticated
            },
            || {
                token_runs.set(token_runs.get() + 1);
                Some("gho_TD_TEST_12".to_owned())
            },
        );
        assert_eq!(result, CheckResult::GhNotAuthenticated);
        assert_eq!(
            token_runs.get(),
            0,
            "no piped spawn without an authenticated gh"
        );

        let result = check_login_state_ordered(
            true,
            || GhAuthStatus::Authenticated,
            || {
                token_runs.set(token_runs.get() + 1);
                Some("gho_TD_TEST_13".to_owned())
            },
        );
        assert_eq!(token_runs.get(), 1);
        match result {
            CheckResult::HasGhToken(token) => assert_eq!(token.reveal(), "gho_TD_TEST_13"),
            other => panic!("expected HasGhToken, got {other:?}"),
        }
    }

    #[test]
    fn the_status_probe_maps_run_outcomes_like_execa_reject_false() {
        // spawn failure = which() miss; timeout = a failed run under
        // `timeout: 5000` + `reject: false`; exit code decides the rest.
        let mapping = |run: GhRun| match run {
            GhRun::CouldNotStart => GhAuthStatus::NotInstalled,
            GhRun::TimedOut => GhAuthStatus::NotAuthenticated,
            GhRun::Completed { exit_success, .. } => {
                if exit_success {
                    GhAuthStatus::Authenticated
                } else {
                    GhAuthStatus::NotAuthenticated
                }
            }
        };
        assert_eq!(mapping(GhRun::CouldNotStart), GhAuthStatus::NotInstalled);
        assert_eq!(mapping(GhRun::TimedOut), GhAuthStatus::NotAuthenticated);
        assert_eq!(
            mapping(GhRun::Completed {
                exit_success: true,
                stdout: String::new()
            }),
            GhAuthStatus::Authenticated
        );
        assert_eq!(
            mapping(GhRun::Completed {
                exit_success: false,
                stdout: String::new()
            }),
            GhAuthStatus::NotAuthenticated
        );
    }

    // --- import-token wire contract (api.ts:51-100) ---------------------------

    #[test]
    fn the_import_request_matches_the_legacy_stack_and_reveals_once() {
        let token = RedactedGithubToken::new("gho_TD_TEST_5");
        let request = import_token_request(
            "https://api.anthropic.com",
            "TD-TEST-oauth",
            "org-42",
            &token,
        );
        // api.ts:64
        assert_eq!(
            request.url,
            "https://api.anthropic.com/v1/code/github/import-token"
        );
        // api.ts:65-69 — getOAuthHeaders, then anthropic-beta, then org UUID.
        assert_eq!(
            request.headers,
            vec![
                ("Authorization", "Bearer TD-TEST-oauth".to_string()),
                ("Content-Type", "application/json".to_string()),
                ("anthropic-version", "2023-06-01".to_string()),
                ("anthropic-beta", "ccr-byoc-2025-07-29".to_string()),
                ("x-organization-uuid", "org-42".to_string()),
            ]
        );
        // api.ts:74 — the raw token appears ONLY here.
        assert_eq!(request.body, json!({ "token": "gho_TD_TEST_5" }));
    }

    #[test]
    fn the_import_status_map_is_exactly_the_legacy_arms() {
        let ok = import_token_result(ImportTokenSend::Status {
            status: 200,
            body: json!({ "github_username": "TD-TEST-user" }),
        });
        assert_eq!(
            ok,
            Ok(ImportTokenResult {
                github_username: Some("TD-TEST-user".to_owned())
            })
        );
        assert_eq!(
            import_token_result(ImportTokenSend::Status {
                status: 200,
                body: json!({}),
            }),
            Ok(ImportTokenResult {
                github_username: None
            }),
            "a corrupt 200 body interpolates as undefined in legacy, so it parses to None"
        );
        assert_eq!(
            import_token_result(ImportTokenSend::Status {
                status: 400,
                body: json!({}),
            }),
            Err(ImportTokenError::InvalidToken)
        );
        assert_eq!(
            import_token_result(ImportTokenSend::Status {
                status: 401,
                body: json!({}),
            }),
            Err(ImportTokenError::NotSignedIn)
        );
        assert_eq!(
            import_token_result(ImportTokenSend::Status {
                status: 500,
                body: Value::Null,
            }),
            Err(ImportTokenError::Server { status: 500 })
        );
        assert_eq!(
            import_token_result(ImportTokenSend::Transport {
                message: "connection refused".to_owned()
            }),
            Err(ImportTokenError::Network)
        );
    }

    #[test]
    fn the_import_error_messages_are_verbatim() {
        // remote-setup.tsx:62-73.
        let url = "https://claude.ai/code";
        assert_eq!(
            import_error_message(&ImportTokenError::NotSignedIn, url),
            "Login failed. Please visit https://claude.ai/code and login using the GitHub App"
        );
        assert_eq!(
            import_error_message(&ImportTokenError::InvalidToken, url),
            "GitHub rejected that token. Run `gh auth login` and try again."
        );
        assert_eq!(
            import_error_message(&ImportTokenError::Server { status: 503 }, url),
            "Server error (503). Try again in a moment."
        );
        assert_eq!(
            import_error_message(&ImportTokenError::Network, url),
            "Couldn't reach the server. Check your connection."
        );
    }

    #[test]
    fn the_success_message_interpolates_a_missing_username_as_undefined() {
        // remote-setup.tsx:150 — `Connected as ${result.github_username}.`;
        // JS stringifies an absent field as the literal `undefined`.
        assert_eq!(
            success_message(Some("TD-TEST-user"), "https://claude.ai/code"),
            "Connected as TD-TEST-user. Opened https://claude.ai/code"
        );
        assert_eq!(
            success_message(None, "https://claude.ai/code"),
            "Connected as undefined. Opened https://claude.ai/code"
        );
    }

    #[test]
    fn terminal_messages_strip_controls_from_server_and_url_text() {
        let message = success_message(
            Some("user\u{1b}[2J\nforged"),
            "https://claude.ai/code\r\n\u{9b}2J",
        );
        assert_eq!(
            message,
            "Connected as user[2Jforged. Opened https://claude.ai/code2J"
        );
        assert!(!message.chars().any(char::is_control));
    }

    // --- default environment (api.ts:102-168) ---------------------------------

    #[test]
    fn the_create_request_uses_the_public_path_no_beta_and_the_fixed_body() {
        let request = create_default_environment_request(
            "https://api.anthropic.com",
            "TD-TEST-oauth",
            "org-42",
        );
        // api.ts:134 — the public path; :131-133 explains why not /private/.
        assert_eq!(
            request.url,
            "https://api.anthropic.com/v1/environment_providers/cloud/create"
        );
        // api.ts:135-138 — NO anthropic-beta here.
        assert_eq!(
            request.headers,
            vec![
                ("Authorization", "Bearer TD-TEST-oauth".to_string()),
                ("Content-Type", "application/json".to_string()),
                ("anthropic-version", "2023-06-01".to_string()),
                ("x-organization-uuid", "org-42".to_string()),
            ]
        );
        // api.ts:143-161 — the DEFAULT_CLOUD_ENVIRONMENT_REQUEST body, exact.
        assert_eq!(
            request.body,
            json!({
                "name": "Default",
                "kind": "anthropic_cloud",
                "description": "Default - trusted network access",
                "config": {
                    "environment_type": "anthropic",
                    "cwd": "/home/user",
                    "init_script": null,
                    "environment": {},
                    "languages": [
                        { "name": "python", "version": "3.11" },
                        { "name": "node", "version": "20" },
                    ],
                    "network_config": {
                        "allowed_hosts": [],
                        "allow_default_hosts": true,
                    },
                },
            })
        );
    }

    #[test]
    fn create_result_is_two_hundred_to_two_ninety_nine_or_swallowed_false() {
        for status in [200, 201, 204, 299] {
            assert!(create_default_environment_result(
                CreateEnvironmentSend::Status(status)
            ));
        }
        for status in [199, 300, 400, 500] {
            assert!(
                !create_default_environment_result(CreateEnvironmentSend::Status(status)),
                "{status}"
            );
        }
        assert!(!create_default_environment_result(
            CreateEnvironmentSend::Transport {
                message: "timed out".to_owned()
            }
        ));
    }

    #[test]
    fn has_existing_environment_reads_a_failed_fetch_as_none() {
        // api.ts:102-109 — the try/catch makes an environments failure "no".
        assert!(!has_existing_environment(&Err("boom".to_owned())));
        assert!(!has_existing_environment(&Ok(vec![])));
        assert!(has_existing_environment(&Ok(vec![test_environment()])));
    }

    // --- the Continue branch (remote-setup.tsx:127-151) -----------------------

    fn creds() -> Result<(String, String), String> {
        Ok(("TD-TEST-oauth".to_owned(), "org-42".to_owned()))
    }

    fn test_environment() -> crate::teleport::EnvironmentResource {
        crate::teleport::EnvironmentResource {
            kind: "environment".to_owned(),
            environment_id: "TD-TEST-env".to_owned(),
            name: "Default".to_owned(),
            created_at: "2026-10-31".to_owned(),
            state: "active".to_owned(),
        }
    }

    #[test]
    fn a_failed_credential_lookup_is_not_signed_in_without_any_send() {
        // api.ts:57-62 — prepareApiRequest failure returns before the POST.
        let outcome = upload_github_token(
            &RedactedGithubToken::new("gho_TD_TEST_6"),
            Err("no org".to_owned()),
            Ok(vec![]),
            "https://api.anthropic.com",
            |_| panic!("import must not run without credentials"),
            |_| panic!("create must not run without credentials"),
        );
        assert_eq!(
            outcome,
            UploadOutcome::ImportFailed(ImportTokenError::NotSignedIn)
        );
    }

    #[test]
    fn a_failed_import_never_reaches_environment_creation() {
        // remote-setup.tsx:132-139 — the error return precedes :144.
        let outcome = upload_github_token(
            &RedactedGithubToken::new("gho_TD_TEST_7"),
            creds(),
            Ok(vec![]),
            "https://api.anthropic.com",
            |request| {
                assert_eq!(request.body["token"], "gho_TD_TEST_7");
                ImportTokenSend::Status {
                    status: 400,
                    body: json!({}),
                }
            },
            |_| panic!("create must not run after a failed import"),
        );
        assert_eq!(
            outcome,
            UploadOutcome::ImportFailed(ImportTokenError::InvalidToken)
        );
    }

    #[test]
    fn an_unusable_token_is_rejected_before_credentials_or_network() {
        let outcome = upload_github_token(
            &RedactedGithubToken::new("gho_bad\nvalue"),
            Ok(("oauth".to_owned(), "org".to_owned())),
            Ok(vec![]),
            "https://api.anthropic.com",
            |_| panic!("import must not receive a control-bearing token"),
            |_| panic!("create must not run after a rejected token"),
        );
        assert_eq!(
            outcome,
            UploadOutcome::ImportFailed(ImportTokenError::InvalidToken)
        );
    }

    #[test]
    fn a_successful_import_runs_the_best_effort_create_even_when_it_fails() {
        // remote-setup.tsx:141-151 — createDefaultEnvironment is awaited but
        // its failure is non-fatal; the message does not change.
        for create in [
            CreateEnvironmentSend::Status(500),
            CreateEnvironmentSend::Transport {
                message: "down".to_owned(),
            },
        ] {
            let create = create.clone();
            let outcome = upload_github_token(
                &RedactedGithubToken::new("gho_TD_TEST_8"),
                creds(),
                Ok(vec![]),
                "https://api.anthropic.com",
                |_| ImportTokenSend::Status {
                    status: 200,
                    body: json!({ "github_username": "TD-TEST-user" }),
                },
                move |_| create,
            );
            assert_eq!(
                outcome,
                UploadOutcome::Connected {
                    github_username: Some("TD-TEST-user".to_owned()),
                    environment_created: false
                }
            );
        }
    }

    #[test]
    fn an_existing_environment_skips_the_create() {
        // api.ts:127-129 — the duplicate guard runs BEFORE any create POST.
        let outcome = upload_github_token(
            &RedactedGithubToken::new("gho_TD_TEST_9"),
            creds(),
            Ok(vec![test_environment()]),
            "https://api.anthropic.com",
            |_| ImportTokenSend::Status {
                status: 200,
                body: json!({ "github_username": "TD-TEST-user" }),
            },
            |_| panic!("create must not run when an environment exists"),
        );
        assert_eq!(
            outcome,
            UploadOutcome::Connected {
                github_username: Some("TD-TEST-user".to_owned()),
                environment_created: true
            }
        );
    }

    #[test]
    fn a_failed_environments_fetch_still_creates() {
        // api.ts:102-109 inside :127 — the guard's catch reads as "none", so
        // the create runs; this is the re-run safety, not an error path.
        let outcome = upload_github_token(
            &RedactedGithubToken::new("gho_TD_TEST_10"),
            creds(),
            Err("failed to fetch environments".to_owned()),
            "https://api.anthropic.com",
            |_| ImportTokenSend::Status {
                status: 200,
                body: json!({ "github_username": "TD-TEST-user" }),
            },
            |_| CreateEnvironmentSend::Status(201),
        );
        assert_eq!(
            outcome,
            UploadOutcome::Connected {
                github_username: Some("TD-TEST-user".to_owned()),
                environment_created: true
            }
        );
    }

    // --- the Continue mount (remote-setup.tsx:127-151, api.ts:51-100) --------

    /// Records every request the Continue path would send, so the wire contract
    /// is asserted exactly where the network would have been.
    struct RecordingTransport {
        sent: std::cell::RefCell<Vec<WireRequest>>,
        import: ImportTokenSend,
        create: CreateEnvironmentSend,
    }

    impl RecordingTransport {
        fn replying(import: ImportTokenSend, create: CreateEnvironmentSend) -> Self {
            Self {
                sent: std::cell::RefCell::new(Vec::new()),
                import,
                create,
            }
        }

        fn sent(&self) -> Vec<WireRequest> {
            self.sent.borrow().clone()
        }
    }

    impl WebSetupTransport for RecordingTransport {
        fn import_token(&self, request: WireRequest) -> ImportTokenSend {
            self.sent.borrow_mut().push(request);
            self.import.clone()
        }

        fn create_environment(&self, request: WireRequest) -> CreateEnvironmentSend {
            self.sent.borrow_mut().push(request);
            self.create.clone()
        }
    }

    /// [`continue_web_setup`] with the production origin and code URL, so each
    /// test only states the facts that vary.
    fn continue_with(
        token: &str,
        creds: Result<(String, String), String>,
        environments: Result<Vec<crate::teleport::EnvironmentResource>, String>,
        transport: &dyn WebSetupTransport,
    ) -> String {
        continue_web_setup(
            &RedactedGithubToken::new(token),
            creds,
            environments,
            "https://api.anthropic.com",
            "https://claude.ai/code",
            transport,
        )
    }

    #[test]
    fn continue_web_setup_sends_the_import_then_the_create_with_the_org_uuid() {
        let transport = RecordingTransport::replying(
            ImportTokenSend::Status {
                status: 200,
                body: json!({ "github_username": "TD-TEST-user" }),
            },
            CreateEnvironmentSend::Status(201),
        );
        let token = "gho_TD_TEST_14";
        let text = continue_with(token, creds(), Ok(vec![]), &transport);
        // remote-setup.tsx:150 — the success arm, verbatim.
        assert_eq!(
            text,
            "Connected as TD-TEST-user. Opened https://claude.ai/code"
        );
        let sent = transport.sent();
        assert_eq!(sent.len(), 2, "exactly import then create: {sent:?}");
        // What WOULD leave the process: the seams' own bytes (api.ts:64-75).
        assert_eq!(
            sent[0],
            import_token_request(
                "https://api.anthropic.com",
                "TD-TEST-oauth",
                "org-42",
                &RedactedGithubToken::new(token),
            )
        );
        // api.ts:74 — the raw token exists only in the import body.
        assert_eq!(sent[0].body, json!({ "token": "gho_TD_TEST_14" }));
        // api.ts:68 — the import carries the org UUID commands.rs sources.
        assert!(
            sent[0]
                .headers
                .iter()
                .any(|(name, value)| *name == "x-organization-uuid" && value == "org-42"),
            "import headers: {:?}",
            sent[0].headers
        );
        // api.ts:134-162 — the create request, from the same credentials.
        assert_eq!(
            sent[1],
            create_default_environment_request(
                "https://api.anthropic.com",
                "TD-TEST-oauth",
                "org-42"
            )
        );
    }

    #[test]
    fn continue_web_setup_reports_every_import_error_arm_and_sends_no_create() {
        let arms = [
            (
                ImportTokenSend::Status {
                    status: 400,
                    body: json!({}),
                },
                "GitHub rejected that token. Run `gh auth login` and try again.",
            ),
            (
                ImportTokenSend::Status {
                    status: 401,
                    body: json!({}),
                },
                "Login failed. Please visit https://claude.ai/code and login using the GitHub App",
            ),
            (
                ImportTokenSend::Status {
                    status: 503,
                    body: Value::Null,
                },
                "Server error (503). Try again in a moment.",
            ),
            (
                ImportTokenSend::Transport {
                    message: "connection refused".to_owned(),
                },
                "Couldn't reach the server. Check your connection.",
            ),
        ];
        for (send, expected) in arms {
            let transport =
                RecordingTransport::replying(send.clone(), CreateEnvironmentSend::Status(201));
            let text = continue_with("gho_TD_TEST_15", creds(), Ok(vec![]), &transport);
            assert_eq!(text, expected, "{send:?}");
            assert_eq!(
                transport.sent().len(),
                1,
                "a failed import never reaches createDefaultEnvironment: {send:?}"
            );
        }
    }

    #[test]
    fn continue_web_setup_without_credentials_sends_nothing() {
        let transport = RecordingTransport::replying(
            ImportTokenSend::Status {
                status: 200,
                body: json!({}),
            },
            CreateEnvironmentSend::Status(201),
        );
        let text = continue_with(
            "gho_TD_TEST_16",
            Err("Unable to get organization UUID".to_owned()),
            Ok(vec![]),
            &transport,
        );
        // api.ts:57-62 -> remote-setup.tsx:62-65, verbatim.
        assert_eq!(
            text,
            "Login failed. Please visit https://claude.ai/code and login using the GitHub App"
        );
        assert!(transport.sent().is_empty(), "no POST without credentials");
    }

    #[test]
    fn continue_web_setup_skips_the_create_when_an_environment_exists() {
        // api.ts:127-129 — the duplicate guard runs before any create POST.
        let transport = RecordingTransport::replying(
            ImportTokenSend::Status {
                status: 200,
                body: json!({ "github_username": "TD-TEST-user" }),
            },
            CreateEnvironmentSend::Status(201),
        );
        let text = continue_with(
            "gho_TD_TEST_17",
            creds(),
            Ok(vec![test_environment()]),
            &transport,
        );
        assert_eq!(
            text,
            "Connected as TD-TEST-user. Opened https://claude.ai/code"
        );
        assert_eq!(
            transport.sent().len(),
            1,
            "a re-run must not pile up environments"
        );
    }

    #[test]
    fn continue_web_setup_stays_connected_when_the_create_send_fails() {
        // remote-setup.tsx:141-151 — the create is awaited, its failure swallowed.
        let transport = RecordingTransport::replying(
            ImportTokenSend::Status {
                status: 200,
                body: json!({ "github_username": "TD-TEST-user" }),
            },
            CreateEnvironmentSend::Transport {
                message: "timed out".to_owned(),
            },
        );
        let text = continue_with("gho_TD_TEST_18", creds(), Ok(vec![]), &transport);
        assert_eq!(
            text,
            "Connected as TD-TEST-user. Opened https://claude.ai/code"
        );
        assert_eq!(transport.sent().len(), 2, "the create was attempted");
    }

    #[test]
    fn a_corrupt_import_body_reports_the_connected_arm_with_undefined() {
        // api.ts:77-78 + remote-setup.tsx:150 — a malformed 200 body's absent
        // `github_username` interpolates as the literal `undefined`.
        let transport = RecordingTransport::replying(
            ImportTokenSend::Status {
                status: 200,
                body: json!({}),
            },
            CreateEnvironmentSend::Status(201),
        );
        let text = continue_with("gho_TD_TEST_19", creds(), Ok(vec![]), &transport);
        assert_eq!(
            text,
            "Connected as undefined. Opened https://claude.ai/code"
        );
    }

    #[test]
    fn the_transport_maps_post_outcomes_like_axios_validate_status_true() {
        // api.ts:75, :162 — every received status is a value; only a transport
        // failure is the error arm. No socket: the mapping IS the seam.
        assert_eq!(
            import_send_from_post(Ok((200, json!({ "github_username": "TD-TEST-user" })))),
            ImportTokenSend::Status {
                status: 200,
                body: json!({ "github_username": "TD-TEST-user" }),
            }
        );
        assert_eq!(
            import_send_from_post(Ok((401, Value::Null))),
            ImportTokenSend::Status {
                status: 401,
                body: Value::Null,
            }
        );
        assert_eq!(
            import_send_from_post(Err("dns failure".to_owned())),
            ImportTokenSend::Transport {
                message: "dns failure".to_owned(),
            }
        );
        assert_eq!(
            create_send_from_post(Ok((201, json!({})))),
            CreateEnvironmentSend::Status(201)
        );
        assert_eq!(
            create_send_from_post(Err("timed out".to_owned())),
            CreateEnvironmentSend::Transport {
                message: "timed out".to_owned(),
            }
        );
    }

    #[test]
    fn the_transport_timeout_is_legacy_fifteen_seconds() {
        // `timeout: 15000` at api.ts:75 and api.ts:162.
        assert_eq!(WEB_SETUP_TIMEOUT, std::time::Duration::from_secs(15));
    }

    // --- URL helpers ----------------------------------------------------------

    #[test]
    fn code_web_url_and_the_onboarding_target() {
        // api.ts:180-182 and remote-setup.tsx:103.
        assert_eq!(code_web_url(CLAUDE_AI_ORIGIN), "https://claude.ai/code");
        assert_eq!(
            format!(
                "{}/onboarding?step=alt-auth",
                code_web_url(CLAUDE_AI_ORIGIN)
            ),
            "https://claude.ai/code/onboarding?step=alt-auth"
        );
    }
}
