//! CCR v2 worker client - port of `src/cli/transports/ccrClient.ts` (998 lines).
//!
//! # What is ported here
//!
//! * Construction and init: URL validation (`ccrClient.ts:336-344`), the
//!   `sessionBaseUrl` derivation that trims exactly one trailing slash
//!   (`:341-342`), session-id extraction from the last path segment (`:344`),
//!   the four uploader configurations (`:346-436`), and the SSE received-ack
//!   wiring (`:438-445`).
//! * `initialize(epoch?)` (`:459-526`): the two synchronous `CCRInitError`
//!   paths (`no_auth_headers`, `missing_epoch`), the worker-register PUT with
//!   the stale-metadata clear, `worker_register_failed`, the idle state, the
//!   heartbeat start, the `sessionActivity` keep-alive registration, and the
//!   `cli_worker_lifecycle_initialized` / `cli_worker_state_restored`
//!   diagnostics. The restored state is the `worker.external_metadata` read
//!   from `GET /worker` (`:530-548`).
//! * `request()` (`:556-642`): auth-header gate, the `Content-Type` /
//!   `anthropic-version` / `User-Agent` header set, the 2xx reset, 409 epoch
//!   mismatch, the 401/403 expired-JWT short circuit and the
//!   `MAX_CONSECUTIVE_AUTH_FAILURES = 10` threshold, the 429 `Retry-After`
//!   hint, and the transport-error errno classification.
//! * `reportState` / `reportMetadata` (`:645-663`) with the
//!   `WorkerStateUploader`'s one-slot coalescing and one-level metadata merge
//!   (`WorkerStateUploader.ts:100-131`).
//! * The three `SerialBatchEventUploader` queues (`:359-436`,
//!   `SerialBatchEventUploader.ts:1-275`): client events, internal events and
//!   delivery updates, including batch size/byte bounds, first-item-always
//!   batching, exponential backoff clamped to `[baseDelayMs, maxDelayMs]`
//!   plus jitter, and a server `Retry-After` overriding the exponential delay.
//! * `writeEvent` (`:735-751`) including the 100 ms `stream_event` delay
//!   buffer, `toClientEvent` UUID injection (`:753-762`), and the text-delta
//!   accumulator whose flushes are full-so-far snapshots (`:98-223`,
//!   `:764-786`). `accumulateStreamEvents` and
//!   `clearStreamAccumulatorForMessage` are ported as free functions.
//! * `writeInternalEvent` (`:788-814`), `flushInternalEvents` (`:816-822`),
//!   `flush` (`:824-834`), `readInternalEvents` / `readSubagentInternalEvents`
//!   (`:836-899`) with the paginated GET and 10-attempt retry
//!   (`:901-958`), `reportDelivery` (`:960-969`), `getWorkerEpoch`
//!   (`:971-974`), `internalEventsPending` (`:976-979`) and `close`
//!   (`:981-997`).
//! * Every status/diagnostic string: the debug lines, the
//!   `logForDiagnosticsNoPII` events, and the `CCRInitError` message. The
//!   strings are asserted in the tests.
//!
//! # Node-only APIs are seams
//!
//! The legacy file touches process globals and Node timers; this port takes
//! them as injected traits so a caller (or `RemoteIO`'s adapter factory) can
//! attach without process-global state, and tests stay deterministic.
//!
//! * [`CcrHttp`] replaces `createAxiosInstance` (`:273`). One call is one HTTP
//!   request; it must return the real status, headers and body, and enforce
//!   `timeout_ms` however the adapter likes (legacy relies on axios'
//!   `timeout`). It must not retry: retry/backoff lives in this module so the
//!   decisions are observable. [`ReqwestHttp`] is the production adapter;
//!   tests use an in-memory recorder or a loopback socket fixture.
//! * [`CcrClock`] replaces `Date.now()`, `Math.random()` and `setTimeout` /
//!   `sleep()` (`:460`, `:534`, `:594`, `:681-693`, `:928-949`). Time never
//!   advances on its own: the driver calls [`CcrClient::run_due_timers`] (or
//!   [`CcrClient::pump`]) with the current time. `sleep_ms` is where a real
//!   clock blocks and where a test clock records the backoff decision.
//!   [`SystemClock`] is the production adapter.
//! * [`CcrEnvironment`] replaces `getSessionIngressAuthHeaders`,
//!   `getSessionIngressAuthToken`, `CLAUDE_CODE_WORKER_EPOCH` and
//!   `getClaudeCodeUserAgent` (`:334`, `:465-466`, `:593`, `:575`).
//!   `auth_headers` is the per-instance injection point legacy added for
//!   concurrent sessions; `session_token` is deliberately separate because
//!   legacy's expired-JWT check reads the *process-global* token even when the
//!   headers were injected.
//! * The `onEpochMismatch: () => never` callback (`:294-300`) is
//!   [`CcrClientOptions::on_fatal`] plus [`CcrClient::fatal_events`]. Library
//!   code never calls `process.exit`: a fatal condition marks the client
//!   closed (stopping timers and uploads) and records the reason. Callers that
//!   want the spawn-mode `exit(1)` translate [`CcrFatalKind`] themselves.
//! * `randomUUID()` (`:759`, `:808`) is [`CcrClientOptions::id_source`].
//! * The SSE `transport.setOnEvent(event => reportDelivery(...))` wiring
//!   (`:438-445`) is [`CcrClient::on_stream_client_event`]. The transport
//!   adapter must call it for every `client_event` frame, including the first
//!   catch-up frame, exactly once - `new()` cannot install the callback here
//!   because the transport is not part of this module.
//! * `AbortSignal` is not modelled: the only cancellation legacy uses is the
//!   axios timeout, which is the `timeout_ms` field on [`HttpRequest`]. Stream
//!   reads and socket lifetime stay with the transport adapter, as documented
//!   on `crate::structured_io::RemoteTransport`.
//! * `registerSessionActivityCallback` (`:504-506`) becomes
//!   [`CcrClient::on_session_activity`]; the caller's activity tracker invokes
//!   it while an API call/tool is in flight. `close` deregisters it.
//!
//! # Driver model and deliberate divergences
//!
//! Legacy's work is asynchronous; this port is synchronous. `enqueue`-shaped
//! APIs (`write_event`, `write_internal_event`, `report_state`,
//! `report_metadata`, `report_delivery`) only mutate queues and never touch
//! the network, matching the "must never block the caller" contract in
//! `structured_io.rs`. [`CcrClient::pump`] sends one batch per queue and
//! applies the retry sleep; [`CcrClient::flush`] repeats `pump` up to
//! [`DEFAULT_FLUSH_MAX_ROUNDS`]. Legacy `flush()` retries forever, so the
//! bounded loop is a divergence; `FlushReport::converged` reports whether the
//! bound was hit.
//! * Queue backpressure (legacy's blocking `enqueue` when `pending` exceeds
//!   `maxQueueSize`) cannot block a synchronous caller. Items are always
//!   queued, and [`CcrClient::backpressure_events`] counts the times a queue
//!   would have blocked.
//! * `getWorkerState` is awaited before the init PUT instead of running
//!   concurrently with it (`:473-474`). The observable metadata and
//!   diagnostics are identical; only the wire ordering (GET before PUT) is
//!   made deterministic.
//! * Fatal conditions mark the client closed. Legacy's default callback
//!   exits the process; an in-process override normally calls `close()`.
//! * `serde_json` maps are sorted (the crate does not enable
//!   `preserve_order`), so JSON field order differs from `JSON.stringify`
//!   insertion order. The wire meaning is identical; tests compare parsed
//!   values plus the exact bytes this serializer emits.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::Read;
use std::time::Duration;

use crate::bridge_repl::{SessionState, decode_jwt_expiry, random_uuid_v4};
use crate::structured_io::{
    CcrClient as CcrClientTrait, CcrInitError as SharedCcrInitError, DeliveryStatus,
    InternalEventOptions, RemoteUrl, RequiresActionDetails,
};
use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Constants (`ccrClient.ts:32-68`)
// ---------------------------------------------------------------------------

/// `:33` - default interval between heartbeat events (server TTL is 60s).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 20_000;
/// `:42` - `stream_event` delay-buffer window before enqueue.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const STREAM_EVENT_FLUSH_INTERVAL_MS: u64 = 100;
/// `:68` - consecutive 401/403s with a valid-looking token before giving up.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_CONSECUTIVE_AUTH_FAILURES: u32 = 10;
/// `:561` - default per-request timeout.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 10_000;
/// `:715` - heartbeat timeout.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const HEARTBEAT_TIMEOUT_MS: u64 = 5_000;
/// `:920` - GET timeout.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GET_TIMEOUT_MS: u64 = 30_000;
/// `:910` - `getWithRetry` attempt budget.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GET_MAX_ATTEMPTS: u32 = 10;
/// `:354` etc - uploader base delay.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const UPLOADER_BASE_DELAY_MS: u64 = 500;
/// `:355` etc - uploader delay cap.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const UPLOADER_MAX_DELAY_MS: u64 = 30_000;
/// `:356` etc - uploader jitter range.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const UPLOADER_JITTER_MS: u64 = 500;
/// `:360` - client-event batch size.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CLIENT_EVENT_MAX_BATCH_SIZE: usize = 100;
/// `:361` - client-event batch byte cap.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CLIENT_EVENT_MAX_BATCH_BYTES: usize = 10 * 1024 * 1024;
/// `:366` - client-event queue bound.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CLIENT_EVENT_MAX_QUEUE: usize = 100_000;
/// `:389` - internal-event batch size.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const INTERNAL_EVENT_MAX_BATCH_SIZE: usize = 100;
/// `:390` - internal-event queue bound.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const INTERNAL_EVENT_MAX_QUEUE: usize = 200;
/// `:414` - delivery batch size.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DELIVERY_MAX_BATCH_SIZE: usize = 64;
/// `:415` - delivery queue bound.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DELIVERY_MAX_QUEUE: usize = 64;
/// Bounded replacement for legacy's unbounded `flush()` drain loop.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_FLUSH_MAX_ROUNDS: u32 = 10;
/// A CCR response is JSON state/events, not an attachment. Bound the adapter
/// read so a hostile or broken gateway cannot exhaust memory.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_CCR_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// `readInternalEvents` paginates until the server stops returning a cursor.
/// These caps also make a repeated/cyclic cursor terminate with a failure.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PAGINATED_GET_MAX_PAGES: usize = 1_000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PAGINATED_GET_MAX_EVENTS: usize = 100_000;
/// `getClaudeCodeUserAgent` (`src/utils/userAgent.ts:8-10`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

// ---------------------------------------------------------------------------
// Errors and classified outcomes
// ---------------------------------------------------------------------------

/// `CCRInitFailReason` (`ccrClient.ts:49-52`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum CcrInitFailReason {
    NoAuthHeaders,
    MissingEpoch,
    WorkerRegisterFailed,
}

impl CcrInitFailReason {
    /// The spelling interpolated into `CCRClient init failed: <reason>`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            CcrInitFailReason::NoAuthHeaders => "no_auth_headers",
            CcrInitFailReason::MissingEpoch => "missing_epoch",
            CcrInitFailReason::WorkerRegisterFailed => "worker_register_failed",
        }
    }
}

/// `CCRInitError` (`ccrClient.ts:54-59`). `Display` is exactly legacy's
/// `CCRClient init failed: ${reason}`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CcrInitError {
    pub reason: CcrInitFailReason,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl CcrInitError {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(reason: CcrInitFailReason) -> Self {
        Self { reason }
    }

    pub fn message(&self) -> String {
        format!("CCRClient init failed: {}", self.reason.as_str())
    }
}

impl fmt::Display for CcrInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for CcrInitError {}

/// Constructor failures (`ccrClient.ts:336-340`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum CcrClientError {
    /// `new URL(...)` rejected the input.
    InvalidUrl(String),
    /// `CCRClient: Expected http(s) URL, got ${protocol}` (`:337-339`).
    NotHttp(String),
}

impl fmt::Display for CcrClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CcrClientError::InvalidUrl(detail) => f.write_str(detail),
            CcrClientError::NotHttp(protocol) => {
                write!(f, "CCRClient: Expected http(s) URL, got {protocol}")
            }
        }
    }
}

impl std::error::Error for CcrClientError {}

/// A local write failure: legacy's `randomUUID()` throw.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CcrError {
    pub message: String,
}

impl CcrError {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CcrError {}

/// The 409 / expired-token / auth-threshold exits (`:586-613`, `:669-675`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum CcrFatalKind {
    /// `cli_worker_epoch_mismatch` - a newer worker epoch superseded ours.
    EpochMismatch,
    /// `cli_worker_token_expired_no_refresh` - deterministic, no retry.
    TokenExpired,
    /// `cli_worker_auth_failures_exhausted` - ten valid-looking-token 401/403s.
    AuthFailuresExhausted,
}

/// `RequestResult` (`ccrClient.ts:225`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum RequestResult {
    Ok,
    Failed { retry_after_ms: Option<u64> },
}

impl RequestResult {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn is_ok(self) -> bool {
        matches!(self, RequestResult::Ok)
    }

    pub fn retry_after_ms(self) -> Option<u64> {
        match self {
            RequestResult::Ok => None,
            RequestResult::Failed { retry_after_ms } => retry_after_ms,
        }
    }
}

/// One `logForDebugging` line (`src/utils/debug.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct DebugEntry {
    pub message: String,
    /// Legacy's second argument (`{level:'warn'|'error'}`); `None` for info.
    pub level: Option<&'static str>,
}

/// One `logForDiagnosticsNoPII` record.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CcrDiagnostic {
    pub level: &'static str,
    pub event: &'static str,
    pub fields: Value,
}

/// Result of [`CcrClient::flush`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct FlushReport {
    pub rounds: u32,
    /// Every queue drained before the bounded round budget ran out.
    pub converged: bool,
}

// ---------------------------------------------------------------------------
// Injectable seams
// ---------------------------------------------------------------------------

/// HTTP methods this client uses. Legacy calls `this.http[method]` with
/// `'post' | 'put'` (`:557`) plus direct `axios.get` (`:913`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum HttpMethod {
    Get,
    Post,
    Put,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl HttpMethod {
    /// Lowercase spelling used in diagnostics (`method` field, `:619`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "get",
            HttpMethod::Post => "post",
            HttpMethod::Put => "put",
        }
    }

    /// Uppercase spelling for the wire.
    pub fn as_http(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
        }
    }
}

/// One outbound request. `body` is already serialized so the adapter sends the
/// exact bytes this module chose; the adapter must not re-serialize.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// axios's `timeout` (`:561`, `:579`, `:715`, `:920`).
    pub timeout_ms: u64,
}

/// One response. Header names keep the server's spelling; lookup is
/// case-insensitive.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpResponse {
    /// Case-insensitive lookup, like axios' normalised header object.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A transport-level failure (the axios `catch` arm, `:631-641`).
/// `code` is `getErrnoCode(error)`'s value (`src/utils/errors.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HttpTransportError {
    pub code: Option<String>,
    pub message: String,
}

