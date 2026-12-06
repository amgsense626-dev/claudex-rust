//! Structured SDK stdio I/O - port of `src/cli/structuredIO.ts` (859 lines).
//!
//! # What is ported here
//!
//! * The NDJSON read loop (`structuredIO.ts:215-261`): arbitrary inbound
//!   chunks are reassembled into `\n`-delimited frames; a residual,
//!   unterminated frame at EOF is still processed (`:248-253`); empty lines are
//!   skipped (`:336-339`).
//! * Line dispatch (`:333-463`): `keep_alive` and
//!   `update_environment_variables` are consumed internally, `control_response`
//!   resolves correlation state, and `user`/`assistant`/`system`/
//!   `control_request` are yielded to the caller. The unknown-type warning
//!   (`:431-441`) and the three fatal exits (`:444`, `:452`, `:459-462`) are
//!   preserved as typed errors instead of `process.exit(1)`.
//! * Request/response correlation by `request_id` (`:469-531`, `:362-430`),
//!   including out-of-order responses, error responses, cancel-before-response
//!   (the abort path at `:490-504`), and the EOF rejection of every pending
//!   request with `Tool permission stream closed before response received`
//!   (`:255-260`).
//! * The bounded `resolvedToolUseIds` duplicate suppression (`:130-133`,
//!   `:176-187`, `:374-399`), which is what stops a re-delivered
//!   `control_response` from pushing a duplicate assistant message.
//! * Streaming input and prepends: `prependUserMessage` (`:199-213`) and its
//!   re-check between every yielded frame (`:222-240`).
//! * Wire writers: `write` (`:465-467`), plus the
//!   `sendControlRequest` / `sendControlResponse` / `sendControlCancelRequest`
//!   frame shapes the SDK host consumes. In legacy those live on the bridge
//!   handle (`src/bridge/replBridge.ts:1779-1819`); the frames here are the
//!   same objects the `outbound` stream carries.
//! * Permission plumbing: `sendRequest` with `can_use_tool` (`:590-606`),
//!   `buildRequiresActionDetails` (`:93-117`), `serializeDecisionReason`
//!   (`:64-91`), the `injectControlResponse` bridge path (`:283-309`), and the
//!   `onControlRequestSent` / `onControlRequestResolved` hooks (`:316-331`).
//!   [`CanUseToolRoundTrip`] is the seam the turn loop holds: [`StructuredIo`]
//!   pumps its transport, while [`RemoteIo::request_can_use_tool`] drains the
//!   `set_on_data` queue (a `WouldBlock` read is idleness, not a protocol
//!   failure). `tool_loop::dispatch_call_via_sdk_permission` is the live
//!   caller under `--sdk-url`.
//! * `createHookCallback` (`:661-689`), `handleElicitation` (`:694-721`),
//!   `createSandboxAskCallback` (`:731-753`) and `sendMcpMessage`
//!   (`:758-773`) as blocking request helpers. Their failures keep legacy's
//!   fallback values: `{}` for hooks, `{action:'cancel'}` for elicitation and
//!   `false` for sandbox access.
//! * The control_request dispatch table. Legacy splits this between
//!   `structuredIO.ts` (which only yields the frame) and `print.ts:2830-4029`
//!   (which owns the subtype chain). [`dispatch_control_request`] ports the
//!   three subtypes whose effects are transport-local (`interrupt`,
//!   `end_session`, `initialize`), forwards the 27 consumer-owned subtypes,
//!   and reproduces print.ts's unknown-subtype error response
//!   (`print.ts:4022-4029`).
//!
//! # The transport seam
//!
//! ```ignore
//! trait IoTransport {
//!     fn read_line(&mut self) -> io::Result<Option<String>>;
//!     fn write_line(&mut self, line: &str) -> io::Result<()>;
//!     fn close(&mut self) -> io::Result<()>;
//! }
//! ```
//!
//! Contract, because the names are narrower than the legacy types:
//!
//! * `read_line` returns the next *inbound block*, not necessarily one line.
//!   Legacy's input is an `AsyncIterable<string>` of arbitrary blocks
//!   (`structuredIO.ts:164-170`), and the split/reassembly buffer lives in the
//!   reader (`:215-247`), so a transport may return a fragment of a frame, a
//!   complete frame, or several frames in one call. `Ok(None)` is EOF; the
//!   residual buffer is then processed as a final frame. A transport must not
//!   strip, trim or add bytes: the `\n` is the only delimiter legacy honours.
//! * `write_line` receives one complete JSON frame with no trailing newline;
//!   the transport appends `\n` (legacy: `writeToStdout(ndjsonSafeStringify(
//!   message) + '\n')`, `:465-467`). One call is one frame; `StructuredIo`
//!   never interleaves frames, which is the same ordering guarantee legacy's
//!   single `outbound` drain loop provides (`:160-163`).
//! * `close` is called only by [`StructuredIo::close`]. EOF is reported
//!   through `read_line`.
//!
//! Everything is synchronous and single-threaded. The legacy code is async
//! because it holds promises in `pendingRequests`; here a pending request is a
//! record plus a resolution slot, and [`StructuredIo::pump_until_resolved`] is
//! the explicit "await" step. A future async RemoteIO adapter can drive the
//! same seam with a blocking channel.
//!
//! # Deliberate, documented divergences
//!
//! * Fatal paths return [`StructuredIoError::Fatal`] instead of calling
//!   `process.exit(1)`; the messages are the ones legacy prints (`:444`,
//!   `:452`, `:459-462`). The caller maps them to its own exit policy.
//! * `serde_json`'s default `Map` is ordered, so serialized field order can
//!   differ from `JSON.stringify` insertion order. Every frame is also parsed
//!   by the receiver, so the wire *meaning* is identical; byte comparisons
//!   must compare parsed values except for [`ndjson_safe_stringify`]'s escape
//!   contract, which is tested directly.
//! * `update_environment_variables` is recorded in
//!   [`StructuredIo::environment_updates`] and delivered to an optional
//!   callback instead of mutating `process.env` (there is no process-global
//!   env mutation seam in this crate). A non-string value is stringified the
//!   way `process.env` assignment coerces it.
//! * The zod schemas in `sendRequest` are modelled by [`Expectation`]. `Any`
//!   resolves `{}` exactly like legacy's schema-less branch (`:305-307`);
//!   the typed variants validate only the fields this module consumes and
//!   return the response object verbatim (zod would also strip unknown keys -
//!   see the LANE-NOTE).
//! * `AbortSignal` is replaced by explicit [`StructuredIo::cancel_request`];
//!   the hook/parent-abort race in `createCanUseTool` (`:561-657`) stays with
//!   the caller because the hook executor and the permission decision model
//!   live outside this module.
//! * `flushInternalEvents` / `internalEventsPending` / `restoredWorkerState`
//!   are the base-class defaults (`:189-197`, `:139-142`); [`RemoteIo`] below
//!   supplies the CCR-backed overrides.
//!
//! # RemoteIO (`src/cli/remoteIO.ts`)
//!
//! [`RemoteIo`] composes [`StructuredIo`] with an outbound transport and an
//! optional CCR v2 client, mirroring the legacy `RemoteIO extends StructuredIO`
//! class (`remoteIO.ts:35-255`). Ported behaviour:
//!
//! * URL parsing and transport selection (`getTransportForUrl`,
//!   `src/cli/transports/transportUtils.ts:23-52`): SSE under
//!   `CLAUDE_CODE_USE_CCR_V2` (with the `/worker/events/stream` derivation and
//!   `ws`/`wss` → `http`/`https` rewrite), Hybrid under
//!   `CLAUDE_CODE_POST_FOR_SESSION_INGRESS_V2`, otherwise WebSocket. Any
//!   non-`ws(s)` URL without CCR v2 is legacy's
//!   `Unsupported protocol: <scheme>:` error.
//! * Auth headers: `Authorization: Bearer <session ingress token>` when the
//!   token is present (`remoteIO.ts:55-63`) plus
//!   `x-environment-runner-version` (`:65-69`), with a refresh callback that
//!   re-reads both (`:71-85`). A missing token logs
//!   `[remote-io] No session ingress token available`.
//! * `isBridge` (`CLAUDE_CODE_ENVIRONMENT_KIND === 'bridge'`, `:96`) and
//!   `isDebug` (`isDebugMode()`, `:97`), the `setOnData`/`setOnClose` wiring
//!   (`:98-109`), and the invariant that both callbacks exist before
//!   `transport.connect()` and before any CCR client is constructed
//!   (`:111-126`, `:170-172`).
//! * The bridge-only keep-alive timer (`:174-196`), gated on
//!   `PollIntervalConfig::session_keepalive_interval_v2_ms > 0`; each tick
//!   writes `{type:'keep_alive'}` through the same `write` path as any other
//!   frame, so CCR routing and the bridge debug echo apply.
//! * `write` routing (`:225-242`): through the CCR client when present,
//!   otherwise through the transport; then, in bridge mode, every
//!   `control_request` is echoed to stdout (everything is echoed in debug).
//! * CCR v2 plumbing (`:111-168`): `initialize()` before `connect()`,
//!   `restoredWorkerState` from the init result, the
//!   `cli_worker_lifecycle_init_failed` diagnostic + error log +
//!   `gracefulShutdown(1,'other')` on init failure, the cleanup registrations,
//!   and the four global registrations: internal event writer, internal event
//!   readers (foreground + subagent), command-lifecycle listener, and the
//!   session state/metadata listeners.
//! * `close` (`:244-254`): clear the keep-alive timer, close the transport,
//!   end the input stream (which rejects every pending request with
//!   [`CLOSED_MESSAGE`]).
//!
//! ## Control subtypes
//!
//! RemoteIO overrides only `flushInternalEvents`, `internalEventsPending`,
//! `write` and `close`; it does **not** answer any `control_request` subtype
//! of its own. The three transport-local subtypes (`interrupt`, `end_session`,
//! `initialize`) keep [`StructuredIo::dispatch_control_request`]'s behaviour,
//! and all of [`CONSUMER_CONTROL_SUBTYPES`] stay forwarded to `print.ts`.
//! (The brief for this lane asserted otherwise; the source disproves it -
//! see the LANE-NOTE.) RemoteIO's wire additions are the `keep_alive` frames
//! it *writes*, the bridge echo of `control_request`, and the CCR event path.
//!
//! ## Adapter guarantees (seams)
//!
//! [`RemoteTransportFactory`] replaces `getTransportForUrl` plus the concrete
//! constructors. [`select_transport`] performs the pure selection; the factory
//! builds the matching [`RemoteTransport`] and the [`CcrClient`]. The adapters
//! are NOT ported here (`SSETransport.ts`, `WebSocketTransport.ts`,
//! `HybridTransport.ts`, `ccrClient.ts`, `SerialBatchEventUploader.ts`,
//! `WorkerStateUploader.ts`). An adapter must guarantee:
//!
//! `RemoteTransport`:
//! * Deliver every inbound block to the handler registered by `set_on_data`
//!   exactly once, unmodified and in order, **or** serve the same blocks from
//!   `read_line` - never both. Blocks are not lines; [`StructuredIo`] owns
//!   frame reassembly.
//! * `read_line` returns `Ok(None)` only at true end of stream. When the
//!   stream is open but no block is available yet it returns
//!   `io::ErrorKind::WouldBlock`, so idleness is never mistaken for EOF and
//!   pending requests are not rejected early.
//! * `write_line` writes exactly one frame plus one `\n`, in call order, and
//!   never writes after `close`.
//! * `set_on_close` fires exactly once when the connection ends for any
//!   reason (clean close, transport error, failed reconnect budget), after
//!   which `read_line` must return `Ok(None)`.
//! * `close` is idempotent. Reconnection must re-read auth headers through
//!   `TransportSelection::refresh_source` (`remoteIO.ts:71-85`), a closure that
//!   re-reads the environment rather than replaying the construction snapshot.
//! * `connect` starts the read loop; it must not write application frames on
//!   its own. RemoteIO calls it only after `set_on_data`, `set_on_close` and
//!   the CCR client exist (`remoteIO.ts:111-126`), and treats a connect
//!   failure as fire-and-forget (`void this.transport.connect()`, `:172`).
//!
//! `CcrClient` (CCR v2 only; `remoteIO.ts:111-168`):
//! * `initialize` performs worker registration + idle-state report and starts
//!   heartbeats; it returns the restored external metadata (or `None`) and
//!   reports failures as [`CcrInitError`] with one of `no_auth_headers`,
//!   `missing_epoch`, `worker_register_failed`. It must be constructed before
//!   the transport connects so the SSE received-ack handler is wired
//!   (`ccrClient.ts:439-447`).
//! * `write_event` is the sole client-event writer when present; it preserves
//!   order and is the only path RemoteIO's `write` uses. `write_internal_event`
//!   persists transcript entries invisibly to frontend clients;
//!   `flush_internal_events`/`internal_events_pending` expose that queue.
//! * `read_internal_events`/`read_subagent_internal_events` return `None` on
//!   failure, matching the legacy `| null` contract.
//! * `report_delivery`/`report_state`/`report_metadata` are enqueue-only and
//!   must never block the caller.
//! * `close` stops timers and uploaders and is idempotent.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::bridge_repl::{
    PollIntervalConfig, SessionState, normalize_control_message_keys, random_uuid_v4,
};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// `structuredIO.ts:62` - synthetic tool name for sandbox network prompts.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SANDBOX_NETWORK_ACCESS_TOOL_NAME: &str = "SandboxNetworkAccess";

/// `structuredIO.ts:133` - bound on the duplicate-suppression history.
pub const MAX_RESOLVED_TOOL_USE_IDS: usize = 1000;

/// `structuredIO.ts:255-259` - rejection text for every pending request at EOF.
pub const CLOSED_MESSAGE: &str = "Tool permission stream closed before response received";

/// `structuredIO.ts:480-482` - `sendRequest` refuses to start after EOF.
pub const STREAM_CLOSED_ERROR: &str = "Stream closed";

/// Control request subtypes whose effects are owned by `print.ts`, not by
/// `StructuredIo`. Extracted verbatim from the `message.request.subtype ===`
/// chain at `src/cli/print.ts:2830-4029` (including the cast-spelled
/// `set_proactive` arm at `:3877`). They are forwarded, never answered here.
pub const CONSUMER_CONTROL_SUBTYPES: &[&str] = &[
    "apply_flag_settings",
    "cancel_async_message",
    "channel_enable",
    "claude_authenticate",
    "claude_oauth_callback",
    "claude_oauth_wait_for_completion",
    "generate_session_title",
    "get_context_usage",
    "get_settings",
    "mcp_authenticate",
    "mcp_clear_auth",
    "mcp_message",
    "mcp_oauth_callback_url",
    "mcp_reconnect",
    "mcp_set_servers",
    "mcp_status",
    "mcp_toggle",
    "reload_plugins",
    "remote_control",
    "rewind_files",
    "seed_read_state",
    "set_max_thinking_tokens",
    "set_model",
    "set_permission_mode",
    "set_proactive",
    "side_question",
    "stop_task",
];

// ---------------------------------------------------------------------------
// Transport seam
// ---------------------------------------------------------------------------

/// The byte pipe behind [`StructuredIo`]. See the module header for the full
/// contract; the short version is that `read_line` yields inbound blocks and
/// [`StructuredIo`] owns frame reassembly.
pub trait IoTransport {
    /// Next inbound block, arbitrary length, unmodified. `Ok(None)` is EOF.
    fn read_line(&mut self) -> io::Result<Option<String>>;

    /// Write one complete JSON frame. The transport owns the `\n` terminator.
    fn write_line(&mut self, line: &str) -> io::Result<()>;

    /// Close the underlying pipe. Called only by [`StructuredIo::close`].
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn close(&mut self) -> io::Result<()>;
}

// ---------------------------------------------------------------------------
// Errors and request outcomes
// ---------------------------------------------------------------------------

/// The three `exitWithMessage`/`process.exit(1)` paths of
/// `structuredIO.ts:333-463`, as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FatalError {
    /// `:457-462` - `Error parsing streaming input line: {line}: {error}`.
    ParseLine { line: String, detail: String },
    /// `:442-445` - `Error: Missing request on control_request`.
    MissingRequest,
    /// `:451-455` - `Error: Expected message role 'user', got '{role}'`.
    ExpectedUserRole { role: String },
}

impl fmt::Display for FatalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FatalError::ParseLine { line, detail } => {
                write!(f, "Error parsing streaming input line: {line}: {detail}")
            }
            FatalError::MissingRequest => write!(f, "Error: Missing request on control_request"),
            FatalError::ExpectedUserRole { role } => {
                write!(f, "Error: Expected message role 'user', got '{role}'")
            }
        }
    }
}

/// A read-loop failure: either the transport failed or legacy would have
/// exited the process.
#[derive(Debug)]
pub enum StructuredIoError {
    Io(io::Error),
    Fatal(FatalError),
}

impl fmt::Display for StructuredIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StructuredIoError::Io(error) => write!(f, "transport error: {error}"),
            StructuredIoError::Fatal(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for StructuredIoError {}

impl From<io::Error> for StructuredIoError {
    fn from(error: io::Error) -> Self {
        StructuredIoError::Io(error)
    }
}

impl From<FatalError> for StructuredIoError {
    fn from(error: FatalError) -> Self {
        StructuredIoError::Fatal(error)
    }
}

/// Failure to *start* a request (`sendRequest`'s synchronous throws at
/// `structuredIO.ts:480-485`, plus write failures).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// `:480-482`.
    StreamClosed,
    /// `randomUUID()` could not be produced.
    Generation(String),
    /// The transport refused the frame. Legacy's drain loop would surface the
    /// same failure out of `writeToStdout`.
    Write(String),
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RequestError::StreamClosed => write!(f, "{STREAM_CLOSED_ERROR}"),
            RequestError::Generation(detail) => write!(f, "request id generation failed: {detail}"),
            RequestError::Write(detail) => write!(f, "write failed: {detail}"),
        }
    }
}

/// Why a pending request settled the way it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestFailure {
    /// `control_response` with `subtype: "error"` (`:411-414`).
    Rejected(String),
    /// Cancelled locally before the host answered (`:490-504`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Aborted,
    /// EOF arrived first (`:255-260`).
    StreamClosed(String),
    /// The response arrived but failed its [`Expectation`].
    InvalidResponse(String),
    /// The request could not be written.
    Send(String),
    /// The read loop hit a fatal line while awaiting the response.
    Protocol(String),
}

impl fmt::Display for RequestFailure {
    /// The phrase legacy's rejected promise carries into
    /// `Tool permission request failed: ${error}`. `Rejected` is the host's
    /// own `control_response.error` text, so it is printed unsugared.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RequestFailure::Rejected(error) => f.write_str(error),
            RequestFailure::Aborted => f.write_str("Request aborted"),
            RequestFailure::StreamClosed(message) => f.write_str(message),
            RequestFailure::InvalidResponse(detail)
            | RequestFailure::Send(detail)
            | RequestFailure::Protocol(detail) => f.write_str(detail),
        }
    }
}

pub type RequestResolution = Result<Value, RequestFailure>;

fn send_failure(error: RequestError) -> RequestFailure {
    match error {
        RequestError::StreamClosed => RequestFailure::StreamClosed(STREAM_CLOSED_ERROR.to_string()),
        RequestError::Generation(detail) | RequestError::Write(detail) => {
            RequestFailure::Send(detail)
        }
    }
}

// ---------------------------------------------------------------------------
// Response schemas (`sendRequest`'s zod arguments)
// ---------------------------------------------------------------------------

/// The subset of zod schemas `sendRequest` is called with in
/// `structuredIO.ts`. Each variant names the legacy call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum Expectation {
    /// No schema: legacy resolves `{}` (`:305-307`, `:422-424`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Any,
    /// `permissionToolOutputSchema()` (`:603`, `:745`) - the allow/deny union.
    Permission,
    /// `hookJSONOutputSchema()` (`:678`).
    HookOutput,
    /// `z.object({mcp_response: z.any()})` (`:768-770`).
    McpMessage,
    /// `SDKControlElicitationResponseSchema()` (`:714`).
    Elicitation,
}

/// `utils/permissions/PermissionPromptToolResultSchema.ts:35-79`.
#[derive(Debug, Clone, PartialEq)]
pub enum PermissionPromptResult {
    Allow {
        updated_input: Map<String, Value>,
        updated_permissions: Option<Vec<Value>>,
    },
    Deny {
        message: String,
        interrupt: bool,
    },
}

/// Parse the SDK host's permission answer. Mirrors the zod union: `allow`
/// needs an object `updatedInput`, `deny` needs a string `message`; malformed
/// `updatedPermissions` degrade to `None` because legacy `.catch(undefined)`
/// deliberately does not reject the whole decision (see the comment at
/// `PermissionPromptToolResultSchema.ts:44-62`).
pub fn parse_permission_prompt_result(value: &Value) -> Result<PermissionPromptResult, String> {
    let behavior = value
        .get("behavior")
        .and_then(Value::as_str)
        .ok_or_else(|| "permission result missing behavior".to_string())?;
    match behavior {
        "allow" => {
            let updated_input = value
                .get("updatedInput")
                .and_then(Value::as_object)
                .ok_or_else(|| "allow result missing updatedInput object".to_string())?
                .clone();
            let updated_permissions = match value.get("updatedPermissions") {
                Some(Value::Array(items)) => Some(items.clone()),
                _ => None,
            };
            Ok(PermissionPromptResult::Allow {
                updated_input,
                updated_permissions,
            })
        }
        "deny" => {
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| "deny result missing message".to_string())?
                .to_string();
            let interrupt = value
                .get("interrupt")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(PermissionPromptResult::Deny { message, interrupt })
        }
        other => Err(format!("unknown permission result behavior: {other}")),
    }
}

fn validate_expectation(expectation: Expectation, value: &Value) -> RequestResolution {
    match expectation {
        Expectation::Any => Ok(json!({})),
        Expectation::Permission => parse_permission_prompt_result(value)
            .map(|_| value.clone())
            .map_err(RequestFailure::InvalidResponse),
        Expectation::HookOutput => {
            if value.is_object() {
                Ok(value.clone())
            } else {
                Err(RequestFailure::InvalidResponse(
                    "hook output must be an object".to_string(),
                ))
            }
        }
        Expectation::McpMessage => {
            if value.get("mcp_response").is_some() {
                Ok(value.clone())
            } else {
                Err(RequestFailure::InvalidResponse(
                    "mcp_message response missing mcp_response".to_string(),
                ))
            }
        }
        Expectation::Elicitation => match value.get("action").and_then(Value::as_str) {
            Some("accept" | "decline" | "cancel") => Ok(value.clone()),
            _ => Err(RequestFailure::InvalidResponse(
                "elicitation response missing a valid action".to_string(),
            )),
        },
    }
}

// ---------------------------------------------------------------------------
// Permission request details
// ---------------------------------------------------------------------------

/// `structuredIO.ts:93-117`. Legacy derives `action_description` from the
/// tool's `getActivityDescription`/`getToolUseSummary`/`userFacingName` and
/// falls back to `tool.name`. Those methods live on `Tool`, which is not in
/// this module, so the caller supplies the description; the name fallback is
/// built in.
#[derive(Debug, Clone, PartialEq)]
pub struct RequiresActionDetails {
    pub tool_name: String,
    pub action_description: String,
    pub tool_use_id: String,
    pub request_id: String,
    pub input: Value,
}

impl RequiresActionDetails {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_value(&self) -> Value {
        json!({
            "tool_name": self.tool_name,
            "action_description": self.action_description,
            "tool_use_id": self.tool_use_id,
            "request_id": self.request_id,
            "input": self.input,
        })
    }
}

/// The `can_use_tool` payload `createCanUseTool` builds at
/// `structuredIO.ts:590-602`. Optional fields are omitted when `None`, which is
/// byte-equivalent to `JSON.stringify` dropping `undefined` properties.
#[derive(Debug, Clone)]
pub struct CanUseToolRequest {
    pub tool_name: String,
    pub input: Value,
    pub permission_suggestions: Option<Vec<Value>>,
    pub blocked_path: Option<String>,
    pub decision_reason: Option<String>,
    pub tool_use_id: String,
    pub agent_id: Option<String>,
    /// Caller-resolved activity description (see [`RequiresActionDetails`]).
    pub action_description: Option<String>,
}

impl CanUseToolRequest {
    pub fn new(tool_name: impl Into<String>, input: Value, tool_use_id: impl Into<String>) -> Self {
        Self {
            tool_name: tool_name.into(),
            input,
            permission_suggestions: None,
            blocked_path: None,
            decision_reason: None,
            tool_use_id: tool_use_id.into(),
            agent_id: None,
            action_description: None,
        }
    }
}

/// The `'stdio'` `can_use_tool` round-trip (`structuredIO.ts:533-657`) as a
/// seam the permission path can hold without naming a concrete transport.
///
/// [`StructuredIo`] answers it by pumping its own transport;
/// [`RemoteIo`] answers it by draining the `set_on_data` queue, which is the
/// only place its transport delivers blocks.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait CanUseToolRoundTrip {
    fn request_can_use_tool(
        &mut self,
        request: &CanUseToolRequest,
        request_id: Option<&str>,
    ) -> Result<PermissionPromptResult, RequestFailure>;
}

impl<T: IoTransport> CanUseToolRoundTrip for StructuredIo<T> {
    fn request_can_use_tool(
        &mut self,
        request: &CanUseToolRequest,
        request_id: Option<&str>,
    ) -> Result<PermissionPromptResult, RequestFailure> {
        StructuredIo::request_can_use_tool(self, request, request_id)
    }
}

fn build_requires_action_details(
    request: &CanUseToolRequest,
    request_id: &str,
) -> RequiresActionDetails {
    RequiresActionDetails {
        tool_name: request.tool_name.clone(),
        action_description: request
            .action_description
            .clone()
            .unwrap_or_else(|| request.tool_name.clone()),
        tool_use_id: request.tool_use_id.clone(),
        request_id: request_id.to_string(),
        input: request.input.clone(),
    }
}

