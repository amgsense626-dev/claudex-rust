//! Team memory sync service — the `src/services/teamMemorySync/` port that
//! `rust/team_secret_scanner.rs` did not already cover.
//!
//! Legacy: `index.ts` (1,164 L) + `types.ts` (146 L) + `watcher.ts` (365 L) +
//! `teamMemSecretGuard.ts` (40 L). `secretScanner.ts` (294 L) is the sibling
//! module `team_secret_scanner.rs`; this file consumes it and never re-derives a
//! rule. Team memory is scoped per repo (owner/name from the git remote) and
//! shared by every authenticated org member.
//!
//! ## Wire contract (`index.ts:1-31`)
//!
//! ```text
//! GET  {base}/api/claude_code/team_memory?repo={owner/name}             → TeamMemoryData
//! GET  {base}/api/claude_code/team_memory?repo={owner/name}&view=hashes → metadata + entryChecksums only
//! PUT  {base}/api/claude_code/team_memory?repo={owner/name}             → upsert entries
//! 404 = no data yet, 304 = ETag matched, 412 = precondition failed, 413 = too
//! many entries (structured body)
//! ```
//!
//! ## Sync semantics (`index.ts:14-19`) — the rules, not the syntax
//!
//! * **Pull**: server wins per key. Every returned entry is written over the
//!   local file. Entries whose on-disk bytes already match are skipped so the
//!   mtime survives (the memory-file caches key off mtime).
//! * **Push**: only keys whose local `hashContent` differs from
//!   [`SyncState::server_checksums`] are uploaded. The server upserts, so keys
//!   absent from the PUT are preserved.
//! * **Deletions never propagate.** Deleting a local file leaves it on the
//!   server, and the next pull restores it — asserted by
//!   `pull_restores_a_locally_deleted_file`.
//! * **ETag**: `state.last_known_checksum` threads `If-None-Match` on GET and
//!   `If-Match` on PUT. A 412 means a teammate committed between our read and
//!   our write; the conflict loop refetches only per-key hashes
//!   (`?view=hashes`), so the retry delta naturally drops keys the teammate's
//!   push already matched.
//! * **413**: the server's structured body carries the *effective*
//!   `max_entries` (GrowthBook-tunable per org), so no client-side default
//!   exists. The value is cached and the next push truncates to it.
//!
//! ## What this port does not do (disclosed, not faked)
//!
//! * **No `fs.watch` leg.** Legacy watches the team directory with
//!   `fs.watch({recursive: true})` (`watcher.ts:167-229`). This crate has no
//!   directory-watch abstraction (the only watchers in-tree are the TUI's
//!   task-dir poll at `tty.rs:18179` and `fs.watchFile`-style polling in
//!   `git_state.rs`), so [`TeamMemoryWatcher`] ports the *debounce and
//!   suppression state machine* — the part with the bug history (`watcher.ts:45-51`:
//!   one no-oauth device emitted 167K push events over 2.5 days) — and takes one
//!   event at a time from the caller. A real watcher would feed
//!   [`TeamMemoryWatcher::on_watch_event`].
//! * **No `clearMemoryFileCaches()`** after a pull (`index.ts:853-855`): this
//!   CLI re-reads memory from disk per turn, so there is no cache to clear.
//! * **No telemetry sink.** Every `logEvent('tengu_team_mem_*', …)` payload is
//!   modelled as a field on the result structs ([`PullOutcome::error_type`],
//!   [`PushOutcome::conflict_retries`], …) for a wiring lane to forward; this
//!   module never calls the analytics queue, matching how `teleport.rs:41`
//!   documents the same boundary.
//! * **No production caller yet.** See the `mod` line note the lane report
//!   hands to the orchestrator.
//!
//! ## Deliberate behaviours worth keeping
//!
//! * A secret-bearing file is excluded from the upload and reported by rule id
//!   and label only — never the matched value (`index.ts:596-615`, PSR
//!   M22174). [`read_local_team_memory`] delegates the decision to
//!   `team_secret_scanner::team_mem_upload_choice`, so the size-cap precedence
//!   and the "first match only" rule stay in one place.
//! * Local paths from the server are validated before any write
//!   (`teamMemPaths.ts:265-284`): null bytes, percent-encoded traversal, NFKC
//!   traversal, backslashes, absolute paths, `..` escapes and symlink escapes
//!   are all refused. A refused key is skipped; it never aborts the batch.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::team_secret_scanner::SkippedSecretFile;

/// `TEAM_MEMORY_SYNC_TIMEOUT_MS` (`index.ts:71`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAM_MEMORY_SYNC_TIMEOUT_MS: u64 = 30_000;
/// `MAX_FILE_SIZE_BYTES` (`index.ts:75`): the server's per-entry default.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_FILE_SIZE_BYTES: u64 = 250_000;
/// `MAX_PUT_BODY_BYTES` (`index.ts:89`): stays under the API gateway's
/// unstructured HTML 413, which fires near 256-512KB (`index.ts:80-88`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_PUT_BODY_BYTES: usize = 200_000;
/// `MAX_RETRIES` (`index.ts:90`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_RETRIES: usize = 3;
/// `MAX_CONFLICT_RETRIES` (`index.ts:91`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_CONFLICT_RETRIES: usize = 2;
/// `DEBOUNCE_MS` (`watcher.ts:35`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEBOUNCE_MS: u64 = 2_000;
/// `getTeamMemorySyncEndpoint`'s env override (`index.ts:164-166`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAM_MEMORY_SYNC_URL_ENV: &str = "TEAM_MEMORY_SYNC_URL";
/// `CLAUDE_AI_PROFILE_SCOPE` (`src/constants/oauth.ts:34`). Team memory needs
/// the profile scope *and* the inference scope; `rust/settings_sync.rs:135`
/// deliberately needs only the latter, so the two predicates differ on purpose.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CLAUDE_AI_PROFILE_SCOPE: &str = "user:profile";

// ─── Sync state (`index.ts:93-127`) ─────────────────────────

/// Mutable per-session state, created once by the caller and threaded through
/// every call. Legacy's comment: "All mutable state … lives in a SyncState
/// object created by the caller and threaded through every call. This avoids
/// module-level mutable state and gives tests natural isolation."
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SyncState {
    /// Last known server checksum (ETag) for conditional requests.
    pub last_known_checksum: Option<String>,
    /// Per-key `sha256:<hex>` of what we believe the server holds. Filled from
    /// `entryChecksums` on pull and from local hashes on a successful push; the
    /// push delta is `local_hash != server_checksums[key]`.
    pub server_checksums: BTreeMap<String, String>,
    /// Server-enforced `max_entries`, learned only from a structured 413.
    /// `None` means "send everything and let the server be authoritative".
    pub server_max_entries: Option<usize>,
}

/// `createSyncState()` (`index.ts:121-127`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_sync_state() -> SyncState {
    SyncState::default()
}

/// `hashContent()` (`index.ts:129-136`): `sha256:` + hex over the **UTF-8
/// bytes** of the content. The format matches the server's `entryChecksums`
/// values so local-vs-server comparison is string equality.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn hash_content(content: &str) -> String {
    format!(
        "sha256:{}",
        crate::policy_limits::hex_sha256(content.as_bytes())
    )
}

// ─── Batching (`index.ts:415-460`) ──────────────────────────

/// `batchDeltaByBytes()`: greedy bin-packing over **sorted** keys, measured on
/// the serialized body so what we count is what goes on the wire.
///
/// Sorting is load-bearing, not cosmetic: deterministic batches keep the ETag
/// chain stable when the conflict loop retries after a partial commit. A single
/// entry larger than [`MAX_PUT_BODY_BYTES`] gets its own solo batch, which is
/// safe because [`MAX_FILE_SIZE_BYTES`] already caps a file at 250K and the
/// gateway's real threshold is higher than our soft cap.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn batch_delta_by_bytes(delta: &BTreeMap<String, String>) -> Vec<BTreeMap<String, String>> {
    if delta.is_empty() {
        return Vec::new();
    }
    // `Buffer.byteLength('{"entries":{}}', 'utf8')`.
    const EMPTY_BODY_BYTES: usize = 14;
    // `jsonStringify(k)` + `jsonStringify(v)` + 2 for "colon + comma". The comma
    // over-counts by one on the final entry of a batch — harmless slack legacy
    // also carries (`index.ts:436-440`).
    let entry_bytes = |key: &str, value: &str| -> usize {
        crate::json::stringify_js(&Value::String(key.to_owned())).len()
            + crate::json::stringify_js(&Value::String(value.to_owned())).len()
            + 2
    };

    let mut batches: Vec<BTreeMap<String, String>> = Vec::new();
    let mut current: BTreeMap<String, String> = BTreeMap::new();
    let mut current_bytes = EMPTY_BODY_BYTES;
    // `Object.keys(delta).sort()` — byte order here, which equals JS' UTF-16
    // code-unit order for every BMP key. Team-memory keys are paths.
    for (key, value) in delta {
        let added = entry_bytes(key, value);
        if current_bytes + added > MAX_PUT_BODY_BYTES && !current.is_empty() {
            batches.push(std::mem::take(&mut current));
            current_bytes = EMPTY_BODY_BYTES;
        }
        current.insert(key.clone(), value.clone());
        current_bytes += added;
    }
    batches.push(current);
    batches
}

// ─── Eligibility & endpoint (`index.ts:146-184`) ────────────

/// The inputs `isUsingOAuth()` reads (`index.ts:151-161`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamMemoryEligibility {
    /// `getAPIProvider() === 'firstParty'`.
    pub api_provider_first_party: bool,
    /// `isFirstPartyAnthropicBaseUrl()`.
    pub base_url_first_party: bool,
    /// `getClaudeAIOAuthTokens()?.accessToken`.
    pub oauth_access_token: Option<String>,
    /// `getClaudeAIOAuthTokens()?.scopes`.
    pub oauth_scopes: Vec<String>,
}

/// `isUsingOAuth()`: first-party provider **and** first-party base URL **and** a
/// bearer carrying both `user:inference` and `user:profile`. There is no API-key
/// path — team memory is OAuth-only.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_using_oauth(eligibility: &TeamMemoryEligibility) -> bool {
    if !eligibility.api_provider_first_party || !eligibility.base_url_first_party {
        return false;
    }
    let has_token = eligibility
        .oauth_access_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty());
    let has_scope = |scope: &str| eligibility.oauth_scopes.iter().any(|s| s == scope);
    has_token
        && has_scope(crate::policy_limits::CLAUDE_AI_INFERENCE_SCOPE)
        && has_scope(CLAUDE_AI_PROFILE_SCOPE)
}

/// `isTeamMemorySyncAvailable()` (`index.ts:759-764`) — the exported predicate.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_team_memory_sync_available(eligibility: &TeamMemoryEligibility) -> bool {
    is_using_oauth(eligibility)
}

/// `getTeamMemorySyncEndpoint()` (`index.ts:163-167`), minus the slug: the
/// caller appends `&view=hashes` for the metadata probe.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn endpoint(base_api_url: &str, repo_slug: &str) -> String {
    format!(
        "{}/api/claude_code/team_memory?repo={}",
        base_api_url.trim_end_matches('/'),
        // `encodeURIComponent(repoSlug)`. `rust/mcp.rs:5400`'s helper leaves
        // `!'()*` unescaped, exactly as JS does; `owner/repo` only needs the
        // slash escaped, which it does.
        crate::mcp::encode_uri_component(repo_slug)
    )
}

/// `process.env.TEAM_MEMORY_SYNC_URL || getOauthConfig().BASE_API_URL`
/// (`index.ts:164-165`). Empty or whitespace-only reads as unset.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn configured_sync_base_url(read: impl Fn(&str) -> Option<String>) -> Option<String> {
    read(TEAM_MEMORY_SYNC_URL_ENV)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// One sync request's fixed inputs. `repo_slug` and `access_token` are resolved
/// by the caller because both are session facts, not service state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamMemorySyncRequest {
    /// `TEAM_MEMORY_SYNC_URL` or `BASE_API_URL`, already trimmed.
    pub base_api_url: String,
    /// `owner/name` from [`github_repo`].
    pub repo_slug: String,
    pub access_token: String,
    pub user_agent: String,
}

impl TeamMemorySyncRequest {
    /// `getTeamMemorySyncEndpoint(repoSlug)`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn url(&self) -> String {
        endpoint(&self.base_api_url, &self.repo_slug)
    }

    /// The `?view=hashes` probe URL (`index.ts:326`).
    pub fn hashes_url(&self) -> String {
        format!("{}&view=hashes", self.url())
    }

    /// `getAuthHeaders()` (`index.ts:169-184`): bearer + OAuth beta +
    /// user-agent, in that order (axios sends insertion order).
    pub fn auth_headers(&self) -> Result<Vec<(String, String)>, String> {
        if self.access_token.trim().is_empty() {
            return Err("No OAuth token available for team memory sync".to_owned());
        }
        Ok(vec![
            (
                "Authorization".to_owned(),
                format!("Bearer {}", self.access_token),
            ),
            (
                "anthropic-beta".to_owned(),
                crate::policy_limits::OAUTH_BETA_HEADER.to_owned(),
            ),
            ("User-Agent".to_owned(), self.user_agent.clone()),
        ])
    }
}

// ─── Transport seam ─────────────────────────────────────────

/// HTTP verb of one sync request. Legacy issues exactly these two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TeamMemoryHttpMethod {
    Get,
    Put,
}

/// One fully-built request. `headers` is insertion-ordered and excludes axios'
/// default `Accept`, which the reqwest transport adds first (the convention
/// `teleport.rs:407-418` documents for the same reason).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamMemoryHttpRequest {
    pub method: TeamMemoryHttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

/// One received response. `etag` is the raw header value; the quote-stripping
/// happens in the caller, matching `index.ts:250`'s `replace(/^"|"$/g, '')`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamMemoryHttpResponse {
    pub status: u16,
    pub etag: Option<String>,
    pub body: String,
}

/// `classifyAxiosError` (`src/utils/errors.ts`) over the sync endpoints, as
/// kinds rather than axios shapes.
///
/// The distinction matters because the three call sites differ: a GET rejects
/// any status outside `200|304|404`, so a 500 arrives here as [`Self::Http`]; a
/// PUT rejects anything outside `200|412`, so a 413 arrives as [`Self::Http`]
/// with the structured body still attached to the transport error's response.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TeamMemoryTransportError {
    /// 401/403 — `classifyAxiosError`'s `auth` arm.
    Auth { status: u16, message: String },
    /// `ECONNABORTED` — axios' timeout code.
    Timeout { message: String },
    /// `ECONNREFUSED` / `ENOTFOUND`.
    Network { message: String },
    /// Any other received status; `body` is the response text so the 413 parser
    /// can still read `error.details`.
    Http {
        status: u16,
        message: String,
        body: String,
    },
    /// Not an axios error at all (client construction, TLS init, …).
    Other { message: String },
}