impl HttpTransportError {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(code: Option<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for HttpTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpTransportError {}

/// `createAxiosInstance({keepAlive:true})` (`ccrClient.ts:273`). See the
/// module header for the adapter contract.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait CcrHttp {
    fn execute(&mut self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError>;
}

/// `Date.now()` / `Math.random()` / `setTimeout` + `sleep` (`ccrClient.ts`
/// throughout). See the module header for the contract.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait CcrClock {
    /// Wall-clock milliseconds.
    fn now_ms(&self) -> i64;
    /// `Math.random()`: uniform in `[0, 1)`.
    fn random_f64(&self) -> f64;
    /// Legacy's `sleep(ms)` / `setTimeout` wait.
    fn sleep_ms(&self, ms: u64);
}

/// The process globals `ccrClient.ts` reads. See the module header.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait CcrEnvironment {
    /// `getSessionIngressAuthToken()` (`:593`). Deliberately the
    /// process-global token, not the injected header set.
    fn session_token(&self) -> Option<String> {
        None
    }
    /// `getAuthHeaders()` (`:308`, `:334`), injected per client.
    fn auth_headers(&self) -> Vec<(String, String)>;
    /// `process.env.CLAUDE_CODE_WORKER_EPOCH` (`:465`).
    fn worker_epoch(&self) -> Option<String> {
        None
    }
    /// `getClaudeCodeUserAgent()` (`src/utils/userAgent.ts:8-10`).
    fn user_agent(&self) -> String {
        format!("claude-code/{}", env!("CARGO_PKG_VERSION"))
    }
}

/// Plain-data [`CcrEnvironment`] for callers/tests that already resolved the
/// process values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct StaticEnvironment {
    pub headers: Vec<(String, String)>,
    pub token: Option<String>,
    pub worker_epoch: Option<String>,
    pub user_agent: Option<String>,
}

impl StaticEnvironment {
    /// The `getSessionIngressAuthHeaders()` shape for a bearer token
    /// (`src/utils/sessionIngressAuth.ts:117-131`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn bearer(token: &str) -> Self {
        Self {
            headers: vec![("Authorization".to_string(), format!("Bearer {token}"))],
            token: Some(token.to_string()),
            worker_epoch: None,
            user_agent: None,
        }
    }
}

impl CcrEnvironment for StaticEnvironment {
    fn session_token(&self) -> Option<String> {
        self.token.clone()
    }
    fn auth_headers(&self) -> Vec<(String, String)> {
        self.headers.clone()
    }
    fn worker_epoch(&self) -> Option<String> {
        self.worker_epoch.clone()
    }
    fn user_agent(&self) -> String {
        self.user_agent
            .clone()
            .unwrap_or_else(|| format!("claude-code/{}", env!("CARGO_PKG_VERSION")))
    }
}

/// Reads the real process environment (`sessionIngressAuth.ts:101-131`).
#[derive(Debug, Clone, Copy, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ProcessEnvironment;

impl CcrEnvironment for ProcessEnvironment {
    fn session_token(&self) -> Option<String> {
        std::env::var("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
            .ok()
            .filter(|value| !value.is_empty())
    }

    fn auth_headers(&self) -> Vec<(String, String)> {
        let Some(token) = self.session_token() else {
            return Vec::new();
        };
        if token.starts_with("sk-ant-sid") {
            let mut headers = vec![("Cookie".to_string(), format!("sessionKey={token}"))];
            if let Ok(org) = std::env::var("CLAUDE_CODE_ORGANIZATION_UUID") {
                if !org.is_empty() {
                    headers.push(("X-Organization-Uuid".to_string(), org));
                }
            }
            headers
        } else {
            vec![("Authorization".to_string(), format!("Bearer {token}"))]
        }
    }

    fn worker_epoch(&self) -> Option<String> {
        std::env::var("CLAUDE_CODE_WORKER_EPOCH").ok()
    }
}

/// Constructor options (`ccrClient.ts:310-324`).
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CcrClientOptions {
    pub heartbeat_interval_ms: u64,
    pub heartbeat_jitter_fraction: f64,
    /// Replaces `onEpochMismatch` (`:294-300`). Called after the fatal kind is
    /// recorded; the client is marked closed either way.
    pub on_fatal: Option<Box<dyn FnMut(CcrFatalKind) + Send>>,
    /// Replaces `randomUUID()` (`:759`, `:808`).
    pub id_source: Option<Box<dyn Fn() -> Result<String, String> + Send>>,
}

/// Wall-clock/thread `CcrClock` for production. `now_ms` is Unix
/// milliseconds, mirroring `Date.now()`.
#[derive(Debug, Clone, Copy, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SystemClock;

impl CcrClock for SystemClock {
    fn now_ms(&self) -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(0)
    }

    fn random_f64(&self) -> f64 {
        let mut bytes = [0u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            return 0.5;
        }
        // 53 random bits, uniform in [0, 1), like Math.random().
        let value = u64::from_le_bytes(bytes);
        (value >> 11) as f64 / (1u64 << 53) as f64
    }

    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// `StreamClientEvent` (`SSETransport.ts:136-144`) - only `event_id` is used.
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct StreamClientEvent {
    pub event_id: String,
    pub sequence_num: u64,
    pub event_type: String,
    pub source: String,
    pub payload: Value,
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// Stream-event accumulator (`ccrClient.ts:98-223`)
// ---------------------------------------------------------------------------

/// Accumulator state for `text_delta` coalescing.
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct StreamAccumulatorState {
    /// API message ID (`msg_...`) -> blocks[blockIndex] -> chunks.
    pub by_message: HashMap<String, Vec<Vec<String>>>,
    /// `{session_id}:{parent_tool_use_id}` -> active message ID.
    pub scope_to_message: HashMap<String, String>,
}

/// `createStreamAccumulator` (`:116-118`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_stream_accumulator() -> StreamAccumulatorState {
    StreamAccumulatorState {
        by_message: HashMap::new(),
        scope_to_message: HashMap::new(),
    }
}

/// `scopeKey` (`:120-125`): `${session_id}:${parent_tool_use_id ?? ''}`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn scope_key(message: &Value) -> String {
    let session_id = message
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let parent = match message.get("parent_tool_use_id") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text.as_str(),
        Some(other) => other.as_str().unwrap_or(""),
    };
    format!("{session_id}:{parent}")
}

/// Upper bound on the provider block index this accumulator will allocate
/// state for. A response's block index is provider-controlled; `resize(index +
/// 1)` on a crafted or buggy index is an unbounded allocation (or a capacity
/// overflow abort) for a field that only ever numbers a handful of content
/// blocks. Out-of-range deltas are passed through unchanged below.
const MAX_ACCUMULATED_BLOCK_INDEX: i64 = 4096;

/// `accumulateStreamEvents` (`:141-203`). Each touched text block emits one
/// event carrying the full-so-far text and reusing the first text-delta UUID.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn accumulate_stream_events(
    buffer: &[Value],
    state: &mut StreamAccumulatorState,
) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    // (messageId, blockIndex) -> index in `out` of the snapshot emitted this
    // flush. Legacy keys by the chunks array reference; here the
    // messageId+index pair is the same identity because `by_message` owns one
    // chunks array per block.
    let mut touched: HashMap<(String, i64), usize> = HashMap::new();

    for message in buffer {
        let event = message.get("event");
        let event_type = event
            .and_then(|event| event.get("type"))
            .and_then(Value::as_str);
        match event_type {
            Some("message_start") => {
                let id = event
                    .and_then(|event| event.get("message"))
                    .and_then(|message| message.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(id) = id {
                    let scope = scope_key(message);
                    if let Some(previous) = state.scope_to_message.get(&scope).cloned() {
                        state.by_message.remove(&previous);
                    }
                    state.scope_to_message.insert(scope, id.clone());
                    state.by_message.insert(id, Vec::new());
                }
                out.push(message.clone());
            }
            Some("content_block_delta") => {
                let is_text_delta = event
                    .and_then(|event| event.get("delta"))
                    .and_then(|delta| delta.get("type"))
                    .and_then(Value::as_str)
                    == Some("text_delta");
                if !is_text_delta {
                    out.push(message.clone());
                    continue;
                }
                let scope = scope_key(message);
                let message_id = state.scope_to_message.get(&scope).cloned();
                let Some(message_id) = message_id else {
                    // Delta without a preceding message_start: pass through.
                    out.push(message.clone());
                    continue;
                };
                let index = event
                    .and_then(|event| event.get("index"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if !(0..=MAX_ACCUMULATED_BLOCK_INDEX).contains(&index) {
                    // Negative and absurd indices cannot be a real block
                    // position. Pass the delta through instead of growing a
                    // Vec to an attacker-chosen size.
                    out.push(message.clone());
                    continue;
                }
                let text = event
                    .and_then(|event| event.get("delta"))
                    .and_then(|delta| delta.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(blocks) = state.by_message.get_mut(&message_id) else {
                    out.push(message.clone());
                    continue;
                };
                let slot = index.max(0) as usize;
                if blocks.len() <= slot {
                    blocks.resize(slot + 1, Vec::new());
                }
                let chunks = &mut blocks[slot];
                chunks.push(text.to_string());
                let joined = chunks.join("");
                let key = (message_id.clone(), index);
                if let Some(out_index) = touched.get(&key) {
                    if let Some(snapshot) = out.get_mut(*out_index) {
                        if let Some(delta) = snapshot
                            .get_mut("event")
                            .and_then(|event| event.get_mut("delta"))
                        {
                            delta["text"] = Value::String(joined);
                        }
                    }
                    continue;
                }
                let snapshot = json!({
                    "type": "stream_event",
                    "uuid": message.get("uuid").cloned().unwrap_or(Value::Null),
                    "session_id": message.get("session_id").cloned().unwrap_or(Value::Null),
                    "parent_tool_use_id": message
                        .get("parent_tool_use_id")
                        .cloned()
                        .unwrap_or(Value::Null),
                    "event": {
                        "type": "content_block_delta",
                        "index": index,
                        "delta": { "type": "text_delta", "text": joined },
                    },
                });
                touched.insert(key, out.len());
                out.push(snapshot);
            }
            _ => out.push(message.clone()),
        }
    }
    out
}

/// `clearStreamAccumulatorForMessage` (`:210-223`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn clear_stream_accumulator_for_message(state: &mut StreamAccumulatorState, assistant: &Value) {
    let Some(message_id) = assistant
        .get("message")
        .and_then(|message| message.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };
    state.by_message.remove(&message_id);
    let scope = scope_key(assistant);
    if state.scope_to_message.get(&scope) == Some(&message_id) {
        state.scope_to_message.remove(&scope);
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// `parseInt(raw, 10)` (`ccrClient.ts:466`): leading whitespace, optional
/// sign, then a decimal prefix. Returns `None` where legacy gets `NaN`
/// (`isNaN(epoch)` at `:468`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn js_parse_int(raw: &str) -> Option<i64> {
    let trimmed = raw.trim_start();
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1i64, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let digit_count = digits
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digit_count == 0 {
        return None;
    }
    digits[..digit_count]
        .parse::<i64>()
        .ok()
        .map(|value| value * sign)
}

/// `SerialBatchEventUploader.retryDelay` / `WorkerStateUploader.retryDelay`
/// (`SerialBatchEventUploader.ts:243-261`, `WorkerStateUploader.ts:85-93`).
///
/// `retry_after_ms` is the `Retry-After` hint from a 429. It is clamped to
/// `[base, max]` before jitter; otherwise the delay is
/// `min(base * 2^(failures-1), max)`. `random` is one `Math.random()` value.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn retry_delay(
    base_delay_ms: u64,
    max_delay_ms: u64,
    jitter_ms: u64,
    failures: u32,
    retry_after_ms: Option<u64>,
    random: f64,
) -> u64 {
    let jitter = (random.max(0.0) * jitter_ms as f64) as u64;
    if let Some(retry_after) = retry_after_ms {
        // `u64::clamp` asserts `min <= max`; an inverted pair is caller-owned
        // configuration and must not panic the retry path. `max` then `min`
        // matches JavaScript's `Math.min(Math.max(value, base), max)`.
        return retry_after.max(base_delay_ms).min(max_delay_ms) + jitter;
    }
    let exponent = failures.saturating_sub(1).min(30);
    let exponential = (base_delay_ms as f64 * 2f64.powi(exponent as i32)).min(max_delay_ms as f64);
    exponential as u64 + jitter
}

/// `getWithRetry`'s sleep (`ccrClient.ts:928-931`, `:946-950`):
/// `min(500 * 2^(attempt-1), 30000) + Math.random() * 500`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_retry_delay(attempt: u32, random: f64) -> u64 {
    let exponent = attempt.saturating_sub(1).min(30);
    let backoff = (500f64 * 2f64.powi(exponent as i32)).min(30_000f64);
    backoff as u64 + (random.max(0.0) * 500f64) as u64
}

/// `takeBatch` (`SerialBatchEventUploader.ts:213-237`): at most
/// `max_batch_size` items, the first always taken, later items only while the
/// cumulative serialized bytes stay within `max_batch_bytes`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn take_batch(
    queue: &mut VecDeque<Value>,
    max_batch_size: usize,
    max_batch_bytes: Option<usize>,
) -> Vec<Value> {
    let max_batch_size = max_batch_size.max(1);
    let count = match max_batch_bytes {
        None => queue.len().min(max_batch_size),
        Some(max_bytes) => {
            let mut bytes = 0usize;
            let mut count = 0usize;
            for item in queue.iter() {
                if count >= max_batch_size {
                    break;
                }
                let item_bytes = crate::json::to_string_js(item)
                    .map(|text| text.len())
                    .unwrap_or(0);
                if count > 0 && bytes + item_bytes > max_bytes {
                    break;
                }
                bytes += item_bytes;
                count += 1;
            }
            count
        }
    };
    queue.drain(..count).collect()
}

/// `coalescePatches` (`WorkerStateUploader.ts:100-131`): top-level keys are
/// last-wins; `external_metadata` / `internal_metadata` merge one level deep
/// (RFC 7396, nulls preserved).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn coalesce_patches(
    base: Map<String, Value>,
    overlay: Map<String, Value>,
) -> Map<String, Value> {
    let mut merged = base;
    for (key, value) in overlay {
        if key == "external_metadata" || key == "internal_metadata" {
            let base_object = merged.get(&key).and_then(Value::as_object).cloned();
            if let (Some(base_object), Some(overlay_object)) = (base_object, value.as_object()) {
                let mut combined = base_object;
                for (inner_key, inner_value) in overlay_object {
                    combined.insert(inner_key.clone(), inner_value.clone());
                }
                merged.insert(key, Value::Object(combined));
                continue;
            }
        }
        merged.insert(key, value);
    }
    merged
}

/// `new Date(exp * 1000).toISOString()` (`ccrClient.ts:597`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn js_iso_string(exp_seconds: f64) -> String {
    crate::timestamps::checked_iso_millis((exp_seconds * 1000.0) as i64)
        .unwrap_or_else(|| exp_seconds.to_string())
}

/// `URLSearchParams.set` / `toString` encoding: spaces become `+`, unreserved
/// characters pass through, everything else is percent-encoded.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Production HTTP adapter
// ---------------------------------------------------------------------------

/// Blocking `reqwest` adapter for [`CcrHttp`]. This is the production half of
/// the seam; tests never point it at an external host.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ReqwestHttp {
    client: reqwest::blocking::Client,
}

impl ReqwestHttp {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Result<Self, HttpTransportError> {
        reqwest::blocking::Client::builder()
            // Legacy's axios instance does not consult a proxy for the CCR
            // session endpoint by default; keep tests immune to proxy env.
            .no_proxy()
            .build()
            .map(|client| Self { client })
            .map_err(|error| HttpTransportError::new(None, error.to_string()))
    }
}

impl CcrHttp for ReqwestHttp {
    fn execute(&mut self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        let method = match request.method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
            HttpMethod::Put => reqwest::Method::PUT,
        };
        let mut builder = self
            .client
            .request(method, &request.url)
            .timeout(Duration::from_millis(request.timeout_ms));
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let response = builder
            .send()
            .map_err(|error| HttpTransportError::new(reqwest_errno(&error), error.to_string()))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_CCR_RESPONSE_BYTES as u64)
        {
            return Err(HttpTransportError::new(
                None,
                format!("CCR response body exceeds {MAX_CCR_RESPONSE_BYTES} bytes"),
            ));
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_CCR_RESPONSE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| HttpTransportError::new(None, error.to_string()))?;
        if bytes.len() > MAX_CCR_RESPONSE_BYTES {
            return Err(HttpTransportError::new(
                None,
                format!("CCR response body exceeds {MAX_CCR_RESPONSE_BYTES} bytes"),
            ));
        }
        let body = String::from_utf8_lossy(&bytes).into_owned();
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