/// `structuredIO.ts:64-91`.
///
/// The feature-gated `classifier` arm is preserved through
/// `crate::skills::build_feature_enabled`; in this restored tree every
/// `feature()` call is false (`rust/skills.rs:2265-2267`), so a classifier
/// reason serializes to `None`, exactly like legacy with both flags off.
pub fn serialize_decision_reason(reason: &Value) -> Option<String> {
    let kind = reason.get("type").and_then(Value::as_str)?;
    if kind == "classifier"
        && (crate::skills::build_feature_enabled("BASH_CLASSIFIER")
            || crate::skills::build_feature_enabled("TRANSCRIPT_CLASSIFIER"))
    {
        return reason
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    match kind {
        "rule" | "mode" | "subcommandResults" | "permissionPromptTool" => None,
        "hook" | "asyncAgent" | "sandboxOverride" | "workingDir" | "safetyCheck" | "other" => {
            reason
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Resolved tool-use ids
// ---------------------------------------------------------------------------

/// `structuredIO.ts:130-187` - insertion-ordered, bounded, duplicate-safe set.
/// Re-adding an existing id must NOT move it to the back (JavaScript `Set`
/// semantics); the eviction policy is oldest-inserted-first.
#[derive(Debug, Clone)]
struct ResolvedToolUseIds {
    max: usize,
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl ResolvedToolUseIds {
    fn new(max: usize) -> Self {
        Self {
            max,
            order: VecDeque::new(),
            set: HashSet::new(),
        }
    }

    fn insert(&mut self, id: &str) {
        if !self.set.insert(id.to_string()) {
            return;
        }
        self.order.push_back(id.to_string());
        while self.order.len() > self.max {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn len(&self) -> usize {
        self.set.len()
    }
}

// ---------------------------------------------------------------------------
// Pending requests
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct PendingRequest {
    request_id: String,
    /// The full `{type, request_id, request}` frame, kept because the
    /// resolved-tool-use tracker and the pending-permission listing both need
    /// the inner request (`structuredIO.ts:119-124`, `:263-267`).
    frame: Value,
    expectation: Expectation,
}

// ---------------------------------------------------------------------------
// Control dispatch
// ---------------------------------------------------------------------------

/// Where a `control_request` subtype is answered. See
/// [`CONSUMER_CONTROL_SUBTYPES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlDisposition {
    /// Abort the current turn, then reply success (`print.ts:2831-2849`).
    Interrupt,
    /// Abort and stop the read loop (`print.ts:2850-2862`).
    EndSession,
    /// The SDK handshake; the response body comes from the consumer
    /// (`print.ts:2863-2917`, `src/cli/print.ts:2904-2909`).
    Initialize,
    /// A subtype `print.ts` handles elsewhere; forward it untouched.
    Consumer(&'static str),
    /// Nothing in legacy handles it, so it gets an error response
    /// (`print.ts:4022-4029`).
    Unknown,
}

pub fn control_disposition(subtype: &str) -> ControlDisposition {
    match subtype {
        "interrupt" => ControlDisposition::Interrupt,
        "end_session" => ControlDisposition::EndSession,
        "initialize" => ControlDisposition::Initialize,
        _ => CONSUMER_CONTROL_SUBTYPES
            .iter()
            .find(|known| **known == subtype)
            .map(|known| ControlDisposition::Consumer(known))
            .unwrap_or(ControlDisposition::Unknown),
    }
}

/// Result of [`StructuredIo::dispatch_control_request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlRoute {
    /// Answered locally; the &str names the subtype.
    Handled(&'static str),
    /// Consumer-owned; the caller must answer it.
    Forwarded(&'static str),
    /// No handler anywhere; an error response was written.
    Unsupported,
}

// ---------------------------------------------------------------------------
// StructuredIo
// ---------------------------------------------------------------------------

/// Port of the `StructuredIO` class (`structuredIO.ts:135-774`).
pub struct StructuredIo<T: IoTransport> {
    transport: T,
    replay_user_messages: bool,

    /// Reassembly buffer (`:216`, `:244-247`).
    content: String,
    /// `prependedLines` (`:156`, `:204-213`). Each entry already ends in `\n`.
    prepended_lines: Vec<String>,

    pending: Vec<PendingRequest>,
    resolutions: HashMap<String, RequestResolution>,
    resolved_tool_use_ids: ResolvedToolUseIds,

    input_closed: bool,
    /// A final EOF frame was yielded; close on the next read (`:248-260`).
    eof_pending_close: bool,
    /// Frames parked while [`StructuredIo::pump_until_resolved`] waits.
    deferred: Vec<Value>,

    /// Legacy mutates `process.env` (`:348-360`); the port records the same
    /// updates for the caller to apply at its seam.
    environment_updates: Vec<(String, String)>,
    interrupted: bool,
    end_session_requested: bool,
    /// `restoredWorkerState` (`:139-142`); `None` is the base-class value.
    restored_worker_state: Option<Value>,

    debug_log: Vec<String>,

    unexpected_response_callback: Option<Box<dyn FnMut(&Value) + Send>>,
    on_control_request_sent: Option<Box<dyn FnMut(&Value) + Send>>,
    on_control_request_resolved: Option<Box<dyn FnMut(&str) + Send>>,
    /// `notifyCommandLifecycle(uuid, 'completed')` (`:362-373`).
    on_command_lifecycle: Option<Box<dyn FnMut(&str) + Send>>,
    on_interrupt: Option<Box<dyn FnMut() + Send>>,
    /// `initialize` response body provider. `Some(Err(text))` produces an
    /// error response; `None` produces `{}`.
    on_initialize: Option<Box<dyn FnMut(&Value) -> Option<Result<Value, String>> + Send>>,
    /// `onPermissionPrompt` (`:534`, `:587-589`).
    on_permission_prompt: Option<Box<dyn FnMut(&RequiresActionDetails) + Send>>,
    on_environment_update: Option<Box<dyn FnMut(&str, &str) + Send>>,
    /// `RemoteIO.write`'s bridge echo (`remoteIO.ts:231-242`). Legacy overrides
    /// `write`, so every write the base class makes - including
    /// `send_control_request` and the response helpers - passes through the
    /// override. The observer reproduces that without inverting ownership.
    write_observer: Option<Box<dyn FnMut(&Value) + Send>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<T: IoTransport> StructuredIo<T> {
    pub fn new(transport: T, replay_user_messages: bool) -> Self {
        Self {
            transport,
            replay_user_messages,
            content: String::new(),
            prepended_lines: Vec::new(),
            pending: Vec::new(),
            resolutions: HashMap::new(),
            resolved_tool_use_ids: ResolvedToolUseIds::new(MAX_RESOLVED_TOOL_USE_IDS),
            input_closed: false,
            eof_pending_close: false,
            deferred: Vec::new(),
            environment_updates: Vec::new(),
            interrupted: false,
            end_session_requested: false,
            restored_worker_state: None,
            debug_log: Vec::new(),
            unexpected_response_callback: None,
            on_control_request_sent: None,
            on_control_request_resolved: None,
            on_command_lifecycle: None,
            on_interrupt: None,
            on_initialize: None,
            on_permission_prompt: None,
            on_environment_update: None,
            write_observer: None,
        }
    }

    // -- Observability / seams ---------------------------------------------

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn debug_log(&self) -> &[String] {
        &self.debug_log
    }

    pub fn environment_updates(&self) -> &[(String, String)] {
        &self.environment_updates
    }

    pub fn is_interrupted(&self) -> bool {
        self.interrupted
    }

    pub fn take_interrupted(&mut self) -> bool {
        std::mem::take(&mut self.interrupted)
    }

    pub fn end_session_requested(&self) -> bool {
        self.end_session_requested
    }

    pub fn is_input_closed(&self) -> bool {
        self.input_closed
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn has_pending(&self, request_id: &str) -> bool {
        self.pending.iter().any(|p| p.request_id == request_id)
    }

    /// Frames parked by [`StructuredIo::pump_until_resolved`].
    pub fn take_deferred(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.deferred)
    }

    pub fn deferred_len(&self) -> usize {
        self.deferred.len()
    }

    pub fn take_resolution(&mut self, request_id: &str) -> Option<RequestResolution> {
        self.resolutions.remove(request_id)
    }

    pub fn peek_resolution(&self, request_id: &str) -> Option<&RequestResolution> {
        self.resolutions.get(request_id)
    }

    /// `structuredIO.ts:189-192` - no-op on the base class; RemoteIO overrides.
    pub fn flush_internal_events(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// `structuredIO.ts:194-197` - zero on the base class.
    pub fn internal_events_pending(&self) -> usize {
        0
    }

    /// `structuredIO.ts:139-142` - `None` until RemoteIO restores worker state.
    pub fn restored_worker_state(&self) -> Option<&Value> {
        self.restored_worker_state.as_ref()
    }

    pub fn set_restored_worker_state(&mut self, state: Option<Value>) {
        self.restored_worker_state = state;
    }

    // -- Callback registration ---------------------------------------------

    /// `structuredIO.ts:269-273`.
    pub fn set_unexpected_response_callback<F>(&mut self, callback: F)
    where
        F: FnMut(&Value) + Send + 'static,
    {
        self.unexpected_response_callback = Some(Box::new(callback));
    }

    /// `structuredIO.ts:316-320`.
    pub fn set_on_control_request_sent<F>(&mut self, callback: F)
    where
        F: FnMut(&Value) + Send + 'static,
    {
        self.on_control_request_sent = Some(Box::new(callback));
    }

    /// `structuredIO.ts:327-331`.
    pub fn set_on_control_request_resolved<F>(&mut self, callback: F)
    where
        F: FnMut(&str) + Send + 'static,
    {
        self.on_control_request_resolved = Some(Box::new(callback));
    }

    pub fn set_on_command_lifecycle<F>(&mut self, callback: F)
    where
        F: FnMut(&str) + Send + 'static,
    {
        self.on_command_lifecycle = Some(Box::new(callback));
    }

    pub fn set_on_interrupt<F>(&mut self, callback: F)
    where
        F: FnMut() + Send + 'static,
    {
        self.on_interrupt = Some(Box::new(callback));
    }

    pub fn set_on_initialize<F>(&mut self, callback: F)
    where
        F: FnMut(&Value) -> Option<Result<Value, String>> + Send + 'static,
    {
        self.on_initialize = Some(Box::new(callback));
    }

    pub fn set_on_permission_prompt<F>(&mut self, callback: F)
    where
        F: FnMut(&RequiresActionDetails) + Send + 'static,
    {
        self.on_permission_prompt = Some(Box::new(callback));
    }

    pub fn set_on_environment_update<F>(&mut self, callback: F)
    where
        F: FnMut(&str, &str) + Send + 'static,
    {
        self.on_environment_update = Some(Box::new(callback));
    }

    /// Observe every successfully written frame. [`RemoteIo`] uses this to
    /// reproduce `RemoteIO.write`'s bridge echo (`remoteIO.ts:231-242`),
    /// which in legacy applies to every base-class write because RemoteIO
    /// overrides `write` (`:465-467`).
    pub fn set_write_observer<F>(&mut self, callback: F)
    where
        F: FnMut(&Value) + Send + 'static,
    {
        self.write_observer = Some(Box::new(callback));
    }

    /// Feed an inbound block into the frame-reassembly buffer. This is the
    /// synchronous shape of writing into the `PassThrough` the base class
    /// reads (`remoteIO.ts:49`, `:98-103`): [`RemoteIo`]'s `on_data` handler
    /// appends every transport block here.
    pub fn feed_input(&mut self, chunk: &str) {
        if self.input_closed {
            return;
        }
        self.content.push_str(chunk);
    }

    /// `structuredIO.ts:199-213` - queue a user turn ahead of the next
    /// inbound frame. Works before iteration starts and mid-stream; the
    /// reader re-checks this queue between every frame (`:222-240`).
    pub fn prepend_user_message(&mut self, content: &str) {
        let message = json!({
            "type": "user",
            "session_id": "",
            "message": { "role": "user", "content": content },
            "parent_tool_use_id": Value::Null,
        });
        self.prepended_lines
            .push(format!("{}\n", ndjson_safe_stringify(&message)));
    }

    // -- NDJSON read loop ---------------------------------------------------

    /// The `structuredInput` async generator (`structuredIO.ts:215-261`),
    /// exposed one frame at a time. `Ok(None)` means the stream is exhausted.
    ///
    /// Only frames legacy's `processLine` returns are yielded: `user`,
    /// `assistant`, `system`, `control_request`, and (in replay mode)
    /// `control_response`.
    pub fn next_message(&mut self) -> Result<Option<Value>, StructuredIoError> {
        loop {
            // Once the generator has returned, legacy never re-checks
            // `prependedLines` again (`structuredIO.ts:254-260`), so a prepend
            // queued after close is dropped rather than yielded.
            if self.input_closed {
                return Ok(None);
            }
            if self.eof_pending_close {
                self.finish_close();
                return Ok(None);
            }

            if let Some(line) = self.take_complete_line() {
                if let Some(message) = self.process_line(&line)? {
                    return Ok(Some(message));
                }
                continue;
            }

            match self.transport.read_line() {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.content.push_str(&chunk);
                }
                Ok(None) => {
                    if !self.content.is_empty() {
                        // `structuredIO.ts:248-253` - a trailing frame with no
                        // newline is still processed.
                        let line = std::mem::take(&mut self.content);
                        if let Some(message) = self.process_line(&line)? {
                            self.eof_pending_close = true;
                            return Ok(Some(message));
                        }
                    }
                    self.finish_close();
                    return Ok(None);
                }
                Err(error) => return Err(StructuredIoError::Io(error)),
            }
        }
    }

    /// Pull one complete line, applying prepends first (`structuredIO.ts:222-240`).
    fn take_complete_line(&mut self) -> Option<String> {
        if !self.prepended_lines.is_empty() {
            let joined: String = self.prepended_lines.drain(..).collect();
            self.content.insert_str(0, &joined);
        }
        let newline = self.content.find('\n')?;
        let line = self.content[..newline].to_string();
        self.content.drain(..=newline);
        Some(line)
    }

    fn finish_close(&mut self) {
        if self.input_closed {
            return;
        }
        self.input_closed = true;
        self.eof_pending_close = false;
        self.reject_all_pending(RequestFailure::StreamClosed(CLOSED_MESSAGE.to_string()));
    }

    fn reject_all_pending(&mut self, failure: RequestFailure) {
        let pending = std::mem::take(&mut self.pending);
        for request in pending {
            self.resolutions
                .insert(request.request_id, Err(failure.clone()));
        }
    }

    /// `structuredIO.ts:333-463`. Returns the frame when legacy returns one.
    fn process_line(&mut self, line: &str) -> Result<Option<Value>, StructuredIoError> {
        if line.is_empty() {
            return Ok(None); // `:336-339`
        }

        let mut message: Value = serde_json::from_str(line).map_err(|error| {
            StructuredIoError::Fatal(FatalError::ParseLine {
                line: line.to_string(),
                detail: error.to_string(),
            })
        })?;

        // `controlMessageCompat.ts` - camelCase requestId normalisation.
        normalize_control_message_keys(&mut message);

        let message_type = message
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string);

        match message_type.as_deref() {
            Some("keep_alive") => Ok(None), // `:344-347`
            Some("update_environment_variables") => {
                self.apply_environment_variables(&message, line)?;
                Ok(None)
            }
            Some("control_response") => self.handle_control_response(message),
            Some("control_request") => {
                // `if (!message.request)` - JavaScript truthiness, not just
                // null/undefined (`:442-445`).
                let has_request = message.get("request").map(js_truthy).unwrap_or(false);
                if !has_request {
                    return Err(StructuredIoError::Fatal(FatalError::MissingRequest));
                }
                Ok(Some(message)) // `:442-447`
            }
            Some("assistant") | Some("system") => Ok(Some(message)), // `:448-450`
            Some("user") => {
                // Legacy dereferences `message.message.role`. A missing/null
                // `message` throws (outer catch -> parse failure); a primitive
                // boxes and yields `role === undefined` instead.
                let Some(inner) = message.get("message").filter(|value| !value.is_null()) else {
                    return Err(StructuredIoError::Fatal(FatalError::ParseLine {
                        line: line.to_string(),
                        detail: "Cannot read properties of undefined (reading 'role')".to_string(),
                    }));
                };
                let role = inner
                    .get("role")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                match role.as_deref() {
                    Some("user") => Ok(Some(message)),
                    Some(other) => Err(StructuredIoError::Fatal(FatalError::ExpectedUserRole {
                        role: other.to_string(),
                    })),
                    None => Err(StructuredIoError::Fatal(FatalError::ExpectedUserRole {
                        role: "undefined".to_string(),
                    })),
                }
            }
            other => {
                // `structuredIO.ts:431-441`.
                self.debug_log.push(format!(
                    "Ignoring unknown message type: {}",
                    other.unwrap_or("undefined")
                ));
                Ok(None)
            }
        }
    }

    /// `structuredIO.ts:348-361`. Ordering note: `serde_json::Map` iterates
    /// sorted keys when the crate is built without `preserve_order`.
    fn apply_environment_variables(
        &mut self,
        message: &Value,
        line: &str,
    ) -> Result<(), StructuredIoError> {
        let Some(variables) = message.get("variables").and_then(Value::as_object) else {
            return Err(StructuredIoError::Fatal(FatalError::ParseLine {
                line: line.to_string(),
                detail: "update_environment_variables without a variables object".to_string(),
            }));
        };
        for (key, value) in variables {
            // `process.env[key] = value` coerces non-strings.
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            self.environment_updates.push((key.clone(), text.clone()));
            self.debug_log.push(format!(
                "[structuredIO] applied update_environment_variables: {key}"
            ));
            if let Some(callback) = self.on_environment_update.as_mut() {
                callback(key, &text);
            }
        }
        Ok(())
    }

    /// `structuredIO.ts:362-430`.
    fn handle_control_response(
        &mut self,
        message: Value,
    ) -> Result<Option<Value>, StructuredIoError> {
        let response = match message.get("response") {
            // `message.response.request_id` on a missing/undefined response is
            // a TypeError in legacy, caught by the outer handler (`:457-462`).
            None | Some(Value::Null) => {
                return Err(StructuredIoError::Fatal(FatalError::ParseLine {
                    line: message.to_string(),
                    detail: "Cannot read properties of undefined (reading 'request_id')"
                        .to_string(),
                }));
            }
            // A primitive/array response is not an error in JS: property
            // access simply yields undefined, which becomes an orphan.
            Some(value) => value.clone(),
        };

        // Close lifecycle for every control_response, including orphans.
        if let Some(uuid) = message.get("uuid").and_then(Value::as_str) {
            let uuid = uuid.to_string();
            if let Some(callback) = self.on_command_lifecycle.as_mut() {
                callback(&uuid);
            }
        }

        let request_id = response
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::to_string);

        if let Some(request_id) = request_id.as_deref() {
            if let Some(pending) = self.take_pending(request_id) {
                self.track_resolved_tool_use_id(&pending.frame);

                let is_can_use_tool = request_subtype(&pending.frame) == Some("can_use_tool");
                if is_can_use_tool {
                    if let Some(callback) = self.on_control_request_resolved.as_mut() {
                        callback(request_id);
                    }
                }

                let subtype = response
                    .get("subtype")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if subtype == "error" {
                    let error = response
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("control_response error")
                        .to_string();
                    self.resolutions
                        .insert(request_id.to_string(), Err(RequestFailure::Rejected(error)));
                    // `:411-414` returns before the replay branch.
                    return Ok(None);
                }

                let result = response.get("response").cloned().unwrap_or(Value::Null);
                let resolution = validate_expectation(pending.expectation, &result);
                self.resolutions.insert(request_id.to_string(), resolution);

                // `:425-429` - replay only successful, correlated responses.
                if self.replay_user_messages {
                    return Ok(Some(message));
                }
                return Ok(None);
            }
        }

        // Orphan (`:374-399`): suppress a re-delivered response for a tool use
        // that the normal permission flow already resolved.
        let response_payload = if response.get("subtype").and_then(Value::as_str) == Some("success")
        {
            response.get("response")
        } else {
            None
        };
        let tool_use_id = response_payload
            .and_then(|payload| payload.get("toolUseID"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(tool_use_id) = tool_use_id {
            if self.resolved_tool_use_ids.contains(&tool_use_id) {
                self.debug_log.push(format!(
                    "Ignoring duplicate control_response for already-resolved toolUseID={tool_use_id} request_id={}",
                    request_id.as_deref().unwrap_or("undefined")
                ));
                return Ok(None);
            }
        }
        if let Some(callback) = self.unexpected_response_callback.as_mut() {
            callback(&message);
        }
        Ok(None)
    }

    fn take_pending(&mut self, request_id: &str) -> Option<PendingRequest> {
        let index = self
            .pending
            .iter()
            .position(|pending| pending.request_id == request_id)?;
        Some(self.pending.remove(index))
    }

    /// `structuredIO.ts:176-187`.
    fn track_resolved_tool_use_id(&mut self, frame: &Value) {
        if request_subtype(frame) != Some("can_use_tool") {
            return;
        }
        if let Some(tool_use_id) = frame
            .get("request")
            .and_then(|request| request.get("tool_use_id"))
            .and_then(Value::as_str)
        {
            self.resolved_tool_use_ids.insert(tool_use_id);
        }
    }

    // -- Writers ------------------------------------------------------------

    /// `structuredIO.ts:465-467`. The observer runs only after a successful
    /// transport write, matching `RemoteIO.write`'s `await ... ; echo` order
    /// (`remoteIO.ts:231-242`).
    pub fn write(&mut self, message: &Value) -> io::Result<()> {
        let line = ndjson_safe_stringify(message);
        self.transport.write_line(&line)?;
        if let Some(observer) = self.write_observer.as_mut() {
            observer(message);
        }
        Ok(())
    }

    /// General `control_response` writer, matching `print.ts`'s
    /// `output.enqueue({type:'control_response', response})`.
    pub fn send_control_response(&mut self, response: Value) -> io::Result<()> {
        self.write(&json!({
            "type": "control_response",
            "response": response,
        }))
    }

    /// `print.ts:2736-2749`.
    pub fn send_control_response_success(
        &mut self,
        request_id: &str,
        body: Option<Value>,
    ) -> io::Result<()> {
        let mut response = Map::new();
        response.insert("subtype".to_string(), json!("success"));
        response.insert("request_id".to_string(), json!(request_id));
        if let Some(body) = body {
            response.insert("response".to_string(), body);
        }
        self.send_control_response(Value::Object(response))
    }

    /// `print.ts:2750-2761`.
    pub fn send_control_response_error(&mut self, request_id: &str, error: &str) -> io::Result<()> {
        self.send_control_response(json!({
            "subtype": "error",
            "request_id": request_id,
            "error": error,
        }))
    }

    /// `replBridge.ts:1779-1791` - write a `control_request` and register its
    /// pending slot. Returns the request id (generated when `None`).
    ///
    /// Ordering: legacy enqueues, fires `onControlRequestSent`, then installs
    /// the promise; the sync seam registers first so no response can race the
    /// registration, then writes, then fires the callback. A write failure
    /// removes the slot (`sendRequest`'s `finally`, `:525-530`).
    pub fn send_control_request(
        &mut self,
        request: Value,
        expectation: Expectation,
        request_id: Option<&str>,
    ) -> Result<String, RequestError> {
        if self.input_closed {
            return Err(RequestError::StreamClosed); // `:480-482`
        }
        let request_id = match request_id {
            Some(id) => id.to_string(),
            None => random_uuid_v4().map_err(RequestError::Generation)?,
        };
        let frame = json!({
            "type": "control_request",
            "request_id": request_id,
            "request": request,
        });

        self.pending.push(PendingRequest {
            request_id: request_id.clone(),
            frame: frame.clone(),
            expectation,
        });

        if let Err(error) = self.write(&frame) {
            self.take_pending(&request_id);
            return Err(RequestError::Write(error.to_string()));
        }

        if request_subtype(&frame) == Some("can_use_tool") {
            if let Some(callback) = self.on_control_request_sent.as_mut() {
                callback(&frame);
            }
        }
        Ok(request_id)
    }

    /// `replBridge.ts:1803-1819` - one `control_cancel_request` frame.
    pub fn send_control_cancel_request(&mut self, request_id: &str) -> io::Result<()> {
        // `structuredIO.ts:291-294` / `:491-494`: this module's cancel frame
        // carries no session_id (the bridge wrapper stamps that later).
        self.write(&json!({
            "type": "control_cancel_request",
            "request_id": request_id,
        }))
    }

    /// The `aborted` handler from `structuredIO.ts:490-504`, made explicit.
    /// Settles the pending request with [`RequestFailure::Aborted`] and marks
    /// its tool use resolved so a late host response is suppressed.
    pub fn cancel_request(&mut self, request_id: &str) -> io::Result<()> {
        let pending = self.take_pending(request_id);
        if let Some(pending) = &pending {
            self.track_resolved_tool_use_id(&pending.frame);
        }
        let write_result = self.send_control_cancel_request(request_id);
        if pending.is_some() {
            self.resolutions
                .insert(request_id.to_string(), Err(RequestFailure::Aborted));
        }
        write_result
    }

    /// `structuredIO.ts:283-309` - bridge injection of a permission response.
    /// Writes the cancel frame so the SDK consumer's `canUseTool` aborts.
    pub fn inject_control_response(&mut self, response: &Value) -> io::Result<()> {
        let Some(request_id) = response
            .get("response")
            .and_then(|inner| inner.get("request_id"))
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return Ok(());
        };
        let Some(pending) = self.take_pending(&request_id) else {
            return Ok(());
        };
        self.track_resolved_tool_use_id(&pending.frame);
        let write_result = self.send_control_cancel_request(&request_id);

        let inner = response.get("response").cloned().unwrap_or(Value::Null);
        if inner.get("subtype").and_then(Value::as_str) == Some("error") {
            let error = inner
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("control_response error")
                .to_string();
            self.resolutions
                .insert(request_id, Err(RequestFailure::Rejected(error)));
        } else {
            let result = inner.get("response").cloned().unwrap_or(Value::Null);
            let resolution = validate_expectation(pending.expectation, &result);
            self.resolutions.insert(request_id, resolution);
        }
        write_result
    }

    // -- Awaiting -----------------------------------------------------------

    /// The explicit "await" for a request id. Reads frames until the
    /// resolution appears; every non-resolution frame is parked in
    /// [`StructuredIo::take_deferred`] for the caller to process afterwards
    /// (this keeps yielded `control_request`s from being silently dropped).
    pub fn pump_until_resolved(&mut self, request_id: &str) -> RequestResolution {
        loop {
            if let Some(resolution) = self.resolutions.get(request_id) {
                return resolution.clone();
            }
            match self.next_message() {
                Ok(Some(message)) => self.deferred.push(message),
                Ok(None) => {
                    return self.resolutions.get(request_id).cloned().unwrap_or(Err(
                        RequestFailure::StreamClosed(CLOSED_MESSAGE.to_string()),
                    ));
                }
                Err(error) => return Err(RequestFailure::Protocol(error.to_string())),
            }
        }
    }

    // -- Permission plumbing ------------------------------------------------

    /// `structuredIO.ts:590-606`: build and send a `can_use_tool` request.
    /// `onPermissionPrompt` fires before the request is written, exactly as in
    /// legacy (`:587-589`).
    pub fn send_can_use_tool_request(
        &mut self,
        request: &CanUseToolRequest,
        request_id: Option<&str>,
    ) -> Result<String, RequestError> {
        // Legacy generates the id and fires `onPermissionPrompt` before
        // `sendRequest`'s closed-stream check (`:586-589` then `:480-482`).
        let request_id = match request_id {
            Some(id) => id.to_string(),
            None => random_uuid_v4().map_err(RequestError::Generation)?,
        };
        if let Some(callback) = self.on_permission_prompt.as_mut() {
            let details = build_requires_action_details(request, &request_id);
            callback(&details);
        }

        let mut payload = Map::new();
        payload.insert("subtype".to_string(), json!("can_use_tool"));
        payload.insert("tool_name".to_string(), json!(request.tool_name));
        payload.insert("input".to_string(), request.input.clone());
        if let Some(suggestions) = &request.permission_suggestions {
            payload.insert("permission_suggestions".to_string(), json!(suggestions));
        }
        if let Some(path) = &request.blocked_path {
            payload.insert("blocked_path".to_string(), json!(path));
        }
        if let Some(reason) = &request.decision_reason {
            payload.insert("decision_reason".to_string(), json!(reason));
        }
        payload.insert("tool_use_id".to_string(), json!(request.tool_use_id));
        if let Some(agent_id) = &request.agent_id {
            payload.insert("agent_id".to_string(), json!(agent_id));
        }

        self.send_control_request(
            Value::Object(payload),
            Expectation::Permission,
            Some(&request_id),
        )
    }

    /// Send a `can_use_tool` request and wait for the answer. The
    /// hook-vs-prompt race (`structuredIO.ts:561-657`) stays caller-side.
    pub fn request_can_use_tool(
        &mut self,
        request: &CanUseToolRequest,
        request_id: Option<&str>,
    ) -> Result<PermissionPromptResult, RequestFailure> {
        let request_id = self
            .send_can_use_tool_request(request, request_id)
            .map_err(send_failure)?;
        let value = self.pump_until_resolved(&request_id)?;
        parse_permission_prompt_result(&value).map_err(RequestFailure::InvalidResponse)
    }

    /// `structuredIO.ts:263-267`.
    pub fn get_pending_permission_requests(&self) -> Vec<Value> {
        self.pending
            .iter()
            .filter(|pending| request_subtype(&pending.frame) == Some("can_use_tool"))
            .map(|pending| pending.frame.clone())
            .collect()
    }

    // -- Request helpers ----------------------------------------------------

    /// `structuredIO.ts:661-689`. Failures return `{}`, as legacy's catch does.
    pub fn call_hook_callback(
        &mut self,
        callback_id: &str,
        input: Value,
        tool_use_id: Option<&str>,
        request_id: Option<&str>,
    ) -> Value {
        let mut payload = Map::new();
        payload.insert("subtype".to_string(), json!("hook_callback"));
        payload.insert("callback_id".to_string(), json!(callback_id));
        payload.insert("input".to_string(), input);
        if let Some(tool_use_id) = tool_use_id.filter(|id| !id.is_empty()) {
            payload.insert("tool_use_id".to_string(), json!(tool_use_id));
        }

        match self.send_control_request(Value::Object(payload), Expectation::HookOutput, request_id)
        {
            Err(_) => json!({}),
            Ok(request_id) => match self.pump_until_resolved(&request_id) {
                Ok(value) => value,
                Err(_) => json!({}),
            },
        }
    }

    /// `structuredIO.ts:694-721`. Any failure becomes `{action:'cancel'}`.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_elicitation(
        &mut self,
        server_name: &str,
        message: &str,
        requested_schema: Option<Value>,
        mode: Option<&str>,
        url: Option<&str>,
        elicitation_id: Option<&str>,
    ) -> Value {
        let mut payload = Map::new();
        payload.insert("subtype".to_string(), json!("elicitation"));
        payload.insert("mcp_server_name".to_string(), json!(server_name));
        payload.insert("message".to_string(), json!(message));
        if let Some(mode) = mode {
            payload.insert("mode".to_string(), json!(mode));
        }
        if let Some(url) = url {
            payload.insert("url".to_string(), json!(url));
        }
        if let Some(elicitation_id) = elicitation_id {
            payload.insert("elicitation_id".to_string(), json!(elicitation_id));
        }
        if let Some(schema) = requested_schema {
            payload.insert("requested_schema".to_string(), schema);
        }

        match self.send_control_request(Value::Object(payload), Expectation::Elicitation, None) {
            Err(_) => json!({ "action": "cancel" }),
            Ok(request_id) => match self.pump_until_resolved(&request_id) {
                Ok(value) => value,
                Err(_) => json!({ "action": "cancel" }),
            },
        }
    }

    /// `structuredIO.ts:731-753`. Any failure denies the connection.
    pub fn request_sandbox_network_access(&mut self, host: &str, request_id: Option<&str>) -> bool {
        let tool_use_id = match random_uuid_v4() {
            Ok(id) => id,
            Err(_) => return false,
        };
        let payload = json!({
            "subtype": "can_use_tool",
            "tool_name": SANDBOX_NETWORK_ACCESS_TOOL_NAME,
            "input": { "host": host },
            "tool_use_id": tool_use_id,
            "description": format!("Allow network connection to {host}?"),
        });
        let request_id =
            match self.send_control_request(payload, Expectation::Permission, request_id) {
                Ok(id) => id,
                Err(_) => return false,
            };
        match self.pump_until_resolved(&request_id) {
            Ok(value) => matches!(
                parse_permission_prompt_result(&value),
                Ok(PermissionPromptResult::Allow { .. })
            ),
            Err(_) => false,
        }
    }

    /// `structuredIO.ts:758-773`.
    pub fn send_mcp_message(
        &mut self,
        server_name: &str,
        message: Value,
    ) -> Result<Value, RequestFailure> {
        let payload = json!({
            "subtype": "mcp_message",
            "server_name": server_name,
            "message": message,
        });
        let request_id = self
            .send_control_request(payload, Expectation::McpMessage, None)
            .map_err(send_failure)?;
        let value = self.pump_until_resolved(&request_id)?;
        value
            .get("mcp_response")
            .cloned()
            .ok_or_else(|| RequestFailure::InvalidResponse("missing mcp_response".to_string()))
    }

    // -- Control dispatch ---------------------------------------------------

    /// Answer the subtypes this module owns and classify the rest. Legacy's
    /// per-type chain is `print.ts:2830-4029`; the unknown fallback is
    /// `print.ts:4022-4029`.
    pub fn dispatch_control_request(
        &mut self,
        message: &Value,
    ) -> Result<ControlRoute, StructuredIoError> {
        let Some(request) = message.get("request").filter(|value| !value.is_null()) else {
            return Err(StructuredIoError::Fatal(FatalError::MissingRequest));
        };
        let subtype = request
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let request_id = message.get("request_id");

        match control_disposition(&subtype) {
            ControlDisposition::Interrupt => {
                self.interrupted = true;
                if let Some(callback) = self.on_interrupt.as_mut() {
                    callback();
                }
                self.write_control_success(request_id, None)?;
                Ok(ControlRoute::Handled("interrupt"))
            }
            ControlDisposition::EndSession => {
                self.end_session_requested = true;
                self.write_control_success(request_id, None)?;
                Ok(ControlRoute::Handled("end_session"))
            }
            ControlDisposition::Initialize => {
                let outcome = match self.on_initialize.as_mut() {
                    Some(callback) => callback(request),
                    None => None,
                };
                match outcome {
                    Some(Err(error)) => self.write_control_error(request_id, &error)?,
                    Some(Ok(body)) => self.write_control_success(request_id, Some(body))?,
                    None => self.write_control_success(request_id, Some(json!({})))?,
                }
                Ok(ControlRoute::Handled("initialize"))
            }
            ControlDisposition::Consumer(name) => Ok(ControlRoute::Forwarded(name)),
            ControlDisposition::Unknown => {
                self.write_control_error(
                    request_id,
                    &format!("Unsupported control request subtype: {subtype}"),
                )?;
                Ok(ControlRoute::Unsupported)
            }
        }
    }

    fn write_control_success(
        &mut self,
        request_id: Option<&Value>,
        body: Option<Value>,
    ) -> io::Result<()> {
        let mut response = Map::new();
        response.insert("subtype".to_string(), json!("success"));
        if let Some(request_id) = request_id {
            response.insert("request_id".to_string(), request_id.clone());
        }
        if let Some(body) = body {
            response.insert("response".to_string(), body);
        }
        self.send_control_response(Value::Object(response))
    }

    fn write_control_error(&mut self, request_id: Option<&Value>, error: &str) -> io::Result<()> {
        let mut response = Map::new();
        response.insert("subtype".to_string(), json!("error"));
        if let Some(request_id) = request_id {
            response.insert("request_id".to_string(), request_id.clone());
        }
        response.insert("error".to_string(), json!(error));
        self.send_control_response(Value::Object(response))
    }

    // -- Lifecycle ----------------------------------------------------------

    /// Explicit shutdown. Legacy only closes through stream end, so EOF and an
    /// explicit close share the same pending-request rejection.
    pub fn close(&mut self) -> io::Result<()> {
        let result = self.transport.close();
        self.finish_close();
        result
    }
}

/// `sendRequest` and the dispatch table both read `request.subtype`.
fn request_subtype(frame: &Value) -> Option<&str> {
    frame
        .get("request")
        .and_then(|request| request.get("subtype"))
        .and_then(Value::as_str)
}

/// JavaScript truthiness, for the `if (!message.request)` guard at
/// `structuredIO.ts:443`. `NaN` cannot be represented in JSON, so the number
/// arm only has to exclude zero.
fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `structuredIO.ts:465-466` / `ndjsonSafeStringify.ts`.
///
/// `JSON.stringify` emits U+2028/U+2029 raw; a receiver that treats them as
/// line terminators (ECMA-262 §11.3) cuts the NDJSON frame in half. The
/// escaped spelling parses to the same string and can never be split.
pub fn ndjson_safe_stringify(value: &Value) -> String {
    let serialized = crate::json::stringify_js(value);
    serialized
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

// ---------------------------------------------------------------------------
// RemoteIO (`src/cli/remoteIO.ts`)
// ---------------------------------------------------------------------------

/// `new URL(streamUrl)` (`remoteIO.ts:52`) - the subset of WHATWG URL the
/// transport selection reads: scheme, host, port, path, query, fragment.
///
/// Kept local instead of pulling in the `url` crate because the only
/// operations RemoteIO performs are `protocol` swaps and `pathname`
/// replacement (`src/cli/transports/transportUtils.ts:29-40`), both of which
/// work on the raw spelling. Schemes and hosts are lowercased and a malformed
/// authority/port is an [`RemoteIoError::InvalidUrl`], like the `URL`
/// constructor's `TypeError`.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
}

impl fmt::Debug for RemoteUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Query strings and fragments are where session ingress URLs carry
        // bearer capabilities. Lookups (`query()`, `href()`) must retain them
        // for the transport, but diagnostics never need the secret.
        f.debug_struct("RemoteUrl")
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("path", &self.path)
            .finish()
    }
}

/// Reduce a URL to the part that is safe to echo in a user-facing error.
///
/// Session ingress URLs may carry a token in the query, a fragment, or
/// `user:password@` authority. A malformed URL cannot be parsed structurally,
/// so strip the query/fragment textually and remove any authority user-info
/// before returning it. The original spelling is never echoed.
fn redact_url_for_error(raw: &str) -> String {
    let without_query = raw.split(['?', '#']).next().unwrap_or_default();
    let Some((scheme, rest)) = without_query.split_once("://") else {
        return if without_query.is_empty() {
            "<redacted-url>".to_owned()
        } else {
            without_query.to_owned()
        };
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    format!("{scheme}://{host}{}", &rest[authority_end..])
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl RemoteUrl {
    pub fn parse(raw: &str) -> Result<Self, RemoteIoError> {
        let invalid = || RemoteIoError::InvalidUrl(redact_url_for_error(raw));
        let (scheme, rest) = raw.split_once("://").ok_or_else(invalid)?;
        if scheme.is_empty() {
            return Err(invalid());
        }
        let scheme = scheme.to_ascii_lowercase();
        let (rest, fragment) = match rest.split_once('#') {
            Some((head, fragment)) => (head, Some(fragment.to_string())),
            None => (rest, None),
        };
        let (rest, query) = match rest.split_once('?') {
            Some((head, query)) => (head, Some(query.to_string())),
            None => (rest, None),
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], rest[index..].to_string()),
            None => (rest, String::new()),
        };
        // WHATWG ignores credentials in the authority for these operations.
        let authority = authority
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(authority);
        if authority.is_empty() {
            return Err(invalid());
        }
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (host, tail) = rest.split_once(']').ok_or_else(invalid)?;
            let port = match tail.strip_prefix(':') {
                Some(port) => Some(port.parse::<u16>().map_err(|_| invalid())?),
                None if tail.is_empty() => None,
                None => return Err(invalid()),
            };
            (format!("[{host}]"), port)
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (
                    host.to_string(),
                    Some(port.parse::<u16>().map_err(|_| invalid())?),
                ),
                None => (authority.to_string(), None),
            }
        };
        if host.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            path,
            query,
            fragment,
        })
    }

    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// The serialized URL. `URL.href` also normalizes an empty path to `/`
    /// for special schemes; the raw spelling is enough for transport
    /// selection and is what the adapters receive.
    pub fn href(&self) -> String {
        let mut out = format!("{}://{}", self.scheme, self.host);
        if let Some(port) = self.port {
            out.push(':');
            out.push_str(&port.to_string());
        }
        out.push_str(&self.path);
        if let Some(query) = &self.query {
            out.push('?');
            out.push_str(query);
        }
        if let Some(fragment) = &self.fragment {
            out.push('#');
            out.push_str(fragment);
        }
        out
    }

    /// `transportUtils.ts:29-40` - SSE reads come from
    /// `<session-url>/worker/events/stream` over http(s), so `ws`/`wss` are
    /// rewritten and a trailing slash is trimmed before the suffix is
    /// appended.
    pub fn sse_stream_url(&self) -> Self {
        let mut url = self.clone();
        match url.scheme.as_str() {
            "wss" => url.scheme = "https".to_string(),
            "ws" => url.scheme = "http".to_string(),
            _ => {}
        }
        let trimmed = url.path.trim_end_matches('/');
        url.path = format!("{trimmed}/worker/events/stream");
        url
    }
}

/// The process environment RemoteIO reads (`remoteIO.ts:55-97`). A trait
/// rather than `std::env` calls because the crate has no process-global env
/// seam and because tests must inject tokens, flags and refreshable values.
pub trait RemoteIoEnvironment: Send + Sync {
    /// `getSessionIngressAuthToken()` (`utils/sessionIngressAuth.ts:74-84`).
    fn session_ingress_token(&self) -> Option<String> {
        None
    }
    /// `CLAUDE_CODE_ENVIRONMENT_RUNNER_VERSION` (`remoteIO.ts:66`).
    fn environment_runner_version(&self) -> Option<String> {
        None
    }
    /// `CLAUDE_CODE_ENVIRONMENT_KIND === 'bridge'` (`remoteIO.ts:96`).
    fn environment_kind_is_bridge(&self) -> bool {
        false
    }
    /// `isDebugMode()` (`remoteIO.ts:97`).
    fn debug_mode(&self) -> bool {
        false
    }
    /// `CLAUDE_CODE_USE_CCR_V2` (`remoteIO.ts:116`).
    fn use_ccr_v2(&self) -> bool {
        false
    }
    /// `CLAUDE_CODE_POST_FOR_SESSION_INGRESS_V2` (`transportUtils.ts:45`).
    fn post_for_session_ingress_v2(&self) -> bool {
        false
    }
}

/// Plain-data [`RemoteIoEnvironment`], for callers and tests that already
/// resolved the process environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct StaticRemoteIoEnvironment {
    pub session_ingress_token: Option<String>,
    pub environment_runner_version: Option<String>,
    pub environment_kind_is_bridge: bool,
    pub debug_mode: bool,
    pub use_ccr_v2: bool,
    pub post_for_session_ingress_v2: bool,
}