impl TeamMemoryTransportError {
    /// The HTTP status, when the failure carried one. Mirrors
    /// `classifyAxiosError`'s optional `status`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Auth { status, .. } => Some(*status),
            Self::Http { status, .. } => Some(*status),
            Self::Timeout { .. } | Self::Network { .. } | Self::Other { .. } => None,
        }
    }

    /// The message `classifyAxiosError` returns: axios' own text for a status
    /// rejection, the runtime's text otherwise.
    pub fn message(&self) -> &str {
        match self {
            Self::Auth { message, .. }
            | Self::Timeout { message }
            | Self::Network { message }
            | Self::Http { message, .. }
            | Self::Other { message } => message,
        }
    }

    /// The error body, for the structured 413 parser. Empty when the failure
    /// had no response (timeout/network/other).
    pub fn body(&self) -> &str {
        match self {
            Self::Http { body, .. } => body,
            _ => "",
        }
    }

    /// `axios.isAxiosError(e) && e.response?.data` — used by the PUT catch to
    /// stringify the body into its debug line.
    pub fn has_response(&self) -> bool {
        matches!(self, Self::Auth { .. } | Self::Http { .. })
    }
}

/// The injectable HTTP seam. Production is [`ReqwestTeamMemoryTransport`];
/// tests script responses so no test reaches a socket.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait TeamMemoryTransport {
    fn send(
        &self,
        request: &TeamMemoryHttpRequest,
    ) -> Result<TeamMemoryHttpResponse, TeamMemoryTransportError>;
}

/// Blocking `reqwest` transport, shaped like `teleport.rs`'s
/// [`crate::teleport::TeleportClient`]: no status rejection at this layer, so
/// every received status reaches the per-endpoint mapping.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ReqwestTeamMemoryTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestTeamMemoryTransport {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Result<Self, reqwest::Error> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(TEAM_MEMORY_SYNC_TIMEOUT_MS))
            .build()?;
        Ok(Self { client })
    }
}

impl TeamMemoryTransport for ReqwestTeamMemoryTransport {
    fn send(
        &self,
        request: &TeamMemoryHttpRequest,
    ) -> Result<TeamMemoryHttpResponse, TeamMemoryTransportError> {
        let base = match request.method {
            TeamMemoryHttpMethod::Get => self.client.get(&request.url),
            TeamMemoryHttpMethod::Put => self.client.put(&request.url),
        };
        // axios' default `Accept`, sent before the explicit headers.
        let mut call = base.header(reqwest::header::ACCEPT, "application/json, text/plain, */*");
        for (name, value) in &request.headers {
            call = call.header(name, value);
        }
        if let Some(body) = &request.body {
            call = call.body(body.clone());
        }
        let response = call.send().map_err(classify_reqwest_error)?;
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        // A body read that fails after the status arrived is a transport
        // failure with no usable status, which is what axios' own
        // `ECONNABORTED` arm looks like.
        let body = response
            .text()
            .map_err(|error| TeamMemoryTransportError::Other {
                message: error.to_string(),
            })?;
        Ok(TeamMemoryHttpResponse { status, etag, body })
    }
}

/// `classifyAxiosError`'s no-response arms. `reqwest` splits the same way with
/// `is_timeout` / `is_connect` (compare `teleport.rs:379-395`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn classify_reqwest_error(error: reqwest::Error) -> TeamMemoryTransportError {
    if error.is_timeout() {
        return TeamMemoryTransportError::Timeout {
            message: error.to_string(),
        };
    }
    if error.is_connect() {
        return TeamMemoryTransportError::Network {
            message: error.to_string(),
        };
    }
    TeamMemoryTransportError::Other {
        message: error.to_string(),
    }
}

/// `classifyAxiosError` for a received status: 401/403 is `auth`, everything
/// else is an `http` failure whose message is axios' own text.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn classify_status(status: u16, body: &str) -> TeamMemoryTransportError {
    let message = format!("Request failed with status code {status}");
    if status == 401 || status == 403 {
        TeamMemoryTransportError::Auth { status, message }
    } else {
        TeamMemoryTransportError::Http {
            status,
            message,
            body: body.to_owned(),
        }
    }
}
// ─── Typed results (`types.ts:74-156`) ──────────────────────

/// `TeamMemoryDataSchema` (`types.ts:16-38`): the GET envelope. `entry_checksums`
/// is optional for forward-compat with a pre-#283027 server, and empty when
/// `entries` is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamMemoryData {
    pub organization_id: String,
    pub repo: String,
    pub version: i64,
    pub last_modified: String,
    pub checksum: String,
    pub entries: BTreeMap<String, String>,
    pub entry_checksums: BTreeMap<String, String>,
}

/// `TeamMemorySyncFetchResult` (`types.ts:77-87`). The four terminal states are
/// variants rather than four flags because legacy's callers always branch on
/// `success` / `notModified` / `isEmpty` in that order; a state machine makes
/// the same order structural.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum FetchOutcome {
    /// 200 with a parsed envelope.
    Data {
        data: TeamMemoryData,
        checksum: Option<String>,
    },
    /// 304: ETag matched, nothing changed.
    NotModified { checksum: Option<String> },
    /// 404: no data exists yet — success, not an error.
    Empty,
    /// A failed attempt. `skip_retry` reproduces the auth/parse legs, where a
    /// retry can never help.
    Failed {
        error: String,
        skip_retry: bool,
        error_type: FetchErrorType,
        http_status: Option<u16>,
    },
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl FetchOutcome {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn success(&self) -> bool {
        !matches!(self, Self::Failed { .. })
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// `errorType?: 'auth' | 'timeout' | 'network' | 'parse' | 'unknown'` — the
/// fetch-side union from `types.ts:85`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum FetchErrorType {
    Auth,
    Timeout,
    Network,
    Parse,
    Unknown,
}

impl FetchErrorType {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Parse => "parse",
            Self::Unknown => "unknown",
        }
    }
}

/// `TeamMemoryHashesResult` (`types.ts:94-102`): the `?view=hashes` probe.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HashesResult {
    pub version: Option<i64>,
    pub checksum: Option<String>,
    pub entry_checksums: BTreeMap<String, String>,
}

/// `TeamMemorySyncUploadResult` (`types.ts:129-156`), including the structured
/// 413 fields. `server_error_code` is the string legacy passes straight through
/// to the Datadog facet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct UploadResult {
    pub success: bool,
    pub checksum: Option<String>,
    pub last_modified: Option<String>,
    /// 412 Precondition Failed.
    pub conflict: bool,
    pub error: Option<String>,
    pub error_type: Option<PushErrorType>,
    pub http_status: Option<u16>,
    pub server_error_code: Option<String>,
    pub server_max_entries: Option<usize>,
    pub server_received_entries: Option<usize>,
}

/// `TeamMemorySyncPushResult`'s `errorType` union (`types.ts:115-123`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum PushErrorType {
    Auth,
    Timeout,
    Network,
    Conflict,
    Unknown,
    NoOauth,
    NoRepo,
}

impl PushErrorType {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Conflict => "conflict",
            Self::Unknown => "unknown",
            Self::NoOauth => "no_oauth",
            Self::NoRepo => "no_repo",
        }
    }
}

/// `TeamMemorySyncPushResult` (`types.ts:107-124`). `conflict_retries` and
/// `put_batches` are the two push telemetry fields legacy folds into
/// `tengu_team_mem_sync_push`; they live here so the wiring lane can forward
/// them without re-running the loop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PushOutcome {
    pub success: bool,
    pub files_uploaded: usize,
    pub checksum: Option<String>,
    pub conflict: bool,
    pub conflict_retries: usize,
    pub put_batches: Option<usize>,
    pub error: Option<String>,
    pub skipped_secrets: Vec<SkippedSecretFile>,
    pub error_type: Option<PushErrorType>,
    pub http_status: Option<u16>,
    pub server_error_code: Option<String>,
    pub server_max_entries: Option<usize>,
    pub server_received_entries: Option<usize>,
}

/// `pullTeamMemory`'s return (`index.ts:773-780`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PullOutcome {
    pub success: bool,
    pub files_written: usize,
    /// Every entry the server returned, whether or not it reached disk.
    pub entry_count: usize,
    pub not_modified: bool,
    pub error: Option<String>,
}

/// `syncTeamMemory`'s return (`index.ts:1153-1158`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SyncOutcome {
    pub success: bool,
    pub files_pulled: usize,
    pub files_pushed: usize,
    pub error: Option<String>,
}

// ─── Envelope parsing (`types.ts:16-57`) ────────────────────

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn string_map(value: Option<&Value>, what: &str) -> Result<BTreeMap<String, String>, String> {
    let object = value
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{what} missing"))?;
    let mut parsed = BTreeMap::new();
    for (key, value) in object {
        let value = value
            .as_str()
            .ok_or_else(|| format!("{what}[{key}] is not a string"))?;
        parsed.insert(key.clone(), value.to_owned());
    }
    Ok(parsed)
}

/// `TeamMemoryDataSchema().safeParse` (`types.ts:29-38`). Zod strips unknown
/// keys, so this ignores them too.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_team_memory_data(value: &Value) -> Result<TeamMemoryData, String> {
    let object = value.as_object().ok_or("envelope is not an object")?;
    let required_str = |name: &str| -> Result<String, String> {
        object
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("{name} missing"))
    };
    let organization_id = required_str("organizationId")?;
    let repo = required_str("repo")?;
    let version = object
        .get("version")
        .and_then(Value::as_i64)
        .ok_or("version missing")?;
    let last_modified = required_str("lastModified")?;
    let checksum = required_str("checksum")?;
    let content = object
        .get("content")
        .and_then(Value::as_object)
        .ok_or("content missing")?;
    let entries = string_map(content.get("entries"), "content.entries")?;
    // Optional: absent on a pre-#283027 deploy, and legacy logs that fact and
    // lets the next push be a full snapshot rather than a delta.
    let entry_checksums = match content.get("entryChecksums") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(_) => string_map(content.get("entryChecksums"), "content.entryChecksums")?,
    };
    Ok(TeamMemoryData {
        organization_id,
        repo,
        version,
        last_modified,
        checksum,
        entries,
        entry_checksums,
    })
}

/// `TeamMemoryTooManyEntriesSchema().safeParse` (`types.ts:47-57`). All three
/// numbers are modelled as `usize`; the schema's `.positive()` is what the
/// server guarantees, and a zero/negative value simply fails the parse here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_too_many_entries(value: &Value) -> Option<(String, usize, usize)> {
    let details = value.get("error")?.get("details")?;
    let code = details.get("error_code")?.as_str()?;
    if code != "team_memory_too_many_entries" {
        return None;
    }
    let max_entries = details.get("max_entries")?.as_i64()?;
    let received_entries = details.get("received_entries")?.as_i64()?;
    if max_entries <= 0 || received_entries <= 0 {
        return None;
    }
    Some((
        code.to_owned(),
        usize::try_from(max_entries).ok()?,
        usize::try_from(received_entries).ok()?,
    ))
}

/// `JSON.stringify(error.response?.data ?? '')` (`index.ts:268-270`). An empty
/// body stands in for the `?? ''` fallback, which stringifies to `""`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn stringify_response_body(body: &str) -> String {
    if body.trim().is_empty() {
        return "\"\"".to_owned();
    }
    match serde_json::from_str::<Value>(body) {
        Ok(value) => crate::json::stringify_js(&value),
        // A non-JSON body (the gateway's HTML 413) stringifies as a JS string.
        Err(_) => crate::json::stringify_js(&Value::String(body.to_owned())),
    }
}

/// `fetchTeamMemoryOnce`'s catch arms (`index.ts:266-305`). The pre-request
/// `getAuthHeaders()` failure is constructed at its own call site, because
/// legacy gives it a different sentence.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn map_fetch_transport_error(error: &TeamMemoryTransportError) -> FetchOutcome {
    let status = error.status();
    match error {
        TeamMemoryTransportError::Auth { .. } => FetchOutcome::Failed {
            error: format!(
                "Not authorized for team memory sync: {}",
                stringify_response_body(error.body())
            ),
            skip_retry: true,
            error_type: FetchErrorType::Auth,
            http_status: status,
        },
        TeamMemoryTransportError::Timeout { .. } => FetchOutcome::Failed {
            error: "Team memory sync request timeout".to_owned(),
            skip_retry: false,
            error_type: FetchErrorType::Timeout,
            http_status: None,
        },
        TeamMemoryTransportError::Network { .. } => FetchOutcome::Failed {
            error: "Cannot connect to server".to_owned(),
            skip_retry: false,
            error_type: FetchErrorType::Network,
            http_status: None,
        },
        TeamMemoryTransportError::Http { message, .. }
        | TeamMemoryTransportError::Other { message } => FetchOutcome::Failed {
            error: message.clone(),
            skip_retry: false,
            error_type: FetchErrorType::Unknown,
            http_status: status,
        },
    }
}

/// `fetchTeamMemoryOnce` (`index.ts:188-306`).
///
/// `etag` is the *unquoted* checksum; legacy strips quotes then re-wraps:
/// `If-None-Match: "<etag>"` (`index.ts:207-209`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn fetch_team_memory_once(
    state: &mut SyncState,
    request: &TeamMemorySyncRequest,
    etag: Option<&str>,
    transport: &dyn TeamMemoryTransport,
) -> FetchOutcome {
    let mut headers = match request.auth_headers() {
        Ok(headers) => headers,
        Err(_) => {
            return FetchOutcome::Failed {
                error: "No OAuth token available for team memory sync".to_owned(),
                skip_retry: true,
                error_type: FetchErrorType::Auth,
                http_status: None,
            };
        }
    };
    if let Some(etag) = etag {
        headers.push((
            "If-None-Match".to_owned(),
            format!("\"{}\"", etag.replace('"', "")),
        ));
    }
    let response = match transport.send(&TeamMemoryHttpRequest {
        method: TeamMemoryHttpMethod::Get,
        url: request.url(),
        headers,
        body: None,
    }) {
        Ok(response) => response,
        Err(error) => return map_fetch_transport_error(&error),
    };

    match response.status {
        304 => FetchOutcome::NotModified {
            checksum: etag.map(str::to_owned),
        },
        404 => {
            // The server holds nothing: drop the ETag so the next request is
            // unconditional, and (in the pull) drop stale per-key checksums so
            // the next push does not skip entries it thinks are there.
            state.last_known_checksum = None;
            FetchOutcome::Empty
        }
        200 => {
            let parsed = serde_json::from_str::<Value>(&response.body)
                .ok()
                .and_then(|value| parse_team_memory_data(&value).ok());
            let Some(data) = parsed else {
                return FetchOutcome::Failed {
                    error: "Invalid team memory response format".to_owned(),
                    skip_retry: true,
                    error_type: FetchErrorType::Parse,
                    http_status: None,
                };
            };
            // `data.checksum || etag.replace(/^"|"$/g, '') || undefined` — the
            // ETag only wins when the body's checksum is falsy (empty string).
            let response_checksum = if data.checksum.is_empty() {
                response
                    .etag
                    .as_deref()
                    .map(|etag| etag.trim_matches('"').to_owned())
                    .filter(|etag| !etag.is_empty())
            } else {
                Some(data.checksum.clone())
            };
            if let Some(checksum) = &response_checksum {
                state.last_known_checksum = Some(checksum.clone());
            }
            FetchOutcome::Data {
                data,
                checksum: response_checksum,
            }
        }
        status => map_fetch_transport_error(&classify_status(status, &response.body)),
    }
}