/// `getErrnoCode(error)` (`src/utils/errors.ts`): the closest `errno` spelling
/// reqwest can give us, or `None` for protocol-level failures.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn reqwest_errno(error: &reqwest::Error) -> Option<String> {
    if error.is_timeout() {
        return Some("ETIMEDOUT".to_string());
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        if let Some(io_error) = current.downcast_ref::<std::io::Error>() {
            let code = match io_error.kind() {
                std::io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
                std::io::ErrorKind::ConnectionReset => "ECONNRESET",
                std::io::ErrorKind::ConnectionAborted => "ECONNABORTED",
                std::io::ErrorKind::TimedOut => "ETIMEDOUT",
                std::io::ErrorKind::NotFound => "ENOENT",
                std::io::ErrorKind::PermissionDenied => "EACCES",
                std::io::ErrorKind::AddrInUse => "EADDRINUSE",
                std::io::ErrorKind::AddrNotAvailable => "EADDRNOTAVAIL",
                std::io::ErrorKind::BrokenPipe => "EPIPE",
                _ => "EIO",
            };
            return Some(code.to_string());
        }
        source = current.source();
    }
    None
}

// ---------------------------------------------------------------------------
// CCRClient (`ccrClient.ts:262-998`)
// ---------------------------------------------------------------------------