impl RemoteIoEnvironment for StaticRemoteIoEnvironment {
    fn session_ingress_token(&self) -> Option<String> {
        self.session_ingress_token.clone()
    }
    fn environment_runner_version(&self) -> Option<String> {
        self.environment_runner_version.clone()
    }
    fn environment_kind_is_bridge(&self) -> bool {
        self.environment_kind_is_bridge
    }
    fn debug_mode(&self) -> bool {
        self.debug_mode
    }
    fn use_ccr_v2(&self) -> bool {
        self.use_ccr_v2
    }
    fn post_for_session_ingress_v2(&self) -> bool {
        self.post_for_session_ingress_v2
    }
}

/// `getTransportForUrl`'s three outcomes (`transportUtils.ts:23-52`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    /// SSE reads + HTTP POST writes (CCR v2).
    Sse,
    /// WebSocket reads + HTTP POST writes.
    Hybrid,
    /// WebSocket reads + WebSocket writes (the default).
    WebSocket,
}

/// Pure result of transport selection: everything a factory needs to build
/// the concrete transport, plus the live header refresher
/// (`remoteIO.ts:71-93`).
pub struct TransportSelection {
    kind: TransportKind,
    url: RemoteUrl,
    headers: Vec<(String, String)>,
    session_id: Option<String>,
    env: Arc<dyn RemoteIoEnvironment>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TransportSelection {
    pub fn kind(&self) -> TransportKind {
        self.kind
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn url(&self) -> &RemoteUrl {
        &self.url
    }

    pub fn href(&self) -> String {
        self.url.href()
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// Case-insensitive header lookup, like a `Record<string,string>` in JS
    /// (HTTP header names are case-insensitive; the transport stores the
    /// spelling legacy used).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// `refreshHeaders` (`remoteIO.ts:74-85`): re-read the token and runner
    /// version. Adapters call this on every reconnection.
    pub fn refresh_headers(&self) -> Vec<(String, String)> {
        build_remote_headers(self.env.as_ref())
    }

    /// A live header source for transport adapters.
    ///
    /// [`Self::headers`] is the construction-time snapshot; this closure calls
    /// [`Self::refresh_headers`] on every invocation, so a rotated session
    /// token is visible to an in-process reconnect (the 4003 retry path in
    /// `remote_transport.rs`). It replaces the snapshot-as-refresher adapter
    /// wiring that only ever replayed the construction-time headers.
    pub fn refresh_source(&self) -> Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync> {
        let env = Arc::clone(&self.env);
        Arc::new(move || build_remote_headers(env.as_ref()))
    }
}

impl fmt::Debug for TransportSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportSelection")
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field(
                "header_names",
                &self.headers.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .field("session_id", &self.session_id)
            .finish()
    }
}

/// JS truthiness for `if (sessionToken)` / `if (erVersion)` - the empty
/// string is falsy, so an empty token/version contributes no header.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

/// Build the initial headers (`remoteIO.ts:54-69`) and the refreshed set
/// (`:74-85`) from the same source.
pub fn build_remote_headers(env: &dyn RemoteIoEnvironment) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if let Some(token) = non_empty(env.session_ingress_token()) {
        headers.push(("Authorization".to_string(), format!("Bearer {token}")));
    }
    if let Some(version) = non_empty(env.environment_runner_version()) {
        headers.push(("x-environment-runner-version".to_string(), version));
    }
    headers
}

/// `getTransportForUrl` (`transportUtils.ts:23-52`), pure half.
///
/// Priority: CCR v2 → SSE (regardless of the URL's scheme, as long as it
/// parses), then `ws`/`wss` → Hybrid under the POST flag or WebSocket by
/// default. A non-websocket URL without CCR v2 is an error carrying the
/// spelling legacy prints (`Unsupported protocol: https:`).
pub fn select_transport(
    url: &RemoteUrl,
    env: Arc<dyn RemoteIoEnvironment>,
    session_id: Option<String>,
) -> Result<TransportSelection, RemoteIoError> {
    let headers = build_remote_headers(env.as_ref());
    if env.use_ccr_v2() {
        return Ok(TransportSelection {
            kind: TransportKind::Sse,
            url: url.sse_stream_url(),
            headers,
            session_id,
            env,
        });
    }
    let kind = match url.scheme() {
        "ws" | "wss" => {
            if env.post_for_session_ingress_v2() {
                TransportKind::Hybrid
            } else {
                TransportKind::WebSocket
            }
        }
        other => {
            return Err(RemoteIoError::UnsupportedProtocol(format!("{other}:")));
        }
    };
    Ok(TransportSelection {
        kind,
        url: url.clone(),
        headers,
        session_id,
        env,
    })
}

/// The transport surface `remoteIO.ts:88-172` consumes on top of the byte
/// pipe. See the module header for the adapter guarantees.
///
/// The callbacks are `Send`: the bridge v2 adapter owns its SSE transport and
/// pumps `read_line` from a background thread, so the handlers it installs
/// must be able to move there. `RemoteIO`'s own handlers satisfy this (their
/// queues are `Arc<Mutex<_>>`).
pub trait RemoteTransport: IoTransport {
    /// `transport.setOnData` (`remoteIO.ts:98`).
    fn set_on_data(&mut self, handler: Box<dyn FnMut(&str) + Send>);
    /// `transport.setOnClose` (`remoteIO.ts:106`).
    fn set_on_close(&mut self, handler: Box<dyn FnMut() + Send>);
    /// `transport.connect()` (`remoteIO.ts:172`); fire-and-forget in legacy.
    fn connect(&mut self) -> io::Result<()>;
}

/// `CCRInitFailReason` (`ccrClient.ts:50-52`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CcrInitError {
    pub reason: String,
}

impl CcrInitError {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    /// `CCRInitError`'s message (`ccrClient.ts:56`).
    pub fn message(&self) -> String {
        format!("CCRClient init failed: {}", self.reason)
    }
}

impl fmt::Display for CcrInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for CcrInitError {}

/// `{ isCompaction?, agentId? }` for `writeInternalEvent`
/// (`ccrClient.ts:793-806`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct InternalEventOptions {
    pub is_compaction: bool,
    pub agent_id: Option<String>,
}

/// `'received' | 'processing' | 'processed'` (`ccrClient.ts:964-969`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum DeliveryStatus {
    Received,
    Processing,
    Processed,
}

impl DeliveryStatus {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            DeliveryStatus::Received => "received",
            DeliveryStatus::Processing => "processing",
            DeliveryStatus::Processed => "processed",
        }
    }
}

/// The CCR v2 contract RemoteIO registers against (`ccrClient.ts:262-998`).
/// The concrete client (heartbeats, epoch handling, uploaders) is a seam; see
/// the module header for what an adapter must guarantee.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait CcrClient: Send {
    /// `initialize(epoch?)` (`ccrClient.ts:459-521`); the value is the
    /// restored external metadata or `None`.
    fn initialize(&mut self) -> Result<Option<Value>, CcrInitError>;
    /// `writeEvent` (`ccrClient.ts:735-750`).
    fn write_event(&mut self, message: &Value) -> Result<(), String>;
    /// `writeInternalEvent` (`ccrClient.ts:793-814`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn write_internal_event(
        &mut self,
        event_type: &str,
        payload: Value,
        options: InternalEventOptions,
    ) -> Result<(), String>;
    /// `flushInternalEvents` (`ccrClient.ts:820-823`).
    fn flush_internal_events(&mut self) -> Result<(), String>;
    /// `internalEventsPending` (`ccrClient.ts:977-979`).
    fn internal_events_pending(&self) -> usize;
    /// `readInternalEvents` (`ccrClient.ts:842-849`); `None` on failure.
    fn read_internal_events(&mut self) -> Result<Option<Vec<Value>>, String>;
    /// `readSubagentInternalEvents` (`ccrClient.ts:852-861`); `None` on failure.
    fn read_subagent_internal_events(&mut self) -> Result<Option<Vec<Value>>, String>;
    /// `reportDelivery` (`ccrClient.ts:964-970`), enqueue-only.
    fn report_delivery(&mut self, event_id: &str, status: DeliveryStatus);
    /// `reportState` (`ccrClient.ts:645-660`), enqueue-only.
    fn report_state(&mut self, state: SessionState, details: Option<&RequiresActionDetails>);
    /// `reportMetadata` (`ccrClient.ts:661-663`), enqueue-only.
    fn report_metadata(&mut self, metadata: &Value);
    /// `close` (`ccrClient.ts:982-998`), idempotent.
    fn close(&mut self);
}

/// `getTransportForUrl`'s impure half plus `new CCRClient(...)`. The adapter
/// owns the concrete transport types (`SSETransport`, `WebSocketTransport`,
/// `HybridTransport`) and the CCR client; none of them are ported here.
pub trait RemoteTransportFactory {
    type Transport: RemoteTransport;

    /// Construct the transport selected by [`select_transport`].
    fn create_transport(
        &mut self,
        selection: &TransportSelection,
    ) -> Result<Self::Transport, RemoteIoError>;