/// `fetchTeamMemory` (`index.ts:387-410`): `MAX_RETRIES + 1` attempts; success
/// (including 304/404) and `skip_retry` return immediately.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn fetch_team_memory(
    state: &mut SyncState,
    request: &TeamMemorySyncRequest,
    etag: Option<&str>,
    transport: &dyn TeamMemoryTransport,
    max_retries: usize,
    delay_for: &dyn Fn(usize) -> Duration,
    sleep: &dyn Fn(Duration),
) -> FetchOutcome {
    for attempt in 1..=max_retries + 1 {
        let result = fetch_team_memory_once(state, request, etag, transport);
        match &result {
            FetchOutcome::Failed {
                skip_retry: false, ..
            } => {
                if attempt > max_retries {
                    return result;
                }
                sleep(delay_for(attempt));
            }
            _ => return result,
        }
    }
    unreachable!("the loop returns within max_retries + 1 attempts")
}

/// `fetchTeamMemoryHashes` (`index.ts:315-385`): metadata-only probe used by
/// the 412 conflict loop, so a conflict costs one small GET instead of ~300KB
/// of entry bodies.
///
/// A 404 clears the ETag and reports success with an empty map — the server
/// legitimately has nothing yet. Missing `entryChecksums` on a 200 is a *parse*
/// failure, not success: it means the deploy is pre-#283027, and legacy fails
/// the push rather than silently uploading a full snapshot mid-conflict.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn fetch_team_memory_hashes(
    state: &mut SyncState,
    request: &TeamMemorySyncRequest,
    transport: &dyn TeamMemoryTransport,
) -> Result<HashesResult, String> {
    let headers = request
        .auth_headers()
        .map_err(|_| "No OAuth token available for team memory sync".to_owned())?;
    let response = match transport.send(&TeamMemoryHttpRequest {
        method: TeamMemoryHttpMethod::Get,
        url: request.hashes_url(),
        headers,
        body: None,
    }) {
        Ok(response) => response,
        Err(error) => {
            return Err(match error {
                TeamMemoryTransportError::Auth { .. } => "Not authorized".to_owned(),
                TeamMemoryTransportError::Timeout { .. } => "Timeout".to_owned(),
                TeamMemoryTransportError::Network { .. } => "Network error".to_owned(),
                other => other.message().to_owned(),
            });
        }
    };
    if response.status == 404 {
        state.last_known_checksum = None;
        return Ok(HashesResult {
            version: None,
            checksum: None,
            entry_checksums: BTreeMap::new(),
        });
    }
    if response.status != 200 {
        return Err(classify_status(response.status, &response.body)
            .message()
            .to_owned());
    }
    let value: Value = serde_json::from_str(&response.body).map_err(|_| {
        "Server did not return entryChecksums (?view=hashes unsupported)".to_owned()
    })?;
    let checksum = value
        .get("checksum")
        .and_then(Value::as_str)
        .filter(|checksum| !checksum.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            response
                .etag
                .as_deref()
                .map(|etag| etag.trim_matches('"').to_owned())
                .filter(|etag| !etag.is_empty())
        });
    let Some(entry_checksums) = value.get("entryChecksums") else {
        return Err("Server did not return entryChecksums (?view=hashes unsupported)".to_owned());
    };
    if entry_checksums.is_null() {
        return Err("Server did not return entryChecksums (?view=hashes unsupported)".to_owned());
    }
    let entry_checksums = string_map(Some(entry_checksums), "entryChecksums")?;
    if let Some(checksum) = &checksum {
        state.last_known_checksum = Some(checksum.clone());
    }
    Ok(HashesResult {
        version: value.get("version").and_then(Value::as_i64),
        checksum,
        entry_checksums,
    })
}

// ─── Upload (`index.ts:462-553`) ────────────────────────────

/// `uploadTeamMemory` (`index.ts:462-553`) — one PUT of one batch.
///
/// `if_match_checksum` is `state.lastKnownChecksum`; the header is
/// `If-Match: "<checksum>"` with the quotes stripped and re-applied
/// (`index.ts:480-482`). A 412 comes back as `conflict: true`, which the push
/// loop treats as "refetch hashes and retry", not as a failure to report.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn upload_team_memory(
    state: &mut SyncState,
    request: &TeamMemorySyncRequest,
    entries: &BTreeMap<String, String>,
    if_match_checksum: Option<&str>,
    transport: &dyn TeamMemoryTransport,
) -> UploadResult {
    let mut headers = match request.auth_headers() {
        Ok(headers) => headers,
        Err(_) => {
            return UploadResult {
                error: Some("No OAuth token available for team memory sync".to_owned()),
                error_type: Some(PushErrorType::Auth),
                ..UploadResult::default()
            };
        }
    };
    headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
    if let Some(checksum) = if_match_checksum {
        headers.push((
            "If-Match".to_owned(),
            format!("\"{}\"", checksum.replace('"', "")),
        ));
    }
    let body = crate::json::stringify_js(&serde_json::json!({ "entries": entries }));

    let response = match transport.send(&TeamMemoryHttpRequest {
        method: TeamMemoryHttpMethod::Put,
        url: request.url(),
        headers,
        body: Some(body),
    }) {
        Ok(response) => response,
        Err(error) => return upload_failure_from_transport(&error),
    };

    if response.status == 412 {
        return UploadResult {
            success: false,
            conflict: true,
            error: Some("ETag mismatch".to_owned()),
            ..UploadResult::default()
        };
    }
    if response.status != 200 {
        return upload_failure_from_transport(&classify_status(response.status, &response.body));
    }

    let parsed = serde_json::from_str::<Value>(&response.body).ok();
    let checksum = parsed
        .as_ref()
        .and_then(|value| value.get("checksum"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(checksum) = &checksum {
        state.last_known_checksum = Some(checksum.clone());
    }
    UploadResult {
        success: true,
        checksum,
        last_modified: parsed
            .as_ref()
            .and_then(|value| value.get("lastModified"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        ..UploadResult::default()
    }
}

/// The PUT catch block (`index.ts:516-552`): `errorType = kind === 'http' ||
/// kind === 'other' ? 'unknown' : kind`, plus the structured 413 parse.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn upload_failure_from_transport(error: &TeamMemoryTransportError) -> UploadResult {
    let error_type = match error {
        TeamMemoryTransportError::Auth { .. } => PushErrorType::Auth,
        TeamMemoryTransportError::Timeout { .. } => PushErrorType::Timeout,
        TeamMemoryTransportError::Network { .. } => PushErrorType::Network,
        TeamMemoryTransportError::Http { .. } | TeamMemoryTransportError::Other { .. } => {
            PushErrorType::Unknown
        }
    };
    let http_status = error.status();
    let mut result = UploadResult {
        success: false,
        error: Some(error.message().to_owned()),
        error_type: Some(error_type),
        http_status,
        ..UploadResult::default()
    };
    // Parse the structured 413 (`anthropic/anthropic#293258`). Only a body that
    // matches the schema contributes; the gateway's unstructured HTML 413
    // leaves all three fields empty, which is the distinction legacy's comment
    // at `index.ts:80-88` measures by latency.
    if http_status == Some(413) && error.has_response() {
        if let Some((code, max_entries, received_entries)) =
            serde_json::from_str::<Value>(error.body())
                .ok()
                .as_ref()
                .and_then(parse_too_many_entries)
        {
            result.server_error_code = Some(code);
            result.server_max_entries = Some(max_entries);
            result.server_received_entries = Some(received_entries);
        }
    }
    result
}

// ─── Local reads: the walk, the size cap, the secret refusal ─

/// One walk's product: the uploadable entries and the files the secret scan
/// refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LocalTeamMemory {
    pub entries: BTreeMap<String, String>,
    pub skipped_secrets: Vec<SkippedSecretFile>,
}

/// `readLocalTeamMemory` (`index.ts:557-673`).
///
/// The walk is depth-first and **sorted**, which legacy's comment calls out as
/// load-bearing for a different reason: its `Promise.all` resolved in completion
/// order, so the N-of-M truncation picked a different subset each push and the
/// "delta" ballooned to a full snapshot. A deterministic order fixes the same
/// class of bug here without the parallel walk.
///
/// Per-file precedence is legacy's: the size cap is checked before the secret
/// scan (an oversized file is skipped without a credential report), and only the
/// first match of a secret-bearing file is reported — one secret is enough to
/// skip a file, and logging more would spread credential locations around.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn read_local_team_memory(
    team_dir: &Path,
    max_entries: Option<usize>,
    max_file_size_bytes: u64,
) -> LocalTeamMemory {
    let mut result = LocalTeamMemory::default();
    let real_root = std::fs::canonicalize(team_dir).unwrap_or_else(|_| team_dir.to_path_buf());
    walk_team_dir(
        team_dir,
        &real_root,
        team_dir,
        max_file_size_bytes,
        &mut result,
    );

    // Truncate only after a cap was LEARNED from a structured 413 — the server's
    // per-org cap is GrowthBook-tunable, so any compile-time default would
    // drift. Before the first 413 everything is sent and the server is
    // authoritative (it validates the merged count and rejects atomically).
    if let Some(max_entries) = max_entries
        && result.entries.len() > max_entries
    {
        let kept: BTreeMap<String, String> = result
            .entries
            .iter()
            .take(max_entries)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        result.entries = kept;
    }
    result
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_link_like(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return true;
    };
    if metadata.file_type().is_symlink() {
        return true;
    }
    false
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn walk_team_dir(
    root: &Path,
    real_root: &Path,
    dir: &Path,
    max_file_size_bytes: u64,
    result: &mut LocalTeamMemory,
) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        // `ENOENT`/`EACCES`/`EPERM` were swallowed by legacy's walkDir
        // (`index.ts:624-632`); every other errno propagated. A walk that cannot
        // read one directory should not abort the whole upload, so the port
        // records nothing and continues — the same outcome for the three
        // swallowed codes, and strictly less destructive for the rest.
        return;
    };
    let mut children: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    children.sort();
    for path in children {
        // `read_dir` returns entries, not containment proofs. A symlink inside
        // team memory can point at any file the user can read; following it
        // would upload that file under an innocent-looking key. Refuse links
        // outright, then require the resolved target (which also resolves a
        // Windows junction) to stay beneath the canonical team root.
        if is_link_like(&path) {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            let Ok(real) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !is_within(&real, real_root, false) {
                continue;
            }
            walk_team_dir(root, real_root, &path, max_file_size_bytes, result);
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        let Ok(real) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !is_within(&real, real_root, false) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            // Legacy skips unreadable files (`index.ts:618-620`).
            continue;
        };
        // `readFile(path, 'utf8')` replaces invalid bytes rather than throwing.
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let rel_path = relative_forward_slashed(root, &path);
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match crate::team_secret_scanner::team_mem_upload_choice(
            &name,
            &rel_path,
            metadata.len(),
            max_file_size_bytes,
            &content,
        ) {
            crate::team_secret_scanner::UploadChoice::Include => {
                result.entries.insert(rel_path, content);
            }
            crate::team_secret_scanner::UploadChoice::Oversized { .. } => {}
            crate::team_secret_scanner::UploadChoice::Secret(skipped) => {
                result.skipped_secrets.push(skipped);
            }
        }
    }
}

/// `relative(teamDir, fullPath).replaceAll('\\', '/')` (`index.ts:594`): the
/// wire key is always forward-slashed, on every platform.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn relative_forward_slashed(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .filter(|component| !matches!(*component, Component::CurDir))
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

// ─── Local writes: key validation, then the write ───────────

/// Why a server-supplied key was refused. Every variant is a
/// `PathTraversalError` in legacy (`teamMemPaths.ts:22-64,265-284`) — the
/// message text is what `logForDebugging` printed, so it is kept verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PathTraversalError {
    pub message: String,
}

impl std::fmt::Display for PathTraversalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PathTraversalError {}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn traversal(message: String) -> PathTraversalError {
    PathTraversalError { message }
}

/// `decodeURIComponent` (`teamMemPaths.ts:28-35`). A malformed escape makes
/// legacy's `try` fail and fall back to the raw key, which is what `None` means
/// here — no URL-encoded traversal is then possible.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn decode_uri_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            let digits = std::str::from_utf8(hex).ok()?;
            let value = u8::from_str_radix(digits, 16).ok()?;
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `sanitizePathKey` (`teamMemPaths.ts:22-64`), rule for rule.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn sanitize_path_key(key: &str) -> Result<(), PathTraversalError> {
    if key.contains('\0') {
        return Err(traversal(format!("Null byte in path key: \"{key}\"")));
    }
    if let Some(decoded) = decode_uri_component(key)
        && decoded != key
        && (decoded.contains("..") || decoded.contains('/'))
    {
        return Err(traversal(format!(
            "URL-encoded traversal in path key: \"{key}\""
        )));
    }
    // Unicode normalization attack: fullwidth ．．／ fold to ASCII separators
    // under NFKC. `fs.writeFile` treats them as literal bytes, but a downstream
    // layer or filesystem may normalize, so they are refused for
    // defense-in-depth (PSR M22187 vector 4).
    let normalized = icu_normalizer::ComposingNormalizerBorrowed::new_nfkc()
        .normalize(key)
        .into_owned();
    if normalized != key
        && (normalized.contains("..")
            || normalized.contains('/')
            || normalized.contains('\\')
            || normalized.contains('\0'))
    {
        return Err(traversal(format!(
            "Unicode-normalized traversal in path key: \"{key}\""
        )));
    }
    if key.contains('\\') {
        return Err(traversal(format!("Backslash in path key: \"{key}\"")));
    }
    if key.starts_with('/') {
        return Err(traversal(format!("Absolute path key: \"{key}\"")));
    }
    Ok(())
}

/// `path.resolve`-style lexical normalization: absolute against `base`, `.` and
/// `..` folded without touching the filesystem.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn lexical_resolve(base: &Path, path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `candidate` is `root` or beneath it when equality is acceptable
/// (`isRealPathWithinTeamDir`'s explicit `realCandidate === realTeamDir` arm).
/// Windows comparisons fold case, the way `rust/tools/team.rs`'s `component_eq`
/// documents for the same containment question: a case mismatch must never
/// *widen* a guard.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_within(candidate: &Path, root: &Path, allow_equal: bool) -> bool {
    let fold = |path: &Path| -> Vec<String> {
        path.components()
            .filter(|component| !matches!(component, Component::CurDir))
            .map(|component| {
                let text = component.as_os_str().to_string_lossy().into_owned();
                if cfg!(windows) {
                    text.to_lowercase()
                } else {
                    text
                }
            })
            .collect()
    };
    let candidate = fold(candidate);
    let root = fold(root);
    let length_ok = if allow_equal {
        candidate.len() >= root.len()
    } else {
        candidate.len() > root.len()
    };
    length_ok && root.iter().zip(candidate.iter()).all(|(a, b)| a == b)
}