/// Port of the `CCRClient` class.
///
/// `H` is the HTTP seam and `C` the timer/random seam. Everything else is
/// owned state; the SSE transport is deliberately not owned (the adapter calls
/// [`CcrClient::on_stream_client_event`]).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CcrClient<H: CcrHttp, C: CcrClock> {
    http: H,
    clock: C,
    env: Box<dyn CcrEnvironment + Send>,
    id_source: Box<dyn Fn() -> Result<String, String> + Send>,
    on_fatal: Option<Box<dyn FnMut(CcrFatalKind) + Send>>,

    // `:263-273`
    worker_epoch: i64,
    heartbeat_interval_ms: u64,
    heartbeat_jitter_fraction: f64,
    heartbeat_due_ms: Option<i64>,
    heartbeat_in_flight: bool,
    closed: bool,
    consecutive_auth_failures: u32,
    current_state: Option<SessionState>,
    session_base_url: String,
    session_id: String,

    // `:275-292` - stream delay buffer + accumulator.
    stream_event_buffer: Vec<Value>,
    stream_event_due_ms: Option<i64>,
    stream_text_accumulator: StreamAccumulatorState,

    // Uploader queues (`:286-292`).
    worker_state_pending: Option<Map<String, Value>>,
    worker_state_failures: u32,
    client_events: VecDeque<Value>,
    client_event_failures: u32,
    internal_events: VecDeque<Value>,
    internal_event_failures: u32,
    delivery_updates: VecDeque<Value>,
    delivery_failures: u32,

    internal_pending_at_close: Option<usize>,
    session_activity_registered: bool,
    dropped_batches: u64,
    backpressure_events: u64,

    // Observability (legacy logs these to process-global sinks).
    debug_log: Vec<DebugEntry>,
    diagnostics: Vec<CcrDiagnostic>,
    fatal_events: Vec<CcrFatalKind>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<H: CcrHttp, C: CcrClock> CcrClient<H, C> {
    /// `new CCRClient(transport, sessionUrl, opts)` (`ccrClient.ts:310-446`),
    /// minus the transport (see [`CcrClient::on_stream_client_event`]).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(
        http: H,
        clock: C,
        env: Box<dyn CcrEnvironment + Send>,
        session_url: &str,
        options: CcrClientOptions,
    ) -> Result<Self, CcrClientError> {
        let url = RemoteUrl::parse(session_url)
            .map_err(|error| CcrClientError::InvalidUrl(error.to_string()))?;
        // `:336-340`
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err(CcrClientError::NotHttp(format!("{}:", url.scheme())));
        }
        // `:341-342` - `${protocol}//${host}${pathname.replace(/\/$/, '')}`.
        let pathname = url.path().trim_end_matches('/');
        let mut session_base_url = format!("{}://{}", url.scheme(), url.host());
        if let Some(port) = url.port() {
            session_base_url.push(':');
            session_base_url.push_str(&port.to_string());
        }
        session_base_url.push_str(pathname);
        // `:344` - last path segment, `|| ''`.
        let session_id = pathname.rsplit('/').next().unwrap_or("").to_string();

        Ok(Self {
            http,
            clock,
            env,
            id_source: options
                .id_source
                .unwrap_or_else(|| Box::new(|| random_uuid_v4())),
            on_fatal: options.on_fatal,
            worker_epoch: 0,
            heartbeat_interval_ms: if options.heartbeat_interval_ms == 0 {
                DEFAULT_HEARTBEAT_INTERVAL_MS
            } else {
                options.heartbeat_interval_ms
            },
            heartbeat_jitter_fraction: options.heartbeat_jitter_fraction,
            heartbeat_due_ms: None,
            heartbeat_in_flight: false,
            closed: false,
            consecutive_auth_failures: 0,
            current_state: None,
            session_base_url,
            session_id,
            stream_event_buffer: Vec::new(),
            stream_event_due_ms: None,
            stream_text_accumulator: create_stream_accumulator(),
            worker_state_pending: None,
            worker_state_failures: 0,
            client_events: VecDeque::new(),
            client_event_failures: 0,
            internal_events: VecDeque::new(),
            internal_event_failures: 0,
            delivery_updates: VecDeque::new(),
            delivery_failures: 0,
            internal_pending_at_close: None,
            session_activity_registered: false,
            dropped_batches: 0,
            backpressure_events: 0,
            debug_log: Vec::new(),
            diagnostics: Vec::new(),
            fatal_events: Vec::new(),
        })
    }

    // -- Accessors ----------------------------------------------------------

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn session_base_url(&self) -> &str {
        &self.session_base_url
    }

    pub fn worker_epoch(&self) -> i64 {
        self.worker_epoch
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn current_state(&self) -> Option<SessionState> {
        self.current_state
    }

    pub fn heartbeat_due_ms(&self) -> Option<i64> {
        self.heartbeat_due_ms
    }

    pub fn stream_event_due_ms(&self) -> Option<i64> {
        self.stream_event_due_ms
    }

    pub fn session_activity_registered(&self) -> bool {
        self.session_activity_registered
    }

    pub fn client_events_pending(&self) -> usize {
        self.client_events.len()
    }

    pub fn internal_events_pending(&self) -> usize {
        match self.internal_pending_at_close {
            Some(count) if self.closed => count,
            _ => self.internal_events.len(),
        }
    }

    pub fn delivery_updates_pending(&self) -> usize {
        self.delivery_updates.len()
    }

    pub fn worker_state_pending(&self) -> bool {
        self.worker_state_pending.is_some()
    }

    pub fn dropped_batches(&self) -> u64 {
        self.dropped_batches
    }

    pub fn backpressure_events(&self) -> u64 {
        self.backpressure_events
    }

    pub fn debug_log(&self) -> &[DebugEntry] {
        &self.debug_log
    }

    pub fn diagnostics(&self) -> &[CcrDiagnostic] {
        &self.diagnostics
    }

    pub fn fatal_events(&self) -> &[CcrFatalKind] {
        &self.fatal_events
    }

    /// The queue is empty and nothing is in flight (synchronous model).
    pub fn queues_empty(&self) -> bool {
        self.worker_state_pending.is_none()
            && self.client_events.is_empty()
            && self.internal_events.is_empty()
            && self.delivery_updates.is_empty()
            && self.stream_event_buffer.is_empty()
    }

    fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    fn debug(&mut self, message: impl Into<String>) {
        self.debug_log.push(DebugEntry {
            message: message.into(),
            level: None,
        });
    }

    fn debug_level(&mut self, message: impl Into<String>, level: &'static str) {
        self.debug_log.push(DebugEntry {
            message: message.into(),
            level: Some(level),
        });
    }

    fn diagnose(&mut self, level: &'static str, event: &'static str, fields: Value) {
        self.diagnostics.push(CcrDiagnostic {
            level,
            event,
            fields,
        });
    }

    /// Record a fatal condition and stop timers/uploads. Replaces
    /// `onEpochMismatch`'s `process.exit(1)` default (`:325-330`).
    fn record_fatal(&mut self, kind: CcrFatalKind) {
        self.fatal_events.push(kind);
        self.closed = true;
        self.stop_heartbeat();
        if let Some(callback) = self.on_fatal.as_mut() {
            callback(kind);
        }
    }

    // -- Initialize (`:459-548`) -------------------------------------------

    /// `initialize()` with no explicit epoch: falls back to
    /// `CLAUDE_CODE_WORKER_EPOCH`.
    pub fn initialize(&mut self) -> Result<Option<Value>, CcrInitError> {
        self.initialize_with_epoch(None)
    }

    /// `initialize(epoch?)` (`ccrClient.ts:459-526`).
    pub fn initialize_with_epoch(
        &mut self,
        epoch: Option<i64>,
    ) -> Result<Option<Value>, CcrInitError> {
        let start_ms = self.now_ms();
        // `:461-463`
        if self.env.auth_headers().is_empty() {
            return Err(CcrInitError::new(CcrInitFailReason::NoAuthHeaders));
        }
        // `:464-470`
        let epoch = match epoch {
            Some(epoch) => epoch,
            None => self
                .env
                .worker_epoch()
                .and_then(|raw| js_parse_int(&raw))
                .ok_or_else(|| CcrInitError::new(CcrInitFailReason::MissingEpoch))?,
        };
        self.worker_epoch = epoch;

        // `:473-474` - legacy runs this concurrently with the PUT; this port
        // makes the ordering deterministic (see the module header).
        let restored = self.get_worker_state();

        // `:476-497`
        let result = self.request(
            HttpMethod::Put,
            "/worker",
            json!({
                "worker_status": SessionState::Idle.as_str(),
                "worker_epoch": self.worker_epoch,
                "external_metadata": {
                    "pending_action": Value::Null,
                    "task_summary": Value::Null,
                },
            }),
            "PUT worker (init)",
            DEFAULT_REQUEST_TIMEOUT_MS,
        );
        if !result.is_ok() {
            return Err(CcrInitError::new(CcrInitFailReason::WorkerRegisterFailed));
        }
        self.current_state = Some(SessionState::Idle);
        self.start_heartbeat();

        // `:504-506` - `registerSessionActivityCallback` writes a keep_alive.
        self.session_activity_registered = true;

        // `:508` / `:509-512`
        let epoch = self.worker_epoch;
        self.debug(format!("CCRClient: initialized, epoch={epoch}"));
        self.diagnose(
            "info",
            "cli_worker_lifecycle_initialized",
            json!({
                "epoch": epoch,
                "duration_ms": self.now_ms() - start_ms,
            }),
        );

        // `:514-525` - log state_restored only after the PUT succeeded and
        // only while the client is still open.
        let (metadata, duration_ms) = restored;
        if !self.closed {
            self.diagnose(
                "info",
                "cli_worker_state_restored",
                json!({
                    "duration_ms": duration_ms,
                    "had_state": metadata.is_some(),
                }),
            );
        }
        Ok(metadata)
    }

    /// `getWorkerState` (`ccrClient.ts:530-548`).
    fn get_worker_state(&mut self) -> (Option<Value>, i64) {
        let start_ms = self.now_ms();
        let auth_headers = self.env.auth_headers();
        if auth_headers.is_empty() {
            return (None, 0);
        }
        let url = format!("{}/worker", self.session_base_url);
        let data = self.get_with_retry(&url, &auth_headers, "worker_state");
        let metadata = data
            .as_ref()
            .and_then(|value| value.as_object())
            .and_then(|object| object.get("worker"))
            .and_then(Value::as_object)
            .and_then(|worker| worker.get("external_metadata"))
            .filter(|value| !value.is_null())
            .cloned();
        (metadata, self.now_ms() - start_ms)
    }

    // -- request (`:556-642`) ----------------------------------------------

    fn auth_headers(&self) -> Vec<(String, String)> {
        self.env.auth_headers()
    }

    fn json_headers(&self, auth: &[(String, String)]) -> Vec<(String, String)> {
        let mut headers = auth.to_vec();
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
        headers.push((
            "anthropic-version".to_string(),
            ANTHROPIC_VERSION.to_string(),
        ));
        headers.push(("User-Agent".to_string(), self.env.user_agent()));
        headers
    }

    fn read_headers(&self, auth: &[(String, String)]) -> Vec<(String, String)> {
        let mut headers = auth.to_vec();
        headers.push((
            "anthropic-version".to_string(),
            ANTHROPIC_VERSION.to_string(),
        ));
        headers.push(("User-Agent".to_string(), self.env.user_agent()));
        headers
    }

    /// `request()` (`ccrClient.ts:556-642`).
    fn request(
        &mut self,
        method: HttpMethod,
        path: &str,
        body: Value,
        label: &str,
        timeout_ms: u64,
    ) -> RequestResult {
        let auth_headers = self.auth_headers();
        if auth_headers.is_empty() {
            return RequestResult::Failed {
                retry_after_ms: None,
            };
        }
        let url = format!("{}{}", self.session_base_url, path);
        let serialized = crate::json::to_string_js(&body).unwrap_or_else(|_| "null".to_string());
        let headers = self.json_headers(&auth_headers);
        let response = self.http.execute(HttpRequest {
            method,
            url,
            headers,
            body: Some(serialized),
            timeout_ms,
        });

        match response {
            Ok(response) => {
                if (200..300).contains(&response.status) {
                    // `:582-585`
                    self.consecutive_auth_failures = 0;
                    return RequestResult::Ok;
                }
                // `:586-588`
                if response.status == 409 {
                    self.handle_epoch_mismatch();
                }
                // `:589-614`
                if response.status == 401 || response.status == 403 {
                    let token = self.env.session_token();
                    let expiry = token.as_deref().and_then(decode_jwt_expiry);
                    if let Some(expiry) = expiry {
                        if expiry * 1000.0 < self.now_ms() as f64 {
                            self.debug_level(
                                format!(
                                    "CCRClient: session_token expired (exp={}) — no refresh was delivered, exiting",
                                    js_iso_string(expiry)
                                ),
                                "error",
                            );
                            self.diagnose(
                                "error",
                                "cli_worker_token_expired_no_refresh",
                                json!({}),
                            );
                            self.record_fatal(CcrFatalKind::TokenExpired);
                            return RequestResult::Failed {
                                retry_after_ms: None,
                            };
                        }
                    }
                    // `:603-613`
                    self.consecutive_auth_failures += 1;
                    if self.consecutive_auth_failures >= MAX_CONSECUTIVE_AUTH_FAILURES {
                        let failures = self.consecutive_auth_failures;
                        self.debug_level(
                            format!(
                                "CCRClient: {failures} consecutive auth failures with a valid-looking token — server-side auth unrecoverable, exiting"
                            ),
                            "error",
                        );
                        self.diagnose("error", "cli_worker_auth_failures_exhausted", json!({}));
                        self.record_fatal(CcrFatalKind::AuthFailuresExhausted);
                    }
                }
                // `:615-622`
                let status = response.status;
                self.debug_level(format!("CCRClient: {label} returned {status}"), "warn");
                self.diagnose(
                    "warn",
                    "cli_worker_request_failed",
                    json!({
                        "method": method.as_str(),
                        "path": path,
                        "status": status,
                    }),
                );
                // `:623-629`
                if status == 429 {
                    // `retry-after` is server-controlled: `seconds as u64 * 1000`
                    // panicked on overflow in debug builds and wrapped in release,
                    // where a wrapped-small value reads as "retry immediately" —
                    // a retry storm produced by the very header meant to damp one.
                    // Saturate here; `retry_delay` clamps the result into
                    // `[base, max]` before it is used as a sleep.
                    let retry_after_ms = response
                        .header("retry-after")
                        .and_then(js_parse_int)
                        .filter(|seconds| *seconds >= 0)
                        .map(|seconds| (seconds as u64).saturating_mul(1000));
                    return RequestResult::Failed { retry_after_ms };
                }
                RequestResult::Failed {
                    retry_after_ms: None,
                }
            }
            Err(error) => {
                // `:631-641`
                self.debug_level(format!("CCRClient: {label} failed: {error}"), "warn");
                self.diagnose(
                    "warn",
                    "cli_worker_request_error",
                    json!({
                        "method": method.as_str(),
                        "path": path,
                        "error_code": error.code,
                    }),
                );
                RequestResult::Failed {
                    retry_after_ms: None,
                }
            }
        }
    }

    /// `handleEpochMismatch` (`ccrClient.ts:665-675`).
    fn handle_epoch_mismatch(&mut self) {
        self.debug_level("CCRClient: Epoch mismatch (409), shutting down", "error");
        self.diagnose("error", "cli_worker_epoch_mismatch", json!({}));
        self.record_fatal(CcrFatalKind::EpochMismatch);
    }

    // -- Heartbeat (`:677-723`) --------------------------------------------

    fn next_heartbeat_delay_ms(&self) -> i64 {
        let random = self.clock.random_f64();
        let jitter = self.heartbeat_interval_ms as f64
            * self.heartbeat_jitter_fraction
            * (2.0 * random - 1.0);
        self.heartbeat_interval_ms as i64 + jitter as i64
    }

    /// `startHeartbeat` (`:678-695`).
    fn start_heartbeat(&mut self) {
        self.stop_heartbeat();
        let delay = self.next_heartbeat_delay_ms();
        self.heartbeat_due_ms = Some(self.now_ms().saturating_add(delay));
    }

    /// `stopHeartbeat` (`:697-703`).
    fn stop_heartbeat(&mut self) {
        self.heartbeat_due_ms = None;
    }

    /// The `tick` + reschedule half of `startHeartbeat` (`:687-694`).
    pub fn run_due_timers(&mut self, now_ms: i64) {
        if let Some(due) = self.stream_event_due_ms {
            if now_ms >= due {
                self.flush_stream_event_buffer();
            }
        }
        if let Some(due) = self.heartbeat_due_ms {
            if now_ms >= due {
                // `stopHeartbeat` semantics: the timer is consumed before the
                // send so `close()` during the send is honoured.
                self.heartbeat_due_ms = None;
                self.send_heartbeat();
                if !self.closed {
                    let delay = self.next_heartbeat_delay_ms();
                    self.heartbeat_due_ms = Some(self.now_ms().saturating_add(delay));
                }
            }
        }
    }

    /// `sendHeartbeat` (`ccrClient.ts:705-723`).
    pub fn send_heartbeat(&mut self) {
        if self.heartbeat_in_flight {
            return;
        }
        self.heartbeat_in_flight = true;
        let body = json!({
            "session_id": self.session_id,
            "worker_epoch": self.worker_epoch,
        });
        let result = self.request(
            HttpMethod::Post,
            "/worker/heartbeat",
            body,
            "Heartbeat",
            HEARTBEAT_TIMEOUT_MS,
        );
        if result.is_ok() {
            self.debug("CCRClient: Heartbeat sent");
        }
        self.heartbeat_in_flight = false;
    }

    // -- Client events (`:725-786`) ----------------------------------------

    /// `writeEvent` (`ccrClient.ts:735-751`). `stream_event` messages join the
    /// 100 ms delay buffer; anything else flushes the buffer first so
    /// ordering is preserved.
    pub fn write_event(&mut self, message: &Value) -> Result<(), CcrError> {
        if message.get("type").and_then(Value::as_str) == Some("stream_event") {
            self.stream_event_buffer.push(message.clone());
            if self.stream_event_due_ms.is_none() {
                self.stream_event_due_ms = Some(
                    self.now_ms()
                        .saturating_add(STREAM_EVENT_FLUSH_INTERVAL_MS as i64),
                );
            }
            return Ok(());
        }
        self.flush_stream_event_buffer();
        if message.get("type").and_then(Value::as_str) == Some("assistant") {
            clear_stream_accumulator_for_message(&mut self.stream_text_accumulator, message);
        }
        let event = self.to_client_event(message)?;
        self.enqueue_client_event(event);
        Ok(())
    }

    /// `toClientEvent` (`:753-762`): injects a UUID when `uuid` is not a
    /// string.
    fn to_client_event(&mut self, message: &Value) -> Result<Value, CcrError> {
        let mut payload = match message {
            Value::Object(map) => map.clone(),
            other => {
                // Legacy spreads a non-object into the payload object; a
                // primitive contributes no keys.
                let _ = other;
                Map::new()
            }
        };
        if payload.get("uuid").and_then(Value::as_str).is_none() {
            let uuid = (self.id_source)().map_err(CcrError::new)?;
            payload.insert("uuid".to_string(), Value::String(uuid));
        }
        Ok(json!({ "payload": Value::Object(payload) }))
    }

    fn enqueue_client_event(&mut self, event: Value) {
        if self.closed {
            return;
        }
        if self.client_events.len() + 1 > CLIENT_EVENT_MAX_QUEUE {
            self.backpressure_events += 1;
        }
        self.client_events.push_back(event);
    }

    /// `flushStreamEventBuffer` (`:764-786`).
    pub fn flush_stream_event_buffer(&mut self) {
        self.stream_event_due_ms = None;
        if self.stream_event_buffer.is_empty() {
            return;
        }
        let buffered = std::mem::take(&mut self.stream_event_buffer);
        let payloads = accumulate_stream_events(&buffered, &mut self.stream_text_accumulator);
        for payload in payloads {
            self.enqueue_client_event(json!({ "payload": payload, "ephemeral": true }));
        }
    }

    // -- Internal events (`:788-858`) --------------------------------------

    /// `writeInternalEvent` (`ccrClient.ts:788-814`).
    pub fn write_internal_event(
        &mut self,
        event_type: &str,
        payload: Value,
        options: InternalEventOptions,
    ) -> Result<(), CcrError> {
        let mut map = Map::new();
        map.insert("type".to_string(), Value::String(event_type.to_string()));
        if let Value::Object(entries) = payload {
            for (key, value) in entries {
                // `{type: eventType, ...payload}` - payload wins on collision.
                map.insert(key, value);
            }
        }
        if map.get("uuid").and_then(Value::as_str).is_none() {
            let uuid = (self.id_source)().map_err(CcrError::new)?;
            map.insert("uuid".to_string(), Value::String(uuid));
        }
        let mut event = Map::new();
        event.insert("payload".to_string(), Value::Object(map));
        if options.is_compaction {
            event.insert("is_compaction".to_string(), Value::Bool(true));
        }
        // `agentId &&` - an empty string is falsy in legacy.
        if let Some(agent_id) = options.agent_id.filter(|value| !value.is_empty()) {
            event.insert("agent_id".to_string(), Value::String(agent_id));
        }
        if self.closed {
            return Ok(());
        }
        if self.internal_events.len() + 1 > INTERNAL_EVENT_MAX_QUEUE {
            self.backpressure_events += 1;
        }
        self.internal_events.push_back(Value::Object(event));
        Ok(())
    }

    /// `flushInternalEvents` (`:816-822`). Bounded by
    /// [`DEFAULT_FLUSH_MAX_ROUNDS`]; legacy retries forever.
    pub fn flush_internal_events(&mut self) -> Result<(), CcrError> {
        let mut rounds = 0;
        while !self.internal_events.is_empty() && !self.closed && rounds < DEFAULT_FLUSH_MAX_ROUNDS
        {
            self.pump_internal_events();
            rounds += 1;
        }
        Ok(())
    }

    /// `flush` (`:824-834`): drain the stream buffer and then the *client
    /// event* queue only. Internal events are flushed by
    /// [`CcrClient::flush_internal_events`], as in legacy.
    pub fn flush(&mut self) -> FlushReport {
        self.flush_stream_event_buffer();
        let mut rounds = 0;
        while !self.client_events.is_empty() && !self.closed && rounds < DEFAULT_FLUSH_MAX_ROUNDS {
            self.pump_client_events();
            rounds += 1;
        }
        FlushReport {
            rounds,
            converged: self.client_events.is_empty(),
        }
    }

    /// `readInternalEvents` (`:836-844`).
    pub fn read_internal_events(&mut self) -> Option<Vec<Value>> {
        self.paginated_get("/worker/internal-events", &[], "internal_events")
    }

    /// `readSubagentInternalEvents` (`:846-858`).
    pub fn read_subagent_internal_events(&mut self) -> Option<Vec<Value>> {
        self.paginated_get(
            "/worker/internal-events",
            &[("subagents", "true")],
            "subagent_events",
        )
    }

    /// `paginatedGet` (`ccrClient.ts:860-899`).
    fn paginated_get(
        &mut self,
        path: &str,
        params: &[(&str, &str)],
        context: &str,
    ) -> Option<Vec<Value>> {
        let auth_headers = self.env.auth_headers();
        if auth_headers.is_empty() {
            return None;
        }
        let mut all_events = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();
        let mut pages = 0usize;
        loop {
            if pages >= PAGINATED_GET_MAX_PAGES {
                self.debug_level(
                    format!(
                        "CCRClient: {context} pagination exceeded {PAGINATED_GET_MAX_PAGES} pages"
                    ),
                    "error",
                );
                return None;
            }
            pages += 1;
            let mut url = format!("{}{}", self.session_base_url, path);
            let mut query: Vec<(String, String)> = params
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            if let Some(cursor) = &cursor {
                query.push(("cursor".to_string(), cursor.clone()));
            }
            if !query.is_empty() {
                url.push('?');
                url.push_str(
                    &query
                        .iter()
                        .map(|(key, value)| format!("{}={}", form_encode(key), form_encode(value)))
                        .collect::<Vec<_>>()
                        .join("&"),
                );
            }
            let page = self.get_with_retry(&url, &auth_headers, context)?;
            if let Some(data) = page.get("data").and_then(Value::as_array) {
                if all_events.len().saturating_add(data.len()) > PAGINATED_GET_MAX_EVENTS {
                    self.debug_level(
                        format!(
                            "CCRClient: {context} pagination exceeded {PAGINATED_GET_MAX_EVENTS} events"
                        ),
                        "error",
                    );
                    return None;
                }
                all_events.extend(data.iter().cloned());
            }
            cursor = page
                .get("next_cursor")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
            if let Some(next) = cursor.as_ref()
                && !seen_cursors.insert(next.clone())
            {
                self.debug_level(
                    format!("CCRClient: {context} pagination cursor repeated: {next}"),
                    "error",
                );
                return None;
            }
        }
        let subagent_suffix = if params
            .iter()
            .any(|(key, value)| *key == "subagents" && !value.is_empty())
        {
            " (subagents)"
        } else {
            ""
        };
        self.debug(format!(
            "CCRClient: Read {} internal events from {path}{subagent_suffix}",
            all_events.len()
        ));
        Some(all_events)
    }

    /// `getWithRetry` (`ccrClient.ts:901-958`).
    fn get_with_retry(
        &mut self,
        url: &str,
        auth_headers: &[(String, String)],
        context: &str,
    ) -> Option<Value> {
        for attempt in 1..=GET_MAX_ATTEMPTS {
            let headers = self.read_headers(auth_headers);
            let response = self.http.execute(HttpRequest {
                method: HttpMethod::Get,
                url: url.to_string(),
                headers,
                body: None,
                timeout_ms: GET_TIMEOUT_MS,
            });
            match response {
                Ok(response) => {
                    if (200..300).contains(&response.status) {
                        // axios' JSON transform hands back the raw string when
                        // the body is not JSON (and `""` for an empty body);
                        // optional chaining then sees no `worker` / `data`.
                        if response.body.trim().is_empty() {
                            return Some(Value::String(String::new()));
                        }
                        match serde_json::from_str::<Value>(&response.body) {
                            Ok(value) => return Some(value),
                            Err(_) => return Some(Value::String(response.body)),
                        }
                    } else {
                        if response.status == 409 {
                            self.handle_epoch_mismatch();
                            return None;
                        }
                        self.debug_level(
                            format!(
                                "CCRClient: GET {url} returned {} (attempt {attempt}/10)",
                                response.status
                            ),
                            "warn",
                        );
                    }
                }
                Err(error) => {
                    self.debug_level(
                        format!("CCRClient: GET {url} failed (attempt {attempt}/10): {error}"),
                        "warn",
                    );
                }
            }
            if self.closed {
                return None;
            }
            if attempt < GET_MAX_ATTEMPTS {
                let delay = get_retry_delay(attempt, self.clock.random_f64());
                self.clock.sleep_ms(delay);
            }
        }
        log_get_retries_exhausted(self, context);
        None
    }
    // -- State / delivery reporting (`:644-663`, `:960-979`) ----------------

    /// `reportState` (`ccrClient.ts:645-660`). Enqueue-only.
    pub fn report_state(&mut self, state: SessionState, details: Option<&RequiresActionDetails>) {
        if self.current_state == Some(state) && details.is_none() {
            return;
        }
        // Legacy updates `currentState` even when the uploader is closed;
        // `enqueue` is the no-op then (`:646-651`).
        self.current_state = Some(state);
        if self.closed {
            return;
        }
        let patch = json!({
            "worker_status": state.as_str(),
            "requires_action_details": details.map(|details| json!({
                "tool_name": details.tool_name.clone(),
                "action_description": details.action_description.clone(),
                "request_id": details.request_id.clone(),
            })),
        });
        self.enqueue_worker_state(patch);
    }

    /// `reportMetadata` (`:661-663`). Enqueue-only.
    pub fn report_metadata(&mut self, metadata: &Value) {
        if self.closed {
            return;
        }
        self.enqueue_worker_state(json!({ "external_metadata": metadata }));
    }

    fn enqueue_worker_state(&mut self, patch: Value) {
        let Some(patch) = patch.as_object().cloned() else {
            return;
        };
        self.worker_state_pending = Some(match self.worker_state_pending.take() {
            Some(existing) => coalesce_patches(existing, patch),
            None => patch,
        });
    }

    /// `reportDelivery` (`ccrClient.ts:960-969`). Enqueue-only.
    pub fn report_delivery(&mut self, event_id: &str, status: DeliveryStatus) {
        if self.closed {
            return;
        }
        if self.delivery_updates.len() + 1 > DELIVERY_MAX_QUEUE {
            self.backpressure_events += 1;
        }
        self.delivery_updates.push_back(json!({
            "event_id": event_id,
            "status": status.as_str(),
        }));
    }

    /// The SSE `setOnEvent` wiring (`ccrClient.ts:438-445`).
    pub fn on_stream_client_event(&mut self, event: &StreamClientEvent) {
        self.report_delivery(&event.event_id, DeliveryStatus::Received);
    }

    /// `registerSessionActivityCallback`'s callback body (`:504-506`).
    pub fn on_session_activity(&mut self) -> Result<(), CcrError> {
        self.write_event(&json!({ "type": "keep_alive" }))
    }

    // -- Uploader drains (`:346-436`, SerialBatchEventUploader.ts) ----------

    /// Send at most one batch per queue and apply a retry sleep on failure.
    pub fn pump(&mut self) {
        self.pump_once();
    }

    fn pump_once(&mut self) {
        if self.closed {
            return;
        }
        self.pump_worker_state();
        self.pump_client_events();
        self.pump_internal_events();
        self.pump_delivery();
    }

    fn pump_worker_state(&mut self) {
        if self.closed {
            return;
        }
        let Some(mut patch) = self.worker_state_pending.take() else {
            return;
        };
        patch.insert("worker_epoch".to_string(), json!(self.worker_epoch));
        let body = Value::Object(patch.clone());
        let result = self.request(
            HttpMethod::Put,
            "/worker",
            body,
            "PUT worker",
            DEFAULT_REQUEST_TIMEOUT_MS,
        );
        if result.is_ok() {
            self.worker_state_failures = 0;
            return;
        }
        self.worker_state_failures += 1;
        // Absorb any patch that arrived while the request would have been in
        // flight (`WorkerStateUploader.ts:76-82`).
        if let Some(pending) = self.worker_state_pending.take() {
            patch = coalesce_patches(patch, pending);
        }
        self.worker_state_pending = Some(patch);
        let delay = retry_delay(
            UPLOADER_BASE_DELAY_MS,
            UPLOADER_MAX_DELAY_MS,
            UPLOADER_JITTER_MS,
            self.worker_state_failures,
            None,
            self.clock.random_f64(),
        );
        self.clock.sleep_ms(delay);
    }

    fn pump_client_events(&mut self) {
        if self.closed {
            return;
        }
        let batch = take_batch(
            &mut self.client_events,
            CLIENT_EVENT_MAX_BATCH_SIZE,
            Some(CLIENT_EVENT_MAX_BATCH_BYTES),
        );
        if batch.is_empty() {
            return;
        }
        let result = self.request(
            HttpMethod::Post,
            "/worker/events",
            json!({ "worker_epoch": self.worker_epoch, "events": batch }),
            "client events",
            DEFAULT_REQUEST_TIMEOUT_MS,
        );
        if result.is_ok() {
            self.client_event_failures = 0;
            return;
        }
        self.client_event_failures += 1;
        for item in batch.into_iter().rev() {
            self.client_events.push_front(item);
        }
        let delay = retry_delay(
            UPLOADER_BASE_DELAY_MS,
            UPLOADER_MAX_DELAY_MS,
            UPLOADER_JITTER_MS,
            self.client_event_failures,
            result.retry_after_ms(),
            self.clock.random_f64(),
        );
        self.clock.sleep_ms(delay);
    }

    fn pump_internal_events(&mut self) {
        if self.closed {
            return;
        }
        let batch = take_batch(
            &mut self.internal_events,
            INTERNAL_EVENT_MAX_BATCH_SIZE,
            Some(CLIENT_EVENT_MAX_BATCH_BYTES),
        );
        if batch.is_empty() {
            return;
        }
        let result = self.request(
            HttpMethod::Post,
            "/worker/internal-events",
            json!({ "worker_epoch": self.worker_epoch, "events": batch }),
            "internal events",
            DEFAULT_REQUEST_TIMEOUT_MS,
        );
        if result.is_ok() {
            self.internal_event_failures = 0;
            return;
        }
        self.internal_event_failures += 1;
        for item in batch.into_iter().rev() {
            self.internal_events.push_front(item);
        }
        let delay = retry_delay(
            UPLOADER_BASE_DELAY_MS,
            UPLOADER_MAX_DELAY_MS,
            UPLOADER_JITTER_MS,
            self.internal_event_failures,
            result.retry_after_ms(),
            self.clock.random_f64(),
        );
        self.clock.sleep_ms(delay);
    }

    fn pump_delivery(&mut self) {
        if self.closed {
            return;
        }
        let batch = take_batch(&mut self.delivery_updates, DELIVERY_MAX_BATCH_SIZE, None);
        if batch.is_empty() {
            return;
        }
        let result = self.request(
            HttpMethod::Post,
            "/worker/events/delivery",
            json!({ "worker_epoch": self.worker_epoch, "updates": batch }),
            "delivery batch",
            DEFAULT_REQUEST_TIMEOUT_MS,
        );
        if result.is_ok() {
            self.delivery_failures = 0;
            return;
        }
        self.delivery_failures += 1;
        for item in batch.into_iter().rev() {
            self.delivery_updates.push_front(item);
        }
        let delay = retry_delay(
            UPLOADER_BASE_DELAY_MS,
            UPLOADER_MAX_DELAY_MS,
            UPLOADER_JITTER_MS,
            self.delivery_failures,
            result.retry_after_ms(),
            self.clock.random_f64(),
        );
        self.clock.sleep_ms(delay);
    }

    // -- Shutdown (`ccrClient.ts:981-997`) ---------------------------------

    /// `close()`. Idempotent; `internalEventsPending` keeps reporting the
    /// depth at close time, as legacy's uploader does.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.internal_pending_at_close = Some(self.internal_events.len());
        self.stop_heartbeat();
        self.session_activity_registered = false;
        self.stream_event_due_ms = None;
        self.stream_event_buffer.clear();
        self.stream_text_accumulator = create_stream_accumulator();
        self.worker_state_pending = None;
        self.client_events.clear();
        self.internal_events.clear();
        self.delivery_updates.clear();
    }
}