    /// Construct the CCR client over the SSE transport. Called only when
    /// `CLAUDE_CODE_USE_CCR_V2` is on; the default factory refuses, which
    /// surfaces a missing adapter instead of silently dropping events.
    fn create_ccr(
        &mut self,
        selection: &TransportSelection,
        transport: &Self::Transport,
    ) -> Result<Box<dyn CcrClient>, RemoteIoError> {
        let _ = (selection, transport);
        Err(RemoteIoError::Ccr(
            "factory does not provide a CCR client".to_string(),
        ))
    }
}

/// RemoteIO's construction failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteIoError {
    /// `new URL(...)` rejected the input (`remoteIO.ts:52`). The payload is
    /// already redacted: no query, fragment, or authority user-info survives.
    InvalidUrl(String),
    /// `Unsupported protocol: <scheme>:` (`transportUtils.ts:50`).
    UnsupportedProtocol(String),
    /// The `instanceof SSETransport` invariant (`remoteIO.ts:121-125`).
    CcrRequiresSse { kind: TransportKind },
    /// The factory failed to build the transport.
    Transport(String),
    /// The factory failed to build the CCR client.
    Ccr(String),
}

impl fmt::Display for RemoteIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteIoError::InvalidUrl(raw) => write!(f, "Invalid URL: {raw}"),
            RemoteIoError::UnsupportedProtocol(protocol) => {
                write!(f, "Unsupported protocol: {protocol}")
            }
            RemoteIoError::CcrRequiresSse { kind } => write!(
                f,
                "CCR v2 requires SSETransport; check getTransportForUrl (got {kind:?})"
            ),
            RemoteIoError::Transport(detail) => {
                write!(f, "transport construction failed: {detail}")
            }
            RemoteIoError::Ccr(detail) => write!(f, "CCR client construction failed: {detail}"),
        }
    }
}

impl std::error::Error for RemoteIoError {}

/// One `logForDiagnosticsNoPII` record (`remoteIO.ts:130-132`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteIoDiagnostic {
    pub level: &'static str,
    pub event: &'static str,
    pub reason: Option<String>,
}

/// One `gracefulShutdown(code, reason)` request (`remoteIO.ts:136`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownRequest {
    pub code: i32,
    pub reason: &'static str,
}

/// Cleanup registrations in `registerCleanup` order (`remoteIO.ts:138`,
/// `:199`). The caller's shutdown registry drains these through
/// [`RemoteIo::run_cleanups`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteCleanup {
    /// `async () => this.ccrClient?.close()` (`:138`).
    CcrClose,
    /// `async () => this.close()` (`:199`).
    RemoteIoClose,
}

/// Side effects the legacy constructor performs on process-global singletons
/// (debug log, diagnostics, error log, graceful shutdown, cleanup registry).
/// Recorded instead of emitted; the caller wires them to its own sinks.
#[derive(Debug, Default)]
pub struct RemoteIoEffects {
    pub debug_log: Vec<String>,
    pub error_log: Vec<String>,
    pub diagnostics: Vec<RemoteIoDiagnostic>,
    pub shutdown_requests: Vec<ShutdownRequest>,
    pub cleanups: Vec<RemoteCleanup>,
}

/// Inbound blocks pushed by the transport's `setOnData` handler, plus the
/// `inputStream.end()` flag set by `setOnClose`.
#[derive(Default)]
struct RemoteInputState {
    queue: VecDeque<String>,
    closed: bool,
}

/// The transport [`StructuredIo`] sees inside [`RemoteIo`]: writes route to the
/// CCR client when present (CCR v2 owns the wire) and to the transport
/// otherwise; reads forward. Once the input stream is ended the read returns
/// `Ok(None)`, so the base class runs its EOF path (residual frame processed,
/// pending requests rejected) exactly as `inputStream.end()` does in legacy.
pub struct RemoteRouteTransport<T: RemoteTransport> {
    transport: T,
    ccr: Option<Arc<Mutex<Box<dyn CcrClient>>>>,
    input: Arc<Mutex<RemoteInputState>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<T: RemoteTransport> RemoteRouteTransport<T> {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn inner(&self) -> &T {
        &self.transport
    }

    pub fn inner_mut(&mut self) -> &mut T {
        &mut self.transport
    }
}

impl<T: RemoteTransport> IoTransport for RemoteRouteTransport<T> {
    fn read_line(&mut self) -> io::Result<Option<String>> {
        if self
            .input
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .closed
        {
            return Ok(None);
        }
        self.transport.read_line()
    }

    fn write_line(&mut self, line: &str) -> io::Result<()> {
        if let Some(ccr) = &self.ccr {
            // `writeEvent(message)` receives the object; re-parsing the frame
            // this module just serialized is semantically identical.
            let message: Value = serde_json::from_str(line)
                .map_err(|error| io::Error::other(format!("remote write is not JSON: {error}")))?;
            let mut guard = ccr.lock().unwrap_or_else(|poisoned| {
                // Mutex poisoned: recover last-known state to avoid cascade failure
                poisoned.into_inner()
            });
            return guard.write_event(&message).map_err(io::Error::other);
        }
        self.transport.write_line(line)
    }

    fn close(&mut self) -> io::Result<()> {
        self.transport.close()
    }
}

/// `LIFECYCLE_TO_DELIVERY` (`remoteIO.ts:155-158`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum CommandLifecycleState {
    Started,
    Completed,
}

impl CommandLifecycleState {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn delivery_status(self) -> DeliveryStatus {
        match self {
            CommandLifecycleState::Started => DeliveryStatus::Processing,
            CommandLifecycleState::Completed => DeliveryStatus::Processed,
        }
    }
}

/// `REMOTE_FLUSH_INTERVAL_MS` is a sessionStorage detail, not RemoteIO's.

/// Port of the `RemoteIO extends StructuredIO` class (`remoteIO.ts:35-255`).
///
/// Composition replaces inheritance: the base surface lives on
/// [`RemoteIo::structured`], while this type owns the transport wiring, the
/// CCR client, the keep-alive timer, the stdout echo and the recorded
/// process-global side effects.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RemoteIo<T: RemoteTransport> {
    structured: StructuredIo<RemoteRouteTransport<T>>,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    url: RemoteUrl,
    selection: TransportSelection,
    is_bridge: bool,
    is_debug: bool,
    ccr: Option<Arc<Mutex<Box<dyn CcrClient>>>>,
    poll_config: PollIntervalConfig,
    keepalive_interval_ms: u64,
    next_keepalive_due_ms: Option<u64>,
    inbound: Arc<Mutex<RemoteInputState>>,
    stdout: Arc<Mutex<Vec<String>>>,
    effects: RemoteIoEffects,
    closed: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<T: RemoteTransport> RemoteIo<T> {
    /// `constructor(streamUrl, initialPrompt?, replayUserMessages?)`
    /// (`remoteIO.ts:44-215`). Ordering mirrors legacy:
    ///
    /// 1. parse the URL and select the transport (`:52`, `:88-93`);
    /// 2. create the transport and register `setOnData`/`setOnClose`
    ///    (`:98-109`);
    /// 3. create the CCR client and call `initialize()` **before** connecting
    ///    (`:111-137`);
    /// 4. `transport.connect()` (`:172`);
    /// 5. register the cleanup, keep-alive and initial-prompt work
    ///    (`:174-214`).
    #[allow(clippy::too_many_arguments)]
    pub fn new<F>(
        factory: &mut F,
        stream_url: &str,
        env: Arc<dyn RemoteIoEnvironment>,
        session_id: Option<String>,
        poll_config: &PollIntervalConfig,
        initial_prompt: Option<Vec<String>>,
        replay_user_messages: bool,
    ) -> Result<Self, RemoteIoError>
    where
        F: RemoteTransportFactory<Transport = T>,
    {
        let url = RemoteUrl::parse(stream_url)?;
        let selection = select_transport(&url, Arc::clone(&env), session_id)?;
        let is_bridge = env.environment_kind_is_bridge();
        let is_debug = env.debug_mode();

        let mut transport = factory.create_transport(&selection)?;

        let inbound: Arc<Mutex<RemoteInputState>> =
            Arc::new(Mutex::new(RemoteInputState::default()));
        let stdout: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        // setOnData (`remoteIO.ts:98-103`): every inbound block goes into the
        // input stream; bridge+debug also mirrors it to stdout, adding a
        // newline when the block does not already end with one.
        {
            let inbound = Arc::clone(&inbound);
            let stdout = Arc::clone(&stdout);
            transport.set_on_data(Box::new(move |data: &str| {
                if is_bridge && is_debug {
                    let mut stdout = stdout
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if data.ends_with('\n') {
                        stdout.push(data.to_string());
                    } else {
                        stdout.push(format!("{data}\n"));
                    }
                }
                inbound
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .queue
                    .push_back(data.to_string());
            }));
        }

        // setOnClose (`remoteIO.ts:106-109`): end the input stream. The route
        // transport turns this into `Ok(None)` on the next read, which is the
        // base class's EOF path.
        {
            let inbound = Arc::clone(&inbound);
            transport.set_on_close(Box::new(move || {
                inbound
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .closed = true;
            }));
        }

        let mut effects = RemoteIoEffects::default();
        if non_empty(env.session_ingress_token()).is_none() {
            effects
                .debug_log
                .push("[remote-io] No session ingress token available".to_string());
        }

        // CCR v2 (`remoteIO.ts:111-168`). The `instanceof SSETransport` assert
        // is an invariant of `getTransportForUrl`, checked here so a future
        // decoupling fails loudly at construction.
        let ccr_setup = if env.use_ccr_v2() {
            if selection.kind() != TransportKind::Sse {
                return Err(RemoteIoError::CcrRequiresSse {
                    kind: selection.kind(),
                });
            }
            // `new CCRClient()` must run before `transport.connect()`.
            let client = factory.create_ccr(&selection, &transport)?;
            let ccr = Arc::new(Mutex::new(client));
            let restored = match ccr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .initialize()
            {
                Ok(state) => state,
                Err(error) => {
                    // `:129-137`: diagnostic, error log, gracefulShutdown(1).
                    effects.diagnostics.push(RemoteIoDiagnostic {
                        level: "error",
                        event: "cli_worker_lifecycle_init_failed",
                        reason: Some(error.reason.clone()),
                    });
                    effects.error_log.push(format!(
                        "CCRClient initialization failed: {}",
                        error.message()
                    ));
                    effects.shutdown_requests.push(ShutdownRequest {
                        code: 1,
                        reason: "other",
                    });
                    None
                }
            };
            Some((ccr, restored))
        } else {
            None
        };

        // `void this.transport.connect()` (`:172`): a failure is swallowed
        // (legacy leaves the rejected promise unhandled); record it so the
        // caller can surface it.
        if let Err(error) = transport.connect() {
            effects
                .debug_log
                .push(format!("[remote-io] transport connect failed: {error}"));
        }

        let (ccr, restored) = match ccr_setup {
            Some((ccr, restored)) => (Some(ccr), restored),
            None => (None, None),
        };
        let route = RemoteRouteTransport {
            transport,
            ccr: ccr.clone(),
            input: Arc::clone(&inbound),
        };
        let mut structured = StructuredIo::new(route, replay_user_messages);
        structured.set_restored_worker_state(restored);

        // RemoteIO.write's bridge echo (`remoteIO.ts:225-242`). In legacy the
        // override catches every base-class write, including
        // `send_control_request`; the observer reproduces that ordering: the
        // write happens first, the echo only on success.
        {
            let stdout = Arc::clone(&stdout);
            structured.set_write_observer(move |message: &Value| {
                if !is_bridge {
                    return;
                }
                let is_control_request =
                    message.get("type").and_then(Value::as_str) == Some("control_request");
                if is_control_request || is_debug {
                    stdout
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(format!("{}\n", ndjson_safe_stringify(message)));
                }
            });
        }

        let mut remote = Self {
            structured,
            url,
            selection,
            is_bridge,
            is_debug,
            ccr,
            poll_config: poll_config.clone(),
            keepalive_interval_ms: 0,
            next_keepalive_due_ms: None,
            inbound,
            stdout,
            effects,
            closed: false,
        };

        // `registerCleanup(ccr close)` (`:138`) then
        // `registerCleanup(this.close)` (`:199`), in registration order.
        if remote.ccr.is_some() {
            remote.effects.cleanups.push(RemoteCleanup::CcrClose);
        }
        remote.effects.cleanups.push(RemoteCleanup::RemoteIoClose);

        // Keep-alive (`:174-196`): bridge-only, `> 0` disables; the interval
        // comes from `getPollIntervalConfig().session_keepalive_interval_v2_ms`
        // (`bridge/pollConfig.ts`, default 120s).
        let interval = remote.poll_config.session_keepalive_interval_v2_ms;
        if remote.is_bridge && interval > 0 {
            remote.keepalive_interval_ms = interval;
            remote.next_keepalive_due_ms = Some(interval);
        }

        // Initial prompt (`:201-214`): `String(chunk).replace(/\n$/, '') + '\n'`
        // - strip one trailing newline, append exactly one. These chunks
        // bypass `setOnData` (they are written to the input stream directly),
        // so they are never echoed to stdout.
        if let Some(chunks) = initial_prompt {
            for chunk in chunks {
                remote
                    .inbound
                    .lock()
                    .unwrap()
                    .queue
                    .push_back(normalize_initial_prompt_chunk(&chunk));
            }
        }

        Ok(remote)
    }

    // -- Observability ------------------------------------------------------

    pub fn structured(&mut self) -> &mut StructuredIo<RemoteRouteTransport<T>> {
        &mut self.structured
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn structured_ref(&self) -> &StructuredIo<RemoteRouteTransport<T>> {
        &self.structured
    }

    pub fn transport(&self) -> &T {
        self.structured.transport.inner()
    }

    pub fn transport_mut(&mut self) -> &mut T {
        self.structured.transport.inner_mut()
    }

    pub fn url(&self) -> &RemoteUrl {
        &self.url
    }

    pub fn selection(&self) -> &TransportSelection {
        &self.selection
    }

    pub fn is_bridge(&self) -> bool {
        self.is_bridge
    }

    pub fn is_debug(&self) -> bool {
        self.is_debug
    }

    pub fn has_ccr_client(&self) -> bool {
        self.ccr.is_some()
    }

    pub fn poll_config(&self) -> &PollIntervalConfig {
        &self.poll_config
    }

    pub fn effects(&self) -> &RemoteIoEffects {
        &self.effects
    }

    pub fn debug_log(&self) -> &[String] {
        &self.effects.debug_log
    }

    /// Everything written to stdout (`writeToStdout`, `remoteIO.ts:101`,
    /// `:239`), in order.
    pub fn stdout_writes(&self) -> Vec<String> {
        self.stdout.lock().unwrap().clone()
    }

    pub fn cleanup_actions(&self) -> &[RemoteCleanup] {
        &self.effects.cleanups
    }

    pub fn keepalive_interval_ms(&self) -> u64 {
        self.keepalive_interval_ms
    }

    pub fn keepalive_active(&self) -> bool {
        self.next_keepalive_due_ms.is_some()
    }

    pub fn next_keepalive_due_ms(&self) -> Option<u64> {
        self.next_keepalive_due_ms
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    // -- I/O ----------------------------------------------------------------

    /// RemoteIO's `write` override (`remoteIO.ts:231-242`). The route
    /// transport sends the frame to the CCR client when present, otherwise to
    /// the transport; the echo is performed by the write observer.
    pub fn write(&mut self, message: &Value) -> io::Result<()> {
        self.structured.write(message)
    }

    /// Feed every queued inbound block into the base class, then read one
    /// message. `Ok(None)` means the input stream ended; an
    /// `ErrorKind::WouldBlock` transport error means no block is available
    /// yet.
    pub fn next_message(&mut self) -> Result<Option<Value>, StructuredIoError> {
        self.drain_inbound();
        self.structured.next_message()
    }

    fn drain_inbound(&mut self) {
        let chunks: Vec<String> = self.inbound.lock().unwrap().queue.drain(..).collect();
        for chunk in chunks {
            self.structured.feed_input(&chunk);
        }
    }

    /// Answer/forward one control request exactly like the base class. RemoteIO
    /// adds no subtype arm; this exists so callers holding a `RemoteIo` do not
    /// need to reach through [`RemoteIo::structured`].
    pub fn dispatch_control_request(
        &mut self,
        message: &Value,
    ) -> Result<ControlRoute, StructuredIoError> {
        self.structured.dispatch_control_request(message)
    }

    /// Answer every control request a blocking wait parked, in arrival order.
    ///
    /// [`RemoteIo::request_can_use_tool`] parks every frame that is not its own
    /// resolution in [`StructuredIo::take_deferred`]. Without this drain an
    /// `interrupt`/`end_session`/`initialize` that arrives while a permission
    /// prompt is pending is answered by nobody. `take_deferred` empties the
    /// queue, so each frame crosses [`RemoteIo::dispatch_control_request`]
    /// exactly once.
    ///
    /// `Ok(true)` means the host asked to stop: legacy aborts the turn's
    /// `abortController` for both `interrupt` and `end_session`
    /// (`src/cli/print.ts:2831-2862`), which the caller expresses with its own
    /// cancellation token.
    ///
    /// Parked non-control frames are consumed but not re-fed: prompts that
    /// arrive mid-permission stay a named gap (the read loop, not this drain,
    /// owns prompts).
    pub fn drain_deferred_control_requests(&mut self) -> Result<bool, StructuredIoError> {
        let mut stop = false;
        for frame in self.structured.take_deferred() {
            if frame.get("type").and_then(Value::as_str) != Some("control_request") {
                continue;
            }
            if matches!(
                self.dispatch_control_request(&frame)?,
                ControlRoute::Handled("interrupt" | "end_session")
            ) {
                stop = true;
            }
        }
        Ok(stop)
    }

    // -- Keep-alive (`remoteIO.ts:174-196`) ---------------------------------

    /// Drive the keep-alive timer with a monotonic clock in milliseconds.
    /// Returns `true` when a `keep_alive` frame was written. A write failure
    /// is logged as `[remote-io] keep_alive write failed: ...` and swallowed,
    /// matching `void this.write(...).catch(...)` (`:189-193`).
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let Some(due) = self.next_keepalive_due_ms else {
            return false;
        };
        if now_ms < due {
            return false;
        }
        self.next_keepalive_due_ms = Some(due.saturating_add(self.keepalive_interval_ms));
        self.effects
            .debug_log
            .push("[remote-io] keep_alive sent".to_string());
        if let Err(error) = self.write(&json!({ "type": "keep_alive" })) {
            self.effects
                .debug_log
                .push(format!("[remote-io] keep_alive write failed: {error}"));
            return false;
        }
        true
    }

    // -- CCR overrides (`remoteIO.ts:217-223`) ------------------------------

    /// `flushInternalEvents` override: `ccrClient?.flushInternalEvents() ??
    /// Promise.resolve()`.
    pub fn flush_internal_events(&mut self) -> Result<(), String> {
        match &self.ccr {
            Some(ccr) => ccr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .flush_internal_events(),
            None => Ok(()),
        }
    }

    /// `internalEventsPending` override: `ccrClient?.internalEventsPending ?? 0`.
    pub fn internal_events_pending(&self) -> usize {
        self.ccr
            .as_ref()
            .map(|ccr| {
                ccr.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .internal_events_pending()
            })
            .unwrap_or(0)
    }

    /// `restoredWorkerState` (`remoteIO.ts:128`): the value `initialize()`
    /// produced, or `None` when init failed (`init.catch(() => null)`).
    pub fn restored_worker_state(&self) -> Option<&Value> {
        self.structured.restored_worker_state()
    }

    /// The writer registered through `setInternalEventWriter` (`:143-145`).
    pub fn write_internal_event(
        &mut self,
        event_type: &str,
        payload: Value,
        options: InternalEventOptions,
    ) -> Result<(), String> {
        match &self.ccr {
            Some(ccr) => ccr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .write_internal_event(event_type, payload, options),
            None => Err("no CCR client".to_string()),
        }
    }

    /// The foreground reader registered through `setInternalEventReader`
    /// (`:150-153`).
    pub fn read_internal_events(&mut self) -> Result<Option<Vec<Value>>, String> {
        match &self.ccr {
            Some(ccr) => ccr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .read_internal_events(),
            None => Err("no CCR client".to_string()),
        }
    }

    /// The subagent reader registered through `setInternalEventReader`
    /// (`:150-153`).
    pub fn read_subagent_internal_events(&mut self) -> Result<Option<Vec<Value>>, String> {
        match &self.ccr {
            Some(ccr) => ccr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .read_subagent_internal_events(),
            None => Err("no CCR client".to_string()),
        }
    }

    // -- Registered listeners (`remoteIO.ts:155-167`) -----------------------

    /// `setCommandLifecycleListener`: `started` → `processing`,
    /// `completed` → `processed` (`:155-161`).
    pub fn notify_command_lifecycle(&mut self, uuid: &str, state: CommandLifecycleState) {
        if let Some(ccr) = &self.ccr {
            ccr.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .report_delivery(uuid, state.delivery_status());
        }
    }

    /// `setSessionStateChangedListener`: `ccrClient?.reportState(state,
    /// details)` (`:162-164`). The listener exists only in CCR v2 mode.
    pub fn notify_session_state_changed(
        &mut self,
        state: SessionState,
        details: Option<&RequiresActionDetails>,
    ) {
        if let Some(ccr) = &self.ccr {
            ccr.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .report_state(state, details);
        }
    }

    /// `setSessionMetadataChangedListener`: `ccrClient?.reportMetadata(
    /// metadata)` (`:165-167`).
    pub fn notify_session_metadata_changed(&mut self, metadata: &Value) {
        if let Some(ccr) = &self.ccr {
            ccr.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .report_metadata(metadata);
        }
    }

    // -- Lifecycle ----------------------------------------------------------

    /// Drain the cleanup registrations in order. `CcrClose` runs before
    /// `RemoteIoClose` when CCR v2 is enabled.
    pub fn run_cleanups(&mut self) {
        let actions: Vec<RemoteCleanup> = self.effects.cleanups.drain(..).collect();
        for action in actions {
            match action {
                RemoteCleanup::CcrClose => {
                    if let Some(ccr) = &self.ccr {
                        ccr.lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .close();
                    }
                }
                RemoteCleanup::RemoteIoClose => {
                    let _ = self.close();
                }
            }
        }
    }

    /// `remoteIO.ts:244-254`: clear the keep-alive timer, close the transport,
    /// end the input stream (which rejects every pending request with
    /// [`CLOSED_MESSAGE`]). Idempotent.
    pub fn close(&mut self) -> io::Result<()> {
        self.next_keepalive_due_ms = None;
        self.keepalive_interval_ms = 0;
        self.inbound.lock().unwrap().closed = true;
        let result = self.structured.close();
        self.closed = true;
        result
    }

    // -- Permission round-trip (`structuredIO.ts:533-657`) ------------------

    /// Send one `can_use_tool` control request and wait for its
    /// `control_response`, draining the `set_on_data` queue between reads.
    ///
    /// [`StructuredIo::request_can_use_tool`] cannot be used directly here:
    /// [`RemoteRouteTransport`] never serves blocks through `read_line` once
    /// `set_on_data` is installed (the constructor always installs it), so the
    /// response arrives in [`RemoteIo::inbound`] and only
    /// [`RemoteIo::next_message`] moves it into the base class. A
    /// `WouldBlock` read is therefore idleness, not a protocol failure.
    ///
    /// Frames that are not this request's resolution are parked in
    /// `structured.deferred`, exactly like
    /// [`StructuredIo::pump_until_resolved`], so a forwarded `control_request`
    /// that arrives mid-permission is not dropped.
    pub fn request_can_use_tool(
        &mut self,
        request: &CanUseToolRequest,
        request_id: Option<&str>,
    ) -> Result<PermissionPromptResult, RequestFailure> {
        let request_id = self
            .structured
            .send_can_use_tool_request(request, request_id)
            .map_err(send_failure)?;
        loop {
            if let Some(resolution) = self.structured.resolutions.get(&request_id).cloned() {
                return resolution.and_then(|value| {
                    parse_permission_prompt_result(&value).map_err(RequestFailure::InvalidResponse)
                });
            }
            match self.next_message() {
                Ok(Some(message)) => self.structured.deferred.push(message),
                Ok(None) => {
                    return match self.structured.resolutions.get(&request_id).cloned() {
                        Some(resolution) => resolution.and_then(|value| {
                            parse_permission_prompt_result(&value)
                                .map_err(RequestFailure::InvalidResponse)
                        }),
                        None => Err(RequestFailure::StreamClosed(CLOSED_MESSAGE.to_string())),
                    };
                }
                Err(StructuredIoError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(error) => return Err(RequestFailure::Protocol(error.to_string())),
            }
        }
    }
}

impl<T: RemoteTransport> RemoteIo<T> {
    /// `createHookCallback(callbackId, timeout).callback`
    /// (`structuredIO.ts:661-689`) over the remote transport: send one
    /// `hook_callback` control request and wait for its response, parking
    /// unrelated frames in `structured.deferred` exactly as
    /// [`Self::request_can_use_tool`] does. Any failure is legacy's `catch`:
    /// the callback returns `{}`.
    pub fn call_hook_callback(
        &mut self,
        callback_id: &str,
        input: Value,
        tool_use_id: Option<&str>,
        request_id: Option<&str>,
    ) -> Value {
        let mut payload = Map::new();
        payload.insert("subtype".to_string(), json!("hook_callback"));
        payload.insert("callback_id".to_string(), json!(callback_id));
        payload.insert("input".to_string(), input);
        if let Some(tool_use_id) = tool_use_id.filter(|id| !id.is_empty()) {
            payload.insert("tool_use_id".to_string(), json!(tool_use_id));
        }
        let Ok(request_id) = self.structured.send_control_request(
            Value::Object(payload),
            Expectation::HookOutput,
            request_id,
        ) else {
            return json!({});
        };
        loop {
            if let Some(resolution) = self.structured.resolutions.get(&request_id).cloned() {
                return resolution.unwrap_or_else(|_| json!({}));
            }
            match self.next_message() {
                Ok(Some(message)) => self.structured.deferred.push(message),
                Ok(None) => {
                    return self
                        .structured
                        .resolutions
                        .get(&request_id)
                        .cloned()
                        .and_then(Result::ok)
                        .unwrap_or_else(|| json!({}));
                }
                Err(StructuredIoError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(_) => return json!({}),
            }
        }
    }
}

impl<T: RemoteTransport> CanUseToolRoundTrip for RemoteIo<T> {
    fn request_can_use_tool(
        &mut self,
        request: &CanUseToolRequest,
        request_id: Option<&str>,
    ) -> Result<PermissionPromptResult, RequestFailure> {
        RemoteIo::request_can_use_tool(self, request, request_id)
    }
}

/// `String(chunk).replace(/\n$/, '') + '\n'` (`remoteIO.ts:211`).
fn normalize_initial_prompt_chunk(chunk: &str) -> String {
    let stripped = chunk.strip_suffix('\n').unwrap_or(chunk);
    format!("{stripped}\n")
}

// ---------------------------------------------------------------------------
// `initialize` response body (`SDKControlInitializeResponse`)
// ---------------------------------------------------------------------------

/// One `commands[]` entry of `SDKControlInitializeResponse`
/// (`SlashCommandSchema`, `src/entrypoints/sdk/coreSchemas.ts:1016-1028`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkCommandInfo {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
}

impl SdkCommandInfo {
    /// `print.ts:4454-4460`: `getCommandName(cmd)`,
    /// `formatDescriptionWithSource(cmd)`, `cmd.argumentHint || ''`.
    ///
    /// Legacy's `userInvocable !== false` filter runs at catalog build time in
    /// this port (built-ins through `is_advertised`, skills through
    /// `SkillMetadata::user_invocable`), so every `DiscoveredCommand` handed
    /// here is already user-invocable.
    pub fn from_discovered(command: &crate::command_registry::DiscoveredCommand) -> Self {
        Self {
            name: command.name.clone(),
            description: sdk_command_description(command),
            // `DiscoveredCommand` has no hint column: the catalog parses and
            // then drops the `argument-hint` frontmatter of skills and
            // Markdown commands. `''` is legacy's own fallback
            // (`cmd.argumentHint || ''`), so the key stays present and honest;
            // a command that DOES declare a hint is under-reported until the
            // catalog carries one.
            argument_hint: String::new(),
        }
    }
}

/// `formatDescriptionWithSource` (`src/commands.ts:736-762`).
///
/// The Rust catalog records a filesystem path for Markdown/skill commands
/// where legacy records a setting-source enum, so legacy's `(user)`,
/// `(project)` and `(local)` suffixes are not reproducible and are omitted
/// rather than invented. The arms below are the ones the catalog can answer
/// exactly: a plugin skill carries `plugin:<name>` as its source.
fn sdk_command_description(command: &crate::command_registry::DiscoveredCommand) -> String {
    if command.kind != crate::commands::CommandType::Prompt {
        return command.description.clone();
    }
    match command.source.as_str() {
        "builtin" | "mcp" => command.description.clone(),
        "bundled" => format!("{} (bundled)", command.description),
        source if source.starts_with("plugin:") => {
            let plugin = &source["plugin:".len()..];
            if plugin.is_empty() {
                format!("{} (plugin)", command.description)
            } else {
                format!("({plugin}) {}", command.description)
            }
        }
        _ => command.description.clone(),
    }
}

/// One `agents[]` entry (`AgentInfoSchema`,
/// `src/entrypoints/sdk/coreSchemas.ts:1030-1045`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkAgentInfo {
    pub name: String,
    pub description: String,
    /// `None` serializes as an absent key, which is what legacy's
    /// `JSON.stringify` does with the `undefined` it substitutes for the
    /// internal `'inherit'` sentinel (`print.ts:4464-4465`).
    pub model: Option<String>,
}

impl SdkAgentInfo {
    /// `print.ts:4461-4466`.
    pub fn from_definition(agent: &crate::agents::AgentDefinition) -> Self {
        Self {
            name: agent.agent_type.clone(),
            description: agent.when_to_use.clone(),
            model: agent.model.clone().filter(|model| model != "inherit"),
        }
    }
}

/// One `models[]` entry (`ModelInfoSchema`,
/// `src/entrypoints/sdk/coreSchemas.ts:1047-1079`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkModelInfo {
    pub value: String,
    pub display_name: String,
    pub description: String,
    pub supports_effort: bool,
    pub supported_effort_levels: Option<Vec<String>>,
    /// The Rust picker rows carry no adaptive-thinking, fast-mode or auto-mode
    /// capability, so these stay `false` and their optional schema keys stay
    /// absent instead of being guessed.
    pub supports_adaptive_thinking: bool,
    pub supports_fast_mode: bool,
    pub supports_auto_mode: bool,
}