/// `realpathDeepestExisting` (`teamMemPaths.ts:109-171`): resolve symlinks on
/// the deepest ancestor that exists, then rejoin the non-existent tail.
///
/// A dangling symlink is a real attack — `writeFile` would follow it and
/// truncate a file outside the team directory — so it is refused rather than
/// walked past. `lstat` is what distinguishes it from a truly absent path.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn realpath_deepest_existing(path: &Path) -> Result<PathBuf, PathTraversalError> {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == current {
            break;
        }
        match std::fs::canonicalize(&current) {
            Ok(real) => {
                let mut joined = real;
                for component in tail.iter().rev() {
                    joined.push(component);
                }
                return Ok(joined);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Distinguish "does not exist" from "dangling symlink".
                match std::fs::symlink_metadata(&current) {
                    Ok(metadata) if metadata.is_symlink() => {
                        return Err(traversal(format!(
                            "Dangling symlink detected (target does not exist): \"{}\"",
                            current.display()
                        )));
                    }
                    _ => {}
                }
            }
            Err(error) => {
                // ELOOP and anything unclassifiable fail closed: containment
                // cannot be verified, so the entry is skipped rather than
                // written.
                //
                // `ErrorKind::FilesystemLoop` would say this directly, but it is
                // still unstable (`io_error_more`, rust-lang#86442), so the two
                // raw codes are checked instead: `ELOOP` (40 on Linux/macOS) and
                // `ERROR_TOO_MANY_LINKS` (114 on Windows).
                if matches!(error.raw_os_error(), Some(40 | 114)) {
                    return Err(traversal(format!(
                        "Symlink loop detected in path: \"{}\"",
                        current.display()
                    )));
                }
                if error.kind() != std::io::ErrorKind::NotADirectory
                    && error.kind() != std::io::ErrorKind::InvalidFilename
                {
                    return Err(traversal(format!(
                        "Cannot verify path containment ({:?}): \"{}\"",
                        error.kind(),
                        current.display()
                    )));
                }
            }
        }
        if let Some(name) = current.file_name() {
            tail.push(name.to_owned());
        }
        current = parent;
    }
    Ok(path.to_path_buf())
}

/// `isRealPathWithinTeamDir` (`teamMemPaths.ts:183-206`): a missing team
/// directory cannot contain a symlink, so containment is vacuously true; any
/// other `realpath` failure fails closed.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_real_path_within_team_dir(real_candidate: &Path, team_dir: &Path) -> bool {
    match std::fs::canonicalize(team_dir) {
        Ok(real_team_dir) => is_within(real_candidate, &real_team_dir, true),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.kind() == std::io::ErrorKind::NotADirectory =>
        {
            true
        }
        Err(_) => false,
    }
}

/// `validateTeamMemKey` (`teamMemPaths.ts:265-284`): the two-pass containment
/// check legacy runs on every server-supplied key before it touches disk.
///
/// The lexical pass rejects `..` and prefix attacks (a sibling named
/// `team-evil` does not start with `team/`); the realpath pass then rejects a
/// pre-existing symlink inside the team directory pointing outward.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn validate_team_mem_key(
    team_dir: &Path,
    relative_key: &str,
) -> Result<PathBuf, PathTraversalError> {
    sanitize_path_key(relative_key)?;
    let root = lexical_resolve(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        team_dir,
    );
    let full_path = root.join(relative_key);
    let resolved = lexical_resolve(&root, &full_path);
    if !is_within(&resolved, &root, false) {
        return Err(traversal(format!(
            "Key escapes team memory directory: \"{relative_key}\""
        )));
    }
    let real_path = realpath_deepest_existing(&resolved)?;
    if !is_real_path_within_team_dir(&real_path, &root) {
        return Err(traversal(format!(
            "Key escapes team memory directory via symlink: \"{relative_key}\""
        )));
    }
    Ok(resolved)
}

/// `writeRemoteEntriesToLocal` (`index.ts:689-755`): the count of files whose
/// bytes actually changed.
///
/// Unchanged files are left alone on purpose — the memory-file caches key off
/// mtime, so rewriting identical content would show up as an edit. Legacy
/// parallelizes this (`Promise.all`); the port walks in sorted order, which
/// produces the same set of writes with a deterministic report.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn write_remote_entries_to_local(
    team_dir: &Path,
    entries: &BTreeMap<String, String>,
    max_file_size_bytes: u64,
) -> usize {
    let mut written = 0;
    for (relative_key, content) in entries {
        let Ok(target) = validate_team_mem_key(team_dir, relative_key) else {
            continue;
        };
        if content.len() as u64 > max_file_size_bytes {
            continue;
        }
        // Skip if on-disk content already matches (`index.ts:714-734`).
        if let Ok(existing) = std::fs::read(&target)
            && existing == content.as_bytes()
        {
            continue;
        }
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
            && std::fs::create_dir_all(parent).is_err()
        {
            continue;
        }
        if std::fs::write(&target, content.as_bytes()).is_ok() {
            written += 1;
        }
    }
    written
}
// ─── Public API: pull, push, sync (`index.ts:757-1191`) ─────

/// `pullTeamMemory` (`index.ts:770-867`): server wins per key, then the count of
/// files whose bytes changed.
///
/// `skip_etag_cache` is the full-sync flag `syncTeamMemory` passes — with it, the
/// GET is unconditional regardless of `state.last_known_checksum`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn pull_team_memory(
    state: &mut SyncState,
    eligibility: &TeamMemoryEligibility,
    repo_slug: Option<&str>,
    request: &TeamMemorySyncRequest,
    team_dir: &Path,
    skip_etag_cache: bool,
    transport: &dyn TeamMemoryTransport,
    max_retries: usize,
    delay_for: &dyn Fn(usize) -> Duration,
    sleep: &dyn Fn(Duration),
) -> PullOutcome {
    if !is_using_oauth(eligibility) {
        return PullOutcome {
            error: Some("OAuth not available".to_owned()),
            ..PullOutcome::default()
        };
    }
    if repo_slug.is_none() {
        return PullOutcome {
            error: Some("No git remote found".to_owned()),
            ..PullOutcome::default()
        };
    }

    let etag = if skip_etag_cache {
        None
    } else {
        state.last_known_checksum.clone()
    };
    let result = fetch_team_memory(
        state,
        request,
        etag.as_deref(),
        transport,
        max_retries,
        delay_for,
        sleep,
    );
    match result {
        FetchOutcome::Failed { error, .. } => PullOutcome {
            success: false,
            files_written: 0,
            entry_count: 0,
            not_modified: false,
            error: Some(error),
        },
        FetchOutcome::NotModified { .. } => PullOutcome {
            success: true,
            files_written: 0,
            entry_count: 0,
            not_modified: true,
            error: None,
        },
        FetchOutcome::Empty => {
            // The server holds nothing: clear stale per-key checksums so the
            // next push does not skip entries it believes are already there
            // (`index.ts:824-830`).
            state.server_checksums.clear();
            PullOutcome {
                success: true,
                ..PullOutcome::default()
            }
        }
        FetchOutcome::Data { data, .. } => {
            // A response without `entryChecksums` (a pre-#283027 deploy) leaves
            // the map empty, so the next push is a full snapshot rather than a
            // delta. It self-corrects on the first successful push.
            state.server_checksums = data.entry_checksums.clone();
            let files_written =
                write_remote_entries_to_local(team_dir, &data.entries, MAX_FILE_SIZE_BYTES);
            PullOutcome {
                success: true,
                files_written,
                entry_count: data.entries.len(),
                not_modified: false,
                error: None,
            }
        }
    }
}

/// `pushTeamMemory`'s inputs. Bundled so the signature stays readable — legacy
/// reads these from module scope.
#[derive(Clone, Debug)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PushContext<'a> {
    pub eligibility: &'a TeamMemoryEligibility,
    pub repo_slug: Option<&'a str>,
    pub request: &'a TeamMemorySyncRequest,
    pub team_dir: &'a Path,
    /// `MAX_FILE_SIZE_BYTES` in production; a test can tighten it.
    pub max_file_size_bytes: u64,
}

/// `pushTeamMemory` (`index.ts:889-1146`) — delta upload with optimistic
/// locking.
///
/// Local-wins-on-conflict is the deliberate opposite of [`sync_team_memory`]'s
/// pull-first order: this runs because the user just edited a file, and that
/// edit must not be silently discarded because a teammate pushed meanwhile.
/// Content-level merge is not attempted — see `index.ts:879-887` for the
/// reasoning the port inherits.
///
/// The three things that make the retry converge:
/// 1. Local hashes are computed **once**; only `server_checksums` changes.
/// 2. Each successful batch updates `server_checksums`, so a later failure
///    resumes from the uncommitted tail instead of re-uploading.
/// 3. A 412 refetches hashes only (`?view=hashes`), so keys the teammate's push
///    made identical drop out of the next delta naturally.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn push_team_memory(
    state: &mut SyncState,
    context: &PushContext<'_>,
    transport: &dyn TeamMemoryTransport,
) -> PushOutcome {
    if !is_using_oauth(context.eligibility) {
        return PushOutcome {
            error: Some("OAuth not available".to_owned()),
            error_type: Some(PushErrorType::NoOauth),
            ..PushOutcome::default()
        };
    }
    if context.repo_slug.is_none() {
        return PushOutcome {
            error: Some("No git remote found".to_owned()),
            error_type: Some(PushErrorType::NoRepo),
            ..PushOutcome::default()
        };
    }

    // Read (and secret-scan) the local tree exactly once. Conflict resolution
    // never re-reads from disk: the delta against a refreshed serverChecksums
    // already excludes server-origin content, so the user's edit survives.
    let local = read_local_team_memory(
        context.team_dir,
        state.server_max_entries,
        context.max_file_size_bytes,
    );
    let entries = local.entries;
    let skipped_secrets = local.skipped_secrets;

    let local_hashes: BTreeMap<String, String> = entries
        .iter()
        .map(|(key, content)| (key.clone(), hash_content(content)))
        .collect();

    let mut saw_conflict = false;
    let mut conflict_retries = 0usize;

    for conflict_attempt in 0..=MAX_CONFLICT_RETRIES {
        let delta: BTreeMap<String, String> = local_hashes
            .iter()
            .filter(|(key, local_hash)| state.server_checksums.get(*key) != Some(*local_hash))
            .map(|(key, _)| (key.clone(), entries[key].clone()))
            .collect();

        if delta.is_empty() {
            // Nothing to upload: the fast path after a fresh pull with no local
            // edits, and the convergence point after a 412 where the teammate's
            // push was a superset of ours.
            return PushOutcome {
                success: true,
                files_uploaded: 0,
                conflict: saw_conflict,
                conflict_retries,
                skipped_secrets,
                ..PushOutcome::default()
            };
        }

        let batches = batch_delta_by_bytes(&delta);
        let mut files_uploaded = 0usize;
        let mut last: Option<UploadResult> = None;

        for batch in &batches {
            // Cloned out because `state` is borrowed mutably by the call itself;
            // legacy reads `state.lastKnownChecksum` at the same point.
            let if_match = state.last_known_checksum.clone();
            let result = upload_team_memory(
                state,
                context.request,
                batch,
                if_match.as_deref(),
                transport,
            );
            let succeeded = result.success;
            last = Some(result);
            if !succeeded {
                break;
            }
            // The keys are on the server now; record the hashes we computed so
            // the next batch (or the conflict-loop retry) does not resend them.
            for key in batch.keys() {
                if let Some(hash) = local_hashes.get(key) {
                    state.server_checksums.insert(key.clone(), hash.clone());
                }
            }
            files_uploaded += batch.len();
        }

        // `batches` is non-empty (the delta was), so at least one PUT ran.
        let result = last.expect("a non-empty delta produces at least one batch");
        let put_batches = (batches.len() > 1).then_some(batches.len());

        if result.success {
            return PushOutcome {
                success: true,
                files_uploaded,
                checksum: result.checksum,
                conflict: saw_conflict,
                conflict_retries,
                put_batches,
                skipped_secrets,
                ..PushOutcome::default()
            };
        }

        if !result.conflict {
            // A structured 413 carries the effective per-org cap. Cache it so the
            // next push trims correctly; this push still fails, because
            // re-trimming mid-push would need a re-read and the delta
            // recomputed — and shrinking below the server's current count needs
            // `soft_delete_keys` anyway (`index.ts:1046-1059`).
            if let Some(max_entries) = result.server_max_entries {
                state.server_max_entries = Some(max_entries);
            }
            return PushOutcome {
                success: false,
                // Non-zero when earlier batches committed before this one
                // failed: those keys are on the server, and they will not be
                // re-uploaded because server_checksums was updated.
                files_uploaded,
                checksum: result.checksum,
                conflict: false,
                conflict_retries,
                put_batches,
                error: result.error,
                skipped_secrets,
                error_type: result.error_type,
                http_status: result.http_status,
                server_error_code: result.server_error_code,
                server_max_entries: result.server_max_entries,
                server_received_entries: result.server_received_entries,
            };
        }

        // 412: refresh the per-key hashes and retry with a tighter delta.
        saw_conflict = true;
        if conflict_attempt >= MAX_CONFLICT_RETRIES {
            return PushOutcome {
                success: false,
                conflict: true,
                conflict_retries,
                error: Some("Conflict resolution failed after retries".to_owned()),
                skipped_secrets,
                ..PushOutcome::default()
            };
        }
        conflict_retries += 1;

        match fetch_team_memory_hashes(state, context.request, transport) {
            Ok(probe) => {
                state.server_checksums = probe.entry_checksums;
            }
            Err(error) => {
                // A transient probe failure is fine: the push is failed and the
                // watcher retries on the next edit.
                return PushOutcome {
                    success: false,
                    conflict: true,
                    conflict_retries,
                    error: Some(format!("Conflict resolution hashes probe failed: {error}")),
                    skipped_secrets,
                    ..PushOutcome::default()
                };
            }
        }
    }

    PushOutcome {
        success: false,
        error: Some("Unexpected end of conflict resolution loop".to_owned()),
        conflict_retries,
        skipped_secrets,
        ..PushOutcome::default()
    }
}

/// `syncTeamMemory` (`index.ts:1153-1191`): pull first (server wins), then push
/// the delta. The full-sync order is what makes "deletions do not propagate"
/// visible — a pull restores the deleted file before the push can miss it.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn sync_team_memory(
    state: &mut SyncState,
    eligibility: &TeamMemoryEligibility,
    context: &PushContext<'_>,
    transport: &dyn TeamMemoryTransport,
    max_retries: usize,
    delay_for: &dyn Fn(usize) -> Duration,
    sleep: &dyn Fn(Duration),
) -> SyncOutcome {
    let pull = pull_team_memory(
        state,
        eligibility,
        context.repo_slug,
        context.request,
        context.team_dir,
        true,
        transport,
        max_retries,
        delay_for,
        sleep,
    );
    if !pull.success {
        return SyncOutcome {
            success: false,
            files_pulled: 0,
            files_pushed: 0,
            error: pull.error,
        };
    }
    let push = push_team_memory(state, context, transport);
    if !push.success {
        return SyncOutcome {
            success: false,
            files_pulled: pull.files_written,
            files_pushed: 0,
            error: push.error,
        };
    }
    SyncOutcome {
        success: true,
        files_pulled: pull.files_written,
        files_pushed: push.files_uploaded,
        error: None,
    }
}

// ─── Watcher (`watcher.ts`) ─────────────────────────────────