/// The tail of `getWithRetry` (`ccrClient.ts:953-957`), pulled out so the
/// mutable borrows in the loop stay simple.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn log_get_retries_exhausted<H: CcrHttp, C: CcrClock>(client: &mut CcrClient<H, C>, context: &str) {
    client.debug_level("CCRClient: GET retries exhausted", "error");
    client.diagnose(
        "error",
        "cli_worker_get_retries_exhausted",
        json!({ "context": context }),
    );
}

// ---------------------------------------------------------------------------
// `structured_io::CcrClient` attachment point
// ---------------------------------------------------------------------------

/// `RemoteIO` consumes exactly this trait (`structured_io.rs:2178-2210`); the
/// generic implementation below is what lets an adapter factory return this
/// concrete client.
impl<H: CcrHttp + Send, C: CcrClock + Send> CcrClientTrait for CcrClient<H, C> {
    fn initialize(&mut self) -> Result<Option<Value>, SharedCcrInitError> {
        CcrClient::initialize(self).map_err(|error| SharedCcrInitError::new(error.reason.as_str()))
    }

    fn write_event(&mut self, message: &Value) -> Result<(), String> {
        CcrClient::write_event(self, message).map_err(|error| error.message)
    }

    fn write_internal_event(
        &mut self,
        event_type: &str,
        payload: Value,
        options: InternalEventOptions,
    ) -> Result<(), String> {
        CcrClient::write_internal_event(self, event_type, payload, options)
            .map_err(|error| error.message)
    }

    fn flush_internal_events(&mut self) -> Result<(), String> {
        CcrClient::flush_internal_events(self).map_err(|error| error.message)
    }

    fn internal_events_pending(&self) -> usize {
        CcrClient::internal_events_pending(self)
    }

    fn read_internal_events(&mut self) -> Result<Option<Vec<Value>>, String> {
        Ok(CcrClient::read_internal_events(self))
    }

    fn read_subagent_internal_events(&mut self) -> Result<Option<Vec<Value>>, String> {
        Ok(CcrClient::read_subagent_internal_events(self))
    }

    fn report_delivery(&mut self, event_id: &str, status: DeliveryStatus) {
        CcrClient::report_delivery(self, event_id, status);
    }

    fn report_state(&mut self, state: SessionState, details: Option<&RequiresActionDetails>) {
        CcrClient::report_state(self, state, details);
    }

    fn report_metadata(&mut self, metadata: &Value) {
        CcrClient::report_metadata(self, metadata);
    }

    fn close(&mut self) {
        CcrClient::close(self);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use std::cell::{Cell, RefCell};
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::thread;

    const SESSION_URL: &str = "https://ccr.example/v1/code/sessions/sess-1";

    // -- Fixtures ----------------------------------------------------------

    #[derive(Clone)]
    struct TestClock {
        now: Rc<Cell<i64>>,
        sleeps: Rc<RefCell<Vec<u64>>>,
        randoms: Rc<RefCell<VecDeque<f64>>>,
    }

    impl TestClock {
        fn new() -> Self {
            Self::at(1_000_000)
        }

        fn at(millis: i64) -> Self {
            Self {
                now: Rc::new(Cell::new(millis)),
                sleeps: Rc::new(RefCell::new(Vec::new())),
                randoms: Rc::new(RefCell::new(VecDeque::new())),
            }
        }

        fn advance(&self, millis: i64) {
            self.now.set(self.now.get() + millis);
        }

        fn push_random(&self, value: f64) {
            self.randoms.borrow_mut().push_back(value);
        }

        fn sleeps(&self) -> Vec<u64> {
            self.sleeps.borrow().clone()
        }
    }

    impl CcrClock for TestClock {
        fn now_ms(&self) -> i64 {
            self.now.get()
        }
        fn random_f64(&self) -> f64 {
            self.randoms.borrow_mut().pop_front().unwrap_or(0.5)
        }
        fn sleep_ms(&self, ms: u64) {
            self.sleeps.borrow_mut().push(ms);
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedRequest {
        method: HttpMethod,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<String>,
        timeout_ms: u64,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }

        fn body_value(&self) -> Value {
            serde_json::from_str(self.body.as_deref().unwrap_or("null")).unwrap()
        }
    }

    #[derive(Clone)]
    struct RecordingHttp {
        requests: Rc<RefCell<Vec<RecordedRequest>>>,
        responses: Rc<RefCell<VecDeque<Result<HttpResponse, HttpTransportError>>>>,
        default_response: HttpResponse,
    }

    impl RecordingHttp {
        fn new() -> Self {
            Self {
                requests: Rc::new(RefCell::new(Vec::new())),
                responses: Rc::new(RefCell::new(VecDeque::new())),
                default_response: response(200, "{}"),
            }
        }

        fn push(&self, result: Result<HttpResponse, HttpTransportError>) {
            self.responses.borrow_mut().push_back(result);
        }

        fn push_ok(&self, status: u16, body: &str) {
            self.push(Ok(response(status, body)));
        }

        fn push_json(&self, status: u16, body: Value) {
            self.push_ok(status, &body.to_string());
        }

        fn push_err(&self, code: Option<&str>, message: &str) {
            self.push(Err(HttpTransportError::new(
                code.map(str::to_string),
                message,
            )));
        }

        fn requests(&self) -> Vec<RecordedRequest> {
            self.requests.borrow().clone()
        }

        fn request(&self, index: usize) -> RecordedRequest {
            self.requests.borrow()[index].clone()
        }

        fn len(&self) -> usize {
            self.requests.borrow().len()
        }
    }

    impl CcrHttp for RecordingHttp {
        fn execute(&mut self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
            self.requests.borrow_mut().push(RecordedRequest {
                method: request.method,
                url: request.url,
                headers: request.headers,
                body: request.body,
                timeout_ms: request.timeout_ms,
            });
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok(self.default_response.clone()))
        }
    }

    fn response(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: body.to_string(),
        }
    }