impl SdkModelInfo {
    /// `print.ts:1195-1219`: `option.value === null ? 'default' : option.value`,
    /// `label` -> `displayName`, `description` verbatim, and `EFFORT_LEVELS`
    /// (`src/utils/effort.ts:14-20`) with `max` dropped when the model does not
    /// support it.
    pub fn from_picker_option(option: &crate::tty::model_picker::ModelPickerOption) -> Self {
        let effort = option.effort;
        Self {
            value: option.model.clone().unwrap_or_else(|| "default".to_owned()),
            display_name: option.label.clone(),
            description: option.description.clone(),
            supports_effort: effort.supported,
            supported_effort_levels: effort.supported.then(|| {
                let mut levels = vec!["none", "low", "medium", "high"];
                if effort.supports_max {
                    levels.push("max");
                }
                levels.into_iter().map(str::to_owned).collect()
            }),
            supports_adaptive_thinking: false,
            supports_fast_mode: false,
            supports_auto_mode: false,
        }
    }

    /// Carry the `modelSupportsAdaptiveThinking` answer into the SDK row. The
    /// picker option itself records effort only, so the caller resolves the
    /// model capability separately (see [`model_supports_adaptive_thinking`]).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn with_adaptive_thinking(mut self, supported: bool) -> Self {
        self.supports_adaptive_thinking = supported;
        self
    }
}

/// Everything `SDKControlInitializeResponse` (`controlSchemas.ts:77-95`) is
/// built from. Owned because the callback the SDK transport installs must be
/// `'static`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdkInitializeData {
    pub commands: Vec<SdkCommandInfo>,
    pub agents: Vec<SdkAgentInfo>,
    pub output_style: String,
    pub available_output_styles: Vec<String>,
    pub models: Vec<SdkModelInfo>,
    pub account: crate::auth::SdkAccountInformation,
    pub pid: u32,
    /// `fast_mode_state` (`print.ts:4484-4490`) is emitted only when `Some`.
    pub fast_mode_state: Option<String>,
}

impl Default for SdkInitializeData {
    /// Legacy's fallbacks where it has one: `DEFAULT_OUTPUT_STYLE_NAME`
    /// (`src/constants/outputStyles.ts:39`) and `process.pid`.
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            agents: Vec::new(),
            output_style: "default".to_owned(),
            available_output_styles: Vec::new(),
            models: Vec::new(),
            account: crate::auth::SdkAccountInformation::default(),
            pid: std::process::id(),
            fast_mode_state: None,
        }
    }
}

/// Build the `response` body of a successful `initialize` control response,
/// porting `print.ts:4453-4490`.
///
/// Every required schema key is always present. Optional keys appear only when
/// legacy would have a defined value, matching what `JSON.stringify` does with
/// `undefined`: `agents[].model`, every unset `account` field, the
/// `models[].supports*` capabilities, and `fast_mode_state`.
pub fn sdk_initialize_body(data: &SdkInitializeData) -> Value {
    let commands = data
        .commands
        .iter()
        .map(|command| {
            json!({
                "name": command.name,
                "description": command.description,
                "argumentHint": command.argument_hint,
            })
        })
        .collect();

    let agents = data
        .agents
        .iter()
        .map(|agent| {
            let mut row = Map::new();
            row.insert("name".to_owned(), json!(agent.name));
            row.insert("description".to_owned(), json!(agent.description));
            if let Some(model) = &agent.model {
                row.insert("model".to_owned(), json!(model));
            }
            Value::Object(row)
        })
        .collect();

    let models = data
        .models
        .iter()
        .map(|model| {
            let mut row = Map::new();
            row.insert("value".to_owned(), json!(model.value));
            row.insert("displayName".to_owned(), json!(model.display_name));
            row.insert("description".to_owned(), json!(model.description));
            if model.supports_effort {
                row.insert("supportsEffort".to_owned(), json!(true));
                if let Some(levels) = &model.supported_effort_levels {
                    row.insert("supportedEffortLevels".to_owned(), json!(levels));
                }
            }
            if model.supports_adaptive_thinking {
                row.insert("supportsAdaptiveThinking".to_owned(), json!(true));
            }
            if model.supports_fast_mode {
                row.insert("supportsFastMode".to_owned(), json!(true));
            }
            if model.supports_auto_mode {
                row.insert("supportsAutoMode".to_owned(), json!(true));
            }
            Value::Object(row)
        })
        .collect();

    let mut body = Map::new();
    body.insert("commands".to_owned(), Value::Array(commands));
    body.insert("agents".to_owned(), Value::Array(agents));
    body.insert("output_style".to_owned(), json!(data.output_style));
    body.insert(
        "available_output_styles".to_owned(),
        json!(data.available_output_styles),
    );
    body.insert("models".to_owned(), Value::Array(models));
    body.insert("account".to_owned(), sdk_account_body(&data.account));
    body.insert("pid".to_owned(), json!(data.pid));
    if let Some(state) = &data.fast_mode_state {
        body.insert("fast_mode_state".to_owned(), json!(state));
    }
    Value::Object(body)
}

/// `AccountInfoSchema` (`coreSchemas.ts:1081-1097`). Every field is optional;
/// `None` is a field legacy leaves `undefined`, which `JSON.stringify` drops.
fn sdk_account_body(account: &crate::auth::SdkAccountInformation) -> Value {
    let mut row = Map::new();
    if let Some(email) = &account.email {
        row.insert("email".to_owned(), json!(email));
    }
    if let Some(organization) = &account.organization {
        row.insert("organization".to_owned(), json!(organization));
    }
    if let Some(subscription) = &account.subscription_type {
        row.insert("subscriptionType".to_owned(), json!(subscription));
    }
    if let Some(token_source) = &account.token_source {
        row.insert("tokenSource".to_owned(), json!(token_source));
    }
    if let Some(api_key_source) = &account.api_key_source {
        row.insert("apiKeySource".to_owned(), json!(api_key_source));
    }
    if let Some(api_provider) = account.api_provider {
        row.insert("apiProvider".to_owned(), json!(api_provider));
    }
    Value::Object(row)
}

// ---------------------------------------------------------------------------
// Headless `initialize.commands` (`print.ts:4454-4460`)
// ---------------------------------------------------------------------------

/// The `commands[]` rows a headless (`-p`) run returns from `initialize`.
///
/// Legacy builds this from the print-mode command catalog, which is exactly
/// [`crate::slash::HEADLESS_SLASH_COMMANDS`] in that order. Four of those
/// names are bundled skills, not built-ins: `getCommands()` merges the bundled
/// registry, so they appear here with `formatDescriptionWithSource`'s
/// ` (bundled)` suffix and their declared `argumentHint`. The built-in
/// `context` row is the non-interactive variant
/// (`src/commands/context/index.ts:10-18`), and `/compact` declares a hint
/// (`src/commands/compact/index.ts:11`). Probed against
/// `.loop/parity-loop/probes/proto/legacy-control-out.jsonl`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn sdk_headless_commands(
    catalog: &[crate::command_registry::DiscoveredCommand],
) -> Vec<SdkCommandInfo> {
    crate::slash::HEADLESS_SLASH_COMMANDS
        .iter()
        .filter_map(|name| headless_sdk_command(name, catalog))
        .collect()
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn headless_sdk_command(
    name: &str,
    catalog: &[crate::command_registry::DiscoveredCommand],
) -> Option<SdkCommandInfo> {
    if let Some(skill) = crate::skills::bundled_skill(name) {
        return Some(SdkCommandInfo {
            name: name.to_owned(),
            description: format!("{} (bundled)", skill.description),
            argument_hint: skill.argument_hint.unwrap_or("").to_owned(),
        });
    }
    let command = catalog.iter().find(|command| command.name == name)?;
    let mut info = SdkCommandInfo::from_discovered(command);
    // Legacy advertises the non-interactive `/context` in a print session.
    if name == "context" {
        info.description = "Show current context usage".to_owned();
    }
    if name == "compact" {
        info.argument_hint = "<optional custom summarization instructions>".to_owned();
    }
    Some(info)
}

/// `modelSupportsAdaptiveThinking` (`src/utils/thinking.ts:113-140`).
///
/// Phase 2: a catalog-known id answers from
/// [`ModelCatalog::lookup_known`](crate::model_catalog::ModelCatalog::lookup_known)
/// (`capabilities.adaptive_thinking`). Only an unknown id falls back to the
/// legacy canonical-name heuristic. That asymmetry is deliberate: the legacy
/// unknown-model default is `true` on the first-party wire, while the
/// catalog's conservative default is `false`, so it cannot be used here.
///
/// The capability override pins are a 3P-only env contract with no Rust
/// equivalent in this build; the canonical-name allowlist and the
/// unknown-model default are the parts the SDK row needs, and they match
/// legacy's first-party/foundry arm (default true) versus Bedrock/Vertex
/// (default false).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn model_supports_adaptive_thinking(model: &str, kind: crate::api::ProviderKind) -> bool {
    if let Some(descriptor) = crate::model_catalog::catalog().lookup_known(model, kind) {
        return descriptor.capabilities.adaptive_thinking;
    }
    legacy_model_supports_adaptive_thinking(model, kind)
}