/// `isPermanentFailure` (`watcher.ts:53-73`): permanent means "retrying without
/// user action fails the same way".
///
/// * `no_oauth` / `no_repo` are pre-request client checks with no status.
/// * 4xx except 409/429 is a client error. 409 is a transient conflict — the
///   server state changed under us and a fresh push can succeed. 429 is a rate
///   limit, which the watcher's own backoff handles.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_permanent_failure(result: &PushOutcome) -> bool {
    if matches!(
        result.error_type,
        Some(PushErrorType::NoOauth) | Some(PushErrorType::NoRepo)
    ) {
        return true;
    }
    matches!(result.http_status, Some(status) if (400..500).contains(&status) && status != 409 && status != 429)
}

/// One watcher event. Legacy's `fs.watch` callback takes
/// `(eventType, filename)` and stats the path to tell an unlink from a write,
/// because `fs.watch` reports all three mutations as `rename`
/// (`watcher.ts:160-166`). A real Rust watcher would feed this; the state
/// machine below is what this port owns.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum WatcherEvent {
    /// A create or modify anywhere under the team directory.
    Changed { path: String },
    /// The path no longer exists — legacy's `ENOENT` from the disambiguating
    /// `stat`. This is the only event that clears suppression.
    Unlinked { path: String },
    /// `filename === null`: watch fired without naming a path.
    Unnamed,
}

/// What the watcher decided to do with an event. Returned rather than performed
/// so the debounce timer stays the caller's (this crate has no task scheduler in
/// the sync path) and tests can assert the decision.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum WatcherDecision {
    /// Nothing to do.
    Idle,
    /// Start (or restart) the debounce timer for [`DEBOUNCE_MS`]; on expiry call
    /// [`TeamMemoryWatcher::ready_to_push`].
    SchedulePush,
    /// Suppression was cleared by an unlink; the caller should schedule a push
    /// (legacy's `pushSuppressedReason = null` then `schedulePush()`).
    ClearedSuppression { reason: String },
}

/// `watcher.ts`'s module state as a struct: the debounce flag, the in-flight
/// flag, the pending-changes flag and the suppression reason.
///
/// The suppression exists because of a measured incident (`watcher.ts:45-51`:
/// one no-oauth device emitted 167K push events over 2.5 days, driven by other
/// sessions' writes into the shared team directory). It persists until an
/// unlink — a file deletion is the user's recovery action for the
/// too-many-entries case — or until the session restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamMemoryWatcher {
    /// The reason a permanent failure suppressed pushes, if any.
    pub suppressed_reason: Option<String>,
    pub has_pending_changes: bool,
    pub push_in_progress: bool,
    /// Set when a push finished while changes were pending, so the caller
    /// re-arms instead of dropping the edit.
    pub push_requested_during_push: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TeamMemoryWatcher {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    /// `isPermanentFailure` result for a failed push, recorded once: the first
    /// suppression wins, and a later failure does not overwrite its reason
    /// (`watcher.ts:103-111`).
    ///
    /// The reason spelling is legacy's: `http_<status>` when a status exists,
    /// otherwise the `errorType` (or `"unknown"`).
    pub fn record_push_result(&mut self, result: &PushOutcome) {
        if result.success {
            self.has_pending_changes = false;
            return;
        }
        if is_permanent_failure(result) && self.suppressed_reason.is_none() {
            self.suppressed_reason = Some(match result.http_status {
                Some(status) => format!("http_{status}"),
                None => result
                    .error_type
                    .map(|error_type| error_type.as_str().to_owned())
                    .unwrap_or_else(|| "unknown".to_owned()),
            });
        }
    }

    /// `schedulePush`'s guard (`watcher.ts:132-134`): a suppressed watcher drops
    /// the event silently.
    pub fn on_watch_event(&mut self, event: &WatcherEvent) -> WatcherDecision {
        match event {
            WatcherEvent::Unnamed => {
                if self.suppressed_reason.is_some() {
                    // Legacy returns before scheduling in this arm
                    // (`watcher.ts:183-186`): `filename === null` cannot be
                    // stat'd, so it cannot clear suppression.
                    return WatcherDecision::Idle;
                }
                self.has_pending_changes = true;
                WatcherDecision::SchedulePush
            }
            WatcherEvent::Changed { .. } => {
                if self.suppressed_reason.is_some() {
                    return WatcherDecision::Idle;
                }
                self.has_pending_changes = true;
                WatcherDecision::SchedulePush
            }
            WatcherEvent::Unlinked { .. } => {
                let Some(reason) = self.suppressed_reason.take() else {
                    self.has_pending_changes = true;
                    return WatcherDecision::SchedulePush;
                };
                self.has_pending_changes = true;
                WatcherDecision::ClearedSuppression { reason }
            }
        }
    }

    /// The debounce timer fired. Legacy re-arms when a push is already running
    /// (`watcher.ts:138-145`); the caller owns the clock, so this reports which
    /// branch it is on.
    pub fn ready_to_push(&mut self) -> WatcherDecision {
        if self.push_in_progress {
            return WatcherDecision::SchedulePush;
        }
        if self.suppressed_reason.is_some() {
            return WatcherDecision::Idle;
        }
        self.push_in_progress = true;
        WatcherDecision::SchedulePush
    }

    /// `executePush`'s `finally` (`watcher.ts:123-126`).
    pub fn finish_push(&mut self) {
        self.push_in_progress = false;
    }

    /// `stopTeamMemoryWatcher`'s flush condition (`watcher.ts:345-351`): pending
    /// changes, no suppression, and not already pushing.
    pub fn should_flush_on_stop(&self) -> bool {
        self.has_pending_changes && self.suppressed_reason.is_none() && !self.push_in_progress
    }
}

// ─── Repo slug (`utils/git.ts:getGithubRepo`, `detectRepository.ts`) ──

/// `looksLikeRealHostname` (`detectRepository.ts`): a dot and an all-alphabetic
/// last segment. That rejects SSH config aliases like `github.com-work`, whose
/// last segment is `com-work`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn looks_like_real_hostname(host: &str) -> bool {
    if !host.contains('.') {
        return false;
    }
    let Some(last) = host.rsplit('.').next() else {
        return false;
    };
    !last.is_empty() && last.chars().all(|c| c.is_ascii_alphabetic())
}

/// `parseGitRemote` (`detectRepository.ts`), restricted to the two shapes that
/// carry `owner/name`: `git@host:owner/repo(.git)` and
/// `(https|http|ssh|git)://[user@]host[:port]/owner/repo(.git)`.
///
/// The port returns `(host, owner, name)` so a caller can decide about
/// `github.com`; [`github_repo`] is the shipped predicate.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_git_remote(input: &str) -> Option<(String, String, String)> {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        let (owner, name) = path.split_once('/')?;
        if !name.contains('/') {
            let name = name.strip_suffix(".git").unwrap_or(name);
            if looks_like_real_hostname(host) && !owner.is_empty() && !name.is_empty() {
                return Some((host.to_owned(), owner.to_owned(), name.to_owned()));
            }
        }
        return None;
    }
    for scheme in ["https://", "http://", "ssh://", "git://"] {
        let Some(rest) = trimmed.strip_prefix(scheme) else {
            continue;
        };
        let (authority, path) = rest.split_once('/')?;
        let host_with_port = authority.rsplit('@').next().unwrap_or(authority);
        let host = host_with_port.split(':').next().unwrap_or(host_with_port);
        let (owner, name) = path.split_once('/')?;
        if name.contains('/') {
            return None;
        }
        let name = name.strip_suffix(".git").unwrap_or(name);
        if !looks_like_real_hostname(host) || owner.is_empty() || name.is_empty() {
            return None;
        }
        // Only HTTPS keeps the port: an SSH/git port is not usable for a web
        // URL, so legacy drops it (`detectRepository.ts`).
        let host = match scheme {
            "https://" | "http://" => host_with_port.to_owned(),
            _ => host.to_owned(),
        };
        return Some((host, owner.to_owned(), name.to_owned()));
    }
    None
}

/// `getGithubRepo()` (`src/utils/git.ts`): `owner/name` **only** for
/// `github.com`, because every caller assumes a GitHub repo. A GHE remote
/// returns `None`, which is what makes the watcher skip sync rather than fail
/// noisily with `no_repo` forever (`watcher.ts:240-243`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn github_repo(remote_url: &str) -> Option<String> {
    let (host, owner, name) = parse_git_remote(remote_url)?;
    if host != "github.com" {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

/// The process-level production entry points. Kept in one place so the wiring
/// lane has a single call site to reach.

/// Resolve the live sync request, or `None` when the caller should not sync:
/// no OAuth token, no first-party base, or no github.com remote.
///
/// Every leg fails open (`None`), matching the service's catch-all arms — a
/// session without team memory must never be blocked by its absence.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn process_team_memory_request()
-> Option<(TeamMemorySyncRequest, TeamMemoryEligibility, String)> {
    let config_dir = crate::auth::config_dir().ok()?;
    let (access_token, scopes) = crate::auth::settings_sync_oauth_tokens(&config_dir)?;
    let base_api_url = configured_sync_base_url(|name| std::env::var(name).ok())
        .or_else(|| crate::auth::configured_api_base_url().ok())?;
    let repo_slug = github_repo(&git_remote_url()?)?;
    let eligibility = TeamMemoryEligibility {
        api_provider_first_party: provider_is_first_party(),
        base_url_first_party: reqwest::Url::parse(&base_api_url)
            .map(|url| crate::api::is_first_party_base_url(&url))
            .unwrap_or(false),
        oauth_access_token: Some(access_token.clone()),
        oauth_scopes: scopes,
    };
    let request = TeamMemorySyncRequest {
        base_api_url,
        repo_slug: repo_slug.clone(),
        access_token,
        user_agent: crate::policy_limits::claude_code_user_agent(),
    };
    Some((request, eligibility, repo_slug))
}

/// `getAPIProvider() === 'firstParty'`: none of the three third-party provider
/// flags is on. The same test `rust/settings_sync.rs`'s `process_context` uses —
/// this crate has no single exported predicate for it, and a fourth copy of the
/// flag list would be worse than the duplication.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn provider_is_first_party() -> bool {
    ![
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ]
    .iter()
    .any(|name| std::env::var(name).is_ok_and(|value| crate::config::is_env_truthy(&value)))
}