    fn response_with_header(status: u16, body: &str, name: &str, value: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: vec![(name.to_string(), value.to_string())],
            body: body.to_string(),
        }
    }

    fn auth_env() -> StaticEnvironment {
        let mut env = StaticEnvironment::bearer("test-token");
        env.worker_epoch = Some("7".to_string());
        env
    }

    fn client_with(
        http: RecordingHttp,
        env: StaticEnvironment,
        clock: TestClock,
        options: CcrClientOptions,
    ) -> CcrClient<RecordingHttp, TestClock> {
        CcrClient::new(http, clock, Box::new(env), SESSION_URL, options).unwrap()
    }

    fn client() -> (
        CcrClient<RecordingHttp, TestClock>,
        RecordingHttp,
        TestClock,
    ) {
        let http = RecordingHttp::new();
        let clock = TestClock::new();
        let client = client_with(
            http.clone(),
            auth_env(),
            clock.clone(),
            CcrClientOptions::default(),
        );
        (client, http, clock)
    }

    fn jwt(exp: i64) -> String {
        let payload = json!({ "exp": exp }).to_string();
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes());
        format!("sk-ant-si-header.{encoded}.signature")
    }

    fn init_ok(client: &mut CcrClient<RecordingHttp, TestClock>, http: &RecordingHttp, epoch: i64) {
        http.push_ok(200, "{}"); // GET /worker
        http.push_ok(200, "{}"); // PUT /worker
        client.initialize_with_epoch(Some(epoch)).unwrap();
    }

    // -- Construction and init --------------------------------------------

    #[test]
    fn init_error_reasons_render_legacy_messages() {
        assert_eq!(
            CcrInitError::new(CcrInitFailReason::NoAuthHeaders).to_string(),
            "CCRClient init failed: no_auth_headers"
        );
        assert_eq!(
            CcrInitError::new(CcrInitFailReason::MissingEpoch).to_string(),
            "CCRClient init failed: missing_epoch"
        );
        assert_eq!(
            CcrInitError::new(CcrInitFailReason::WorkerRegisterFailed).to_string(),
            "CCRClient init failed: worker_register_failed"
        );
        assert_eq!(CcrInitFailReason::NoAuthHeaders.as_str(), "no_auth_headers");
    }

    #[test]
    fn new_rejects_non_http_url() {
        let error = CcrClient::new(
            RecordingHttp::new(),
            TestClock::new(),
            Box::new(auth_env()),
            "ftp://ccr.example/sessions/x",
            CcrClientOptions::default(),
        )
        .err()
        .expect("ftp URL must be rejected");
        assert_eq!(
            error.to_string(),
            "CCRClient: Expected http(s) URL, got ftp:"
        );
    }

    #[test]
    fn new_rejects_invalid_url() {
        let error = CcrClient::new(
            RecordingHttp::new(),
            TestClock::new(),
            Box::new(auth_env()),
            "not a url",
            CcrClientOptions::default(),
        )
        .err()
        .expect("invalid URL must be rejected");
        assert_eq!(error.to_string(), "Invalid URL: not a url");
    }

    #[test]
    fn new_derives_session_id_and_trims_trailing_slash() {
        let (client, _http, _clock) = client();
        assert_eq!(client.session_id(), "sess-1");
        assert_eq!(
            client.session_base_url(),
            "https://ccr.example/v1/code/sessions/sess-1"
        );

        let http = RecordingHttp::new();
        let redirected = CcrClient::new(
            http,
            TestClock::new(),
            Box::new(auth_env()),
            "http://127.0.0.1:8443/v1/code/sessions/abc/",
            CcrClientOptions::default(),
        )
        .unwrap();
        assert_eq!(redirected.session_id(), "abc");
        assert_eq!(
            redirected.session_base_url(),
            "http://127.0.0.1:8443/v1/code/sessions/abc"
        );
    }

    #[test]
    fn init_fails_without_auth_headers() {
        let http = RecordingHttp::new();
        let mut client = client_with(
            http.clone(),
            StaticEnvironment::default(),
            TestClock::new(),
            CcrClientOptions::default(),
        );
        let error = client.initialize_with_epoch(Some(7)).unwrap_err();
        assert_eq!(error.reason, CcrInitFailReason::NoAuthHeaders);
        assert_eq!(http.len(), 0);
        assert!(client.fatal_events().is_empty());
    }

    #[test]
    fn init_fails_without_epoch() {
        let http = RecordingHttp::new();
        let mut client = client_with(
            http.clone(),
            StaticEnvironment::bearer("test-token"),
            TestClock::new(),
            CcrClientOptions::default(),
        );
        let error = client.initialize().unwrap_err();
        assert_eq!(error.reason, CcrInitFailReason::MissingEpoch);
        assert_eq!(http.len(), 0);
    }

    #[test]
    fn init_parses_epoch_prefix_from_env() {
        let http = RecordingHttp::new();
        let mut env = StaticEnvironment::bearer("test-token");
        env.worker_epoch = Some("42abc".to_string());
        let mut client = client_with(
            http.clone(),
            env,
            TestClock::new(),
            CcrClientOptions::default(),
        );
        http.push_ok(200, "{}");
        http.push_ok(200, "{}");
        client.initialize().unwrap();
        assert_eq!(client.worker_epoch(), 42);
        assert_eq!(http.request(1).body_value()["worker_epoch"], json!(42));
    }

    #[test]
    fn init_rejects_non_numeric_env_epoch() {
        let http = RecordingHttp::new();
        let mut env = StaticEnvironment::bearer("test-token");
        env.worker_epoch = Some("abc".to_string());
        let mut client = client_with(
            http.clone(),
            env,
            TestClock::new(),
            CcrClientOptions::default(),
        );
        let error = client.initialize().unwrap_err();
        assert_eq!(error.reason, CcrInitFailReason::MissingEpoch);
    }

    #[test]
    fn init_success_registers_idle_and_payload_bytes() {
        let (mut client, http, clock) = client();
        let restored = client.initialize_with_epoch(Some(7)).unwrap();
        assert!(restored.is_none());

        let requests = http.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, HttpMethod::Get);
        assert_eq!(requests[0].url, format!("{SESSION_URL}/worker"));
        assert_eq!(requests[1].method, HttpMethod::Put);
        assert_eq!(requests[1].url, format!("{SESSION_URL}/worker"));
        assert_eq!(
            requests[1].body.as_deref(),
            Some(
                "{\"worker_status\":\"idle\",\"worker_epoch\":7,\"external_metadata\":{\"pending_action\":null,\"task_summary\":null}}"
            )
        );
        assert_eq!(
            requests[1].header("Authorization"),
            Some("Bearer test-token")
        );
        assert_eq!(requests[1].header("Content-Type"), Some("application/json"));
        assert_eq!(requests[1].header("anthropic-version"), Some("2023-06-01"));
        assert_eq!(
            requests[1].header("User-Agent"),
            Some(format!("claude-code/{}", env!("CARGO_PKG_VERSION")).as_str())
        );
        assert_eq!(requests[1].timeout_ms, DEFAULT_REQUEST_TIMEOUT_MS);

        assert_eq!(client.current_state(), Some(SessionState::Idle));
        assert!(client.session_activity_registered());
        assert_eq!(client.heartbeat_due_ms(), Some(clock.now_ms() + 20_000));
        assert!(
            client
                .debug_log()
                .iter()
                .any(|entry| entry.message == "CCRClient: initialized, epoch=7")
        );

        let events: Vec<&str> = client
            .diagnostics()
            .iter()
            .map(|diagnostic| diagnostic.event)
            .collect();
        assert_eq!(
            events,
            vec![
                "cli_worker_lifecycle_initialized",
                "cli_worker_state_restored"
            ]
        );
        assert_eq!(client.diagnostics()[0].fields["epoch"], json!(7));
        assert_eq!(client.diagnostics()[0].fields["duration_ms"], json!(0));
        assert_eq!(client.diagnostics()[1].fields["had_state"], json!(false));
    }

    #[test]
    fn init_restores_external_metadata() {
        let (mut client, http, _clock) = client();
        http.push_json(
            200,
            json!({ "worker": { "external_metadata": { "last_turn": 3 } } }),
        );
        http.push_ok(200, "{}");
        let restored = client.initialize_with_epoch(Some(7)).unwrap();
        assert_eq!(restored, Some(json!({ "last_turn": 3 })));
        assert_eq!(client.diagnostics()[1].fields["had_state"], json!(true));
    }

    #[test]
    fn get_worker_state_without_headers_skips_request() {
        let http = RecordingHttp::new();
        let mut client = client_with(
            http.clone(),
            StaticEnvironment::default(),
            TestClock::new(),
            CcrClientOptions::default(),
        );
        assert_eq!(client.get_worker_state(), (None, 0));
        assert_eq!(http.len(), 0);
    }

    #[test]
    fn init_put_failure_returns_worker_register_failed_and_no_heartbeat() {
        let (mut client, http, _clock) = client();
        http.push_ok(200, "{}");
        http.push_ok(500, "{}");
        let error = client.initialize_with_epoch(Some(7)).unwrap_err();
        assert_eq!(error.reason, CcrInitFailReason::WorkerRegisterFailed);
        assert_eq!(client.heartbeat_due_ms(), None);
        assert_eq!(client.current_state(), None);
        assert!(
            !client
                .diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.event == "cli_worker_lifecycle_initialized")
        );
    }

    #[test]
    fn init_409_marks_closed_and_reports_register_failed() {
        let (mut client, http, _clock) = client();
        http.push_ok(200, "{}");
        http.push_ok(409, "{}");
        let error = client.initialize_with_epoch(Some(7)).unwrap_err();
        assert_eq!(error.reason, CcrInitFailReason::WorkerRegisterFailed);
        assert_eq!(client.fatal_events(), &[CcrFatalKind::EpochMismatch]);
        assert!(client.is_closed());
        assert_eq!(client.heartbeat_due_ms(), None);
    }

    // -- request classification -------------------------------------------

    #[test]
    fn request_2xx_resets_consecutive_auth_failures() {
        let (mut client, http, _clock) = client();
        client.consecutive_auth_failures = 5;
        http.push_ok(200, "{}");
        client.send_heartbeat();
        assert_eq!(client.consecutive_auth_failures, 0);
    }

    #[test]
    fn auth_401_expired_token_records_fatal() {
        let http = RecordingHttp::new();
        let mut env = StaticEnvironment::bearer(&jwt(500));
        env.worker_epoch = Some("7".to_string());
        let mut client = client_with(
            http.clone(),
            env,
            TestClock::new(),
            CcrClientOptions::default(),
        );
        http.push_ok(401, "{}");
        client.send_heartbeat();

        assert_eq!(client.fatal_events(), &[CcrFatalKind::TokenExpired]);
        assert!(client.is_closed());
        assert_eq!(client.consecutive_auth_failures, 0);
        assert!(
            client
                .diagnostics()
                .iter()
                .any(
                    |diagnostic| diagnostic.event == "cli_worker_token_expired_no_refresh"
                        && diagnostic.level == "error"
                )
        );
        assert!(client.debug_log().iter().any(|entry| entry.message
            == "CCRClient: session_token expired (exp=1970-01-01T00:08:20.000Z) — no refresh was delivered, exiting"));
    }

    #[test]
    fn auth_401_valid_token_increments_and_ten_exhausts() {
        let http = RecordingHttp::new();
        let mut env = StaticEnvironment::bearer(&jwt(9_999_999_999));
        env.worker_epoch = Some("7".to_string());
        let mut client = client_with(
            http.clone(),
            env,
            TestClock::new(),
            CcrClientOptions::default(),
        );
        for _ in 0..10 {
            http.push_ok(401, "{}");
        }
        for attempt in 1..=9 {
            client.send_heartbeat();
            assert_eq!(client.consecutive_auth_failures, attempt);
            assert!(client.fatal_events().is_empty());
        }
        client.send_heartbeat();
        assert_eq!(client.consecutive_auth_failures, 10);
        assert_eq!(
            client.fatal_events(),
            &[CcrFatalKind::AuthFailuresExhausted]
        );
        assert!(client.is_closed());
        assert!(
            client
                .diagnostics()
                .iter()
                .any(
                    |diagnostic| diagnostic.event == "cli_worker_auth_failures_exhausted"
                        && diagnostic.level == "error"
                )
        );
        assert!(client.debug_log().iter().any(|entry| entry.message
            == "CCRClient: 10 consecutive auth failures with a valid-looking token — server-side auth unrecoverable, exiting"));
    }

    #[test]
    fn auth_403_counts_like_401() {
        let http = RecordingHttp::new();
        let mut env = StaticEnvironment::bearer(&jwt(9_999_999_999));
        env.worker_epoch = Some("7".to_string());
        let mut client = client_with(
            http.clone(),
            env,
            TestClock::new(),
            CcrClientOptions::default(),
        );
        http.push_ok(403, "{}");
        client.send_heartbeat();
        assert_eq!(client.consecutive_auth_failures, 1);
        assert!(client.fatal_events().is_empty());
        assert!(
            client
                .diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.event == "cli_worker_request_failed"
                    && diagnostic.fields["status"] == json!(403))
        );
    }

    #[test]
    fn request_429_on_worker_state_uses_plain_backoff() {
        // `WorkerStateUploader`'s send closure only reports success/failure
        // (`ccrClient.ts:347-353`), so the 429 hint is dropped there - unlike
        // the event uploaders, whose `RetryableError` carries it.
        let (mut client, http, clock) = client();
        client.worker_epoch = 7;
        http.push(Ok(response_with_header(429, "{}", "retry-after", "2")));
        client.report_state(SessionState::Running, None);
        client.pump();
        assert_eq!(clock.sleeps(), vec![750]);
        assert!(client.worker_state_pending());
        assert!(
            client
                .diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.event == "cli_worker_request_failed"
                    && diagnostic.fields["status"] == json!(429))
        );
    }

    #[test]
    fn request_429_on_client_events_honors_retry_hint() {
        let (mut client, http, clock) = client();
        client.worker_epoch = 7;
        http.push(Ok(response_with_header(429, "{}", "retry-after", "2")));
        client
            .write_event(&json!({ "type": "system", "uuid": "u1" }))
            .unwrap();
        client.pump();
        assert_eq!(clock.sleeps(), vec![2_250]);
        assert_eq!(client.client_events_pending(), 1);
    }

    #[test]
    fn request_429_without_hint_uses_exponential_backoff() {
        let (mut client, http, clock) = client();
        http.push_ok(429, "{}");
        client.report_state(SessionState::Running, None);
        client.pump();
        assert_eq!(clock.sleeps(), vec![750]);
    }

    /// A `Retry-After` large enough to overflow the old `seconds as u64 * 1000`
    /// must be clamped by `retry_delay`, not panicked on (debug) or wrapped into
    /// a tiny delay (release), which would turn the damping header into a
    /// retry storm.
    #[test]
    fn request_429_with_overflowing_retry_hint_is_clamped() {
        let (mut client, http, clock) = client();
        client.worker_epoch = 7;
        http.push(Ok(response_with_header(
            429,
            "{}",
            "retry-after",
            "9223372036854775807",
        )));
        client
            .write_event(&json!({ "type": "system", "uuid": "u1" }))
            .unwrap();
        client.pump();
        // Clamped to `UPLOADER_MAX_DELAY_MS` (30 s) plus the test clock's 0.5
        // of the 0.5 s jitter bound, never an immediate retry.
        assert_eq!(clock.sleeps(), vec![30_250]);
        assert_eq!(client.client_events_pending(), 1);
    }

    #[test]
    fn request_500_fails_without_retry_hint() {
        let (mut client, http, clock) = client();
        http.push_ok(500, "{}");
        client.report_state(SessionState::Running, None);
        client.pump();
        assert_eq!(clock.sleeps(), vec![750]);
        assert!(client.worker_state_pending());
    }

    #[test]
    fn transport_error_records_errno_code() {
        let (mut client, http, _clock) = client();
        http.push_err(Some("ECONNREFUSED"), "connection refused");
        client.report_state(SessionState::Running, None);
        client.pump();
        let diagnostic = client
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.event == "cli_worker_request_error")
            .expect("request error diagnostic");
        assert_eq!(diagnostic.level, "warn");
        assert_eq!(diagnostic.fields["error_code"], json!("ECONNREFUSED"));
        assert!(
            client
                .debug_log()
                .iter()
                .any(|entry| entry.message == "CCRClient: PUT worker failed: connection refused")
        );
    }

    #[test]
    fn epoch_mismatch_from_heartbeat_is_fatal() {
        let (mut client, http, _clock) = client();
        http.push_ok(409, "{}");
        client.send_heartbeat();
        assert_eq!(client.fatal_events(), &[CcrFatalKind::EpochMismatch]);
        assert!(client.is_closed());
        assert!(
            client
                .diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.event == "cli_worker_epoch_mismatch"
                    && diagnostic.level == "error")
        );
        assert!(
            client
                .debug_log()
                .iter()
                .any(|entry| entry.message == "CCRClient: Epoch mismatch (409), shutting down")
        );
    }

    // -- State and delivery reporting -------------------------------------

    #[test]
    fn report_state_payload_bytes() {
        let (mut client, http, _clock) = client();
        client.worker_epoch = 7;
        client.report_state(SessionState::Running, None);
        assert!(client.worker_state_pending());
        assert_eq!(client.current_state(), Some(SessionState::Running));
        client.pump();
        assert_eq!(
            http.request(0).body.as_deref(),
            Some(
                "{\"worker_status\":\"running\",\"requires_action_details\":null,\"worker_epoch\":7}"
            )
        );
        assert_eq!(http.request(0).method, HttpMethod::Put);
    }

    #[test]
    fn report_state_includes_requires_action_details() {
        let (mut client, http, _clock) = client();
        client.worker_epoch = 7;
        let details = RequiresActionDetails {
            tool_name: "Bash".to_string(),
            action_description: "Run ls".to_string(),
            tool_use_id: "tool-1".to_string(),
            request_id: "req-1".to_string(),
            input: json!({ "command": "ls" }),
        };
        client.report_state(SessionState::RequiresAction, Some(&details));
        client.pump();
        assert_eq!(
            http.request(0).body_value()["requires_action_details"],
            json!({
                "tool_name": "Bash",
                "action_description": "Run ls",
                "request_id": "req-1",
            })
        );
        assert_eq!(
            http.request(0).body_value()["worker_status"],
            json!("requires_action")
        );
    }

    #[test]
    fn report_state_same_state_is_a_noop_unless_details_arrive() {
        let (mut client, _http, _clock) = client();
        client.current_state = Some(SessionState::Running);
        client.report_state(SessionState::Running, None);
        assert!(!client.worker_state_pending());

        let details = RequiresActionDetails {
            tool_name: "Bash".to_string(),
            action_description: "Run ls".to_string(),
            tool_use_id: "tool-1".to_string(),
            request_id: "req-1".to_string(),
            input: json!({}),
        };
        client.report_state(SessionState::Running, Some(&details));
        assert!(client.worker_state_pending());
    }

    #[test]
    fn report_metadata_coalesces_into_one_slot() {
        let (mut client, http, _clock) = client();
        client.report_metadata(&json!({ "a": 1 }));
        client.report_metadata(&json!({ "b": 2 }));
        client.pump();
        assert_eq!(http.len(), 1);
        assert_eq!(
            http.request(0).body_value()["external_metadata"],
            json!({ "a": 1, "b": 2 })
        );
        assert!(!client.worker_state_pending());
    }

    #[test]
    fn worker_state_coalesce_merges_metadata_one_level() {
        let (mut client, http, _clock) = client();
        client.report_metadata(&json!({ "a": 1, "b": 2 }));
        client.report_metadata(&json!({ "b": 3, "c": null }));
        client.pump();
        assert_eq!(
            http.request(0).body_value()["external_metadata"],
            json!({ "a": 1, "b": 3, "c": null })
        );
    }

    #[test]
    fn delivery_batch_payload() {
        let (mut client, http, _clock) = client();
        client.worker_epoch = 7;
        client.report_delivery("evt-1", DeliveryStatus::Received);
        client.report_delivery("evt-2", DeliveryStatus::Processed);
        client.pump();
        let request = http.request(0);
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.url, format!("{SESSION_URL}/worker/events/delivery"));
        assert_eq!(
            request.body_value()["updates"],
            json!([
                { "event_id": "evt-1", "status": "received" },
                { "event_id": "evt-2", "status": "processed" },
            ])
        );
        assert_eq!(request.body_value()["worker_epoch"], json!(7));
    }

    #[test]
    fn stream_client_event_acks_received() {
        let (mut client, http, _clock) = client();
        client.on_stream_client_event(&StreamClientEvent {
            event_id: "evt-9".to_string(),
            ..StreamClientEvent::default()
        });
        client.pump();
        assert_eq!(
            http.request(0).body_value()["updates"],
            json!([{ "event_id": "evt-9", "status": "received" }])
        );
    }

    // -- Client events -----------------------------------------------------

    #[test]
    fn write_event_injects_uuid() {
        let (mut client, http, _clock) = client();
        client
            .write_event(&json!({ "type": "assistant", "session_id": "s" }))
            .unwrap();
        assert_eq!(client.client_events_pending(), 1);
        client.pump();
        let event = &http.request(0).body_value()["events"][0];
        assert_eq!(event["payload"]["type"], json!("assistant"));
        let uuid = event["payload"]["uuid"].as_str().expect("uuid string");
        assert_eq!(uuid.len(), 36);
        assert!(event.get("ephemeral").is_none());
    }

    #[test]
    fn write_event_keeps_string_uuid() {
        let (mut client, http, _clock) = client();
        client
            .write_event(&json!({ "type": "system", "uuid": "fixed-uuid" }))
            .unwrap();
        client.pump();
        assert_eq!(
            http.request(0).body_value()["events"][0]["payload"]["uuid"],
            json!("fixed-uuid")
        );
    }

    #[test]
    fn write_event_uuid_source_error_propagates() {
        let http = RecordingHttp::new();
        let mut options = CcrClientOptions::default();
        options.id_source = Some(Box::new(|| Err("boom".to_string())));
        let mut client = client_with(http, auth_env(), TestClock::new(), options);
        let error = client
            .write_event(&json!({ "type": "system" }))
            .unwrap_err();
        assert_eq!(error.message, "boom");
        assert_eq!(client.client_events_pending(), 0);
    }

    #[test]
    fn stream_event_buffers_until_flush_interval() {
        let (mut client, _http, clock) = client();
        let now = clock.now_ms();
        client
            .write_event(&json!({
                "type": "stream_event",
                "uuid": "u1",
                "session_id": "s",
                "parent_tool_use_id": null,
                "event": { "type": "message_start", "message": { "id": "m1" } },
            }))
            .unwrap();
        assert_eq!(client.client_events_pending(), 0);
        assert_eq!(client.stream_event_due_ms(), Some(now + 100));
        client.run_due_timers(now + 99);
        assert_eq!(client.client_events_pending(), 0);
        clock.advance(100);
        client.run_due_timers(clock.now_ms());
        assert_eq!(client.client_events_pending(), 1);
        assert_eq!(client.stream_event_due_ms(), None);
    }

    #[test]
    fn stream_events_coalesce_text_deltas_into_full_so_far() {
        let (mut client, http, _clock) = client();
        let start = json!({
            "type": "stream_event",
            "uuid": "u1",
            "session_id": "s",
            "parent_tool_use_id": null,
            "event": { "type": "message_start", "message": { "id": "m1" } },
        });
        let delta_one = json!({
            "type": "stream_event",
            "uuid": "u2",
            "session_id": "s",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "Hel" },
            },
        });
        let delta_two = json!({
            "type": "stream_event",
            "uuid": "u3",
            "session_id": "s",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "lo" },
            },
        });
        client.write_event(&start).unwrap();
        client.write_event(&delta_one).unwrap();
        client.write_event(&delta_two).unwrap();
        client.flush_stream_event_buffer();
        assert_eq!(client.client_events_pending(), 2);
        client.pump();
        let events = &http.request(0).body_value()["events"];
        assert_eq!(events[0]["ephemeral"], json!(true));
        assert_eq!(events[1]["ephemeral"], json!(true));
        assert_eq!(events[1]["payload"]["uuid"], json!("u2"));
        assert_eq!(
            events[1]["payload"]["event"]["delta"]["text"],
            json!("Hello")
        );
    }

    #[test]
    fn stream_delta_without_message_start_passes_through() {
        let (mut client, http, _clock) = client();
        let delta = json!({
            "type": "stream_event",
            "uuid": "u9",
            "session_id": "s",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "raw" },
            },
        });
        client.write_event(&delta).unwrap();
        client.flush_stream_event_buffer();
        client.pump();
        assert_eq!(http.request(0).body_value()["events"][0]["payload"], delta);
    }

    #[test]
    fn non_stream_event_flushes_buffer_first() {
        let (mut client, http, _clock) = client();
        client
            .write_event(&json!({
                "type": "stream_event",
                "uuid": "u1",
                "session_id": "s",
                "parent_tool_use_id": null,
                "event": { "type": "message_start", "message": { "id": "m1" } },
            }))
            .unwrap();
        client
            .write_event(&json!({
                "type": "stream_event",
                "uuid": "u2",
                "session_id": "s",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": "Hi" },
                },
            }))
            .unwrap();
        client
            .write_event(&json!({
                "type": "assistant",
                "uuid": "a1",
                "message": { "id": "m1" },
            }))
            .unwrap();
        assert_eq!(client.client_events_pending(), 3);
        client.pump();
        let events = &http.request(0).body_value()["events"];
        assert_eq!(
            events[0]["payload"]["event"]["type"],
            json!("message_start")
        );
        assert_eq!(events[1]["payload"]["event"]["delta"]["text"], json!("Hi"));
        assert_eq!(events[2]["payload"]["type"], json!("assistant"));
        assert!(events[2].get("ephemeral").is_none());
    }

    #[test]
    fn assistant_message_clears_the_accumulator() {
        let (mut client, http, _clock) = client();
        client
            .write_event(&json!({
                "type": "stream_event",
                "uuid": "u1",
                "session_id": "s",
                "parent_tool_use_id": null,
                "event": { "type": "message_start", "message": { "id": "m1" } },
            }))
            .unwrap();
        client
            .write_event(&json!({
                "type": "stream_event",
                "uuid": "u2",
                "session_id": "s",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": "A" },
                },
            }))
            .unwrap();
        client
            .write_event(&json!({
                "type": "assistant",
                "uuid": "a1",
                "message": { "id": "m1" },
            }))
            .unwrap();
        // No message_start for this one: the scope was cleared, so it must
        // pass through raw rather than accumulate.
        client
            .write_event(&json!({
                "type": "stream_event",
                "uuid": "u3",
                "session_id": "s",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": "B" },
                },
            }))
            .unwrap();
        client.flush_stream_event_buffer();
        client.pump();
        let events = &http.request(0).body_value()["events"];
        assert_eq!(
            events[0]["payload"]["event"]["type"],
            json!("message_start")
        );
        assert_eq!(events[1]["payload"]["event"]["delta"]["text"], json!("A"));
        assert_eq!(events[2]["payload"]["type"], json!("assistant"));
        assert_eq!(events[3]["payload"]["event"]["delta"]["text"], json!("B"));
    }

    #[test]
    fn accumulate_non_text_delta_passes_through() {
        let mut state = create_stream_accumulator();
        let delta = json!({
            "type": "stream_event",
            "uuid": "u1",
            "session_id": "s",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "input_json_delta", "partial_json": "{" },
            },
        });
        let out = accumulate_stream_events(&[delta.clone()], &mut state);
        assert_eq!(out, vec![delta]);
    }

    #[test]
    fn accumulate_passes_through_out_of_range_block_indices_without_allocating() {
        let start = json!({
            "type": "stream_event",
            "uuid": "u0",
            "session_id": "s",
            "parent_tool_use_id": null,
            "event": { "type": "message_start", "message": { "id": "m1" } },
        });
        for index in [i64::MAX, -1] {
            let mut state = create_stream_accumulator();
            accumulate_stream_events(&[start.clone()], &mut state);
            let delta = json!({
                "type": "stream_event",
                "uuid": "u1",
                "session_id": "s",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": index,
                    "delta": { "type": "text_delta", "text": "x" },
                },
            });
            // Passed through rather than used as a `Vec` length; a `resize`
            // on `i64::MAX` would abort the process.
            assert_eq!(
                accumulate_stream_events(&[delta.clone()], &mut state),
                vec![delta]
            );
            assert!(state.by_message["m1"].is_empty());
        }
    }

    #[test]
    fn scope_key_handles_null_and_missing_parent() {
        assert_eq!(
            scope_key(&json!({ "session_id": "s", "parent_tool_use_id": null })),
            "s:"
        );
        assert_eq!(scope_key(&json!({ "session_id": "s" })), "s:");
        assert_eq!(
            scope_key(&json!({ "session_id": "s", "parent_tool_use_id": "p" })),
            "s:p"
        );
    }

    // -- Internal events ---------------------------------------------------

    #[test]
    fn write_internal_event_payload_and_flags() {
        let (mut client, http, _clock) = client();
        client.worker_epoch = 7;
        client
            .write_internal_event(
                "transcript",
                json!({ "type": "override", "uuid": "fixed", "x": 1 }),
                InternalEventOptions {
                    is_compaction: true,
                    agent_id: Some("agent-1".to_string()),
                },
            )
            .unwrap();
        client.pump();
        let request = http.request(0);
        assert_eq!(request.url, format!("{SESSION_URL}/worker/internal-events"));
        assert_eq!(
            request.body_value()["events"][0],
            json!({
                "payload": { "type": "override", "uuid": "fixed", "x": 1 },
                "is_compaction": true,
                "agent_id": "agent-1",
            })
        );
    }

    #[test]
    fn write_internal_event_omits_falsy_flags() {
        let (mut client, http, _clock) = client();
        client
            .write_internal_event(
                "transcript",
                json!({}),
                InternalEventOptions {
                    is_compaction: false,
                    agent_id: Some(String::new()),
                },
            )
            .unwrap();
        client.pump();
        let event = &http.request(0).body_value()["events"][0];
        assert!(event.get("is_compaction").is_none());
        assert!(event.get("agent_id").is_none());
        assert_eq!(event["payload"]["type"], json!("transcript"));
        assert_eq!(event["payload"]["uuid"].as_str().unwrap().len(), 36);
    }

    #[test]
    fn flush_internal_events_drains_the_queue() {
        let (mut client, http, _clock) = client();
        for index in 0..3 {
            client
                .write_internal_event(
                    "transcript",
                    json!({ "uuid": format!("u{index}") }),
                    InternalEventOptions::default(),
                )
                .unwrap();
        }
        assert_eq!(client.internal_events_pending(), 3);
        client.flush_internal_events().unwrap();
        assert_eq!(client.internal_events_pending(), 0);
        assert_eq!(http.len(), 1);
        assert_eq!(
            http.request(0).body_value()["events"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn client_event_batches_cap_at_one_hundred() {
        let (mut client, http, _clock) = client();
        for index in 0..101 {
            client
                .write_event(&json!({ "type": "system", "uuid": format!("u{index}") }))
                .unwrap();
        }
        client.pump();
        assert_eq!(
            http.request(0).body_value()["events"]
                .as_array()
                .unwrap()
                .len(),
            100
        );
        assert_eq!(client.client_events_pending(), 1);
        client.pump();
        assert_eq!(
            http.request(1).body_value()["events"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(client.client_events_pending(), 0);
    }

    #[test]
    fn retry_requeues_and_backs_off_then_succeeds() {
        let (mut client, http, clock) = client();
        client.worker_epoch = 7;
        client.report_state(SessionState::Running, None);
        http.push_err(None, "network down");
        client.pump();
        assert!(client.worker_state_pending());
        assert_eq!(clock.sleeps(), vec![750]);
        assert_eq!(http.len(), 1);

        http.push_ok(200, "{}");
        client.pump();
        assert!(!client.worker_state_pending());
        assert_eq!(clock.sleeps(), vec![750]);
        assert_eq!(http.len(), 2);
    }

    // -- Heartbeat / timers -------------------------------------------------

    #[test]
    fn heartbeat_cadence_and_payload() {
        let (mut client, http, clock) = client();
        init_ok(&mut client, &http, 7);
        assert_eq!(client.heartbeat_due_ms(), Some(clock.now_ms() + 20_000));

        clock.advance(20_000);
        client.run_due_timers(clock.now_ms());
        assert_eq!(http.len(), 3);
        let heartbeat = http.request(2);
        assert_eq!(heartbeat.method, HttpMethod::Post);
        assert_eq!(heartbeat.url, format!("{SESSION_URL}/worker/heartbeat"));
        assert_eq!(
            heartbeat.body.as_deref(),
            Some("{\"session_id\":\"sess-1\",\"worker_epoch\":7}")
        );
        assert_eq!(heartbeat.timeout_ms, HEARTBEAT_TIMEOUT_MS);
        assert!(
            client
                .debug_log()
                .iter()
                .any(|entry| entry.message == "CCRClient: Heartbeat sent")
        );
        assert_eq!(client.heartbeat_due_ms(), Some(clock.now_ms() + 20_000));

        // Not due yet: no second heartbeat.
        client.run_due_timers(clock.now_ms());
        assert_eq!(http.len(), 3);
    }

    #[test]
    fn heartbeat_jitter_is_applied() {
        let http = RecordingHttp::new();
        let clock = TestClock::new();
        clock.push_random(0.75);
        let mut options = CcrClientOptions::default();
        options.heartbeat_jitter_fraction = 0.5;
        let mut client = client_with(http, auth_env(), clock.clone(), options);
        client.start_heartbeat();
        // 20s * 0.5 * (2*0.75 - 1) = +5s.
        assert_eq!(client.heartbeat_due_ms(), Some(clock.now_ms() + 25_000));
    }

    #[test]
    fn heartbeat_stops_after_close() {
        let (mut client, http, clock) = client();
        init_ok(&mut client, &http, 7);
        client.close();
        assert_eq!(client.heartbeat_due_ms(), None);
        clock.advance(100_000);
        client.run_due_timers(clock.now_ms());
        assert_eq!(http.len(), 2);
    }

    #[test]
    fn close_is_idempotent_and_freezes_pending_count() {
        let (mut client, _http, _clock) = client();
        client
            .write_internal_event("a", json!({}), InternalEventOptions::default())
            .unwrap();
        client
            .write_internal_event("b", json!({}), InternalEventOptions::default())
            .unwrap();
        assert_eq!(client.internal_events_pending(), 2);
        client.close();
        assert!(client.is_closed());
        assert!(!client.session_activity_registered());
        assert_eq!(client.internal_events_pending(), 2);
        assert_eq!(client.client_events_pending(), 0);
        assert!(!client.worker_state_pending());
        assert_eq!(client.delivery_updates_pending(), 0);

        // Enqueues after close are dropped.
        client.report_delivery("evt", DeliveryStatus::Processed);
        client.report_state(SessionState::Running, None);
        assert_eq!(client.delivery_updates_pending(), 0);
        assert!(!client.worker_state_pending());

        client.close();
        assert_eq!(client.internal_events_pending(), 2);
    }

    #[test]
    fn session_activity_writes_keep_alive_event() {
        let (mut client, http, _clock) = client();
        client.on_session_activity().unwrap();
        client.pump();
        let event = &http.request(0).body_value()["events"][0];
        assert_eq!(event["payload"]["type"], json!("keep_alive"));
        assert!(event["payload"]["uuid"].is_string());
    }

    // -- Paginated reads ----------------------------------------------------

    #[test]
    fn read_internal_events_paginates_with_cursor() {
        let (mut client, http, _clock) = client();
        http.push_json(
            200,
            json!({ "data": [{ "event_id": "e1" }], "next_cursor": "c1" }),
        );
        http.push_json(200, json!({ "data": [{ "event_id": "e2" }] }));
        let events = client.read_internal_events().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["event_id"], json!("e1"));
        assert_eq!(events[1]["event_id"], json!("e2"));
        let requests = http.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, HttpMethod::Get);
        assert_eq!(
            requests[0].url,
            format!("{SESSION_URL}/worker/internal-events")
        );
        assert_eq!(
            requests[1].url,
            format!("{SESSION_URL}/worker/internal-events?cursor=c1")
        );
        assert!(requests[0].header("Content-Type").is_none());
        assert_eq!(requests[0].timeout_ms, GET_TIMEOUT_MS);
        assert!(client.debug_log().iter().any(|entry| entry.message
            == "CCRClient: Read 2 internal events from /worker/internal-events"));
    }

    #[test]
    fn read_subagent_internal_events_sets_subagents_param() {
        let (mut client, http, _clock) = client();
        http.push_json(200, json!({ "data": [] }));
        assert_eq!(client.read_subagent_internal_events(), Some(Vec::new()));
        assert_eq!(
            http.request(0).url,
            format!("{SESSION_URL}/worker/internal-events?subagents=true")
        );
        assert!(client.debug_log().iter().any(|entry| entry.message
            == "CCRClient: Read 0 internal events from /worker/internal-events (subagents)"));
    }

    #[test]
    fn read_internal_events_without_auth_returns_none() {
        let http = RecordingHttp::new();
        let mut client = client_with(
            http.clone(),
            StaticEnvironment::default(),
            TestClock::new(),
            CcrClientOptions::default(),
        );
        assert_eq!(client.read_internal_events(), None);
        assert_eq!(http.len(), 0);
    }

    #[test]
    fn read_internal_events_retries_then_exhausts() {
        let (mut client, http, clock) = client();
        for _ in 0..10 {
            http.push_err(None, "network down");
        }
        assert_eq!(client.read_internal_events(), None);
        assert_eq!(http.len(), 10);
        assert_eq!(
            clock.sleeps(),
            vec![
                750, 1_250, 2_250, 4_250, 8_250, 16_250, 30_250, 30_250, 30_250
            ]
        );
        let diagnostic = client
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.event == "cli_worker_get_retries_exhausted")
            .expect("retries exhausted diagnostic");
        assert_eq!(diagnostic.level, "error");
        assert_eq!(diagnostic.fields["context"], json!("internal_events"));
        assert!(
            client
                .debug_log()
                .iter()
                .any(|entry| entry.message == "CCRClient: GET retries exhausted")
        );
    }

    #[test]
    fn pagination_rejects_a_cyclic_cursor_without_looping_forever() {
        let (mut client, http, _clock) = client();
        http.push_json(
            200,
            json!({ "data": [{ "event_id": "e1" }], "next_cursor": "loop" }),
        );
        http.push_json(
            200,
            json!({ "data": [{ "event_id": "e2" }], "next_cursor": "loop" }),
        );
        assert_eq!(client.read_internal_events(), None);
        assert_eq!(http.len(), 2, "the repeated cursor must stop the loop");
        assert!(client.debug_log().iter().any(|entry| {
            entry.level == Some("error") && entry.message.contains("cursor repeated")
        }));
    }

    #[test]
    fn read_internal_events_409_is_fatal() {
        let (mut client, http, _clock) = client();
        http.push_ok(409, "{}");
        assert_eq!(client.read_internal_events(), None);
        assert_eq!(client.fatal_events(), &[CcrFatalKind::EpochMismatch]);
        assert!(client.is_closed());
        assert_eq!(http.len(), 1);
    }

    #[test]
    fn flush_drains_client_events_but_not_internal_events() {
        let (mut client, http, _clock) = client();
        client
            .write_internal_event("transcript", json!({}), InternalEventOptions::default())
            .unwrap();
        client
            .write_event(&json!({ "type": "system", "uuid": "u1" }))
            .unwrap();
        let report = client.flush();
        assert!(report.converged);
        assert_eq!(client.client_events_pending(), 0);
        assert_eq!(client.internal_events_pending(), 1);
        assert_eq!(http.len(), 1);
        client.flush_internal_events().unwrap();
        assert_eq!(client.internal_events_pending(), 0);
    }

    #[test]
    fn get_with_retry_accepts_non_json_2xx_body_without_retrying() {
        let (mut client, http, clock) = client();
        http.push_ok(200, "not json");
        assert_eq!(client.read_internal_events(), Some(Vec::new()));
        assert_eq!(http.len(), 1);
        assert!(clock.sleeps().is_empty());
    }

    #[test]
    fn system_clock_reports_wall_clock_millis() {
        let clock = SystemClock;
        assert!(clock.now_ms() > 1_600_000_000_000);
        let random = clock.random_f64();
        assert!((0.0..1.0).contains(&random));
        clock.sleep_ms(0);
    }

    // -- Pure helpers -------------------------------------------------------

    #[test]
    fn js_parse_int_matches_javascript_parse_int() {
        assert_eq!(js_parse_int("42abc"), Some(42));
        assert_eq!(js_parse_int("  -17x"), Some(-17));
        assert_eq!(js_parse_int("+5"), Some(5));
        assert_eq!(js_parse_int("abc"), None);
        assert_eq!(js_parse_int(""), None);
        assert_eq!(js_parse_int("   "), None);
    }

    #[test]
    fn retry_delay_matches_uploader_rules() {
        assert_eq!(retry_delay(500, 30_000, 500, 1, None, 0.0), 500);
        assert_eq!(retry_delay(500, 30_000, 500, 5, None, 0.0), 8_000);
        assert_eq!(retry_delay(500, 30_000, 500, 20, None, 0.0), 30_000);
        assert_eq!(retry_delay(500, 30_000, 500, 1, Some(2_000), 0.0), 2_000);
        assert_eq!(retry_delay(500, 30_000, 500, 1, Some(100), 0.0), 500);
        assert_eq!(retry_delay(500, 30_000, 500, 1, Some(999_999), 0.0), 30_000);
        assert_eq!(retry_delay(500, 30_000, 500, 1, None, 0.5), 750);
    }

    #[test]
    fn retry_delay_survives_inverted_bounds() {
        // Both bounds are caller-supplied here; `clamp` would assert.
        assert_eq!(retry_delay(9_000, 8_000, 0, 1, Some(8_500), 0.0), 8_000);
        assert_eq!(retry_delay(9_000, 8_000, 0, 1, None, 0.0), 8_000);
    }

    #[test]
    fn get_retry_delay_matches_get_with_retry() {
        assert_eq!(get_retry_delay(1, 0.0), 500);
        assert_eq!(get_retry_delay(3, 0.0), 2_000);
        assert_eq!(get_retry_delay(10, 0.0), 30_000);
        assert_eq!(get_retry_delay(1, 0.5), 750);
    }

    #[test]
    fn coalesce_patches_merges_metadata_only() {
        let base = json!({ "a": 1, "external_metadata": { "x": 1, "y": 2 } })
            .as_object()
            .unwrap()
            .clone();
        let overlay = json!({ "a": 2, "external_metadata": { "y": 3, "z": null } })
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            Value::Object(coalesce_patches(base, overlay)),
            json!({ "a": 2, "external_metadata": { "x": 1, "y": 3, "z": null } })
        );
    }

    #[test]
    fn take_batch_respects_size_and_always_takes_first_item() {
        let mut queue: VecDeque<Value> = (0..5).map(|index| json!({ "i": index })).collect();
        let batch = take_batch(&mut queue, 2, None);
        assert_eq!(batch.len(), 2);
        assert_eq!(queue.len(), 3);

        let mut queue: VecDeque<Value> = vec![json!("aaaaaaaaaa"), json!("bbbbbbbbbb")].into();
        let batch = take_batch(&mut queue, 10, Some(1));
        assert_eq!(batch.len(), 1);
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn accumulate_message_start_drops_previous_message_blocks() {
        let mut state = create_stream_accumulator();
        let first_start = json!({
            "type": "stream_event", "session_id": "s", "parent_tool_use_id": null,
            "event": { "type": "message_start", "message": { "id": "m1" } },
        });
        let delta = json!({
            "type": "stream_event", "uuid": "u2", "session_id": "s", "parent_tool_use_id": null,
            "event": { "type": "content_block_delta", "index": 0,
                       "delta": { "type": "text_delta", "text": "x" } },
        });
        accumulate_stream_events(&[first_start.clone(), delta], &mut state);
        assert!(state.by_message.contains_key("m1"));
        let second_start = json!({
            "type": "stream_event", "session_id": "s", "parent_tool_use_id": null,
            "event": { "type": "message_start", "message": { "id": "m2" } },
        });
        accumulate_stream_events(&[second_start], &mut state);
        assert!(!state.by_message.contains_key("m1"));
        assert!(state.by_message.contains_key("m2"));
        assert_eq!(state.scope_to_message.get("s:"), Some(&"m2".to_string()));
    }

    // -- Loopback wire fixture ---------------------------------------------

    fn spawn_loopback(
        responses: Vec<HttpResponse>,
    ) -> (u16, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let raw = read_http_request(&mut stream);
                captured.lock().unwrap().push(raw);
                let body = response.body;
                let head = format!(
                    "HTTP/1.1 {} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.status,
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body.as_bytes()).unwrap();
                stream.flush().unwrap();
                let _ = stream.shutdown(Shutdown::Both);
            }
        });
        (port, requests, handle)
    }

    fn read_http_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut data = Vec::new();
        let mut buffer = [0u8; 2048];
        loop {
            let read = stream.read(&mut buffer).unwrap();
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            if let Some(header_end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&data[..header_end]).to_string();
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
                if data.len() >= header_end + 4 + content_length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&data).to_string()
    }

    /// Minimal HTTP/1.1 client over a loopback socket, so the exact bytes this
    /// module emits can be inspected without an external dependency.
    struct LoopbackHttp {
        port: u16,
    }

    impl CcrHttp for LoopbackHttp {
        fn execute(&mut self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
            let url = RemoteUrl::parse(&request.url)
                .map_err(|error| HttpTransportError::new(None, error.to_string()))?;
            let mut path = url.path().to_string();
            if let Some(query) = url.query() {
                path.push('?');
                path.push_str(query);
            }
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).map_err(|error| {
                HttpTransportError::new(Some("ECONNREFUSED".to_string()), error.to_string())
            })?;
            let body = request.body.unwrap_or_default();
            let mut head = format!(
                "{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
                request.method.as_http(),
                path,
                self.port
            );
            for (name, value) in &request.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            if !body.is_empty() {
                head.push_str(&format!("Content-Length: {}\r\n", body.len()));
            }
            head.push_str("Connection: close\r\n\r\n");
            stream
                .write_all(head.as_bytes())
                .and_then(|_| stream.write_all(body.as_bytes()))
                .map_err(|error| HttpTransportError::new(None, error.to_string()))?;
            let mut raw = Vec::new();
            stream
                .read_to_end(&mut raw)
                .map_err(|error| HttpTransportError::new(None, error.to_string()))?;
            let text = String::from_utf8_lossy(&raw).to_string();
            let (response_head, response_body) =
                text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
            let status = response_head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse().ok())
                .unwrap_or(0);
            Ok(HttpResponse {
                status,
                headers: Vec::new(),
                body: response_body.to_string(),
            })
        }
    }

    #[test]
    fn loopback_wire_registration_bytes() {
        let (port, requests, handle) =
            spawn_loopback(vec![response(200, "{}"), response(200, "{}")]);
        let clock = TestClock::new();
        let mut client = CcrClient::new(
            LoopbackHttp { port },
            clock,
            Box::new(auth_env()),
            SESSION_URL,
            CcrClientOptions::default(),
        )
        .unwrap();
        assert!(client.initialize_with_epoch(Some(7)).unwrap().is_none());
        handle.join().unwrap();

        let captured = requests.lock().unwrap().clone();
        assert_eq!(captured.len(), 2);
        assert!(captured[0].starts_with("GET /v1/code/sessions/sess-1/worker HTTP/1.1"));
        assert!(captured[1].starts_with("PUT /v1/code/sessions/sess-1/worker HTTP/1.1"));
        assert!(captured[1].contains("Authorization: Bearer test-token"));
        assert!(captured[1].contains("Content-Type: application/json"));
        assert!(captured[1].contains(
            "\r\n\r\n{\"worker_status\":\"idle\",\"worker_epoch\":7,\"external_metadata\":{\"pending_action\":null,\"task_summary\":null}}"
        ));
    }

    #[test]
    fn reqwest_http_round_trip_over_loopback() {
        let (port, _requests, handle) = spawn_loopback(vec![response(200, "{\"ok\":true}")]);
        let mut http = ReqwestHttp::new().unwrap();
        let response = http
            .execute(HttpRequest {
                method: HttpMethod::Get,
                url: format!("http://127.0.0.1:{port}/ping"),
                headers: Vec::new(),
                body: None,
                timeout_ms: 5_000,
            })
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "{\"ok\":true}");
        handle.join().unwrap();
    }

    // --- the park decision, pinned against the SPEC rather than ourselves ----

    /// Walk up from the cwd to the restored fork root (the dir holding
    /// `src/utils/telemetry`), or `None` in an install dir / tree without it.
    /// Same skip-when-not-a-checkout policy as `telemetry::tests`, so this
    /// never fails in a packed install.
    fn fork_root() -> Option<std::path::PathBuf> {
        let mut dir = Some(std::env::current_dir().expect("cwd is readable"));
        while let Some(cwd) = dir {
            if cwd.join("src").join("utils").join("telemetry").is_dir() {
                return Some(cwd);
            }
            dir = cwd.parent().map(|p| p.to_path_buf());
        }
        None
    }

    /// This module's "parked: no production caller" claim is only safe while
    /// legacy reaches a concrete `CCRClient` on paths this crate does not have.
    /// The tests above assert this module against itself (a tautology about
    /// Rust). This is the disk-side pin: it re-reads the two legacy call sites
    /// and the gate that closes one of them, so restoring a caller in the fork
    /// reddens this test instead of quietly making the seam live-by-accident.
    ///
    /// Skipped when `src/` is not reachable from the cwd.
    #[test]
    fn legacy_ccr_client_callers_are_gated_or_undeclared() {
        let Some(root) = fork_root() else {
            eprintln!("legacy src/ not reachable from cwd — fork-pin skipped");
            return;
        };
        let read = |rel: &str| {
            let p = root.join(rel);
            std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("{} is readable: {e}", p.display()))
                .replace("\r\n", "\n")
        };

        // (1) remoteIO.ts constructs the concrete client under an env flag that
        //     this crate reads nowhere — the RemoteIO-host path is the only one.
        let remote_io = read("src/cli/remoteIO.ts");
        assert!(
            remote_io.contains("if (isEnvTruthy(process.env.CLAUDE_CODE_USE_CCR_V2)) {")
                && remote_io.contains("this.ccrClient = new CCRClient(this.transport, this.url)"),
            "remoteIO.ts no longer builds a concrete `CCRClient`. A real production \
             caller may now exist — re-run the reachability probe and reconsider the \
             `mod ccr_client;` park in rust/main.rs."
        );

        // (2) RemoteIO is only chosen from print.ts when `--sdk-url` is given,
        //     and this parser deliberately does not declare `--sdk-url`.
        let print = read("src/cli/print.ts");
        assert!(
            print.contains("return options.sdkUrl\n    ? new RemoteIO(options.sdkUrl, inputStream, options.replayUserMessages)"),
            "print.ts no longer selects RemoteIO on `options.sdkUrl`. If it now builds \
             the client on an unflagged path, the park is stale and the `--sdk-url` \
             refusal in validation.rs must be revisited."
        );

        // (3) the bridge path (replBridgeTransport.ts → repl bridge) that also
        //     reaches the client is behind feature('BRIDGE_MODE').
        let cli = read("src/entrypoints/cli.tsx");
        assert!(
            cli.contains("if (feature('BRIDGE_MODE') && (args[0] === 'remote-control' || args[0] === 'rc' || args[0] === 'remote' || args[0] === 'sync' || args[0] === 'bridge')) {"),
            "cli.tsx:112 no longer gates the bridge fast path on `feature('BRIDGE_MODE')`. \
             If the bridge now dispatches ungated, `ccr_client` may have a live caller — \
             re-measure BRIDGE_MODE before trusting the park."
        );
    }
}