/// Pre-catalog `modelSupportsAdaptiveThinking`, retained as the unknown-id
/// fallback and the differential-test oracle.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn legacy_model_supports_adaptive_thinking(model: &str, kind: crate::api::ProviderKind) -> bool {
    let canonical = crate::api::canonical_model_name(model);
    if canonical.contains("opus-4-6") || canonical.contains("sonnet-4-6") {
        return true;
    }
    if canonical.contains("opus") || canonical.contains("sonnet") || canonical.contains("haiku") {
        return false;
    }
    !matches!(
        kind,
        crate::api::ProviderKind::Bedrock | crate::api::ProviderKind::Vertex
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    // -- Test transports ----------------------------------------------------

    #[derive(Default)]
    struct MemoryTransport {
        reads: VecDeque<Option<String>>,
        writes: Vec<String>,
        fail_writes: bool,
        closed: bool,
    }

    impl MemoryTransport {
        fn with_input(chunks: &[&str]) -> Self {
            let mut reads = VecDeque::new();
            for chunk in chunks {
                reads.push_back(Some((*chunk).to_string()));
            }
            reads.push_back(None);
            Self {
                reads,
                ..Self::default()
            }
        }

        fn wire(&self) -> String {
            self.writes.iter().map(|line| format!("{line}\n")).collect()
        }
    }

    impl IoTransport for MemoryTransport {
        fn read_line(&mut self) -> io::Result<Option<String>> {
            Ok(self.reads.pop_front().unwrap_or(None))
        }

        fn write_line(&mut self, line: &str) -> io::Result<()> {
            if self.fail_writes {
                return Err(io::Error::other("write failed"));
            }
            self.writes.push(line.to_string());
            Ok(())
        }

        fn close(&mut self) -> io::Result<()> {
            self.closed = true;
            Ok(())
        }
    }

    /// Answers every written `control_request` with a canned response. Used
    /// for the helpers whose request id is generated internally.
    struct AutoReplyTransport {
        reads: VecDeque<Option<String>>,
        writes: Vec<String>,
        reply: Value,
        closed: bool,
    }

    impl AutoReplyTransport {
        fn new(reply: Value) -> Self {
            Self {
                reads: VecDeque::new(),
                writes: Vec::new(),
                reply,
                closed: false,
            }
        }
    }

    impl IoTransport for AutoReplyTransport {
        fn read_line(&mut self) -> io::Result<Option<String>> {
            Ok(self.reads.pop_front().unwrap_or(None))
        }

        fn write_line(&mut self, line: &str) -> io::Result<()> {
            self.writes.push(line.to_string());
            let Ok(frame) = serde_json::from_str::<Value>(line) else {
                return Ok(());
            };
            if frame.get("type").and_then(Value::as_str) != Some("control_request") {
                return Ok(());
            }
            let request_id = frame.get("request_id").cloned().unwrap_or(Value::Null);
            let mut response = self.reply.clone();
            if let Some(inner) = response.get_mut("response").and_then(Value::as_object_mut) {
                inner.insert("request_id".to_string(), request_id);
            }
            self.reads.push_back(Some(format!(
                "{}\n",
                serde_json::to_string(&response).expect("reply serializes")
            )));
            Ok(())
        }

        fn close(&mut self) -> io::Result<()> {
            self.closed = true;
            Ok(())
        }
    }

    // -- Helpers ------------------------------------------------------------

    fn io_with(chunks: &[&str]) -> StructuredIo<MemoryTransport> {
        StructuredIo::new(MemoryTransport::with_input(chunks), false)
    }

    fn user_line(content: &str) -> String {
        format!(
            "{}\n",
            serde_json::to_string(&json!({
                "type": "user",
                "message": {"role": "user", "content": content},
            }))
            .unwrap()
        )
    }

    fn response_line(subtype: &str, request_id: &str, body: Option<Value>) -> String {
        let mut response = Map::new();
        response.insert("subtype".to_string(), json!(subtype));
        response.insert("request_id".to_string(), json!(request_id));
        if let Some(body) = body {
            response.insert("response".to_string(), body);
        }
        format!(
            "{}\n",
            serde_json::to_string(&json!({
                "type": "control_response",
                "response": Value::Object(response),
            }))
            .unwrap()
        )
    }

    fn drain(io: &mut StructuredIo<MemoryTransport>) {
        while io.next_message().expect("no fatal line").is_some() {}
    }

    fn can_use_request(request_id: &'static str, tool_use_id: &str) -> (Value, &'static str) {
        (
            json!({
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": {"command": "ls"},
                "tool_use_id": tool_use_id,
            }),
            request_id,
        )
    }

    fn written_frames(io: &StructuredIo<MemoryTransport>) -> Vec<Value> {
        io.transport
            .writes
            .iter()
            .map(|line| serde_json::from_str(line).expect("written frame is JSON"))
            .collect()
    }

    // -- NDJSON read loop ---------------------------------------------------

    #[test]
    fn ndjson_safe_stringify_escapes_line_separators() {
        let value = json!({ "text": "a\u{2028}b\u{2029}c" });
        let line = ndjson_safe_stringify(&value);
        assert!(line.contains("\\u2028"), "U+2028 must be escaped: {line}");
        assert!(line.contains("\\u2029"), "U+2029 must be escaped: {line}");
        assert!(!line.contains('\u{2028}'));
        assert!(!line.contains('\u{2029}'));
        // The escaped spelling is still the same value.
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), value);
    }

    #[test]
    fn empty_lines_are_skipped() {
        let mut io = io_with(&["\n\n", &user_line("hi")]);
        assert_eq!(io.next_message().unwrap().unwrap()["type"], json!("user"));
        assert_eq!(io.next_message().unwrap(), None);
    }

    #[test]
    fn chunks_are_reassembled_into_lines() {
        let mut io = io_with(&[
            "{\"type\":\"user\",\"mess",
            "age\":{\"role\":\"user\",\"content\":\"split\"}}\n",
        ]);
        let message = io.next_message().unwrap().unwrap();
        assert_eq!(message["message"]["content"], json!("split"));
    }

    #[test]
    fn one_chunk_can_hold_several_lines() {
        let mut io = io_with(&[&format!("{}{}", user_line("one"), user_line("two"))]);
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("one")
        );
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("two")
        );
        assert_eq!(io.next_message().unwrap(), None);
    }

    #[test]
    fn final_unterminated_frame_is_processed_at_eof() {
        let mut io =
            io_with(&["{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"tail\"}}"]);
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("tail")
        );
        assert_eq!(io.next_message().unwrap(), None);
        assert!(io.is_input_closed());
    }

    #[test]
    fn malformed_line_is_fatal_after_earlier_messages() {
        let mut io = io_with(&[&format!("{}{}\n", user_line("first"), "{not json")]);
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("first")
        );
        let error = io.next_message().unwrap_err();
        match error {
            StructuredIoError::Fatal(FatalError::ParseLine { line, .. }) => {
                assert_eq!(line, "{not json")
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn unknown_top_level_type_is_ignored() {
        let mut io = io_with(&["{\"type\":\"bogus\"}\n"]);
        assert_eq!(io.next_message().unwrap(), None);
        assert!(
            io.debug_log()
                .iter()
                .any(|line| line.contains("Ignoring unknown message type: bogus"))
        );
    }

    #[test]
    fn keep_alive_is_ignored() {
        let mut io = io_with(&["{\"type\":\"keep_alive\"}\n"]);
        assert_eq!(io.next_message().unwrap(), None);
    }

    #[test]
    fn update_environment_variables_are_recorded_and_skipped() {
        let mut io = io_with(&[
            "{\"type\":\"update_environment_variables\",\"variables\":{\"A\":\"1\",\"B\":2}}\n",
        ]);
        assert_eq!(io.next_message().unwrap(), None);
        let updates = io.environment_updates();
        assert!(updates.contains(&("A".to_string(), "1".to_string())));
        assert!(updates.contains(&("B".to_string(), "2".to_string())));
    }

    #[test]
    fn update_environment_variables_without_object_is_fatal() {
        let mut io = io_with(&["{\"type\":\"update_environment_variables\"}\n"]);
        assert!(matches!(
            io.next_message().unwrap_err(),
            StructuredIoError::Fatal(FatalError::ParseLine { .. })
        ));
    }

    #[test]
    fn user_assistant_and_system_messages_are_yielded() {
        let mut io = io_with(&[
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\"}}\n",
            "{\"type\":\"system\",\"subtype\":\"init\"}\n",
            &user_line("go"),
        ]);
        assert_eq!(
            io.next_message().unwrap().unwrap()["type"],
            json!("assistant")
        );
        assert_eq!(io.next_message().unwrap().unwrap()["type"], json!("system"));
        assert_eq!(io.next_message().unwrap().unwrap()["type"], json!("user"));
        assert_eq!(io.next_message().unwrap(), None);
    }

    #[test]
    fn user_message_with_wrong_role_is_fatal() {
        let mut io = io_with(&["{\"type\":\"user\",\"message\":{\"role\":\"assistant\"}}\n"]);
        match io.next_message().unwrap_err() {
            StructuredIoError::Fatal(FatalError::ExpectedUserRole { role }) => {
                assert_eq!(role, "assistant")
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn user_message_without_message_object_is_fatal() {
        let mut io = io_with(&["{\"type\":\"user\"}\n"]);
        assert!(matches!(
            io.next_message().unwrap_err(),
            StructuredIoError::Fatal(FatalError::ParseLine { .. })
        ));
    }

    #[test]
    fn control_request_without_request_is_fatal() {
        let mut io = io_with(&["{\"type\":\"control_request\",\"request_id\":\"r1\"}\n"]);
        assert!(matches!(
            io.next_message().unwrap_err(),
            StructuredIoError::Fatal(FatalError::MissingRequest)
        ));
    }

    #[test]
    fn control_request_is_yielded() {
        let mut io = io_with(&[
            "{\"type\":\"control_request\",\"request_id\":\"r1\",\"request\":{\"subtype\":\"interrupt\"}}\n",
        ]);
        let message = io.next_message().unwrap().unwrap();
        assert_eq!(message["type"], json!("control_request"));
        assert_eq!(message["request_id"], json!("r1"));
    }

    #[test]
    fn control_response_without_response_object_is_fatal() {
        let mut io = io_with(&["{\"type\":\"control_response\"}\n"]);
        assert!(matches!(
            io.next_message().unwrap_err(),
            StructuredIoError::Fatal(FatalError::ParseLine { .. })
        ));
    }

    // -- Prepends -----------------------------------------------------------

    #[test]
    fn prepended_message_comes_before_stdin() {
        let mut io = io_with(&[&user_line("stdin")]);
        io.prepend_user_message("prepended");
        let first = io.next_message().unwrap().unwrap();
        assert_eq!(first["message"]["content"], json!("prepended"));
        assert_eq!(first["session_id"], json!(""));
        assert_eq!(first["parent_tool_use_id"], Value::Null);
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("stdin")
        );
    }

    #[test]
    fn prepend_between_messages_in_one_chunk_lands_first() {
        let mut io = io_with(&[&format!("{}{}", user_line("one"), user_line("two"))]);
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("one")
        );
        io.prepend_user_message("mid");
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("mid")
        );
        assert_eq!(
            io.next_message().unwrap().unwrap()["message"]["content"],
            json!("two")
        );
    }

    // -- Correlation --------------------------------------------------------

    #[test]
    fn response_correlates_by_request_id() {
        let mut io = io_with(&[&format!(
            "{}",
            response_line("success", "r1", Some(json!({"mcp_response": {"id": 1}})))
        )]);
        io.send_control_request(
            json!({"subtype": "mcp_message", "server_name": "s", "message": {}}),
            Expectation::McpMessage,
            Some("r1"),
        )
        .unwrap();
        drain(&mut io);
        assert_eq!(
            io.take_resolution("r1"),
            Some(Ok(json!({"mcp_response": {"id": 1}})))
        );
    }

    #[test]
    fn out_of_order_responses_resolve_the_right_requests() {
        let mut io = io_with(&[&format!(
            "{}{}",
            response_line("success", "r2", None),
            response_line("success", "r1", Some(json!({"mcp_response": {"id": 7}}))),
        )]);
        io.send_control_request(
            json!({"subtype": "mcp_message"}),
            Expectation::McpMessage,
            Some("r1"),
        )
        .unwrap();
        io.send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r2"))
            .unwrap();
        drain(&mut io);
        assert_eq!(
            io.take_resolution("r1"),
            Some(Ok(json!({"mcp_response": {"id": 7}})))
        );
        assert_eq!(io.take_resolution("r2"), Some(Ok(json!({}))));
    }

    #[test]
    fn error_response_rejects_the_pending_request() {
        let mut io = io_with(&[&format!(
            "{}",
            response_line("error", "r1", None).replace(
                "\"subtype\":\"error\"",
                "\"subtype\":\"error\",\"error\":\"boom\""
            )
        )]);
        io.send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r1"))
            .unwrap();
        drain(&mut io);
        assert_eq!(
            io.take_resolution("r1"),
            Some(Err(RequestFailure::Rejected("boom".to_string())))
        );
    }

    #[test]
    fn unknown_response_id_calls_unexpected_callback() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut io = io_with(&[&response_line("success", "ghost", None)]);
        let recorded = std::sync::Arc::clone(&seen);
        io.set_unexpected_response_callback(move |message| {
            recorded
                .lock()
                .unwrap()
                .push(message["response"]["request_id"].clone());
        });
        drain(&mut io);
        assert_eq!(*seen.lock().unwrap(), vec![json!("ghost")]);
    }

    #[test]
    fn duplicate_response_for_resolved_tool_use_id_is_ignored() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let duplicate = format!(
            "{}{}",
            response_line(
                "success",
                "r1",
                Some(json!({"behavior": "allow", "updatedInput": {}}))
            ),
            response_line(
                "success",
                "r2",
                Some(json!({"behavior": "allow", "updatedInput": {}, "toolUseID": "tu1"}))
            ),
        );
        let mut io = io_with(&[&duplicate]);
        let recorded = std::sync::Arc::clone(&seen);
        io.set_unexpected_response_callback(move |_| {
            *recorded.lock().unwrap() += 1;
        });
        io.send_control_request(
            json!({"subtype": "can_use_tool", "tool_use_id": "tu1"}),
            Expectation::Permission,
            Some("r1"),
        )
        .unwrap();
        drain(&mut io);
        assert_eq!(
            *seen.lock().unwrap(),
            0,
            "duplicate must not reach the orphan handler"
        );
        assert!(
            io.debug_log()
                .iter()
                .any(|line| line.contains("Ignoring duplicate control_response"))
        );
    }

    #[test]
    fn control_response_replayed_when_enabled() {
        let mut io = StructuredIo::new(
            MemoryTransport::with_input(&[&response_line("success", "r1", None)]),
            true,
        );
        io.send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r1"))
            .unwrap();
        let message = io.next_message().unwrap().unwrap();
        assert_eq!(message["type"], json!("control_response"));
        assert_eq!(io.take_resolution("r1"), Some(Ok(json!({}))));
    }

    #[test]
    fn control_response_not_replayed_by_default() {
        let mut io = io_with(&[&response_line("success", "r1", None)]);
        io.send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r1"))
            .unwrap();
        assert_eq!(io.next_message().unwrap(), None);
    }

    #[test]
    fn error_response_is_not_replayed() {
        let mut io = StructuredIo::new(
            MemoryTransport::with_input(&[&response_line("error", "r1", None)]),
            true,
        );
        io.send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r1"))
            .unwrap();
        // `structuredIO.ts:411-414` returns before the replay branch.
        assert_eq!(io.next_message().unwrap(), None);
        assert!(matches!(
            io.take_resolution("r1"),
            Some(Err(RequestFailure::Rejected(_)))
        ));
    }

    // -- Cancel / EOF / close ----------------------------------------------

    #[test]
    fn cancel_before_response_aborts_and_writes_cancel_frame() {
        let (request, id) = can_use_request("r1", "tu1");
        let mut io = io_with(&[]);
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        io.cancel_request("r1").unwrap();
        assert_eq!(io.take_resolution("r1"), Some(Err(RequestFailure::Aborted)));
        assert!(!io.has_pending("r1"));
        let frames = written_frames(&io);
        assert_eq!(
            frames.last().unwrap()["type"],
            json!("control_cancel_request")
        );
        assert_eq!(frames.last().unwrap()["request_id"], json!("r1"));
    }

    #[test]
    fn late_response_after_cancel_does_not_overwrite_resolution() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let (request, id) = can_use_request("r1", "tu1");
        let mut io = io_with(&[&response_line(
            "success",
            "r1",
            Some(json!({"behavior": "allow", "updatedInput": {}, "toolUseID": "tu1"})),
        )]);
        let recorded = std::sync::Arc::clone(&seen);
        io.set_unexpected_response_callback(move |_| {
            *recorded.lock().unwrap() += 1;
        });
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        io.cancel_request("r1").unwrap();
        drain(&mut io);
        assert_eq!(
            *seen.lock().unwrap(),
            0,
            "late response is orphan-suppressed"
        );
        assert_eq!(
            io.peek_resolution("r1"),
            Some(&Err(RequestFailure::Aborted))
        );
    }

    #[test]
    fn pending_permission_requests_are_listed_and_filtered() {
        let (request, id) = can_use_request("r1", "tu1");
        let mut io = io_with(&[]);
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        io.send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r2"))
            .unwrap();
        let pending = io.get_pending_permission_requests();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["request_id"], json!("r1"));
        assert_eq!(pending[0]["request"]["subtype"], json!("can_use_tool"));
        assert_eq!(io.pending_len(), 2);
    }

    #[test]
    fn eof_rejects_pending_requests() {
        let (request, id) = can_use_request("r1", "tu1");
        let mut io = io_with(&[]);
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        assert_eq!(io.next_message().unwrap(), None);
        assert_eq!(
            io.take_resolution("r1"),
            Some(Err(RequestFailure::StreamClosed(
                CLOSED_MESSAGE.to_string()
            )))
        );
        assert!(io.is_input_closed());
    }

    #[test]
    fn send_request_after_close_fails() {
        let mut io = io_with(&[]);
        assert_eq!(io.next_message().unwrap(), None);
        let error = io
            .send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r1"))
            .unwrap_err();
        assert_eq!(error, RequestError::StreamClosed);
    }

    #[test]
    fn write_error_is_propagated_and_request_not_registered() {
        let mut transport = MemoryTransport::with_input(&[]);
        transport.fail_writes = true;
        let mut io = StructuredIo::new(transport, false);
        let error = io
            .send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r1"))
            .unwrap_err();
        assert!(matches!(error, RequestError::Write(_)));
        assert!(!io.has_pending("r1"));
    }

    #[test]
    fn close_rejects_pending_and_closes_transport() {
        let (request, id) = can_use_request("r1", "tu1");
        let mut io = io_with(&[]);
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        io.close().unwrap();
        assert!(io.transport.closed);
        assert_eq!(
            io.take_resolution("r1"),
            Some(Err(RequestFailure::StreamClosed(
                CLOSED_MESSAGE.to_string()
            )))
        );
    }

    #[test]
    fn inject_control_response_resolves_and_cancels() {
        let (request, id) = can_use_request("r1", "tu1");
        let mut io = io_with(&[]);
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        io.inject_control_response(&json!({
            "type": "control_response",
            "response": {"subtype": "error", "request_id": "r1", "error": "bridge won"},
        }))
        .unwrap();
        assert_eq!(
            io.take_resolution("r1"),
            Some(Err(RequestFailure::Rejected("bridge won".to_string())))
        );
        let frames = written_frames(&io);
        assert_eq!(
            frames.last().unwrap()["type"],
            json!("control_cancel_request")
        );
    }

    // -- Permission plumbing ------------------------------------------------

    #[test]
    fn permission_request_round_trip_allow() {
        let mut io = io_with(&[&response_line(
            "success",
            "r1",
            Some(json!({"behavior": "allow", "updatedInput": {"command": "ls -la"}})),
        )]);
        let request = CanUseToolRequest::new("Bash", json!({"command": "ls"}), "tu1");
        let result = io.request_can_use_tool(&request, Some("r1")).unwrap();
        let PermissionPromptResult::Allow { updated_input, .. } = result else {
            panic!("expected allow");
        };
        assert_eq!(updated_input.get("command"), Some(&json!("ls -la")));
        let frames = written_frames(&io);
        assert_eq!(frames[0]["request"]["subtype"], json!("can_use_tool"));
        assert_eq!(frames[0]["request"]["tool_use_id"], json!("tu1"));
    }

    #[test]
    fn permission_request_round_trip_deny() {
        let mut io = io_with(&[&response_line(
            "success",
            "r1",
            Some(json!({"behavior": "deny", "message": "no", "interrupt": true})),
        )]);
        let request = CanUseToolRequest::new("Bash", json!({}), "tu1");
        let result = io.request_can_use_tool(&request, Some("r1")).unwrap();
        assert_eq!(
            result,
            PermissionPromptResult::Deny {
                message: "no".to_string(),
                interrupt: true,
            }
        );
    }

    #[test]
    fn invalid_permission_response_rejects() {
        let mut io = io_with(&[&response_line(
            "success",
            "r1",
            Some(json!({"behavior": "maybe"})),
        )]);
        let request = CanUseToolRequest::new("Bash", json!({}), "tu1");
        let error = io.request_can_use_tool(&request, Some("r1")).unwrap_err();
        assert!(matches!(error, RequestFailure::InvalidResponse(_)));
    }

    #[test]
    fn on_control_request_sent_fires_only_for_can_use_tool() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut io = io_with(&[]);
        let recorded = std::sync::Arc::clone(&seen);
        io.set_on_control_request_sent(move |frame| {
            recorded
                .lock()
                .unwrap()
                .push(frame["request"]["subtype"].clone());
        });
        io.send_control_request(json!({"subtype": "other"}), Expectation::Any, Some("r1"))
            .unwrap();
        let (request, id) = can_use_request("r2", "tu1");
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![json!("can_use_tool")]);
    }

    #[test]
    fn on_control_request_resolved_fires_for_can_use_tool() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (request, id) = can_use_request("r1", "tu1");
        let mut io = io_with(&[&response_line(
            "success",
            "r1",
            Some(json!({"behavior": "allow", "updatedInput": {}})),
        )]);
        let recorded = std::sync::Arc::clone(&seen);
        io.set_on_control_request_resolved(move |request_id| {
            recorded.lock().unwrap().push(request_id.to_string());
        });
        io.send_control_request(request, Expectation::Permission, Some(id))
            .unwrap();
        drain(&mut io);
        assert_eq!(*seen.lock().unwrap(), vec!["r1".to_string()]);
    }

    #[test]
    fn on_permission_prompt_fires_before_write() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut io = io_with(&[]);
        let recorded = std::sync::Arc::clone(&seen);
        io.set_on_permission_prompt(move |details| {
            recorded.lock().unwrap().push(details.to_value());
        });
        let request = CanUseToolRequest::new("Bash", json!({"command": "ls"}), "tu1");
        io.send_can_use_tool_request(&request, Some("r1")).unwrap();
        let details = seen.lock().unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0]["request_id"], json!("r1"));
        assert_eq!(details[0]["action_description"], json!("Bash"));
    }

    // -- Helpers ------------------------------------------------------------

    #[test]
    fn serialize_decision_reason_matches_the_legacy_switch() {
        // feature('BASH_CLASSIFIER')/feature('TRANSCRIPT_CLASSIFIER') are both
        // build-time false in this tree, so a classifier reason falls through.
        assert_eq!(
            serialize_decision_reason(&json!({"type": "classifier", "reason": "why"})),
            None
        );
        assert_eq!(
            serialize_decision_reason(&json!({"type": "rule", "reason": "why"})),
            None
        );
        assert_eq!(
            serialize_decision_reason(&json!({"type": "hook", "reason": "why"})),
            Some("why".to_string())
        );
        assert_eq!(serialize_decision_reason(&json!({"type": "other"})), None);
        assert_eq!(serialize_decision_reason(&json!({})), None);
    }

    #[test]
    fn resolved_tool_use_ids_are_bounded_and_do_not_reorder() {
        let mut ids = ResolvedToolUseIds::new(2);
        ids.insert("a");
        ids.insert("b");
        ids.insert("b"); // re-add must not move it
        ids.insert("c");
        assert!(!ids.contains("a"), "oldest entry evicted");
        assert!(ids.contains("b"));
        assert!(ids.contains("c"));
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn prepend_after_close_is_not_yielded() {
        let mut io = io_with(&[]);
        assert_eq!(io.next_message().unwrap(), None);
        io.prepend_user_message("late");
        assert_eq!(io.next_message().unwrap(), None);
    }

    #[test]
    fn control_request_with_falsy_request_value_is_fatal() {
        let mut io = io_with(&["{\"type\":\"control_request\",\"request\":false}\n"]);
        assert!(matches!(
            io.next_message().unwrap_err(),
            StructuredIoError::Fatal(FatalError::MissingRequest)
        ));
    }

    // -- Dispatch -----------------------------------------------------------

    #[test]
    fn dispatch_interrupt_calls_callback_and_replies() {
        let called = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let mut io = io_with(&[]);
        let recorded = std::sync::Arc::clone(&called);
        io.set_on_interrupt(move || *recorded.lock().unwrap() += 1);
        let route = io
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "interrupt"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Handled("interrupt"));
        assert_eq!(*called.lock().unwrap(), 1);
        assert!(io.take_interrupted());
        let frames = written_frames(&io);
        assert_eq!(frames[0]["response"]["subtype"], json!("success"));
        assert_eq!(frames[0]["response"]["request_id"], json!("r1"));
    }

    #[test]
    fn dispatch_end_session_sets_flag_and_replies() {
        let mut io = io_with(&[]);
        let route = io
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "end_session"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Handled("end_session"));
        assert!(io.end_session_requested());
        assert_eq!(written_frames(&io).len(), 1);
    }

    #[test]
    fn dispatch_initialize_uses_the_callback_body() {
        let mut io = io_with(&[]);
        io.set_on_initialize(|request| {
            Some(Ok(json!({
                "commands": [],
                "agentProgressSummaries": request.get("agentProgressSummaries").cloned(),
            })))
        });
        let route = io
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "initialize", "agentProgressSummaries": true},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Handled("initialize"));
        let frames = written_frames(&io);
        assert_eq!(frames[0]["response"]["subtype"], json!("success"));
        assert_eq!(
            frames[0]["response"]["response"]["agentProgressSummaries"],
            json!(true)
        );
    }

    // -- SDK initialize response body (`print.ts:4453-4490`) ----------------

    fn discovered(
        name: &str,
        description: &str,
        source: &str,
        kind: crate::commands::CommandType,
    ) -> crate::command_registry::DiscoveredCommand {
        crate::command_registry::DiscoveredCommand {
            name: name.to_owned(),
            aliases: Vec::new(),
            description: description.to_owned(),
            source: source.to_owned(),
            kind,
            availability: crate::command_registry::Availability::Ready,
            argument_hint: None,
        }
    }

    fn picker_option(
        model: Option<&str>,
        label: &str,
        description: &str,
        supported: bool,
        supports_max: bool,
    ) -> crate::tty::model_picker::ModelPickerOption {
        crate::tty::model_picker::ModelPickerOption {
            model: model.map(str::to_owned),
            provider_id: None,
            label: label.to_owned(),
            description: description.to_owned(),
            effort: crate::tty::model_picker::ModelEffort {
                supported,
                supports_max,
                supports_none: false,
                default: crate::tty::model_picker::EffortLevel::High,
            },
        }
    }

    #[test]
    fn sdk_headless_commands_match_the_legacy_probe_rows() {
        // `legacy-control-out.jsonl`: 14 rows in the print-mode order, the four
        // bundled skills first with `(bundled)` and their declared hints.
        use crate::commands::CommandType;
        let catalog = vec![
            discovered(
                "compact",
                "Clear conversation history but keep a summary in context. Optional: /compact [instructions for summarization]",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "context",
                "Visualize current context usage as a colored grid",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "cost",
                "Show the total cost and duration of the current session",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "heapdump",
                "Dump the JS heap to ~/Desktop",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "init",
                "Initialize a new CLAUDE.md file with codebase documentation",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "pr-comments",
                "Get comments from a GitHub pull request",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "release-notes",
                "View release notes",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "review",
                "Review a pull request",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "security-review",
                "Complete a security review of the pending changes on the current branch",
                "builtin",
                CommandType::Local,
            ),
            discovered(
                "insights",
                "Generate a report analyzing your Claude Code sessions",
                "builtin",
                CommandType::Local,
            ),
        ];
        let rows = sdk_headless_commands(&catalog);
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "update-config",
                "debug",
                "simplify",
                "batch",
                "compact",
                "context",
                "cost",
                "heapdump",
                "init",
                "pr-comments",
                "release-notes",
                "review",
                "security-review",
                "insights",
            ],
            "legacy's print-mode initialize order"
        );
        assert!(
            rows[0]
                .description
                .starts_with("Use this skill to configure the Claude Code harness")
        );
        assert!(rows[0].description.ends_with(" (bundled)"));
        assert_eq!(rows[0].argument_hint, "");
        assert_eq!(
            rows[1].description,
            "Enable debug logging for this session and help diagnose issues (bundled)"
        );
        assert_eq!(rows[1].argument_hint, "[issue description]");
        assert_eq!(
            rows[2].description,
            "Review changed code for reuse, quality, and efficiency, then fix any issues found. (bundled)"
        );
        assert_eq!(rows[2].argument_hint, "");
        assert_eq!(
            rows[3].description,
            "Research and plan a large-scale change, then execute it in parallel across 5\u{2013}30 isolated worktree agents that each open a PR. (bundled)"
        );
        assert_eq!(rows[3].argument_hint, "<instruction>");
        assert_eq!(
            rows[4].argument_hint,
            "<optional custom summarization instructions>"
        );
        assert_eq!(rows[5].description, "Show current context usage");
        assert_eq!(
            rows[6].description,
            "Show the total cost and duration of the current session"
        );
    }

    #[test]
    fn adaptive_thinking_prefers_catalog_and_falls_back_for_unknown_ids() {
        use crate::provider_types::ProviderKind;
        let catalog = crate::model_catalog::ModelCatalog::builtin();
        let claude_ids = [
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-opus-4-5",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-3-7-sonnet-20250219",
            "claude-3-5-sonnet-20241022",
            "us.anthropic.claude-opus-4-6-v1:0",
            "claude-sonnet-4-6@20250929",
        ];
        for provider in [
            ProviderKind::Anthropic,
            ProviderKind::Bedrock,
            ProviderKind::Vertex,
        ] {
            for id in claude_ids {
                let descriptor = catalog
                    .lookup_known(id, provider)
                    .unwrap_or_else(|| panic!("{id} must resolve for {provider:?}"));
                let legacy = legacy_model_supports_adaptive_thinking(id, provider);
                assert_eq!(
                    descriptor.capabilities.adaptive_thinking, legacy,
                    "descriptor {id} {provider:?}"
                );
                assert_eq!(
                    model_supports_adaptive_thinking(id, provider),
                    legacy,
                    "{id} {provider:?}"
                );
            }
        }
        for provider in [ProviderKind::OpenAiChat, ProviderKind::OpenAiResponses] {
            for id in ["gpt-4o", "gpt-5.4", "o3", "o1-mini"] {
                let descriptor = catalog.lookup_known(id, provider).unwrap();
                assert_eq!(
                    model_supports_adaptive_thinking(id, provider),
                    legacy_model_supports_adaptive_thinking(id, provider),
                    "{id} {provider:?}"
                );
                assert_eq!(
                    descriptor.capabilities.adaptive_thinking,
                    legacy_model_supports_adaptive_thinking(id, provider),
                    "descriptor {id} {provider:?}"
                );
            }
        }

        // Unknown ids keep the legacy heuristic, not the catalog's conservative
        // default: first-party stays `true`, Bedrock/Vertex is `false`.
        for (id, provider, expected) in [
            ("custom-pinned-model", ProviderKind::Anthropic, true),
            ("custom-pinned-model", ProviderKind::Bedrock, false),
            ("my-opus-4-6-clone", ProviderKind::Anthropic, true),
            ("claude-opus-4-6-preview", ProviderKind::Anthropic, true),
            ("gpt-4o-clone", ProviderKind::OpenAiChat, true),
        ] {
            assert!(
                catalog.lookup_known(id, provider).is_none(),
                "{id} {provider:?} must be unknown"
            );
            assert!(
                !catalog
                    .default_descriptor(provider)
                    .capabilities
                    .adaptive_thinking
            );
            assert_eq!(
                model_supports_adaptive_thinking(id, provider),
                expected,
                "{id} {provider:?}"
            );
        }
    }

    #[test]
    fn adaptive_thinking_matches_legacy_allowlist() {
        use crate::provider_types::ProviderKind;
        assert!(model_supports_adaptive_thinking(
            "claude-sonnet-4-6",
            ProviderKind::Anthropic
        ));
        assert!(model_supports_adaptive_thinking(
            "claude-opus-4-6",
            ProviderKind::Anthropic
        ));
        assert!(!model_supports_adaptive_thinking(
            "claude-haiku-4-5",
            ProviderKind::Anthropic
        ));
        assert!(!model_supports_adaptive_thinking(
            "claude-3-5-sonnet-latest",
            ProviderKind::Anthropic
        ));
        // Unknown model strings default to true on the first-party wire and
        // false on Bedrock/Vertex (`thinking.ts:130-140`).
        assert!(model_supports_adaptive_thinking(
            "custom-pinned-model",
            ProviderKind::Anthropic
        ));
        assert!(!model_supports_adaptive_thinking(
            "custom-pinned-model",
            ProviderKind::Bedrock
        ));
        // A `with_adaptive_thinking` row serializes the key only when true.
        let row = SdkModelInfo::from_picker_option(&picker_option(
            Some("claude-sonnet-4-6"),
            "claude-sonnet-4-6",
            "Anthropic-compatible",
            true,
            false,
        ))
        .with_adaptive_thinking(true);
        let body = sdk_initialize_body(&SdkInitializeData {
            models: vec![row],
            ..Default::default()
        });
        assert_eq!(body["models"][0]["supportsAdaptiveThinking"], json!(true));
    }

    #[test]
    fn sdk_initialize_body_has_exactly_the_schema_keys() {
        use std::collections::BTreeSet;

        let data = SdkInitializeData {
            commands: vec![SdkCommandInfo {
                name: "help".to_owned(),
                description: "Show help and available commands".to_owned(),
                argument_hint: String::new(),
            }],
            agents: vec![SdkAgentInfo {
                name: "Explore".to_owned(),
                description: "Read-only search".to_owned(),
                model: Some("haiku".to_owned()),
            }],
            output_style: "Explanatory".to_owned(),
            available_output_styles: vec!["default".to_owned(), "Explanatory".to_owned()],
            models: vec![SdkModelInfo::from_picker_option(&picker_option(
                None,
                "Default (recommended)",
                "Use the default model",
                true,
                false,
            ))],
            account: crate::auth::SdkAccountInformation {
                token_source: Some("none".to_owned()),
                api_provider: Some("firstParty"),
                ..Default::default()
            },
            pid: 4242,
            fast_mode_state: None,
        };
        let body = sdk_initialize_body(&data);
        let object = body.as_object().expect("body is an object");
        let keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "account",
                "agents",
                "available_output_styles",
                "commands",
                "models",
                "output_style",
                "pid",
            ]),
            "no invented keys and no missing required key"
        );

        let command_keys: BTreeSet<&str> = object["commands"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            command_keys,
            BTreeSet::from(["argumentHint", "description", "name"])
        );
        let agent_keys: BTreeSet<&str> = object["agents"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(agent_keys, BTreeSet::from(["description", "model", "name"]));
        let model_keys: BTreeSet<&str> = object["models"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            model_keys,
            BTreeSet::from([
                "description",
                "displayName",
                "supportedEffortLevels",
                "supportsEffort",
                "value",
            ]),
            "picker rows cannot answer adaptive/fast/auto mode, so those keys stay absent"
        );
        let account_keys: BTreeSet<&str> = object["account"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(account_keys, BTreeSet::from(["apiProvider", "tokenSource"]));
        assert_eq!(object["pid"], json!(4242));
        assert!(object.get("fast_mode_state").is_none());
    }

    #[test]
    fn sdk_command_mapping_follows_format_description_with_source() {
        use crate::commands::CommandType;

        let builtin = SdkCommandInfo::from_discovered(&discovered(
            "help",
            "Show help",
            "builtin",
            CommandType::Local,
        ));
        assert_eq!(builtin.name, "help");
        assert_eq!(builtin.description, "Show help");
        assert_eq!(builtin.argument_hint, "", "legacy's `argumentHint || ''`");

        let plugin = SdkCommandInfo::from_discovered(&discovered(
            "demo:review",
            "Review code",
            "plugin:demo",
            CommandType::Prompt,
        ));
        assert_eq!(plugin.description, "(demo) Review code");

        let unnamed_plugin = SdkCommandInfo::from_discovered(&discovered(
            "x",
            "Do x",
            "plugin:",
            CommandType::Prompt,
        ));
        assert_eq!(unnamed_plugin.description, "Do x (plugin)");

        let mcp = SdkCommandInfo::from_discovered(&discovered(
            "srv:prompt (MCP)",
            "Prompt",
            "mcp",
            CommandType::Prompt,
        ));
        assert_eq!(
            mcp.description, "Prompt",
            "mcp keeps the description verbatim"
        );

        let bundled = SdkCommandInfo::from_discovered(&discovered(
            "x",
            "Do x",
            "bundled",
            CommandType::Prompt,
        ));
        assert_eq!(bundled.description, "Do x (bundled)");

        // A Markdown/skill source is a file path in this catalog; legacy's
        // setting-source suffix cannot be reconstructed, so it is not invented.
        let markdown = SdkCommandInfo::from_discovered(&discovered(
            "x",
            "Do x",
            "C:\\repo\\.claude\\commands\\x.md",
            CommandType::Prompt,
        ));
        assert_eq!(markdown.description, "Do x");
    }

    #[test]
    fn sdk_agent_mapping_normalizes_inherit_model() {
        let mut agent = crate::agents::built_in_agents()
            .into_iter()
            .next()
            .expect("at least one built-in agent");
        let info = SdkAgentInfo::from_definition(&agent);
        assert_eq!(info.name, agent.agent_type);
        assert_eq!(info.description, agent.when_to_use);
        assert_eq!(info.model, agent.model);

        agent.model = Some("inherit".to_owned());
        assert_eq!(
            SdkAgentInfo::from_definition(&agent).model,
            None,
            "'inherit' is an internal sentinel and must become an absent key"
        );
        agent.model = Some("opus".to_owned());
        assert_eq!(
            SdkAgentInfo::from_definition(&agent).model.as_deref(),
            Some("opus")
        );
    }

    #[test]
    fn sdk_model_mapping_uses_picker_effort_caps() {
        let unsupported = SdkModelInfo::from_picker_option(&picker_option(
            None,
            "Default (recommended)",
            "Use the default model",
            false,
            false,
        ));
        assert_eq!(
            unsupported.value, "default",
            "a null picker value is 'default'"
        );
        assert_eq!(unsupported.display_name, "Default (recommended)");
        assert_eq!(unsupported.description, "Use the default model");
        assert!(!unsupported.supports_effort);
        assert_eq!(unsupported.supported_effort_levels, None);

        let no_max = SdkModelInfo::from_picker_option(&picker_option(
            Some("sonnet"),
            "Sonnet",
            "Sonnet 4.6",
            true,
            false,
        ));
        assert_eq!(
            no_max.supported_effort_levels,
            Some(
                ["none", "low", "medium", "high"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            )
        );

        let with_max = SdkModelInfo::from_picker_option(&picker_option(
            Some("opus"),
            "Opus",
            "Opus 4.6",
            true,
            true,
        ));
        assert_eq!(
            with_max.supported_effort_levels,
            Some(
                ["none", "low", "medium", "high", "max"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            )
        );

        let body = sdk_initialize_body(&SdkInitializeData {
            models: vec![unsupported, no_max, with_max],
            ..Default::default()
        });
        let rows = body["models"].as_array().unwrap();
        assert!(rows[0].get("supportsEffort").is_none());
        assert!(rows[0].get("supportedEffortLevels").is_none());
        assert_eq!(rows[1]["supportsEffort"], json!(true));
        assert_eq!(
            rows[1]["supportedEffortLevels"],
            json!(["none", "low", "medium", "high"])
        );
        assert_eq!(
            rows[2]["supportedEffortLevels"],
            json!(["none", "low", "medium", "high", "max"])
        );
        for row in rows {
            for key in [
                "supportsAdaptiveThinking",
                "supportsFastMode",
                "supportsAutoMode",
            ] {
                assert!(
                    row.get(key).is_none(),
                    "the picker row has no {key} fact, so the key must stay absent"
                );
            }
        }
    }

    #[test]
    fn sdk_initialize_empty_and_partial_arms_omit_optional_keys() {
        let body = sdk_initialize_body(&SdkInitializeData::default());
        assert_eq!(body["commands"], json!([]));
        assert_eq!(body["agents"], json!([]));
        assert_eq!(body["models"], json!([]));
        assert_eq!(body["output_style"], json!("default"));
        assert_eq!(body["available_output_styles"], json!([]));
        assert_eq!(body["account"], json!({}));
        assert_eq!(body["pid"], json!(std::process::id()));
        assert!(body.get("fast_mode_state").is_none());

        let partial = sdk_initialize_body(&SdkInitializeData {
            output_style: "Explanatory".to_owned(),
            available_output_styles: vec!["default".to_owned(), "Explanatory".to_owned()],
            fast_mode_state: Some("cooldown".to_owned()),
            account: crate::auth::SdkAccountInformation {
                email: Some("user@example.test".to_owned()),
                api_provider: Some("bedrock"),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(partial["output_style"], json!("Explanatory"));
        assert_eq!(
            partial["available_output_styles"],
            json!(["default", "Explanatory"]),
            "the caller's style list passes through in order"
        );
        assert_eq!(partial["fast_mode_state"], json!("cooldown"));
        assert_eq!(
            partial["account"],
            json!({"email": "user@example.test", "apiProvider": "bedrock"}),
            "unset account fields are absent, not empty strings"
        );
    }

    #[test]
    fn dispatch_initialize_installs_the_full_response_body() {
        let data = SdkInitializeData {
            commands: vec![SdkCommandInfo {
                name: "help".to_owned(),
                description: "Show help".to_owned(),
                argument_hint: String::new(),
            }],
            output_style: "Learning".to_owned(),
            available_output_styles: vec!["default".to_owned(), "Learning".to_owned()],
            pid: 7,
            ..Default::default()
        };
        let expected = sdk_initialize_body(&data);
        let mut io = io_with(&[]);
        io.set_on_initialize(move |_request| Some(Ok(sdk_initialize_body(&data))));
        let route = io
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "initialize"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Handled("initialize"));
        let frames = written_frames(&io);
        assert_eq!(frames[0]["response"]["response"], expected);
        assert_eq!(
            frames[0]["response"]["response"]["output_style"],
            json!("Learning")
        );
    }

    #[test]
    fn dispatch_forwards_consumer_owned_subtypes() {
        let mut io = io_with(&[]);
        let route = io
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "mcp_status"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Forwarded("mcp_status"));
        assert!(
            written_frames(&io).is_empty(),
            "forwarded requests are unanswered"
        );
    }

    #[test]
    fn unknown_control_subtype_replies_with_error() {
        let mut io = io_with(&[]);
        let route = io
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "no_such_subtype"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Unsupported);
        let frames = written_frames(&io);
        assert_eq!(frames[0]["response"]["subtype"], json!("error"));
        assert_eq!(
            frames[0]["response"]["error"],
            json!("Unsupported control request subtype: no_such_subtype")
        );
    }

    // -- Remaining request helpers -----------------------------------------

    #[test]
    fn sandbox_network_access_allow_and_deny() {
        let allow = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "response": {"behavior": "allow", "updatedInput": {}},
            },
        });
        let mut io = StructuredIo::new(AutoReplyTransport::new(allow), false);
        assert!(io.request_sandbox_network_access("example.com", Some("s1")));

        let deny = json!({
            "type": "control_response",
            "response": {"subtype": "error", "error": "blocked"},
        });
        let mut io = StructuredIo::new(AutoReplyTransport::new(deny), false);
        assert!(!io.request_sandbox_network_access("example.com", Some("s2")));
    }

    #[test]
    fn elicitation_success_returns_the_value() {
        let reply = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "response": {"action": "accept", "content": {"name": "x"}},
            },
        });
        let mut io = StructuredIo::new(AutoReplyTransport::new(reply), false);
        let result = io.handle_elicitation("srv", "pick", None, None, None, None);
        assert_eq!(result["action"], json!("accept"));
        assert_eq!(result["content"]["name"], json!("x"));
    }

    #[test]
    fn elicitation_failure_returns_cancel() {
        let reply = json!({
            "type": "control_response",
            "response": {"subtype": "error", "error": "nope"},
        });
        let mut io = StructuredIo::new(AutoReplyTransport::new(reply), false);
        assert_eq!(
            io.handle_elicitation("srv", "pick", None, None, None, None),
            json!({"action": "cancel"})
        );
    }

    #[test]
    fn hook_callback_failure_returns_empty_object() {
        let reply = json!({
            "type": "control_response",
            "response": {"subtype": "error", "error": "nope"},
        });
        let mut io = StructuredIo::new(AutoReplyTransport::new(reply), false);
        assert_eq!(
            io.call_hook_callback("cb", json!({}), Some("tu1"), None),
            json!({})
        );
    }

    #[test]
    fn mcp_message_unwraps_the_response() {
        let reply = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "response": {"mcp_response": {"jsonrpc": "2.0", "id": 1, "result": {}}},
            },
        });
        let mut io = StructuredIo::new(AutoReplyTransport::new(reply), false);
        let result = io
            .send_mcp_message("srv", json!({"jsonrpc": "2.0"}))
            .unwrap();
        assert_eq!(result["id"], json!(1));
    }

    #[test]
    fn base_class_remote_hooks_are_inert() {
        let mut io = io_with(&[]);
        assert!(io.flush_internal_events().is_ok());
        assert_eq!(io.internal_events_pending(), 0);
        assert_eq!(io.restored_worker_state(), None);
    }

    // -- RemoteIO (`src/cli/remoteIO.ts`) -----------------------------------

    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct TestEnv {
        token: Arc<Mutex<Option<String>>>,
        runner_version: Option<String>,
        bridge: bool,
        debug: bool,
        ccr_v2: bool,
        post_ingress: bool,
    }

    impl TestEnv {
        fn with_token(value: Option<&str>) -> Self {
            let env = Self::default();
            env.set_token(value);
            env
        }

        fn set_token(&self, value: Option<&str>) {
            *self.token.lock().unwrap() = value.map(str::to_string);
        }

        fn bridge(mut self) -> Self {
            self.bridge = true;
            self
        }

        fn debug(mut self) -> Self {
            self.debug = true;
            self
        }

        fn ccr_v2(mut self) -> Self {
            self.ccr_v2 = true;
            self
        }

        fn post_ingress(mut self) -> Self {
            self.post_ingress = true;
            self
        }

        fn runner(mut self, version: &str) -> Self {
            self.runner_version = Some(version.to_string());
            self
        }
    }

    impl RemoteIoEnvironment for TestEnv {
        fn session_ingress_token(&self) -> Option<String> {
            self.token.lock().unwrap().clone()
        }
        fn environment_runner_version(&self) -> Option<String> {
            self.runner_version.clone()
        }
        fn environment_kind_is_bridge(&self) -> bool {
            self.bridge
        }
        fn debug_mode(&self) -> bool {
            self.debug
        }
        fn use_ccr_v2(&self) -> bool {
            self.ccr_v2
        }
        fn post_for_session_ingress_v2(&self) -> bool {
            self.post_ingress
        }
    }

    #[derive(Default)]
    struct TestTransportState {
        trace: Rc<RefCell<Vec<String>>>,
        writes: Vec<String>,
        reads: VecDeque<io::Result<Option<String>>>,
        on_data: Option<Box<dyn FnMut(&str) + Send>>,
        on_close: Option<Box<dyn FnMut() + Send>>,
        closed: bool,
        connect_error: Option<String>,
        selection_kind: Option<TransportKind>,
        selection_url: Option<String>,
        selection_headers: Vec<(String, String)>,
        selection_session_id: Option<String>,
    }

    struct RecordingTransport {
        state: Rc<RefCell<TestTransportState>>,
    }

    impl IoTransport for RecordingTransport {
        fn read_line(&mut self) -> io::Result<Option<String>> {
            let mut state = self.state.borrow_mut();
            match state.reads.pop_front() {
                Some(result) => result,
                None => Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "no inbound block",
                )),
            }
        }

        fn write_line(&mut self, line: &str) -> io::Result<()> {
            self.state.borrow_mut().writes.push(line.to_string());
            Ok(())
        }

        fn close(&mut self) -> io::Result<()> {
            self.state.borrow_mut().closed = true;
            Ok(())
        }
    }

    impl RemoteTransport for RecordingTransport {
        fn set_on_data(&mut self, handler: Box<dyn FnMut(&str) + Send>) {
            let mut state = self.state.borrow_mut();
            state.trace.borrow_mut().push("set_on_data".to_string());
            state.on_data = Some(handler);
        }

        fn set_on_close(&mut self, handler: Box<dyn FnMut() + Send>) {
            let mut state = self.state.borrow_mut();
            state.trace.borrow_mut().push("set_on_close".to_string());
            state.on_close = Some(handler);
        }

        fn connect(&mut self) -> io::Result<()> {
            let state = self.state.borrow();
            state.trace.borrow_mut().push("connect".to_string());
            match &state.connect_error {
                Some(error) => Err(io::Error::other(error.clone())),
                None => Ok(()),
            }
        }
    }

    fn emit_data(state: &Rc<RefCell<TestTransportState>>, data: &str) {
        let mut state = state.borrow_mut();
        let handler = state.on_data.as_mut().expect("set_on_data was wired");
        handler(data);
    }

    fn emit_close(state: &Rc<RefCell<TestTransportState>>) {
        let mut state = state.borrow_mut();
        let handler = state.on_close.as_mut().expect("set_on_close was wired");
        handler();
    }

    #[derive(Default)]
    struct MockCcrState {
        trace: Rc<RefCell<Vec<String>>>,
        initialize_result: Option<Result<Option<Value>, CcrInitError>>,
        events: Vec<Value>,
        internal_events: Vec<(String, Value, InternalEventOptions)>,
        deliveries: Vec<(String, DeliveryStatus)>,
        states: Vec<(SessionState, Option<RequiresActionDetails>)>,
        metadata: Vec<Value>,
        flush_calls: usize,
        pending: usize,
        read_foreground_calls: usize,
        read_subagent_calls: usize,
        foreground_events: Option<Vec<Value>>,
        subagent_events: Option<Vec<Value>>,
        closed: bool,
        write_error: Option<String>,
    }

    struct MockCcr {
        state: Rc<RefCell<MockCcrState>>,
    }

    // SAFETY: the fixture never leaves the test thread; `CcrClient: Send` is
    // required by the production `RemoteIo` handle, not exercised here.
    unsafe impl Send for MockCcr {}

    impl CcrClient for MockCcr {
        fn initialize(&mut self) -> Result<Option<Value>, CcrInitError> {
            let state = self.state.borrow_mut();
            state.trace.borrow_mut().push("initialize".to_string());
            state.initialize_result.clone().unwrap_or(Ok(None))
        }

        fn write_event(&mut self, message: &Value) -> Result<(), String> {
            let mut state = self.state.borrow_mut();
            let kind = message
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            state.trace.borrow_mut().push(format!("write_event:{kind}"));
            if let Some(error) = &state.write_error {
                return Err(error.clone());
            }
            state.events.push(message.clone());
            Ok(())
        }

        fn write_internal_event(
            &mut self,
            event_type: &str,
            payload: Value,
            options: InternalEventOptions,
        ) -> Result<(), String> {
            self.state.borrow_mut().internal_events.push((
                event_type.to_string(),
                payload,
                options,
            ));
            Ok(())
        }

        fn flush_internal_events(&mut self) -> Result<(), String> {
            self.state.borrow_mut().flush_calls += 1;
            Ok(())
        }

        fn internal_events_pending(&self) -> usize {
            self.state.borrow().pending
        }

        fn read_internal_events(&mut self) -> Result<Option<Vec<Value>>, String> {
            let mut state = self.state.borrow_mut();
            state.read_foreground_calls += 1;
            Ok(state.foreground_events.clone())
        }

        fn read_subagent_internal_events(&mut self) -> Result<Option<Vec<Value>>, String> {
            let mut state = self.state.borrow_mut();
            state.read_subagent_calls += 1;
            Ok(state.subagent_events.clone())
        }

        fn report_delivery(&mut self, event_id: &str, status: DeliveryStatus) {
            self.state
                .borrow_mut()
                .deliveries
                .push((event_id.to_string(), status));
        }

        fn report_state(&mut self, state: SessionState, details: Option<&RequiresActionDetails>) {
            self.state
                .borrow_mut()
                .states
                .push((state, details.cloned()));
        }

        fn report_metadata(&mut self, metadata: &Value) {
            self.state.borrow_mut().metadata.push(metadata.clone());
        }

        fn close(&mut self) {
            self.state.borrow_mut().closed = true;
        }
    }

    struct TestFactory {
        transport_state: Rc<RefCell<TestTransportState>>,
        ccr_state: Rc<RefCell<MockCcrState>>,
    }

    impl RemoteTransportFactory for TestFactory {
        type Transport = RecordingTransport;

        fn create_transport(
            &mut self,
            selection: &TransportSelection,
        ) -> Result<RecordingTransport, RemoteIoError> {
            let mut state = self.transport_state.borrow_mut();
            state
                .trace
                .borrow_mut()
                .push("create_transport".to_string());
            state.selection_kind = Some(selection.kind());
            state.selection_url = Some(selection.href());
            state.selection_headers = selection.headers().to_vec();
            state.selection_session_id = selection.session_id().map(str::to_string);
            Ok(RecordingTransport {
                state: Rc::clone(&self.transport_state),
            })
        }

        fn create_ccr(
            &mut self,
            _selection: &TransportSelection,
            _transport: &RecordingTransport,
        ) -> Result<Box<dyn CcrClient>, RemoteIoError> {
            self.ccr_state
                .borrow_mut()
                .trace
                .borrow_mut()
                .push("create_ccr".to_string());
            Ok(Box::new(MockCcr {
                state: Rc::clone(&self.ccr_state),
            }))
        }
    }

    struct Harness {
        remote: RemoteIo<RecordingTransport>,
        transport: Rc<RefCell<TestTransportState>>,
        ccr: Rc<RefCell<MockCcrState>>,
        trace: Rc<RefCell<Vec<String>>>,
    }

    fn new_remote_states() -> (
        Rc<RefCell<TestTransportState>>,
        Rc<RefCell<MockCcrState>>,
        Rc<RefCell<Vec<String>>>,
    ) {
        let trace: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let mut transport = TestTransportState::default();
        transport.trace = Rc::clone(&trace);
        let mut ccr = MockCcrState::default();
        ccr.trace = Rc::clone(&trace);
        (
            Rc::new(RefCell::new(transport)),
            Rc::new(RefCell::new(ccr)),
            trace,
        )
    }

    fn build_remote(
        url: &str,
        env: TestEnv,
        poll: &PollIntervalConfig,
        initial: Option<Vec<String>>,
        transport_state: Rc<RefCell<TestTransportState>>,
        ccr_state: Rc<RefCell<MockCcrState>>,
    ) -> Result<RemoteIo<RecordingTransport>, RemoteIoError> {
        let mut factory = TestFactory {
            transport_state: Rc::clone(&transport_state),
            ccr_state: Rc::clone(&ccr_state),
        };
        RemoteIo::new(
            &mut factory,
            url,
            Arc::new(env),
            Some("session-1".to_string()),
            poll,
            initial,
            false,
        )
    }

    fn harness_poll(
        url: &str,
        env: TestEnv,
        poll: PollIntervalConfig,
        initial: Option<Vec<String>>,
    ) -> Harness {
        let (transport, ccr, trace) = new_remote_states();
        let remote = build_remote(
            url,
            env,
            &poll,
            initial,
            Rc::clone(&transport),
            Rc::clone(&ccr),
        )
        .expect("RemoteIo::new succeeds");
        Harness {
            remote,
            transport,
            ccr,
            trace,
        }
    }

    fn harness(url: &str, env: TestEnv) -> Harness {
        harness_poll(url, env, PollIntervalConfig::default(), None)
    }

    fn keepalive_poll(interval_ms: u64) -> PollIntervalConfig {
        let mut config = PollIntervalConfig::default();
        config.session_keepalive_interval_v2_ms = interval_ms;
        config
    }

    fn parse_written(frame: &str) -> Value {
        serde_json::from_str(frame).expect("written frame is JSON")
    }

    // -- RemoteURL / transport selection ------------------------------------

    #[test]
    fn remote_url_parses_scheme_host_port_path_query() {
        let url = RemoteUrl::parse("wss://Example.Test:8443/v1/code/sessions/abc?x=1#frag")
            .expect("url parses");
        assert_eq!(url.scheme(), "wss");
        assert_eq!(url.host(), "example.test");
        assert_eq!(url.port(), Some(8443));
        assert_eq!(url.path(), "/v1/code/sessions/abc");
        assert_eq!(url.query(), Some("x=1"));
        assert_eq!(
            url.href(),
            "wss://example.test:8443/v1/code/sessions/abc?x=1#frag"
        );
    }

    #[test]
    fn remote_url_rejects_invalid_urls() {
        for raw in ["not a url", "://host/x", "wss:///path"] {
            assert!(
                matches!(RemoteUrl::parse(raw), Err(RemoteIoError::InvalidUrl(_))),
                "{raw} must be rejected"
            );
        }
    }

    #[test]
    fn remote_url_errors_and_debug_output_never_echo_credentials() {
        // A malformed authority forces the InvalidUrl arm while the raw input
        // still carries both a query token and URL user-info.
        let raw = "wss://alice:password@:443/session?token=query-secret#fragment-secret";
        let error = RemoteUrl::parse(raw).expect_err("empty host is invalid");
        let rendered = format!("{error} {error:?}");
        for secret in ["alice", "password", "query-secret", "fragment-secret"] {
            assert!(
                !rendered.contains(secret),
                "credential {secret:?} escaped in {rendered}"
            );
        }

        // Debug output on a successfully parsed URL is a diagnostics surface;
        // it must omit the query/fragment while href() keeps them for I/O.
        let url = RemoteUrl::parse("wss://api.example.test/s?token=debug-secret#frag-secret")
            .expect("url parses");
        let debug = format!("{url:?}");
        assert!(!debug.contains("debug-secret"), "{debug}");
        assert!(!debug.contains("frag-secret"), "{debug}");
        assert!(debug.contains("api.example.test"), "{debug}");
        assert!(url.href().contains("token=debug-secret"));
    }

    #[test]
    fn transport_selection_debug_redacts_url_and_header_credentials() {
        let url = RemoteUrl::parse("wss://api.example.test/s?token=url-secret").unwrap();
        let env: Arc<dyn RemoteIoEnvironment> =
            Arc::new(TestEnv::with_token(Some("header-secret")));
        let selection =
            select_transport(&url, env, Some("session-1".to_owned())).expect("websocket selection");
        let debug = format!("{selection:?}");
        assert!(!debug.contains("url-secret"), "{debug}");
        assert!(!debug.contains("header-secret"), "{debug}");
        assert!(debug.contains("api.example.test"), "{debug}");
        assert!(debug.contains("Authorization"), "{debug}");
    }

    #[test]
    fn sse_stream_url_converts_ws_schemes_and_appends_worker_stream() {
        let wss = RemoteUrl::parse("wss://api.example.test/v1/code/sessions/s1").unwrap();
        let sse = wss.sse_stream_url();
        assert_eq!(sse.scheme(), "https");
        assert_eq!(
            sse.href(),
            "https://api.example.test/v1/code/sessions/s1/worker/events/stream"
        );

        let ws = RemoteUrl::parse("ws://api.example.test/sessions/s1/").unwrap();
        let sse = ws.sse_stream_url();
        assert_eq!(sse.scheme(), "http");
        assert_eq!(
            sse.href(),
            "http://api.example.test/sessions/s1/worker/events/stream"
        );

        let with_query = RemoteUrl::parse("wss://h.test/s/1?token=t").unwrap();
        assert_eq!(
            with_query.sse_stream_url().href(),
            "https://h.test/s/1/worker/events/stream?token=t"
        );
    }

    #[test]
    fn select_transport_sse_under_ccr_v2() {
        let url = RemoteUrl::parse("wss://api.example.test/sessions/s1").unwrap();
        let env: Arc<dyn RemoteIoEnvironment> = Arc::new(TestEnv::default().ccr_v2());
        let selection = select_transport(&url, env, Some("s1".to_string())).unwrap();
        assert_eq!(selection.kind(), TransportKind::Sse);
        assert_eq!(
            selection.href(),
            "https://api.example.test/sessions/s1/worker/events/stream"
        );
        assert_eq!(selection.session_id(), Some("s1"));
    }

    #[test]
    fn select_transport_websocket_is_the_default_for_ws_urls() {
        let url = RemoteUrl::parse("wss://api.example.test/s").unwrap();
        let env: Arc<dyn RemoteIoEnvironment> = Arc::new(TestEnv::default());
        let selection = select_transport(&url, env, None).unwrap();
        assert_eq!(selection.kind(), TransportKind::WebSocket);
        assert_eq!(selection.href(), "wss://api.example.test/s");
        assert_eq!(selection.session_id(), None);

        let url = RemoteUrl::parse("ws://api.example.test/s").unwrap();
        let env: Arc<dyn RemoteIoEnvironment> = Arc::new(TestEnv::default());
        assert_eq!(
            select_transport(&url, env, None).unwrap().kind(),
            TransportKind::WebSocket
        );
    }

    #[test]
    fn select_transport_hybrid_when_post_ingress_v2() {
        let url = RemoteUrl::parse("wss://api.example.test/s").unwrap();
        let env: Arc<dyn RemoteIoEnvironment> = Arc::new(TestEnv::default().post_ingress());
        assert_eq!(
            select_transport(&url, env, None).unwrap().kind(),
            TransportKind::Hybrid
        );
    }

    #[test]
    fn select_transport_rejects_http_urls() {
        let url = RemoteUrl::parse("https://api.example.test/s").unwrap();
        let env: Arc<dyn RemoteIoEnvironment> = Arc::new(TestEnv::default());
        let error = select_transport(&url, env, None).unwrap_err();
        assert_eq!(
            error,
            RemoteIoError::UnsupportedProtocol("https:".to_string())
        );
        assert_eq!(error.to_string(), "Unsupported protocol: https:");
    }

    #[test]
    fn select_headers_include_bearer_token_and_runner_version() {
        let url = RemoteUrl::parse("wss://api.example.test/s").unwrap();
        let env = TestEnv::with_token(Some("tok-123")).runner("1.2.3");
        let selection = select_transport(&url, Arc::new(env), None).expect("selection succeeds");
        assert_eq!(selection.header("Authorization"), Some("Bearer tok-123"));
        assert_eq!(selection.header("authorization"), Some("Bearer tok-123"));
        assert_eq!(
            selection.header("x-environment-runner-version"),
            Some("1.2.3")
        );
    }

    #[test]
    fn select_headers_omit_missing_token_and_empty_values() {
        let url = RemoteUrl::parse("wss://api.example.test/s").unwrap();
        let selection = select_transport(&url, Arc::new(TestEnv::with_token(None)), None)
            .expect("selection succeeds");
        assert_eq!(selection.header("Authorization"), None);

        // An empty token is falsy in legacy (`if (sessionToken)`).
        let selection = select_transport(&url, Arc::new(TestEnv::with_token(Some(""))), None)
            .expect("selection succeeds");
        assert_eq!(selection.header("Authorization"), None);
    }

    #[test]
    fn transport_selection_refresh_headers_reads_fresh_token() {
        let url = RemoteUrl::parse("wss://api.example.test/s").unwrap();
        let env = TestEnv::with_token(Some("old-token"));
        let selection =
            select_transport(&url, Arc::new(env.clone()), None).expect("selection succeeds");
        assert_eq!(
            selection.refresh_headers(),
            vec![("Authorization".to_string(), "Bearer old-token".to_string())]
        );

        env.set_token(Some("new-token"));
        assert_eq!(
            selection.refresh_headers(),
            vec![("Authorization".to_string(), "Bearer new-token".to_string())]
        );

        env.set_token(None);
        assert!(selection.refresh_headers().is_empty());
    }

    /// The adapter seam `WebSocketRemoteTransportFactory` now consumes: the
    /// closure must re-read the environment on every call, not replay the
    /// construction-time snapshot.
    #[test]
    fn transport_selection_refresh_source_is_live() {
        let url = RemoteUrl::parse("wss://api.example.test/s").unwrap();
        let env = TestEnv::with_token(Some("old-token"));
        let selection =
            select_transport(&url, Arc::new(env.clone()), None).expect("selection succeeds");
        let refresh = selection.refresh_source();
        assert_eq!(
            refresh(),
            vec![("Authorization".to_string(), "Bearer old-token".to_string())]
        );

        env.set_token(Some("rotated"));
        assert_eq!(
            refresh(),
            vec![("Authorization".to_string(), "Bearer rotated".to_string())]
        );
        // The snapshot the headers were built from stays put.
        assert_eq!(selection.header("Authorization"), Some("Bearer old-token"));
    }

    // -- RemoteIO construction ---------------------------------------------

    /// RemoteIo's `can_use_tool` round-trip must drain the `set_on_data` queue;
    /// the transport itself never serves blocks through `read_line` once the
    /// handler is installed, so a pre-queued response is only visible after a
    /// `WouldBlock` retry.
    #[test]
    fn remote_io_can_use_tool_round_trip_drains_the_inbound_queue() {
        let mut h = harness("ws://example.test/s", TestEnv::with_token(Some("tok")));
        h.transport.borrow_mut().reads.push_back(Ok(Some(format!(
            "{}\n",
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "perm-1",
                    "response": {"behavior": "allow", "updatedInput": {}},
                },
            })
        ))));
        let request = CanUseToolRequest::new("Write", json!({"file_path": "x"}), "toolu-1");
        let answer = h
            .remote
            .request_can_use_tool(&request, Some("perm-1"))
            .expect("the host answered");
        assert_eq!(
            answer,
            PermissionPromptResult::Allow {
                updated_input: Map::new(),
                updated_permissions: None,
            }
        );
        let writes = &h.transport.borrow().writes;
        let frame = parse_written(writes.last().expect("the request was written"));
        assert_eq!(frame["type"], json!("control_request"));
        assert_eq!(frame["request"]["subtype"], json!("can_use_tool"));
        assert_eq!(frame["request"]["tool_name"], json!("Write"));
        assert_eq!(frame["request"]["tool_use_id"], json!("toolu-1"));
    }

    /// `createHookCallback` over the remote transport: the request carries
    /// legacy's `hook_callback` shape and the host's answer is the result; a
    /// closed stream is legacy's `catch` → `{}`.
    #[test]
    fn remote_io_hook_callback_round_trip_returns_the_host_answer() {
        let mut h = harness("ws://example.test/s", TestEnv::with_token(Some("tok")));
        h.transport.borrow_mut().reads.push_back(Ok(Some(format!(
            "{}
",
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "hook-1",
                    "response": {"hookSpecificOutput": {
                        "hookEventName": "WorktreeCreate",
                        "worktreePath": "/w/tree"
                    }},
                },
            })
        ))));
        let answer = h.remote.call_hook_callback(
            "cb-7",
            json!({"hook_event_name": "WorktreeCreate", "name": "x"}),
            None,
            Some("hook-1"),
        );
        assert_eq!(
            answer["hookSpecificOutput"]["worktreePath"],
            json!("/w/tree")
        );
        let writes = &h.transport.borrow().writes;
        let frame = parse_written(writes.last().expect("the request was written"));
        assert_eq!(frame["request"]["subtype"], json!("hook_callback"));
        assert_eq!(frame["request"]["callback_id"], json!("cb-7"));
        assert_eq!(frame["request"]["input"]["name"], json!("x"));
        assert!(frame["request"].get("tool_use_id").is_none());
    }

    #[test]
    fn remote_io_logs_missing_ingress_token() {
        let h = harness("wss://api.example.test/s", TestEnv::default());
        assert!(
            h.remote
                .debug_log()
                .iter()
                .any(|line| line == "[remote-io] No session ingress token available")
        );
    }

    #[test]
    fn remote_io_does_not_log_when_token_present() {
        let h = harness("wss://api.example.test/s", TestEnv::with_token(Some("tok")));
        assert!(
            !h.remote
                .debug_log()
                .iter()
                .any(|line| line == "[remote-io] No session ingress token available")
        );
    }

    #[test]
    fn remote_io_reads_bridge_and_debug_flags() {
        let h = harness(
            "wss://api.example.test/s",
            TestEnv::default().bridge().debug(),
        );
        assert!(h.remote.is_bridge());
        assert!(h.remote.is_debug());
        assert!(!h.remote.has_ccr_client());

        let h = harness("wss://api.example.test/s", TestEnv::default());
        assert!(!h.remote.is_bridge());
        assert!(!h.remote.is_debug());
    }

    #[test]
    fn remote_io_wires_callbacks_and_connects_in_order() {
        let h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        assert_eq!(
            *h.trace.borrow(),
            vec![
                "create_transport",
                "set_on_data",
                "set_on_close",
                "create_ccr",
                "initialize",
                "connect",
            ]
        );

        let h = harness("wss://api.example.test/s", TestEnv::default());
        assert_eq!(
            *h.trace.borrow(),
            vec!["create_transport", "set_on_data", "set_on_close", "connect"]
        );
    }

    #[test]
    fn remote_io_connection_selection_reaches_the_factory() {
        let h = harness(
            "wss://api.example.test/v1/code/sessions/s1",
            TestEnv::with_token(Some("tok")).runner("9.9.9"),
        );
        let transport = h.transport.borrow();
        assert_eq!(transport.selection_kind, Some(TransportKind::WebSocket));
        assert_eq!(
            transport.selection_url.as_deref(),
            Some("wss://api.example.test/v1/code/sessions/s1")
        );
        assert_eq!(
            transport.selection_headers,
            vec![
                ("Authorization".to_string(), "Bearer tok".to_string()),
                (
                    "x-environment-runner-version".to_string(),
                    "9.9.9".to_string()
                ),
            ]
        );
        assert_eq!(transport.selection_session_id.as_deref(), Some("session-1"));
    }

    #[test]
    fn remote_io_connect_failure_is_logged() {
        let (transport_state, ccr_state, _trace) = new_remote_states();
        transport_state.borrow_mut().connect_error = Some("boom".to_string());
        let remote = build_remote(
            "wss://api.example.test/s",
            TestEnv::default(),
            &PollIntervalConfig::default(),
            None,
            Rc::clone(&transport_state),
            ccr_state,
        )
        .expect("constructor succeeds");
        assert!(
            remote
                .debug_log()
                .iter()
                .any(|line| line == "[remote-io] transport connect failed: boom")
        );
    }

    #[test]
    fn ccr_init_success_stores_restored_worker_state() {
        let (transport_state, ccr_state, _trace) = new_remote_states();
        ccr_state.borrow_mut().initialize_result = Some(Ok(Some(json!({"model": "claude-test"}))));
        let remote = build_remote(
            "wss://api.example.test/s",
            TestEnv::default().ccr_v2(),
            &PollIntervalConfig::default(),
            None,
            transport_state,
            ccr_state,
        )
        .expect("constructor succeeds");
        assert!(remote.has_ccr_client());
        assert_eq!(
            remote.restored_worker_state(),
            Some(&json!({"model": "claude-test"}))
        );
    }

    #[test]
    fn ccr_init_failure_reports_diagnostic_and_shutdown() {
        let (transport_state, ccr_state, _trace) = new_remote_states();
        ccr_state.borrow_mut().initialize_result = Some(Err(CcrInitError::new("missing_epoch")));
        let remote = build_remote(
            "wss://api.example.test/s",
            TestEnv::default().ccr_v2(),
            &PollIntervalConfig::default(),
            None,
            transport_state,
            ccr_state,
        )
        .expect("constructor still succeeds");

        assert_eq!(
            remote.effects().diagnostics,
            vec![RemoteIoDiagnostic {
                level: "error",
                event: "cli_worker_lifecycle_init_failed",
                reason: Some("missing_epoch".to_string()),
            }]
        );
        assert!(
            remote.effects().error_log.iter().any(|line| line
                == "CCRClient initialization failed: CCRClient init failed: missing_epoch")
        );
        assert_eq!(
            remote.effects().shutdown_requests,
            vec![ShutdownRequest {
                code: 1,
                reason: "other",
            }]
        );
        assert_eq!(remote.restored_worker_state(), None);
    }

    // -- write routing and echo --------------------------------------------

    #[test]
    fn non_ccr_write_goes_to_transport() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        let message = json!({"type": "assistant", "message": {"role": "assistant"}});
        h.remote.write(&message).unwrap();
        let writes = h.transport.borrow().writes.clone();
        assert_eq!(writes.len(), 1);
        assert_eq!(parse_written(&writes[0]), message);
        assert!(h.ccr.borrow().events.is_empty());
    }

    #[test]
    fn ccr_v2_write_goes_to_ccr_not_transport() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        let message = json!({"type": "assistant", "message": {"role": "assistant"}});
        h.remote.write(&message).unwrap();
        assert_eq!(h.ccr.borrow().events, vec![message]);
        assert!(h.transport.borrow().writes.is_empty());
    }

    #[test]
    fn bridge_echoes_control_request_to_stdout() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().bridge());
        h.remote
            .write(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "can_use_tool"},
            }))
            .unwrap();
        let stdout = h.remote.stdout_writes();
        assert_eq!(stdout.len(), 1);
        assert!(stdout[0].ends_with('\n'));
        assert_eq!(
            parse_written(stdout[0].trim_end()),
            json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "can_use_tool"},
            })
        );
    }

    #[test]
    fn bridge_does_not_echo_other_types_without_debug() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().bridge());
        h.remote.write(&json!({"type": "assistant"})).unwrap();
        assert!(h.remote.stdout_writes().is_empty());
    }

    #[test]
    fn bridge_debug_echoes_every_outbound_type() {
        let mut h = harness(
            "wss://api.example.test/s",
            TestEnv::default().bridge().debug(),
        );
        h.remote.write(&json!({"type": "assistant"})).unwrap();
        h.remote
            .write(&json!({"type": "result", "subtype": "success"}))
            .unwrap();
        let stdout = h.remote.stdout_writes();
        assert_eq!(stdout.len(), 2);
        assert_eq!(
            parse_written(stdout[0].trim_end())["type"],
            json!("assistant")
        );
        assert_eq!(parse_written(stdout[1].trim_end())["type"], json!("result"));
    }

    #[test]
    fn non_bridge_never_echoes_outbound() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().debug());
        h.remote
            .write(&json!({"type": "control_request", "request": {"subtype": "x"}}))
            .unwrap();
        assert!(h.remote.stdout_writes().is_empty());
    }

    #[test]
    fn bridge_debug_echoes_inbound_data_with_newline() {
        let h = harness(
            "wss://api.example.test/s",
            TestEnv::default().bridge().debug(),
        );
        emit_data(&h.transport, "{\"a\":1}");
        emit_data(&h.transport, "line\n");
        assert_eq!(
            h.remote.stdout_writes(),
            vec!["{\"a\":1}\n".to_string(), "line\n".to_string()]
        );
    }

    #[test]
    fn bridge_without_debug_does_not_echo_inbound_data() {
        let h = harness("wss://api.example.test/s", TestEnv::default().bridge());
        emit_data(&h.transport, "{\"a\":1}");
        assert!(h.remote.stdout_writes().is_empty());
    }

    // -- Input stream -------------------------------------------------------

    #[test]
    fn inbound_data_produces_structured_messages() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        emit_data(&h.transport, &user_line("hello"));
        let message = h.remote.next_message().unwrap().expect("a user message");
        assert_eq!(message["type"], json!("user"));
        assert_eq!(message["message"]["content"], json!("hello"));
    }

    #[test]
    fn initial_prompt_chunks_are_normalized_and_fed_first() {
        let first = serde_json::to_string(&json!({
            "type": "user",
            "message": {"role": "user", "content": "first"},
        }))
        .unwrap();
        let second = serde_json::to_string(&json!({
            "type": "user",
            "message": {"role": "user", "content": "second"},
        }))
        .unwrap();
        let mut h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default().bridge().debug(),
            PollIntervalConfig::default(),
            Some(vec![format!("{first}\n"), second]),
        );
        let message = h.remote.next_message().unwrap().expect("first prompt");
        assert_eq!(message["message"]["content"], json!("first"));
        let message = h.remote.next_message().unwrap().expect("second prompt");
        assert_eq!(message["message"]["content"], json!("second"));
        // Initial prompt chunks bypass setOnData, so nothing is echoed.
        assert!(h.remote.stdout_writes().is_empty());
    }

    #[test]
    fn on_close_ends_input_and_rejects_pending() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        h.remote
            .structured()
            .send_control_request(
                json!({"subtype": "hook_callback", "callback_id": "cb"}),
                Expectation::Any,
                Some("r1"),
            )
            .unwrap();
        assert_eq!(h.remote.structured().pending_len(), 1);
        emit_close(&h.transport);
        assert_eq!(h.remote.next_message().unwrap(), None);
        let resolution = h
            .remote
            .structured()
            .take_resolution("r1")
            .expect("pending request resolved");
        assert!(matches!(
            resolution,
            Err(RequestFailure::StreamClosed(message)) if message == CLOSED_MESSAGE
        ));
    }

    // -- CCR delegation -----------------------------------------------------

    #[test]
    fn flush_internal_events_delegates_to_ccr() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        h.remote.flush_internal_events().unwrap();
        assert_eq!(h.ccr.borrow().flush_calls, 1);

        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        assert!(h.remote.flush_internal_events().is_ok());
        h.remote.flush_internal_events().unwrap();
    }

    #[test]
    fn internal_events_pending_delegates_to_ccr() {
        let h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        h.ccr.borrow_mut().pending = 7;
        assert_eq!(h.remote.internal_events_pending(), 7);

        let h = harness("wss://api.example.test/s", TestEnv::default());
        assert_eq!(h.remote.internal_events_pending(), 0);
    }

    #[test]
    fn write_internal_event_uses_registered_writer_and_options() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        h.remote
            .write_internal_event(
                "assistant",
                json!({"uuid": "u1"}),
                InternalEventOptions {
                    is_compaction: true,
                    agent_id: Some("agent-1".to_string()),
                },
            )
            .unwrap();
        assert_eq!(
            h.ccr.borrow().internal_events,
            vec![(
                "assistant".to_string(),
                json!({"uuid": "u1"}),
                InternalEventOptions {
                    is_compaction: true,
                    agent_id: Some("agent-1".to_string()),
                },
            )]
        );

        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        assert_eq!(
            h.remote
                .write_internal_event("assistant", json!({}), InternalEventOptions::default()),
            Err("no CCR client".to_string())
        );
    }

    #[test]
    fn internal_event_readers_delegate_to_ccr() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        {
            let mut state = h.ccr.borrow_mut();
            state.foreground_events = Some(vec![json!({"payload": {"type": "user"}})]);
            state.subagent_events = Some(vec![json!({"agent_id": "a", "payload": {}})]);
        }
        assert_eq!(
            h.remote.read_internal_events().unwrap(),
            Some(vec![json!({"payload": {"type": "user"}})])
        );
        assert_eq!(
            h.remote.read_subagent_internal_events().unwrap(),
            Some(vec![json!({"agent_id": "a", "payload": {}})])
        );
        let state = h.ccr.borrow();
        assert_eq!(state.read_foreground_calls, 1);
        assert_eq!(state.read_subagent_calls, 1);
    }

    // -- Registered listeners ----------------------------------------------

    #[test]
    fn command_lifecycle_started_and_completed_map_to_delivery_status() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        h.remote
            .notify_command_lifecycle("u1", CommandLifecycleState::Started);
        h.remote
            .notify_command_lifecycle("u1", CommandLifecycleState::Completed);
        assert_eq!(
            h.ccr.borrow().deliveries,
            vec![
                ("u1".to_string(), DeliveryStatus::Processing),
                ("u1".to_string(), DeliveryStatus::Processed),
            ]
        );
    }

    #[test]
    fn session_state_listener_reports_state_with_details() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        let details = RequiresActionDetails {
            tool_name: "Bash".to_string(),
            action_description: "Running ls".to_string(),
            tool_use_id: "tu1".to_string(),
            request_id: "r1".to_string(),
            input: json!({"command": "ls"}),
        };
        h.remote
            .notify_session_state_changed(SessionState::RequiresAction, Some(&details));
        h.remote
            .notify_session_state_changed(SessionState::Idle, None);
        assert_eq!(
            h.ccr.borrow().states,
            vec![
                (SessionState::RequiresAction, Some(details)),
                (SessionState::Idle, None),
            ]
        );
    }

    #[test]
    fn session_metadata_listener_reports_metadata() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        h.remote
            .notify_session_metadata_changed(&json!({"model": "claude-test"}));
        h.remote
            .notify_session_metadata_changed(&json!({"pending_action": null}));
        assert_eq!(
            h.ccr.borrow().metadata,
            vec![
                json!({"model": "claude-test"}),
                json!({"pending_action": null}),
            ]
        );
    }

    #[test]
    fn listeners_are_inert_without_ccr() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        assert!(!h.remote.has_ccr_client());
        h.remote
            .notify_command_lifecycle("u1", CommandLifecycleState::Started);
        h.remote
            .notify_session_state_changed(SessionState::Idle, None);
        h.remote
            .notify_session_metadata_changed(&json!({"model": "x"}));
        let ccr = h.ccr.borrow();
        assert!(ccr.deliveries.is_empty());
        assert!(ccr.states.is_empty());
        assert!(ccr.metadata.is_empty());
    }

    // -- Keep-alive ---------------------------------------------------------

    #[test]
    fn keepalive_disabled_outside_bridge_mode() {
        let mut h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default(),
            keepalive_poll(100),
            None,
        );
        assert!(!h.remote.keepalive_active());
        assert!(!h.remote.tick(10_000));
        assert!(h.transport.borrow().writes.is_empty());
    }

    #[test]
    fn keepalive_disabled_when_interval_is_zero() {
        let h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default().bridge(),
            keepalive_poll(0),
            None,
        );
        assert!(!h.remote.keepalive_active());
        assert_eq!(h.remote.keepalive_interval_ms(), 0);
    }

    #[test]
    fn keepalive_fires_at_the_configured_interval() {
        let mut h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default().bridge(),
            keepalive_poll(100),
            None,
        );
        assert!(h.remote.keepalive_active());
        assert_eq!(h.remote.next_keepalive_due_ms(), Some(100));
        assert!(!h.remote.tick(99));
        assert!(h.remote.tick(100));
        assert_eq!(
            parse_written(&h.transport.borrow().writes[0]),
            json!({"type": "keep_alive"})
        );
        assert!(!h.remote.tick(150));
        assert!(h.remote.tick(200));
        assert_eq!(h.transport.borrow().writes.len(), 2);
        assert!(
            h.remote
                .debug_log()
                .iter()
                .any(|line| line == "[remote-io] keep_alive sent")
        );
    }

    #[test]
    fn keepalive_routes_through_ccr_when_present() {
        let mut h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default().bridge().ccr_v2(),
            keepalive_poll(100),
            None,
        );
        assert!(h.remote.tick(100));
        assert_eq!(h.ccr.borrow().events, vec![json!({"type": "keep_alive"})]);
        assert!(h.transport.borrow().writes.is_empty());
    }

    #[test]
    fn keepalive_is_echoed_in_bridge_debug_mode() {
        let mut h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default().bridge().debug(),
            keepalive_poll(100),
            None,
        );
        assert!(h.remote.tick(100));
        let stdout = h.remote.stdout_writes();
        assert_eq!(stdout.len(), 1);
        assert_eq!(
            parse_written(stdout[0].trim_end())["type"],
            json!("keep_alive")
        );
    }

    #[test]
    fn keepalive_write_failure_is_logged() {
        let mut h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default().bridge().ccr_v2(),
            keepalive_poll(100),
            None,
        );
        h.ccr.borrow_mut().write_error = Some("nope".to_string());
        assert!(!h.remote.tick(100));
        assert!(
            h.remote
                .debug_log()
                .iter()
                .any(|line| line == "[remote-io] keep_alive write failed: nope")
        );
    }

    #[test]
    fn close_disables_keepalive_and_closes_transport() {
        let mut h = harness_poll(
            "wss://api.example.test/s",
            TestEnv::default().bridge(),
            keepalive_poll(100),
            None,
        );
        assert!(h.remote.tick(100));
        h.remote.close().unwrap();
        assert!(h.remote.is_closed());
        assert!(!h.remote.keepalive_active());
        assert!(h.transport.borrow().closed);
        assert!(!h.remote.tick(200));
        assert_eq!(h.transport.borrow().writes.len(), 1);
        h.remote.close().unwrap();
    }

    // -- Cleanup registration ----------------------------------------------

    #[test]
    fn cleanup_registration_order_with_and_without_ccr() {
        let h = harness("wss://api.example.test/s", TestEnv::default());
        assert_eq!(h.remote.cleanup_actions(), &[RemoteCleanup::RemoteIoClose]);

        let h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        assert_eq!(
            h.remote.cleanup_actions(),
            &[RemoteCleanup::CcrClose, RemoteCleanup::RemoteIoClose]
        );
    }

    #[test]
    fn run_cleanups_closes_ccr_then_remote_io() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default().ccr_v2());
        h.remote.run_cleanups();
        assert!(h.ccr.borrow().closed);
        assert!(h.transport.borrow().closed);
        assert!(h.remote.cleanup_actions().is_empty());
    }

    // -- Control subtypes ---------------------------------------------------

    #[test]
    fn remote_io_forwards_every_consumer_control_subtype() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        for &subtype in CONSUMER_CONTROL_SUBTYPES {
            let route = h
                .remote
                .dispatch_control_request(&json!({
                    "type": "control_request",
                    "request_id": "r1",
                    "request": {"subtype": subtype},
                }))
                .unwrap();
            assert_eq!(
                route,
                ControlRoute::Forwarded(subtype),
                "subtype {subtype} must be forwarded"
            );
        }
        assert!(h.transport.borrow().writes.is_empty());
    }

    #[test]
    fn remote_io_answers_interrupt_end_session_and_initialize_like_the_base() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default());

        let route = h
            .remote
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "interrupt"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Handled("interrupt"));
        assert!(h.remote.structured().take_interrupted());

        let route = h
            .remote
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r2",
                "request": {"subtype": "end_session"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Handled("end_session"));
        assert!(h.remote.structured().end_session_requested());

        h.remote
            .structured()
            .set_on_initialize(|_| Some(Ok(json!({"commands": []}))));
        let route = h
            .remote
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r3",
                "request": {"subtype": "initialize"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Handled("initialize"));
        let writes = h.transport.borrow().writes.clone();
        assert_eq!(writes.len(), 3);
        assert_eq!(
            parse_written(&writes[2])["response"]["response"],
            json!({"commands": []})
        );
    }

    #[test]
    fn remote_io_has_no_extra_answered_control_subtype() {
        // remoteIO.ts overrides only flushInternalEvents, internalEventsPending,
        // write and close; it adds no dispatch arm. An otherwise-unhandled
        // subtype (not even a consumer one) still gets print.ts's error.
        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        assert_eq!(
            control_disposition("keep_alive"),
            ControlDisposition::Unknown
        );
        let route = h
            .remote
            .dispatch_control_request(&json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "keep_alive"},
            }))
            .unwrap();
        assert_eq!(route, ControlRoute::Unsupported);
        let writes = h.transport.borrow().writes.clone();
        assert_eq!(writes.len(), 1);
        assert_eq!(
            parse_written(&writes[0])["response"]["error"],
            json!("Unsupported control request subtype: keep_alive")
        );
    }

    #[test]
    fn remote_io_drains_deferred_control_requests_in_arrival_order_exactly_once() {
        let mut h = harness("wss://api.example.test/s", TestEnv::default());
        // A blocking wait (`RemoteIo::request_can_use_tool`) parks every frame
        // that is not its own resolution in `deferred`; the parked frames are
        // injected directly here so the drain is isolated from the transport.
        for frame in [
            json!({"type": "assistant", "message": {"role": "assistant", "content": []}}),
            json!({
                "type": "control_request",
                "request_id": "r1",
                "request": {"subtype": "interrupt"},
            }),
            json!({
                "type": "control_request",
                "request_id": "r2",
                "request": {"subtype": "initialize"},
            }),
            json!({
                "type": "control_request",
                "request_id": "r3",
                "request": {"subtype": "end_session"},
            }),
        ] {
            h.remote.structured().deferred.push(frame);
        }

        assert!(h.remote.drain_deferred_control_requests().unwrap());
        let writes = h.transport.borrow().writes.clone();
        assert_eq!(writes.len(), 3, "one answer per parked control request");
        let answered: Vec<Value> = writes.iter().map(|line| parse_written(line)).collect();
        let ids: Vec<&str> = answered
            .iter()
            .map(|frame| frame["response"]["request_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["r1", "r2", "r3"], "arrival order is preserved");
        assert_eq!(answered[0]["response"]["subtype"], json!("success"));
        assert_eq!(
            answered[1]["response"]["response"],
            json!({}),
            "initialize without a handler answers an empty body"
        );
        assert_eq!(answered[2]["response"]["subtype"], json!("success"));
        assert!(h.remote.structured().is_interrupted());
        assert!(h.remote.structured().end_session_requested());

        // `take_deferred` emptied the queue: the same frames are not answered
        // twice, and a non-control frame produces no write.
        assert_eq!(h.remote.structured().deferred_len(), 0);
        assert!(!h.remote.drain_deferred_control_requests().unwrap());
        assert_eq!(h.transport.borrow().writes.len(), 3);
    }
}