/// `git config --get remote.origin.url` in the current directory. Legacy's
/// `getRemoteUrl()` reads the same config key through its git wrapper.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn git_remote_url() -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["config", "--get", "remote.origin.url"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!url.is_empty()).then_some(url)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // ─── fixtures ───────────────────────────────────────────

    fn eligible() -> TeamMemoryEligibility {
        TeamMemoryEligibility {
            api_provider_first_party: true,
            base_url_first_party: true,
            oauth_access_token: Some("token".to_owned()),
            oauth_scopes: vec![
                crate::policy_limits::CLAUDE_AI_INFERENCE_SCOPE.to_owned(),
                CLAUDE_AI_PROFILE_SCOPE.to_owned(),
            ],
        }
    }

    fn request() -> TeamMemorySyncRequest {
        TeamMemorySyncRequest {
            base_api_url: "https://api.anthropic.com".to_owned(),
            repo_slug: "owner/repo".to_owned(),
            access_token: "token".to_owned(),
            user_agent: "claude-code/test".to_owned(),
        }
    }

    /// One scripted response, plus whether the request carried `If-Match` /
    /// `If-None-Match` — the conditional-request assertions read those.
    #[derive(Clone, Debug)]
    struct Scripted {
        status: u16,
        etag: Option<String>,
        body: String,
    }

    impl Scripted {
        fn json(status: u16, body: Value) -> Self {
            Self {
                status,
                etag: None,
                body: crate::json::stringify_js(&body),
            }
        }
    }

    #[derive(Default)]
    struct FakeTransport {
        responses: RefCell<Vec<Scripted>>,
        requests: RefCell<Vec<TeamMemoryHttpRequest>>,
    }

    impl FakeTransport {
        fn new(responses: Vec<Scripted>) -> Self {
            Self {
                responses: RefCell::new(responses),
                requests: RefCell::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<TeamMemoryHttpRequest> {
            self.requests.borrow().clone()
        }

        fn urls(&self) -> Vec<String> {
            self.requests
                .borrow()
                .iter()
                .map(|request| request.url.clone())
                .collect()
        }
    }

    impl TeamMemoryTransport for FakeTransport {
        fn send(
            &self,
            request: &TeamMemoryHttpRequest,
        ) -> Result<TeamMemoryHttpResponse, TeamMemoryTransportError> {
            self.requests.borrow_mut().push(request.clone());
            let mut responses = self.responses.borrow_mut();
            if responses.is_empty() {
                panic!("FakeTransport ran out of scripted responses; got {request:?}");
            }
            let scripted = responses.remove(0);
            Ok(TeamMemoryHttpResponse {
                status: scripted.status,
                etag: scripted.etag,
                body: scripted.body,
            })
        }
    }

    fn no_sleep(_: Duration) {}
    fn no_delay(_: usize) -> Duration {
        Duration::from_millis(0)
    }

    fn team_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("a temp dir")
    }

    fn envelope(entries: &[(&str, &str)], checksums: &[(&str, &str)]) -> Value {
        let entries: serde_json::Map<String, Value> = entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), Value::String((*value).to_owned())))
            .collect();
        let checksums: serde_json::Map<String, Value> = checksums
            .iter()
            .map(|(key, value)| ((*key).to_owned(), Value::String((*value).to_owned())))
            .collect();
        serde_json::json!({
            "organizationId": "org_1",
            "repo": "owner/repo",
            "version": 3,
            "lastModified": "2026-01-01T00:00:00Z",
            "checksum": "abc123",
            "content": { "entries": entries, "entryChecksums": checksums },
        })
    }

    fn push_context<'a>(
        eligibility: &'a TeamMemoryEligibility,
        request: &'a TeamMemorySyncRequest,
        team_dir: &'a Path,
    ) -> PushContext<'a> {
        PushContext {
            eligibility,
            repo_slug: Some("owner/repo"),
            request,
            team_dir,
            max_file_size_bytes: MAX_FILE_SIZE_BYTES,
        }
    }

    // ─── hashContent (`index.ts:129-136`) ───────────────────

    /// The format is the wire contract: `sha256:` + lowercase hex over the
    /// UTF-8 bytes, no prefix, no trailing newline. Both halves matter — a hash
    /// of the escaped JSON string, or of UTF-16 code units, would silently make
    /// every push a full snapshot.
    #[test]
    fn hash_content_is_sha256_of_utf8_bytes_with_the_server_prefix() {
        // The well-known SHA-256 of the empty string.
        assert_eq!(
            hash_content(""),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // ASCII: hash of the bytes "abc" is well-known too.
        assert_eq!(
            hash_content("abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Non-ASCII must hash its UTF-8 bytes (2 bytes for é), not UTF-16 units
        // and not an escaped "\\u00e9".
        assert_eq!(
            hash_content("é"),
            format!(
                "sha256:{}",
                crate::policy_limits::hex_sha256("é".as_bytes())
            )
        );
        assert_ne!(
            hash_content("é"),
            format!("sha256:{}", crate::policy_limits::hex_sha256(br"\u00e9"))
        );
        // Stable across calls, and content-sensitive.
        assert_eq!(hash_content("same"), hash_content("same"));
        assert_ne!(hash_content("same"), hash_content("same\n"));
    }

    // ─── batchDeltaByBytes (`index.ts:415-460`) ────────────

    #[test]
    fn batching_is_empty_for_an_empty_delta_and_one_batch_for_a_small_one() {
        assert!(batch_delta_by_bytes(&BTreeMap::new()).is_empty());
        let mut delta = BTreeMap::new();
        delta.insert("MEMORY.md".to_owned(), "hello".to_owned());
        delta.insert("patterns.md".to_owned(), "world".to_owned());
        let batches = batch_delta_by_bytes(&delta);
        assert_eq!(batches.len(), 1, "a tiny delta must not split");
        assert_eq!(batches[0], delta);
    }

    /// Keys are consumed in sorted order, so batches are deterministic — the
    /// property the ETag chain depends on when a partial commit is retried.
    #[test]
    fn batching_sorts_keys_and_splits_on_the_byte_cap() {
        let mut delta = BTreeMap::new();
        // Inserted out of order on purpose.
        delta.insert("zzz.md".to_owned(), "z".repeat(120_000));
        delta.insert("aaa.md".to_owned(), "a".repeat(120_000));
        let batches = batch_delta_by_bytes(&delta);
        assert_eq!(
            batches.len(),
            2,
            "two 120KB entries cannot share a 200KB body"
        );
        let first: Vec<&String> = batches[0].keys().collect();
        assert_eq!(
            first,
            vec!["aaa.md"],
            "the alphabetically-first key goes first"
        );
        let second: Vec<&String> = batches[1].keys().collect();
        assert_eq!(second, vec!["zzz.md"]);
    }

    /// A single entry over the cap goes into its own solo batch rather than
    /// being dropped: `MAX_FILE_SIZE_BYTES` already caps a file at 250K, and a
    /// solo 250K body is under the gateway's real threshold.
    #[test]
    fn batching_gives_an_oversized_entry_its_own_batch() {
        let mut delta = BTreeMap::new();
        delta.insert("big.md".to_owned(), "x".repeat(MAX_PUT_BODY_BYTES + 1_000));
        delta.insert("small.md".to_owned(), "y".to_owned());
        let batches = batch_delta_by_bytes(&delta);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].keys().collect::<Vec<_>>(), vec!["big.md"]);
        assert_eq!(batches[1].keys().collect::<Vec<_>>(), vec!["small.md"]);
    }

    // ─── eligibility / endpoint ─────────────────────────────

    /// `isUsingOAuth` needs the profile scope *and* the inference scope, unlike
    /// `settings_sync::is_using_oauth`. Dropping either leg must close the gate.
    #[test]
    fn oauth_requires_both_scopes_and_a_first_party_base() {
        assert!(is_team_memory_sync_available(&eligible()));

        let mut no_profile = eligible();
        no_profile.oauth_scopes = vec![crate::policy_limits::CLAUDE_AI_INFERENCE_SCOPE.to_owned()];
        assert!(!is_team_memory_sync_available(&no_profile));

        let mut no_inference = eligible();
        no_inference.oauth_scopes = vec![CLAUDE_AI_PROFILE_SCOPE.to_owned()];
        assert!(!is_team_memory_sync_available(&no_inference));

        let mut third_party = eligible();
        third_party.api_provider_first_party = false;
        assert!(!is_team_memory_sync_available(&third_party));

        let mut relayed = eligible();
        relayed.base_url_first_party = false;
        assert!(!is_team_memory_sync_available(&relayed));

        let mut no_token = eligible();
        no_token.oauth_access_token = Some("  ".to_owned());
        assert!(!is_team_memory_sync_available(&no_token));
    }

    #[test]
    fn endpoint_encodes_the_repo_slug_and_the_hashes_probe_appends_a_query() {
        assert_eq!(
            endpoint("https://api.anthropic.com", "owner/repo"),
            "https://api.anthropic.com/api/claude_code/team_memory?repo=owner%2Frepo"
        );
        // A trailing slash on the base must not double up.
        assert_eq!(
            endpoint("https://api.anthropic.com/", "owner/repo"),
            "https://api.anthropic.com/api/claude_code/team_memory?repo=owner%2Frepo"
        );
        assert_eq!(
            request().hashes_url(),
            "https://api.anthropic.com/api/claude_code/team_memory?repo=owner%2Frepo&view=hashes"
        );
    }

    #[test]
    fn auth_headers_are_bearer_beta_and_user_agent_in_that_order() {
        let headers = request().auth_headers().expect("a token is present");
        assert_eq!(headers[0].0, "Authorization");
        assert_eq!(headers[0].1, "Bearer token");
        assert_eq!(headers[1].0, "anthropic-beta");
        assert_eq!(headers[1].1, crate::policy_limits::OAUTH_BETA_HEADER);
        assert_eq!(headers[2].0, "User-Agent");

        let mut empty = request();
        empty.access_token = "  ".to_owned();
        assert_eq!(
            empty.auth_headers().unwrap_err(),
            "No OAuth token available for team memory sync"
        );
    }

    /// `TEAM_MEMORY_SYNC_URL` wins over the configured base; blank reads as
    /// unset so an empty env var cannot produce a URL like `/api/...`.
    #[test]
    fn sync_url_env_override_ignores_blank_values() {
        assert_eq!(
            configured_sync_base_url(
                |name| (name == TEAM_MEMORY_SYNC_URL_ENV).then(|| "http://127.0.0.1:9/".to_owned())
            ),
            Some("http://127.0.0.1:9/".to_owned())
        );
        assert_eq!(configured_sync_base_url(|_| Some("   ".to_owned())), None);
        assert_eq!(configured_sync_base_url(|_| None), None);
    }

    // ─── fetch: 404 is empty, 304 is not-modified ──────────

    /// 404 means "the server has nothing yet" and is a **success**, not an
    /// error. It also clears the ETag so the next GET is unconditional — a
    /// stale checksum would otherwise keep producing 304 against content that
    /// no longer exists.
    #[test]
    fn a_404_is_empty_not_an_error_and_clears_the_etag() {
        let dir = team_dir();
        let mut state = create_sync_state();
        state.last_known_checksum = Some("stale".to_owned());
        state
            .server_checksums
            .insert("MEMORY.md".to_owned(), "sha256:x".to_owned());

        let transport = FakeTransport::new(vec![Scripted {
            status: 404,
            etag: None,
            body: String::new(),
        }]);
        let outcome = pull_team_memory(
            &mut state,
            &eligible(),
            Some("owner/repo"),
            &request(),
            dir.path(),
            false,
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(outcome.success, "404 is a success with no data");
        assert_eq!(outcome.entry_count, 0);
        assert_eq!(outcome.files_written, 0);
        assert!(!outcome.not_modified);
        assert_eq!(outcome.error, None);
        assert_eq!(state.last_known_checksum, None, "the ETag is dropped");
        assert!(
            state.server_checksums.is_empty(),
            "stale per-key checksums must be cleared so the next push is not a no-op"
        );
    }

    /// 304 short-circuits the pull: no writes, `not_modified: true`, and the
    /// ETag is carried through unchanged.
    #[test]
    fn a_304_is_not_modified_and_writes_nothing() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "local").unwrap();
        let mut state = create_sync_state();
        state.last_known_checksum = Some("etag-1".to_owned());

        let transport = FakeTransport::new(vec![Scripted {
            status: 304,
            etag: Some("\"etag-1\"".to_owned()),
            body: String::new(),
        }]);
        let outcome = pull_team_memory(
            &mut state,
            &eligible(),
            Some("owner/repo"),
            &request(),
            dir.path(),
            false,
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(outcome.success);
        assert!(outcome.not_modified);
        assert_eq!(outcome.files_written, 0);
        // The conditional header went out.
        let sent = transport.requests();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0]
                .headers
                .iter()
                .any(|(name, value)| name == "If-None-Match" && value == "\"etag-1\""),
            "a cached ETag must produce If-None-Match, got {:?}",
            sent[0].headers
        );
        // …and the local file was left alone.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("MEMORY.md")).unwrap(),
            "local"
        );
    }

    /// `skipEtagCache` is what `syncTeamMemory` passes: the GET must go out
    /// unconditionally even with a known checksum.
    #[test]
    fn skip_etag_cache_sends_no_if_none_match() {
        let dir = team_dir();
        let mut state = create_sync_state();
        state.last_known_checksum = Some("etag-1".to_owned());
        let transport = FakeTransport::new(vec![Scripted::json(404, Value::Null)]);
        let _ = pull_team_memory(
            &mut state,
            &eligible(),
            Some("owner/repo"),
            &request(),
            dir.path(),
            true,
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        let sent = transport.requests();
        assert!(
            sent[0]
                .headers
                .iter()
                .all(|(name, _)| name != "If-None-Match"),
            "skip_etag_cache must not send If-None-Match"
        );
    }

    // ─── pull: server wins, deletions do not propagate ─────

    /// The documented asymmetry: pull overwrites local bytes with server bytes,
    /// **and** restores a file the user deleted locally. That second half is the
    /// whole of "deletions do not propagate".
    #[test]
    fn pull_overwrites_and_restores_a_locally_deleted_file() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "stale local").unwrap();
        // `patterns.md` exists only on the server (the user deleted it locally).
        let transport = FakeTransport::new(vec![Scripted::json(
            200,
            envelope(
                &[("MEMORY.md", "server truth"), ("patterns.md", "restored")],
                &[("MEMORY.md", "sha256:aaa"), ("patterns.md", "sha256:bbb")],
            ),
        )]);
        let mut state = create_sync_state();
        let outcome = pull_team_memory(
            &mut state,
            &eligible(),
            Some("owner/repo"),
            &request(),
            dir.path(),
            true,
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );

        assert!(outcome.success);
        assert!(!outcome.not_modified);
        assert_eq!(
            outcome.entry_count, 2,
            "the count is what the SERVER returned"
        );
        assert_eq!(
            outcome.files_written, 2,
            "both files actually changed on disk"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("MEMORY.md")).unwrap(),
            "server truth",
            "pull must overwrite a stale local copy (server wins per key)"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("patterns.md")).unwrap(),
            "restored",
            "a locally deleted file comes back on the next pull"
        );
        // serverChecksums was refreshed from the envelope.
        assert_eq!(
            state.server_checksums.get("MEMORY.md"),
            Some(&"sha256:aaa".to_owned())
        );
        assert_eq!(state.last_known_checksum, Some("abc123".to_owned()));
    }

    /// An unchanged file keeps its bytes and is not rewritten (the mtime feeds
    /// the memory-file caches, so a spurious write would look like an edit).
    #[test]
    fn pull_skips_files_whose_bytes_already_match() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "identical").unwrap();
        let transport = FakeTransport::new(vec![Scripted::json(
            200,
            envelope(&[("MEMORY.md", "identical")], &[("MEMORY.md", "sha256:a")]),
        )]);
        let mut state = create_sync_state();
        let outcome = pull_team_memory(
            &mut state,
            &eligible(),
            Some("owner/repo"),
            &request(),
            dir.path(),
            true,
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(outcome.success);
        assert_eq!(outcome.entry_count, 1);
        assert_eq!(outcome.files_written, 0, "identical bytes are not a write");
    }

    /// A server key that tries to escape the team directory is skipped, and it
    /// does not abort the batch.
    #[test]
    fn pull_refuses_traversal_keys_and_keeps_the_rest() {
        // The team directory is a child of the temp dir, so an escaping key has
        // a fully controlled destination to prove itself absent from.
        let outer = team_dir();
        let dir = outer.path().join("team");
        std::fs::create_dir_all(&dir).unwrap();
        let transport = FakeTransport::new(vec![Scripted::json(
            200,
            envelope(
                &[
                    ("../escaped.md", "nope"),
                    ("nested/ok.md", "yes"),
                    ("/absolute.md", "nope"),
                ],
                &[],
            ),
        )]);
        let mut state = create_sync_state();
        let outcome = pull_team_memory(
            &mut state,
            &eligible(),
            Some("owner/repo"),
            &request(),
            &dir,
            true,
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(outcome.success);
        assert_eq!(outcome.entry_count, 3);
        assert_eq!(outcome.files_written, 1, "only the safe key is written");
        assert_eq!(
            std::fs::read_to_string(dir.join("nested/ok.md")).unwrap(),
            "yes"
        );
        assert!(
            !outer.path().join("escaped.md").exists(),
            "../escaped.md must not escape the team directory"
        );
    }

    /// A pull with no OAuth never issues a request, and reports the legacy
    /// sentence.
    #[test]
    fn pull_without_oauth_never_sends_a_request() {
        let dir = team_dir();
        let transport = FakeTransport::new(vec![]);
        let mut state = create_sync_state();
        let mut ineligible = eligible();
        ineligible.oauth_access_token = None;
        let outcome = pull_team_memory(
            &mut state,
            &ineligible,
            Some("owner/repo"),
            &request(),
            dir.path(),
            true,
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(!outcome.success);
        assert_eq!(outcome.error.as_deref(), Some("OAuth not available"));
        assert!(transport.requests().is_empty());
    }

    // ─── push: the delta ───────────────────────────────────

    /// The delta rule: a key whose local hash equals `serverChecksums` is not
    /// uploaded. This is the fast path after a pull with no edits, and it is
    /// what keeps a warm session from re-uploading the whole directory.
    #[test]
    fn push_skips_keys_whose_hash_matches_the_server() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "same content").unwrap();
        std::fs::write(dir.path().join("patterns.md"), "edited").unwrap();

        let mut state = create_sync_state();
        state
            .server_checksums
            .insert("MEMORY.md".to_owned(), hash_content("same content"));
        state
            .server_checksums
            .insert("patterns.md".to_owned(), hash_content("the old content"));

        let transport = FakeTransport::new(vec![Scripted::json(
            200,
            serde_json::json!({"checksum": "new-etag"}),
        )]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );

        assert!(outcome.success, "got {outcome:?}");
        assert_eq!(outcome.files_uploaded, 1, "only the edited key goes up");
        let sent = transport.requests();
        assert_eq!(sent.len(), 1);
        let body: Value = serde_json::from_str(sent[0].body.as_deref().unwrap()).unwrap();
        let entries = body.get("entries").unwrap().as_object().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.get("patterns.md").and_then(Value::as_str),
            Some("edited")
        );
        assert!(
            entries.get("MEMORY.md").is_none(),
            "the unchanged key must not be uploaded"
        );
        // The successful upload recorded the new hash, so a second push is a
        // no-op — this is what makes the loop converge.
        assert_eq!(
            state.server_checksums.get("patterns.md"),
            Some(&hash_content("edited"))
        );
    }

    /// Nothing changed at all ⇒ zero PUTs and `success: true`.
    #[test]
    fn push_with_no_delta_sends_no_put() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "content").unwrap();
        let mut state = create_sync_state();
        state
            .server_checksums
            .insert("MEMORY.md".to_owned(), hash_content("content"));
        let transport = FakeTransport::new(vec![]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );
        assert!(outcome.success);
        assert_eq!(outcome.files_uploaded, 0);
        assert!(!outcome.conflict);
        assert!(transport.requests().is_empty(), "no PUT for an empty delta");
    }

    /// The first batch commits, the second conflicts: the reported
    /// `files_uploaded` counts the committed one, and its keys are not resent.
    #[test]
    fn a_partial_commit_reports_the_uploaded_batches_and_resumes_from_the_tail() {
        let dir = team_dir();
        std::fs::write(dir.path().join("aaa.md"), "a".repeat(120_000)).unwrap();
        std::fs::write(dir.path().join("zzz.md"), "z".repeat(120_000)).unwrap();
        let mut state = create_sync_state();

        let transport = FakeTransport::new(vec![
            // batch 1 (aaa.md) commits
            Scripted::json(200, serde_json::json!({"checksum": "etag-1"})),
            // batch 2 (zzz.md) conflicts
            Scripted::json(412, Value::Null),
            // hashes probe: aaa.md is on the server, zzz.md is not
            Scripted::json(
                200,
                serde_json::json!({
                    "version": 4,
                    "checksum": "etag-1",
                    "entryChecksums": {"aaa.md": hash_content(&"a".repeat(120_000))},
                }),
            ),
            // the retry's sole batch (zzz.md) succeeds
            Scripted::json(200, serde_json::json!({"checksum": "etag-2"})),
        ]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );

        assert!(outcome.success, "got {outcome:?}");
        assert!(outcome.conflict, "a conflict happened before convergence");
        assert_eq!(outcome.conflict_retries, 1);
        // `filesUploaded` is re-zeroed at the top of every conflict-loop
        // iteration (`index.ts:1000`), so the converged retry reports only what
        // IT uploaded — the first batch's key is already recorded in
        // `server_checksums` and is not resent. Likewise `put_batches` describes
        // the converging iteration, which had one batch.
        assert_eq!(outcome.files_uploaded, 1);
        assert_eq!(outcome.put_batches, None);
        // Both keys are on the server now.
        assert_eq!(state.server_checksums.len(), 2);

        let urls = transport.urls();
        assert_eq!(urls.len(), 4);
        assert!(
            urls[2].ends_with("&view=hashes"),
            "the probe URL: {}",
            urls[2]
        );
        // The retry's body carries zzz.md only — aaa.md already matched.
        let retry_body: Value =
            serde_json::from_str(transport.requests()[3].body.as_deref().unwrap()).unwrap();
        let retry_entries = retry_body.get("entries").unwrap().as_object().unwrap();
        assert_eq!(retry_entries.len(), 1);
        assert!(retry_entries.contains_key("zzz.md"));
    }

    /// 412 triggers exactly one `?view=hashes` probe, and the retry that follows
    /// carries `If-Match` with the checksum the probe returned. Two conflicts in
    /// a row exhausts the budget (`MAX_CONFLICT_RETRIES = 2`: attempts 0 and 1).
    #[test]
    fn a_412_probes_hashes_then_retries_once() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "mine").unwrap();
        let mut state = create_sync_state();
        state.last_known_checksum = Some("etag-old".to_owned());

        let transport = FakeTransport::new(vec![
            Scripted::json(412, Value::Null),
            Scripted::json(
                200,
                serde_json::json!({
                    "version": 2,
                    "checksum": "etag-new",
                    "entryChecksums": {"MEMORY.md": "sha256:teammate"},
                }),
            ),
            Scripted::json(200, serde_json::json!({"checksum": "etag-final"})),
        ]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );

        assert!(
            outcome.success,
            "local wins, so the retry must succeed: {outcome:?}"
        );
        assert!(outcome.conflict);
        assert_eq!(outcome.conflict_retries, 1);
        assert_eq!(outcome.files_uploaded, 1);

        let sent = transport.requests();
        assert_eq!(sent.len(), 3, "412 → probe → retry");
        assert!(sent[1].url.ends_with("&view=hashes"));
        // First PUT used the stale ETag; the retry uses the probed one.
        let if_match = |request: &TeamMemoryHttpRequest| {
            request
                .headers
                .iter()
                .find(|(name, _)| name == "If-Match")
                .map(|(_, value)| value.clone())
        };
        assert_eq!(if_match(&sent[0]).as_deref(), Some("\"etag-old\""));
        assert_eq!(if_match(&sent[2]).as_deref(), Some("\"etag-new\""));
        // The probe first refreshed serverChecksums to the teammate's value — which
        // is why the retry's delta still contained our key (our hash differs) —
        // and the retry's success then recorded OUR hash, exactly as
        // `index.ts:1012-1014` does after a committed batch. That overwrite is
        // what makes the next push a no-op, so assert the final value, not the
        // intermediate one.
        assert_eq!(
            state.server_checksums.get("MEMORY.md"),
            Some(&hash_content("mine")),
            "a committed batch records the local hash it uploaded"
        );
        assert_ne!(
            state.server_checksums.get("MEMORY.md").map(String::as_str),
            Some("sha256:teammate"),
            "the teammate's probed value must not survive our committed upload"
        );
    }

    /// Two consecutive 412s exhaust `MAX_CONFLICT_RETRIES` and fail with the
    /// legacy sentence.
    ///
    /// The loop runs `0..=MAX_CONFLICT_RETRIES` inclusive (`index.ts:956-960`),
    /// so attempt 2 *does* issue one more PUT, sees its 412, and only then gives
    /// up: PUT, probe, PUT, probe, PUT.
    #[test]
    fn repeated_conflicts_give_up_after_the_retry_budget() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "mine").unwrap();
        let mut state = create_sync_state();
        let transport = FakeTransport::new(vec![
            Scripted::json(412, Value::Null),
            Scripted::json(
                200,
                serde_json::json!({"version": 1, "checksum": "e1", "entryChecksums": {}}),
            ),
            Scripted::json(412, Value::Null),
            Scripted::json(
                200,
                serde_json::json!({"version": 2, "checksum": "e2", "entryChecksums": {}}),
            ),
            Scripted::json(412, Value::Null),
        ]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );
        assert!(!outcome.success);
        assert!(outcome.conflict);
        assert_eq!(outcome.conflict_retries, 2);
        assert_eq!(
            outcome.error.as_deref(),
            Some("Conflict resolution failed after retries")
        );
        let urls = transport.urls();
        assert_eq!(urls.len(), 5, "PUT, probe, PUT, probe, PUT — got {urls:?}");
        assert!(urls[1].ends_with("&view=hashes"));
        assert!(urls[3].ends_with("&view=hashes"));
    }

    /// A probe that fails (a pre-#283027 deploy, or a transient error) fails the
    /// push with the legacy sentence rather than silently sending a full
    /// snapshot mid-conflict.
    #[test]
    fn a_failed_hashes_probe_fails_the_push() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "mine").unwrap();
        let mut state = create_sync_state();
        let transport = FakeTransport::new(vec![
            Scripted::json(412, Value::Null),
            // 200 without entryChecksums: the deploy predates #283027.
            Scripted::json(200, serde_json::json!({"version": 1, "checksum": "e1"})),
        ]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );
        assert!(!outcome.success);
        assert!(outcome.conflict);
        assert_eq!(
            outcome.error.as_deref(),
            Some(
                "Conflict resolution hashes probe failed: Server did not return entryChecksums \
(?view=hashes unsupported)"
            )
        );
    }

    // ─── 413: the structured entry-limit feedback ──────────

    /// A structured 413 carries the *effective* per-org `max_entries`. All three
    /// fields must reach the result (the Datadog facet reads them), and the value
    /// must be cached on the state so the next push truncates to it.
    #[test]
    fn a_structured_413_reports_and_caches_the_entry_limit() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "mine").unwrap();
        let mut state = create_sync_state();
        let transport = FakeTransport::new(vec![Scripted::json(
            413,
            serde_json::json!({
                "error": {
                    "details": {
                        "error_code": "team_memory_too_many_entries",
                        "max_entries": 40,
                        "received_entries": 57,
                    }
                }
            }),
        )]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );

        assert!(!outcome.success, "a rejected push is a failure");
        assert!(!outcome.conflict, "413 is not a conflict — do not retry");
        assert_eq!(outcome.http_status, Some(413));
        assert_eq!(
            outcome.server_error_code.as_deref(),
            Some("team_memory_too_many_entries")
        );
        assert_eq!(outcome.server_max_entries, Some(40));
        assert_eq!(outcome.server_received_entries, Some(57));
        assert_eq!(
            state.server_max_entries,
            Some(40),
            "the learned cap must be cached for the next push"
        );
        assert_eq!(
            transport.urls().len(),
            1,
            "a 413 must not trigger the hashes probe"
        );
    }

    /// The next push after a learned 413 truncates the local read to the cap,
    /// alphabetically, so the same keys are compared every time.
    #[test]
    fn a_learned_cap_truncates_the_next_read_alphabetically() {
        let dir = team_dir();
        for name in ["aaa.md", "bbb.md", "ccc.md"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let read = read_local_team_memory(dir.path(), Some(2), MAX_FILE_SIZE_BYTES);
        assert_eq!(read.entries.len(), 2);
        assert_eq!(
            read.entries.keys().cloned().collect::<Vec<_>>(),
            vec!["aaa.md".to_owned(), "bbb.md".to_owned()],
            "the alphabetically-last file is the one that stops syncing"
        );
        // With no learned cap, everything is sent and the server decides.
        let read = read_local_team_memory(dir.path(), None, MAX_FILE_SIZE_BYTES);
        assert_eq!(read.entries.len(), 3);
    }

    /// An *unstructured* 413 (the gateway's HTML page) has no `error.details`, so
    /// all three structured fields stay empty — the distinction the telemetry
    /// uses to tell gateway rejections from server ones.
    #[test]
    fn an_unstructured_413_leaves_the_structured_fields_empty() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "mine").unwrap();
        let mut state = create_sync_state();
        let transport = FakeTransport::new(vec![Scripted {
            status: 413,
            etag: None,
            body: "<html><body>413 Request Entity Too Large</body></html>".to_owned(),
        }]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );
        assert!(!outcome.success);
        assert_eq!(outcome.http_status, Some(413));
        assert_eq!(outcome.server_error_code, None);
        assert_eq!(outcome.server_max_entries, None);
        assert_eq!(outcome.server_received_entries, None);
        assert_eq!(state.server_max_entries, None, "nothing was learned");
    }

    /// A 404 on the PUT is a client error, not a retryable one, and it becomes a
    /// permanent-failure suppression at the watcher.
    #[test]
    fn a_push_404_is_a_permanent_failure() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "mine").unwrap();
        let mut state = create_sync_state();
        let transport = FakeTransport::new(vec![Scripted::json(
            404,
            serde_json::json!({"error": "repo not found"}),
        )]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );
        assert!(!outcome.success);
        assert_eq!(outcome.http_status, Some(404));
        assert_eq!(outcome.error_type, Some(PushErrorType::Unknown));
        assert!(is_permanent_failure(&outcome));
    }

    // ─── the secret refusal (PSR M22174) ───────────────────

    /// A file containing a credential is excluded from the PUT and reported by
    /// path + rule id + label. The *value* — and the secret itself, in any form
    /// — must appear nowhere in the result.
    #[test]
    fn a_secret_bearing_file_is_skipped_and_never_leaves_the_machine() {
        let dir = team_dir();
        // A github-PAT-shaped token, assembled at runtime so this test file is
        // not itself a greppable credential.
        let secret = format!("ghp_{}", "a".repeat(36));
        std::fs::write(
            dir.path().join("leaky.md"),
            format!("# notes\ntoken: {secret}\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join("clean.md"), "# fine\n").unwrap();

        let mut state = create_sync_state();
        let transport = FakeTransport::new(vec![Scripted::json(
            200,
            serde_json::json!({"checksum": "etag-1"}),
        )]);
        let eligibility = eligible();
        let request = request();
        let outcome = push_team_memory(
            &mut state,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
        );

        assert!(outcome.success, "a skipped file must not block the push");
        assert_eq!(outcome.files_uploaded, 1, "only the clean file is uploaded");
        assert_eq!(outcome.skipped_secrets.len(), 1);
        let skipped = &outcome.skipped_secrets[0];
        assert_eq!(skipped.path, "leaky.md");
        assert_eq!(skipped.rule_id, "github-pat");
        assert_eq!(skipped.label, "GitHub PAT");
        assert!(
            !skipped.path.contains(&secret)
                && !skipped.rule_id.contains(&secret)
                && !skipped.label.contains(&secret),
            "the report must not carry the secret"
        );

        // The wire body carries the clean file only, and no secret anywhere.
        let body = transport.requests()[0].body.clone().unwrap();
        assert!(body.contains("clean.md"));
        assert!(
            !body.contains(&secret),
            "the secret value reached the upload payload"
        );
        assert!(!body.contains("leaky.md"));
        // Nor does the debug-facing result text.
        let rendered = format!("{:?}", outcome);
        assert!(
            !rendered.contains(&secret),
            "the secret leaked into the result's Debug form"
        );
    }

    /// The size cap is checked before the secret scan (legacy's order), so an
    /// oversized secret-bearing file is silently dropped rather than reported.
    #[test]
    fn the_size_cap_is_checked_before_the_secret_scan() {
        let dir = team_dir();
        let secret = format!("ghp_{}", "b".repeat(36));
        let body = format!("{secret}\n{}", "x".repeat(300));
        std::fs::write(dir.path().join("big.md"), &body).unwrap();
        let read = read_local_team_memory(dir.path(), None, 100);
        assert!(read.entries.is_empty());
        assert!(
            read.skipped_secrets.is_empty(),
            "an oversized file is dropped without a credential report"
        );

        // Under the cap the same content IS reported.
        let read = read_local_team_memory(dir.path(), None, 10_000);
        assert!(read.entries.is_empty());
        assert_eq!(read.skipped_secrets.len(), 1);
        assert_eq!(read.skipped_secrets[0].rule_id, "github-pat");
    }

    /// Keys are forward-slashed and relative, on every platform.
    #[test]
    fn local_keys_are_relative_forward_slashed_paths() {
        let dir = team_dir();
        std::fs::create_dir_all(dir.path().join("nested/deep")).unwrap();
        std::fs::write(dir.path().join("nested/deep/notes.md"), "x").unwrap();
        std::fs::write(dir.path().join("top.md"), "y").unwrap();
        let read = read_local_team_memory(dir.path(), None, MAX_FILE_SIZE_BYTES);
        assert_eq!(
            read.entries.keys().cloned().collect::<Vec<_>>(),
            vec!["nested/deep/notes.md".to_owned(), "top.md".to_owned()]
        );
    }

    #[cfg(windows)]
    #[test]
    fn local_walk_does_not_follow_junctions_outside_team_memory() {
        let team = team_dir();
        let outside = tempfile::tempdir().expect("outside fixture");
        std::fs::write(outside.path().join("private.md"), "outside content").unwrap();
        std::fs::write(team.path().join("MEMORY.md"), "inside content").unwrap();
        let link = team.path().join("escape");
        let output = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .output()
            .expect("junction fixture command runs");
        assert!(
            output.status.success(),
            "junction fixture creation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let read = read_local_team_memory(team.path(), None, MAX_FILE_SIZE_BYTES);
        assert!(
            read.entries.contains_key("MEMORY.md"),
            "regular team files still upload: {:?}",
            read.entries.keys().collect::<Vec<_>>()
        );
        assert!(
            !read.entries.keys().any(|key| key.starts_with("escape/")),
            "a junction escaped the team directory: {:?}",
            read.entries.keys().collect::<Vec<_>>()
        );
    }

    // ─── syncTeamMemory (`index.ts:1153-1191`) ─────────────

    /// Pull-then-push: the pull restores what the server has, so a push right
    /// after it finds no delta for restored files. That is why a deletion never
    /// propagates as a delete.
    #[test]
    fn sync_pulls_first_so_a_restored_file_is_not_pushed_back() {
        let dir = team_dir();
        std::fs::write(dir.path().join("MEMORY.md"), "server copy").unwrap();
        let mut state = create_sync_state();
        let eligibility = eligible();
        let request = request();
        let server_entry = envelope(
            &[("MEMORY.md", "server copy")],
            &[("MEMORY.md", hash_content("server copy").as_str())],
        );
        let transport = FakeTransport::new(vec![
            Scripted::json(200, server_entry),
            // The push then has an empty delta, so there is no PUT at all.
        ]);
        let outcome = sync_team_memory(
            &mut state,
            &eligibility,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(outcome.success, "got {outcome:?}");
        assert_eq!(outcome.files_pulled, 0, "the bytes already matched");
        assert_eq!(outcome.files_pushed, 0, "nothing differs after the pull");
        assert_eq!(transport.urls().len(), 1, "one GET, no PUT");

        // Now the local file is edited, but the sync path pulls FIRST: the
        // server's copy overwrites the edit before the push runs, so nothing is
        // uploaded. That is `syncTeamMemory`'s documented server-wins order, and
        // it is why a full sync is not the right entry point for a local edit —
        // `pushTeamMemory` alone is (`index.ts:879-887`).
        std::fs::write(dir.path().join("MEMORY.md"), "my edit").unwrap();
        let transport = FakeTransport::new(vec![
            Scripted::json(
                200,
                envelope(
                    &[("MEMORY.md", "server copy")],
                    &[("MEMORY.md", hash_content("server copy").as_str())],
                ),
            ),
            Scripted::json(200, serde_json::json!({"checksum": "etag-2"})),
        ]);
        let outcome = sync_team_memory(
            &mut state,
            &eligibility,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(outcome.success, "got {outcome:?}");
        assert_eq!(
            outcome.files_pulled, 1,
            "the pull overwrote the local edit (server wins), so it counts as a write"
        );
        assert_eq!(outcome.files_pushed, 0);
    }

    #[test]
    fn sync_reports_a_pull_failure_without_pushing() {
        let dir = team_dir();
        let mut state = create_sync_state();
        let eligibility = eligible();
        let request = request();
        let transport = FakeTransport::new(vec![Scripted::json(
            500,
            serde_json::json!({"error": "boom"}),
        )]);
        let outcome = sync_team_memory(
            &mut state,
            &eligibility,
            &push_context(&eligibility, &request, dir.path()),
            &transport,
            0,
            &no_delay,
            &no_sleep,
        );
        assert!(!outcome.success);
        assert_eq!(outcome.files_pushed, 0);
        assert_eq!(
            outcome.error.as_deref(),
            Some("Request failed with status code 500")
        );
        assert_eq!(transport.urls().len(), 1, "no PUT after a failed pull");
    }

    // ─── watcher (`watcher.ts`) ────────────────────────────

    /// 4xx except 409/429 is permanent; `no_oauth`/`no_repo` are permanent with
    /// no status; 409 and 429 are not.
    #[test]
    fn permanent_failure_classification_matches_the_watcher_table() {
        let base = PushOutcome::default();

        let mut no_oauth = base.clone();
        no_oauth.error_type = Some(PushErrorType::NoOauth);
        assert!(is_permanent_failure(&no_oauth));

        let mut no_repo = base.clone();
        no_repo.error_type = Some(PushErrorType::NoRepo);
        assert!(is_permanent_failure(&no_repo));

        for status in [400u16, 403, 404, 413] {
            let mut outcome = base.clone();
            outcome.http_status = Some(status);
            assert!(is_permanent_failure(&outcome), "{status} is permanent");
        }
        for status in [409u16, 429, 500, 503] {
            let mut outcome = base.clone();
            outcome.http_status = Some(status);
            assert!(!is_permanent_failure(&outcome), "{status} is retryable");
        }
        // No status and no typed reason is not a permanent failure.
        assert!(!is_permanent_failure(&base));
        // A 401 (auth) with a status is permanent, which is the same answer the
        // status rule gives.
        let mut auth = base.clone();
        auth.http_status = Some(401);
        auth.error_type = Some(PushErrorType::Auth);
        assert!(is_permanent_failure(&auth));
    }

    /// A permanent failure suppresses pushes until an unlink; a retryable one
    /// does not. This is the 167K-event incident's regression test.
    #[test]
    fn a_permanent_failure_suppresses_until_an_unlink() {
        let mut watcher = TeamMemoryWatcher::new();

        // A retryable failure leaves the watcher free.
        watcher.record_push_result(&PushOutcome {
            http_status: Some(503),
            error: Some("boom".to_owned()),
            ..PushOutcome::default()
        });
        assert_eq!(watcher.suppressed_reason, None);
        assert_eq!(
            watcher.on_watch_event(&WatcherEvent::Changed {
                path: "MEMORY.md".to_owned()
            }),
            WatcherDecision::SchedulePush
        );

        // A permanent one suppresses, once, with the status spelling.
        watcher.record_push_result(&PushOutcome {
            http_status: Some(413),
            error: Some("too many".to_owned()),
            ..PushOutcome::default()
        });
        assert_eq!(watcher.suppressed_reason.as_deref(), Some("http_413"));
        // Further events are dropped, so other sessions' writes cannot drive a
        // retry loop.
        assert_eq!(
            watcher.on_watch_event(&WatcherEvent::Changed {
                path: "MEMORY.md".to_owned()
            }),
            WatcherDecision::Idle
        );
        // A second failure does not overwrite the first reason.
        watcher.record_push_result(&PushOutcome {
            http_status: Some(403),
            ..PushOutcome::default()
        });
        assert_eq!(watcher.suppressed_reason.as_deref(), Some("http_413"));

        // An unlink is the recovery action: it clears suppression and schedules.
        assert_eq!(
            watcher.on_watch_event(&WatcherEvent::Unlinked {
                path: "MEMORY.md".to_owned()
            }),
            WatcherDecision::ClearedSuppression {
                reason: "http_413".to_owned()
            }
        );
        assert_eq!(watcher.suppressed_reason, None);
        assert_eq!(
            watcher.on_watch_event(&WatcherEvent::Changed {
                path: "MEMORY.md".to_owned()
            }),
            WatcherDecision::SchedulePush
        );
    }

    /// `no_oauth`/`no_repo` have no status, so the reason is the `errorType`.
    #[test]
    fn suppression_reason_falls_back_to_the_error_type() {
        let mut watcher = TeamMemoryWatcher::new();
        watcher.record_push_result(&PushOutcome {
            error_type: Some(PushErrorType::NoOauth),
            error: Some("OAuth not available".to_owned()),
            ..PushOutcome::default()
        });
        assert_eq!(watcher.suppressed_reason.as_deref(), Some("no_oauth"));
    }

    /// `filename === null` cannot be stat'd, so it cannot clear suppression.
    #[test]
    fn an_unnamed_event_never_clears_suppression() {
        let mut watcher = TeamMemoryWatcher::new();
        watcher.suppressed_reason = Some("no_oauth".to_owned());
        assert_eq!(
            watcher.on_watch_event(&WatcherEvent::Unnamed),
            WatcherDecision::Idle
        );
        assert_eq!(watcher.suppressed_reason.as_deref(), Some("no_oauth"));
    }

    /// A successful push clears the pending flag; a debounce that fires while a
    /// push is running re-arms instead of dropping the edit.
    #[test]
    fn the_debounce_rearms_while_a_push_is_in_flight() {
        let mut watcher = TeamMemoryWatcher::new();
        assert_eq!(
            watcher.on_watch_event(&WatcherEvent::Changed {
                path: "a.md".to_owned()
            }),
            WatcherDecision::SchedulePush
        );
        assert!(watcher.has_pending_changes);
        assert_eq!(watcher.ready_to_push(), WatcherDecision::SchedulePush);
        assert!(watcher.push_in_progress);
        // A second timer expiry during the push re-arms.
        assert_eq!(watcher.ready_to_push(), WatcherDecision::SchedulePush);

        watcher.record_push_result(&PushOutcome {
            success: true,
            ..PushOutcome::default()
        });
        assert!(!watcher.has_pending_changes);
        watcher.finish_push();
        assert!(!watcher.push_in_progress);
    }

    /// `stopTeamMemoryWatcher`'s flush condition: pending, unsuppressed, idle.
    #[test]
    fn shutdown_flushes_only_pending_unsuppressed_changes() {
        let mut watcher = TeamMemoryWatcher::new();
        assert!(!watcher.should_flush_on_stop());

        watcher.has_pending_changes = true;
        assert!(watcher.should_flush_on_stop());

        watcher.suppressed_reason = Some("http_413".to_owned());
        assert!(
            !watcher.should_flush_on_stop(),
            "suppression wins over the flush"
        );

        watcher.suppressed_reason = None;
        watcher.push_in_progress = true;
        assert!(
            !watcher.should_flush_on_stop(),
            "an in-flight push owns the flush"
        );
    }

    // ─── key validation (`teamMemPaths.ts:22-284`) ─────────

    #[test]
    fn key_validation_refuses_every_traversal_vector() {
        let dir = team_dir();
        let root = dir.path();
        let refuse = |key: &str| {
            assert!(
                validate_team_mem_key(root, key).is_err(),
                "expected {key:?} to be refused"
            );
        };
        refuse("../escape.md");
        refuse("nested/../../escape.md");
        refuse("/absolute.md");
        refuse("back\\slash.md");
        refuse("null\0byte.md");
        // Percent-encoded traversal: `%2e%2e%2f` decodes to `../`.
        refuse("%2e%2e%2fescape.md");
        // Fullwidth dots/slash fold to ASCII separators under NFKC.
        refuse("．．／escape.md");

        // The safe keys are accepted.
        assert!(validate_team_mem_key(root, "MEMORY.md").is_ok());
        assert!(validate_team_mem_key(root, "nested/deep/notes.md").is_ok());
        // A sibling that merely shares the prefix is outside the directory.
        assert!(
            validate_team_mem_key(root, "MEMORY.md")
                .unwrap()
                .starts_with(root),
            "a validated key must stay under the team directory"
        );
    }

    /// `TeamMemoryTooManyEntriesSchema` refuses a body whose numbers are not
    /// positive, and ignores a different `error_code`.
    #[test]
    fn the_too_many_entries_parser_is_strict() {
        let good = serde_json::json!({
            "error": {"details": {
                "error_code": "team_memory_too_many_entries",
                "max_entries": 5,
                "received_entries": 9
            }}
        });
        assert_eq!(
            parse_too_many_entries(&good),
            Some(("team_memory_too_many_entries".to_owned(), 5, 9))
        );
        let zero_max = serde_json::json!({
            "error": {"details": {
                "error_code": "team_memory_too_many_entries",
                "max_entries": 0,
                "received_entries": 9
            }}
        });
        assert_eq!(parse_too_many_entries(&zero_max), None);
        let other_code = serde_json::json!({
            "error": {"details": {
                "error_code": "team_memory_entry_too_large",
                "max_entries": 5,
                "received_entries": 9
            }}
        });
        assert_eq!(parse_too_many_entries(&other_code), None);
        assert_eq!(parse_too_many_entries(&serde_json::json!({})), None);
    }

    // ─── envelope parsing (`types.ts:16-38`) ───────────────

    #[test]
    fn the_envelope_parser_requires_the_documented_fields() {
        let full = envelope(&[("a.md", "x")], &[("a.md", "sha256:1")]);
        let parsed = parse_team_memory_data(&full).expect("the fixture is valid");
        assert_eq!(parsed.version, 3);
        assert_eq!(parsed.entries.get("a.md").map(String::as_str), Some("x"));
        assert_eq!(
            parsed.entry_checksums.get("a.md").map(String::as_str),
            Some("sha256:1")
        );

        for missing in [
            "organizationId",
            "repo",
            "version",
            "lastModified",
            "checksum",
            "content",
        ] {
            let mut broken = full.clone();
            broken.as_object_mut().unwrap().remove(missing);
            assert!(
                parse_team_memory_data(&broken).is_err(),
                "a body without {missing} must fail the parse"
            );
        }
        // `entryChecksums` is optional (pre-#283027) and defaults to empty.
        let mut no_checksums = full.clone();
        no_checksums["content"]
            .as_object_mut()
            .unwrap()
            .remove("entryChecksums");
        let parsed = parse_team_memory_data(&no_checksums).expect("optional field");
        assert!(parsed.entry_checksums.is_empty());
    }

    // ─── repo slug (`detectRepository.ts`) ─────────────────

    #[test]
    fn github_repo_accepts_the_url_forms_git_writes() {
        for remote in [
            "git@github.com:owner/repo.git",
            "git@github.com:owner/repo",
            "https://github.com/owner/repo.git",
            "https://github.com/owner/repo",
            "https://user@github.com/owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "git://github.com/owner/repo",
        ] {
            assert_eq!(
                github_repo(remote).as_deref(),
                Some("owner/repo"),
                "failed on {remote}"
            );
        }
        // A dot in the repo name is fine.
        assert_eq!(
            github_repo("https://github.com/owner/cc.kurs.web.git").as_deref(),
            Some("owner/cc.kurs.web")
        );
        // A GHE host is refused: every caller assumes github.com.
        assert_eq!(github_repo("https://ghe.example.test/owner/repo.git"), None);
        // An SSH config alias (`github.com-work`) is not a real hostname.
        assert_eq!(github_repo("git@github.com-work:owner/repo.git"), None);
        assert_eq!(github_repo("not a url"), None);
        assert_eq!(github_repo(""), None);
    }

    // ─── the transport seam itself ─────────────────────────

    /// The transport records what the code asked for, so header and URL
    /// assertions can be precise; this pins the fake's own contract.
    #[test]
    fn the_fake_transport_records_requests_and_drains_scripts() {
        let transport = FakeTransport::new(vec![Scripted::json(200, Value::Null)]);
        let response = transport
            .send(&TeamMemoryHttpRequest {
                method: TeamMemoryHttpMethod::Get,
                url: "http://example.test/x".to_owned(),
                headers: vec![("A".to_owned(), "b".to_owned())],
                body: None,
            })
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(transport.urls(), vec!["http://example.test/x".to_owned()]);
        assert_eq!(transport.requests()[0].method, TeamMemoryHttpMethod::Get);
    }

    /// `classifyAxiosError`'s split: 401/403 is `auth`, 413 keeps its body so
    /// the structured parser can still read it, and neither is a network error.
    #[test]
    fn status_classification_keeps_the_body_for_a_413() {
        let auth = classify_status(401, "");
        assert!(matches!(
            auth,
            TeamMemoryTransportError::Auth { status: 401, .. }
        ));
        let too_large = classify_status(413, "{\"error\":{}}");
        assert_eq!(too_large.status(), Some(413));
        assert_eq!(too_large.body(), "{\"error\":{}}");
        assert!(too_large.has_response());
        let timeout = TeamMemoryTransportError::Timeout {
            message: "timeout".to_owned(),
        };
        assert_eq!(timeout.status(), None);
        assert!(!timeout.has_response());
        assert_eq!(timeout.body(), "");
    }
}
