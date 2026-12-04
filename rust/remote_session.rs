//! Remote CCR session port — the four `src/remote/` files that wire the CLI to
//! a remote Claude Code session:
//!
//! - `RemoteSessionManager.ts` (343 L, class at `:95`) — the facade that
//!   subscribes to the session's WebSocket, routes SDK vs control messages,
//!   tracks pending permission requests, and answers them.
//! - `SessionsWebSocket.ts` (404 L, class at `:82`) — the connection state
//!   machine: connect/auth, inbound message parsing, reconnect/backoff,
//!   heartbeat pings, close-code classification.
//! - `sdkMessageAdapter.ts` (302 L) — SDK message → internal REPL message
//!   adaptation, including every user-visible string.
//! - `remotePermissionBridge.ts` (78 L) — the synthetic assistant message and
//!   tool stub used to render a permission prompt that the remote container
//!   initiated.
//!
//! # Seams
//!
//! The two seams below stay injectable for the state-machine tests; the live
//! production implementations are now included too.
//!
//! 1. **Transport** — [`SessionSocket`] (legacy `WebSocketLike`,
//!    `SessionsWebSocket.ts:67-72`: `send`/`close`/`ping`, plus a polled read)
//!    and [`SocketConnector::open`], which receives the exact url and headers
//!    legacy builds. [`TungsteniteConnector`]/[`TungsteniteSessionSocket`] are
//!    the production implementation (TLS-capable `ws://`/`wss://`). Messages
//!    arrive as text and are parsed inside the state machine, exactly where
//!    legacy's `message` listener calls `handleMessage`
//!    (`SessionsWebSocket.ts:141-145`). A caller drives the read half with
//!    [`SessionsWebSocket::poll_socket`].
//! 2. **Scheduler/clock** — [`SessionScheduler`] replaces `setTimeout` /
//!    `setInterval` / `Date.now`. [`SessionsWebSocket::handle_timer`] is the
//!    timer-fired event; tests drive a fake scheduler and never wall-clock
//!    sleep. Every scheduling decision is the same arithmetic as legacy:
//!    reconnect `2000 ms`, 4001 retry `2000 * n ms`, forced reconnect
//!    `500 ms`, heartbeat `30000 ms`.
//!
//! The manager's inbound path is an **inbox feed** ([`RemoteSessionManager::drain_inbound`])
//! because legacy's `connect()` captures `this` in the WS callbacks; a plain
//! Rust struct cannot own a callback that mutably borrows it. The wiring is:
//! WS `on_message` → inbox, and the caller calls
//! [`RemoteSessionManager::poll_inbound`] (poll + drain); dispatch itself is
//! [`RemoteSessionManager::handle_inbound_message`], the exact body of
//! legacy's private `handleMessage`.
//!
//! # Divergences (all disclosed, none behavioural for the ported logic)
//!
//! - `undefined`-valued object properties are omitted here. Legacy's
//!   in-memory objects keep the key with value `undefined`; JSON.stringify
//!   drops it, and nothing in these four files reads key presence.
//! - `JSON.stringify` key order is JS insertion order; serde_json's default
//!   map is sorted. Payloads are compared structurally (order-insensitive).
//! - JS `String(error)` text differs from serde_json's parse-error text; the
//!   prefix (`[SessionsWebSocket] Failed to parse message: `) is identical.
//! - The factory only constructs the WS; `RemoteSessionManager::connect` then
//!   calls [`SessionsWebSocket::connect_blocking`], matching legacy's
//!   `void this.websocket.connect()` (`RemoteSessionManager.ts:140`). The
//!   blocking variant combines the synchronous handshake with the `open`
//!   event because [`SocketConnector::open`] cannot return before the upgrade.
//! - Legacy's `pong` listener only logs (`SessionsWebSocket.ts:161-163`,
//!   `:201-203`); the polled read path returns control frames as
//!   [`SocketPoll::Idle`] without a debug line (it influences no decision).
//! - Bun's proxy agent and mTLS TLS options (`SessionsWebSocket.ts:120-127`,
//!   `:166-171`) are connector configuration; the default
//!   [`TungsteniteConnector`] uses tungstenite's platform TLS and no proxy.
//! - A failed synchronous handshake is reported through
//!   [`SessionsWebSocket::handle_socket_error`] + `handle_close(1006)`, the
//!   same two callbacks legacy receives from the runtime's `error`/`close`
//!   events.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Constants — `SessionsWebSocket.ts:17-36`
// ---------------------------------------------------------------------------

/// `RECONNECT_DELAY_MS` (`SessionsWebSocket.ts:17`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const RECONNECT_DELAY_MS: u64 = 2000;
/// `MAX_RECONNECT_ATTEMPTS` (`SessionsWebSocket.ts:18`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_RECONNECT_ATTEMPTS: u32 = 5;
/// `PING_INTERVAL_MS` (`SessionsWebSocket.ts:19`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PING_INTERVAL_MS: u64 = 30000;
/// `MAX_SESSION_NOT_FOUND_RETRIES` (`SessionsWebSocket.ts:26`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_SESSION_NOT_FOUND_RETRIES: u32 = 3;
/// `PERMANENT_CLOSE_CODES` (`SessionsWebSocket.ts:34-36`) — 4003 unauthorized.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PERMANENT_CLOSE_CODES: &[i32] = &[4003];
/// Legacy's literal forced-reconnect delay (`SessionsWebSocket.ts:402`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const FORCED_RECONNECT_DELAY_MS: u64 = 500;
/// `NO_CONTENT_MESSAGE` (`src/constants/messages.ts:1`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const NO_CONTENT_MESSAGE: &str = "(no content)";

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// JS `String(value)` for the values these files stringify (log labels,
/// `Array.prototype.join`, template interpolation).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::String(s) => s.clone(),
        Value::Number(n) => number_to_js_string(n),
        Value::Array(items) => items.iter().map(join_element).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `Array.prototype.join` renders null/undefined elements as `""`; plain
/// `String(null)` is `"null"`. Both call sites that join are `join(', ')`
/// (`sdkMessageAdapter.ts:58`) and `Array.toString`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn join_element(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        other => js_string(other),
    }
}

/// JS `String(number)` for the interpolation used by tool progress
/// (`sdkMessageAdapter.ts:117`). Integers print without a decimal point
/// (`String(3)` → `"3"`), unlike Rust's `{}` on `3.0`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn js_number_string(value: &Value) -> String {
    match value {
        Value::Number(n) => number_to_js_string(n),
        other => js_string(other),
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn number_to_js_string(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    if let Some(f) = n.as_f64() {
        if f == 0.0 {
            return "0".to_string();
        }
        let text = format!("{f}");
        return text.strip_suffix(".0").map(str::to_string).unwrap_or(text);
    }
    n.to_string()
}

/// `JSON.stringify(value)` (`utils/slowOperations.ts:170`). JS returns
/// `undefined` for values JSON cannot represent; that maps to `"undefined"`
/// in a template literal.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn json_stringify(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "undefined".to_string())
}

/// `new Date().toISOString()` — e.g. `2026-11-04T12:00:00.000Z`.
pub fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

/// `crypto.randomUUID()` (`SessionsWebSocket.ts:349`, `remotePermissionBridge.ts:18`).
pub fn random_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // randomUUID cannot fail; all-zero bytes are still a well-formed v4
        // shape. Only reachable if the OS RNG is unavailable.
        bytes = [0u8; 16];
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

// ---------------------------------------------------------------------------
// Runtime seams
// ---------------------------------------------------------------------------

/// One non-blocking read result from a live [`SessionSocket`]. The default
/// implementation has no read half and always returns [`SocketPoll::Idle`], so
/// the fake sockets the state-machine tests inject are unaffected.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SocketPoll {
    Idle,
    Text(String),
    Closed(i32),
}

/// Legacy `WebSocketLike` (`SessionsWebSocket.ts:67-72`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait SessionSocket {
    fn send(&mut self, data: &str);
    fn close(&mut self);
    /// `ws.ping?.()` — optional in legacy (`SessionsWebSocket.ts:307`).
    fn ping(&mut self) {}
    /// Poll one inbound frame. Legacy registers a `message` listener and lets
    /// the runtime drive it (`SessionsWebSocket.ts:141-145`, `:185-187`); a
    /// synchronous port exposes the same feed as a poll so the orchestrator can
    /// call [`SessionsWebSocket::poll_socket`] from its event loop.
    fn try_recv_text(&mut self) -> SocketPoll {
        SocketPoll::Idle
    }
}

/// The connect request legacy hands to `new WebSocket(url, { headers })`
/// (`SessionsWebSocket.ts:115-118`, `:166-170`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ConnectRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Produces the transport. Called once per connection attempt
/// (`SessionsWebSocket.ts:100-205`). `open` is a synchronous handshake in this
/// port, so a failure is reported to the state machine instead of surfacing as
/// an asynchronous `error` event.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait SocketConnector {
    fn open(&mut self, request: &ConnectRequest) -> Result<Box<dyn SessionSocket>, String>;
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
type WsSocket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>;

/// The live transport: `tungstenite` text frames over `ws://`/`wss://`.
///
/// Legacy built the same connection inline with Bun's `WebSocket` or the `ws`
/// package (`SessionsWebSocket.ts:120-204`). Header auth is identical; proxy
/// and mTLS options stay with the caller's connector configuration.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TungsteniteSessionSocket {
    socket: WsSocket,
}

impl TungsteniteSessionSocket {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn new(socket: WsSocket) -> Self {
        Self { socket }
    }
}

impl SessionSocket for TungsteniteSessionSocket {
    fn send(&mut self, data: &str) {
        let _ = self
            .socket
            .send(tungstenite::Message::Text(data.to_string().into()));
    }

    fn close(&mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
        // Wake a reader blocked on `read()` so a synchronous `close()` cannot
        // hang. The transport also applies a bounded read timeout to the TCP
        // socket underneath TLS.
        match self.socket.get_mut() {
            tungstenite::stream::MaybeTlsStream::Plain(stream) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            tungstenite::stream::MaybeTlsStream::Rustls(stream) => {
                let _ = stream.get_mut().shutdown(std::net::Shutdown::Both);
            }
            _ => {}
        }
    }

    fn ping(&mut self) {
        let _ = self
            .socket
            .send(tungstenite::Message::Ping(Vec::new().into()));
    }

    fn try_recv_text(&mut self) -> SocketPoll {
        match self.socket.read() {
            Ok(tungstenite::Message::Text(text)) => SocketPoll::Text(text.to_string()),
            Ok(tungstenite::Message::Binary(bytes)) => {
                SocketPoll::Text(String::from_utf8_lossy(&bytes).into_owned())
            }
            Ok(tungstenite::Message::Close(frame)) => SocketPoll::Closed(
                frame
                    .map(|frame| i32::from(u16::from(frame.code)))
                    .unwrap_or(1005),
            ),
            Ok(tungstenite::Message::Ping(_))
            | Ok(tungstenite::Message::Pong(_))
            | Ok(tungstenite::Message::Frame(_)) => {
                // tungstenite queues the pong while reading.
                let _ = self.socket.flush();
                SocketPoll::Idle
            }
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                SocketPoll::Idle
            }
            Err(tungstenite::Error::ConnectionClosed) | Err(tungstenite::Error::AlreadyClosed) => {
                SocketPoll::Closed(1006)
            }
            Err(_) => SocketPoll::Closed(1006),
        }
    }
}

/// Default production [`SocketConnector`]: a blocking TLS-capable WebSocket.
/// `poll_timeout_ms` bounds [`TungsteniteSessionSocket::try_recv_text`] on both
/// plaintext and rustls connections by applying the timeout to the underlying
/// TCP stream.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TungsteniteConnector {
    pub poll_timeout_ms: u64,
}

impl TungsteniteConnector {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(poll_timeout_ms: u64) -> Self {
        Self { poll_timeout_ms }
    }
}

impl Default for TungsteniteConnector {
    fn default() -> Self {
        Self::new(250)
    }
}

impl SocketConnector for TungsteniteConnector {
    fn open(&mut self, request: &ConnectRequest) -> Result<Box<dyn SessionSocket>, String> {
        let url = normalize_ws_url(&request.url);
        let uri: tungstenite::http::Uri = url
            .parse()
            .map_err(|error| format!("invalid WebSocket URL {url}: {error}"))?;
        let mut builder = tungstenite::ClientRequestBuilder::new(uri);
        for (key, value) in &request.headers {
            if key.is_empty() || key.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
                return Err(
                    "WebSocket header names and values must not contain newlines".to_string(),
                );
            }
            builder = builder.with_header(key.as_str(), value.as_str());
        }
        let (mut socket, _) = tungstenite::connect(builder).map_err(|error| error.to_string())?;
        let timeout = Some(std::time::Duration::from_millis(
            self.poll_timeout_ms.max(1),
        ));
        match socket.get_mut() {
            tungstenite::stream::MaybeTlsStream::Plain(stream) => {
                let _ = stream.set_read_timeout(timeout);
            }
            tungstenite::stream::MaybeTlsStream::Rustls(stream) => {
                let _ = stream.get_mut().set_read_timeout(timeout);
            }
            _ => {}
        }
        Ok(Box::new(TungsteniteSessionSocket::new(socket)))
    }
}

/// `http://`/`https://` are the scheme `SessionsWebSocket.ts:108-109` derives
/// from `BASE_API_URL` before rewriting `https` to `wss`; tungstenite speaks
/// the `ws`/`wss` scheme, so a loopback or proxy-supplied base URL is converted
/// here rather than changing the legacy-derived URL builder.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn normalize_ws_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if let Some(rest) = url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else {
        url.to_string()
    }
}

/// Clock + timer seam replacing `setTimeout`/`setInterval`/`Date.now`
/// (`SessionsWebSocket.ts:295-313`). `schedule` returns an id `handle_timer`
/// can recognize; `cancel` is `clearTimeout`/`clearInterval`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait SessionScheduler {
    fn now_ms(&mut self) -> u64;
    fn schedule(&mut self, delay_ms: u64) -> u64;
    fn cancel(&mut self, timer_id: u64);
}

/// `randomUUID()` calls (`SessionsWebSocket.ts:349`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait IdGenerator {
    fn new_id(&mut self) -> String;
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RandomIdGenerator;

impl IdGenerator for RandomIdGenerator {
    fn new_id(&mut self) -> String {
        random_uuid_v4()
    }
}

/// `logForDebugging` / `logError` sink. Both are user-visible in CLI logs, so
/// every legacy string is passed through verbatim.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait RemoteLog {
    fn debug(&mut self, message: &str);
    fn error(&mut self, message: &str);
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct NoopLog;

impl RemoteLog for NoopLog {
    fn debug(&mut self, _message: &str) {}
    fn error(&mut self, _message: &str) {}
}

/// `config.getAccessToken()` — read fresh for every connection attempt
/// (`SessionsWebSocket.ts:113-114`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait AccessTokenSource {
    fn access_token(&mut self) -> String;
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct FnTokenSource<F: FnMut() -> String>(pub F);

impl<F: FnMut() -> String> AccessTokenSource for FnTokenSource<F> {
    fn access_token(&mut self) -> String {
        (self.0)()
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub type SharedTokenSource = Rc<RefCell<Box<dyn AccessTokenSource>>>;

/// A cloneable handle so several owners (manager, WS callbacks) can log.
#[derive(Clone)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SharedLog(pub Rc<RefCell<Box<dyn RemoteLog>>>);

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SharedLog {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(log: Box<dyn RemoteLog>) -> Self {
        Self(Rc::new(RefCell::new(log)))
    }
    pub fn debug(&self, message: &str) {
        self.0.borrow_mut().debug(message);
    }
    pub fn error(&self, message: &str) {
        self.0.borrow_mut().error(message);
    }
}

impl RemoteLog for SharedLog {
    fn debug(&mut self, message: &str) {
        self.0.borrow_mut().debug(message);
    }
    fn error(&mut self, message: &str) {
        self.0.borrow_mut().error(message);
    }
}

// ---------------------------------------------------------------------------
// sdkMessageAdapter.ts — SDK message → internal REPL message
// ---------------------------------------------------------------------------

/// `ConvertedMessage` (`sdkMessageAdapter.ts:145-148`).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum ConvertedMessage {
    Message(Value),
    StreamEvent(Value),
    Ignored,
}

/// `ConvertOptions` (`sdkMessageAdapter.ts:150-163`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ConvertOptions {
    pub convert_tool_results: bool,
    pub convert_user_text_messages: bool,
}

/// The deterministic inputs legacy reads inline: `new Date().toISOString()`,
/// `randomUUID()` (via `createUserMessage`), and `logForDebugging`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct AdapterContext<'a> {
    pub now_iso: &'a str,
    pub new_uuid: &'a mut dyn FnMut() -> String,
    pub log: &'a mut dyn RemoteLog,
}

impl<'a> AdapterContext<'a> {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn debug(&mut self, message: &str) {
        self.log.debug(message);
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn insert_if_present(map: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(v) = value {
        map.insert(key.to_string(), v.clone());
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn message_with_uuid_and_timestamp(
    mut map: Map<String, Value>,
    uuid: Option<&Value>,
    now_iso: &str,
) -> Value {
    insert_if_present(&mut map, "uuid", uuid);
    map.insert("timestamp".to_string(), json!(now_iso));
    Value::Object(map)
}

/// `convertAssistantMessage` (`sdkMessageAdapter.ts:31-40`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_assistant_message(msg: &Value, now_iso: &str) -> Value {
    let mut map = Map::new();
    map.insert("type".to_string(), json!("assistant"));
    map.insert(
        "message".to_string(),
        msg.get("message").cloned().unwrap_or(Value::Null),
    );
    insert_if_present(&mut map, "uuid", msg.get("uuid"));
    // `requestId: undefined` is not representable; JSON semantics omit it.
    insert_if_present(&mut map, "error", msg.get("error"));
    message_with_uuid_and_timestamp(map, None, now_iso)
}

/// `convertStreamEvent` (`sdkMessageAdapter.ts:45-50`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_stream_event(msg: &Value) -> Value {
    let mut map = Map::new();
    map.insert("type".to_string(), json!("stream_event"));
    map.insert(
        "event".to_string(),
        msg.get("event").cloned().unwrap_or(Value::Null),
    );
    Value::Object(map)
}

/// `convertResultMessage` (`sdkMessageAdapter.ts:55-69`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_result_message(msg: &Value, now_iso: &str) -> Value {
    let is_error = msg.get("subtype").and_then(Value::as_str) != Some("success");
    let content = if is_error {
        let joined = match msg.get("errors") {
            Some(Value::Array(items)) => items
                .iter()
                .map(join_element)
                .collect::<Vec<_>>()
                .join(", "),
            _ => String::new(),
        };
        if joined.is_empty() {
            "Unknown error".to_string()
        } else {
            joined
        }
    } else {
        "Session completed successfully".to_string()
    };
    let mut map = Map::new();
    map.insert("type".to_string(), json!("system"));
    map.insert("subtype".to_string(), json!("informational"));
    map.insert("content".to_string(), json!(content));
    map.insert(
        "level".to_string(),
        json!(if is_error { "warning" } else { "info" }),
    );
    message_with_uuid_and_timestamp(map, msg.get("uuid"), now_iso)
}

/// `convertInitMessage` (`sdkMessageAdapter.ts:74-83`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_init_message(msg: &Value, now_iso: &str) -> Value {
    let model = msg
        .get("model")
        .map(js_string)
        .unwrap_or_else(|| "undefined".to_string());
    let mut map = Map::new();
    map.insert("type".to_string(), json!("system"));
    map.insert("subtype".to_string(), json!("informational"));
    map.insert(
        "content".to_string(),
        json!(format!("Remote session initialized (model: {model})")),
    );
    map.insert("level".to_string(), json!("info"));
    message_with_uuid_and_timestamp(map, msg.get("uuid"), now_iso)
}

/// `convertStatusMessage` (`sdkMessageAdapter.ts:88-104`). Returns `None` for
/// a falsy `status` (legacy `if (!msg.status) return null`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_status_message(msg: &Value, now_iso: &str) -> Option<Value> {
    let status = match msg.get("status") {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => return None,
    };
    let content = if status == "compacting" {
        "Compacting conversation\u{2026}".to_string()
    } else {
        format!("Status: {status}")
    };
    let mut map = Map::new();
    map.insert("type".to_string(), json!("system"));
    map.insert("subtype".to_string(), json!("informational"));
    map.insert("content".to_string(), json!(content));
    map.insert("level".to_string(), json!("info"));
    Some(message_with_uuid_and_timestamp(
        map,
        msg.get("uuid"),
        now_iso,
    ))
}

/// `convertToolProgressMessage` (`sdkMessageAdapter.ts:111-123`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_tool_progress_message(msg: &Value, now_iso: &str) -> Value {
    let tool_name = msg
        .get("tool_name")
        .map(js_string)
        .unwrap_or_else(|| "undefined".to_string());
    let elapsed = msg
        .get("elapsed_time_seconds")
        .map(js_number_string)
        .unwrap_or_else(|| "undefined".to_string());
    let mut map = Map::new();
    map.insert("type".to_string(), json!("system"));
    map.insert("subtype".to_string(), json!("informational"));
    map.insert(
        "content".to_string(),
        json!(format!("Tool {tool_name} running for {elapsed}s\u{2026}")),
    );
    map.insert("level".to_string(), json!("info"));
    insert_if_present(&mut map, "toolUseID", msg.get("tool_use_id"));
    message_with_uuid_and_timestamp(map, msg.get("uuid"), now_iso)
}

/// `fromSDKCompactMetadata` (`utils/messages/mappers.ts:98-113`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn from_sdk_compact_metadata(meta: &Value) -> Value {
    let mut out = Map::new();
    insert_if_present(&mut out, "trigger", meta.get("trigger"));
    insert_if_present(&mut out, "preTokens", meta.get("pre_tokens"));
    if let Some(seg) = meta.get("preserved_segment").filter(|v| !v.is_null()) {
        out.insert(
            "preservedSegment".to_string(),
            json!({
                "headUuid": seg.get("head_uuid").cloned().unwrap_or(Value::Null),
                "anchorUuid": seg.get("anchor_uuid").cloned().unwrap_or(Value::Null),
                "tailUuid": seg.get("tail_uuid").cloned().unwrap_or(Value::Null),
            }),
        );
    }
    Value::Object(out)
}

/// `convertCompactBoundaryMessage` (`sdkMessageAdapter.ts:128-140`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_compact_boundary_message(msg: &Value, now_iso: &str) -> Value {
    let mut map = Map::new();
    map.insert("type".to_string(), json!("system"));
    map.insert("subtype".to_string(), json!("compact_boundary"));
    map.insert("content".to_string(), json!("Conversation compacted"));
    map.insert("level".to_string(), json!("info"));
    map.insert(
        "compactMetadata".to_string(),
        msg.get("compact_metadata")
            .map(from_sdk_compact_metadata)
            .unwrap_or(Value::Null),
    );
    message_with_uuid_and_timestamp(map, msg.get("uuid"), now_iso)
}

/// `createUserMessage` (`utils/messages.ts:460-520`) as used by the adapter.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn create_user_message(
    content: Value,
    tool_use_result: Option<&Value>,
    uuid: Option<&Value>,
    timestamp: Option<&Value>,
    ctx: &mut AdapterContext<'_>,
) -> Value {
    // `content || NO_CONTENT_MESSAGE` — only `''` and null are falsy here.
    let content = match &content {
        Value::Null => json!(NO_CONTENT_MESSAGE),
        Value::String(s) if s.is_empty() => json!(NO_CONTENT_MESSAGE),
        other => other.clone(),
    };
    // `uuid || randomUUID()` (`src/utils/messages.ts:500`): an empty string is
    // falsy and therefore falls back to a generated id.
    let uuid = match uuid.and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => (ctx.new_uuid)(),
    };
    let timestamp = match timestamp.and_then(Value::as_str) {
        Some(s) => s.to_string(),
        None => ctx.now_iso.to_string(),
    };
    let mut map = Map::new();
    map.insert("type".to_string(), json!("user"));
    map.insert(
        "message".to_string(),
        json!({"role": "user", "content": content}),
    );
    map.insert("uuid".to_string(), json!(uuid));
    map.insert("timestamp".to_string(), json!(timestamp));
    insert_if_present(&mut map, "toolUseResult", tool_use_result);
    Value::Object(map)
}

/// `msg.type === 'user'` arm (`sdkMessageAdapter.ts:176-215`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn convert_user_message(
    msg: &Value,
    opts: ConvertOptions,
    ctx: &mut AdapterContext<'_>,
) -> ConvertedMessage {
    let content = msg.get("message").and_then(|m| m.get("content"));
    let is_tool_result = match content {
        Some(Value::Array(blocks)) => blocks
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")),
        _ => false,
    };
    let converted = if opts.convert_tool_results && is_tool_result {
        true
    } else if opts.convert_user_text_messages && !is_tool_result {
        matches!(content, Some(Value::String(_)) | Some(Value::Array(_)))
    } else {
        false
    };
    if !converted {
        return ConvertedMessage::Ignored;
    }
    let content = content.cloned().unwrap_or(Value::Null);
    ConvertedMessage::Message(create_user_message(
        content,
        msg.get("tool_use_result"),
        msg.get("uuid"),
        msg.get("timestamp"),
        ctx,
    ))
}

/// `convertSDKMessage` (`sdkMessageAdapter.ts:168-278`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn convert_sdk_message(
    msg: &Value,
    opts: ConvertOptions,
    ctx: &mut AdapterContext<'_>,
) -> ConvertedMessage {
    let now = ctx.now_iso.to_string();
    match msg.get("type").and_then(Value::as_str) {
        Some("assistant") => ConvertedMessage::Message(convert_assistant_message(msg, &now)),
        Some("user") => convert_user_message(msg, opts, ctx),
        Some("stream_event") => ConvertedMessage::StreamEvent(convert_stream_event(msg)),
        Some("result") => {
            // Success results are noise in multi-turn sessions
            // (`sdkMessageAdapter.ts:222-226`).
            if msg.get("subtype").and_then(Value::as_str) == Some("success") {
                ConvertedMessage::Ignored
            } else {
                ConvertedMessage::Message(convert_result_message(msg, &now))
            }
        }
        Some("system") => {
            let subtype = msg.get("subtype").and_then(Value::as_str);
            match subtype {
                Some("init") => ConvertedMessage::Message(convert_init_message(msg, &now)),
                Some("status") => match convert_status_message(msg, &now) {
                    Some(message) => ConvertedMessage::Message(message),
                    None => ConvertedMessage::Ignored,
                },
                Some("compact_boundary") => {
                    ConvertedMessage::Message(convert_compact_boundary_message(msg, &now))
                }
                other => {
                    let label = other.unwrap_or("undefined");
                    ctx.debug(&format!(
                        "[sdkMessageAdapter] Ignoring system message subtype: {label}"
                    ));
                    ConvertedMessage::Ignored
                }
            }
        }
        Some("tool_progress") => {
            ConvertedMessage::Message(convert_tool_progress_message(msg, &now))
        }
        Some("auth_status") => {
            ctx.debug("[sdkMessageAdapter] Ignoring auth_status message");
            ConvertedMessage::Ignored
        }
        Some("tool_use_summary") => {
            ctx.debug("[sdkMessageAdapter] Ignoring tool_use_summary message");
            ConvertedMessage::Ignored
        }
        Some("rate_limit_event") => {
            ctx.debug("[sdkMessageAdapter] Ignoring rate_limit_event message");
            ConvertedMessage::Ignored
        }
        other => {
            let label = other.unwrap_or("undefined");
            ctx.debug(&format!(
                "[sdkMessageAdapter] Unknown message type: {label}"
            ));
            ConvertedMessage::Ignored
        }
    }
}

/// Clock/uuid convenience for a production caller. Tests use
/// [`convert_sdk_message`] with fixed inputs instead.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn convert_sdk_message_now(msg: &Value, opts: ConvertOptions) -> ConvertedMessage {
    let mut log = NoopLog;
    let now = now_iso();
    let mut uuid = random_uuid_v4;
    let mut ctx = AdapterContext {
        now_iso: &now,
        new_uuid: &mut uuid,
        log: &mut log,
    };
    convert_sdk_message(msg, opts, &mut ctx)
}

/// `isSessionEndMessage` (`sdkMessageAdapter.ts:283-285`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_session_end_message(msg: &Value) -> bool {
    msg.get("type").and_then(Value::as_str) == Some("result")
}

/// `isSuccessResult` (`sdkMessageAdapter.ts:290-292`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_success_result(msg: &Value) -> bool {
    msg.get("subtype").and_then(Value::as_str) == Some("success")
}

/// `getResultText` (`sdkMessageAdapter.ts:297-302`). Legacy returns the typed
/// `result`; a missing field becomes `None` here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_result_text(msg: &Value) -> Option<String> {
    if is_success_result(msg) {
        msg.get("result")
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// SessionsWebSocket.ts — connection state machine
// ---------------------------------------------------------------------------

/// `WebSocketState` (`SessionsWebSocket.ts:38`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum WebSocketState {
    Connecting,
    Connected,
    Closed,
}

/// Classification of an error the WS layer observes. Legacy has two error
/// sources: the socket `error` event (`SessionsWebSocket.ts:147-151`,
/// `:189-192`) and a JSON parse failure (`:222-228`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SessionSocketErrorKind {
    WebSocket,
    Parse,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SessionSocketError {
    pub kind: SessionSocketErrorKind,
    pub message: String,
}

/// `SessionsWebSocketCallbacks` (`SessionsWebSocket.ts:57-65`).
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SessionsWebSocketCallbacks {
    pub on_message: Option<Box<dyn FnMut(Value)>>,
    pub on_close: Option<Box<dyn FnMut()>>,
    pub on_error: Option<Box<dyn FnMut(SessionSocketError)>>,
    pub on_connected: Option<Box<dyn FnMut()>>,
    pub on_reconnecting: Option<Box<dyn FnMut()>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SessionsWebSocketCallbacks {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn emit_message(&mut self, message: Value) {
        if let Some(cb) = self.on_message.as_mut() {
            cb(message);
        }
    }
    fn emit_close(&mut self) {
        if let Some(cb) = self.on_close.as_mut() {
            cb();
        }
    }
    fn emit_error(&mut self, error: SessionSocketError) {
        if let Some(cb) = self.on_error.as_mut() {
            cb(error);
        }
    }
    fn emit_connected(&mut self) {
        if let Some(cb) = self.on_connected.as_mut() {
            cb();
        }
    }
    fn emit_reconnecting(&mut self) {
        if let Some(cb) = self.on_reconnecting.as_mut() {
            cb();
        }
    }
}

/// Everything [`SessionsWebSocket::new`] needs. The transport pieces are the
/// injected seams; `base_api_url` is `getOauthConfig().BASE_API_URL`
/// (`SessionsWebSocket.ts:108`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SessionsWebSocketConfig {
    pub session_id: String,
    pub org_uuid: String,
    pub token_source: SharedTokenSource,
    pub callbacks: SessionsWebSocketCallbacks,
    pub connector: Box<dyn SocketConnector>,
    pub scheduler: Box<dyn SessionScheduler>,
    pub id_generator: Box<dyn IdGenerator>,
    pub log: Box<dyn RemoteLog>,
    pub base_api_url: String,
}

/// Outcome of `handleClose` (`SessionsWebSocket.ts:234-288`), returned so the
/// state transition is assertable in addition to the callbacks.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum CloseDisposition {
    /// `this.state === 'closed'` early return (`:237-239`).
    AlreadyClosed,
    /// `PERMANENT_CLOSE_CODES` (`:247-253`).
    Permanent { code: i32 },
    /// 4001 within the retry budget (`:258-272`).
    SessionNotFoundRetry { attempt: u32, delay_ms: u64 },
    /// Transient close while connected (`:274-283`).
    Reconnecting { attempt: u32, delay_ms: u64 },
    /// No reconnect; `onClose` fired (`:284-287`).
    Stopped,
}

/// Outcome of one inbound frame (`handleMessage`, `SessionsWebSocket.ts:210-229`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum InboundOutcome {
    Delivered,
    /// Parsed JSON but not an object with a string `type` (`:216-221`).
    Ignored,
    ParseFailed(String),
}

/// Result of one [`SessionsWebSocket::poll_socket`] step.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SessionsPoll {
    /// No frame was ready (or the transport has no read half).
    Idle,
    Inbound(InboundOutcome),
    Closed(CloseDisposition),
}

/// `isSessionsMessage` (`SessionsWebSocket.ts:46-55`): any object with a
/// string `type` is accepted; downstream handlers decide what to do with it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_sessions_message(value: &Value) -> bool {
    value.get("type").is_some_and(|t| t.is_string())
}

/// `getOauthConfig().BASE_API_URL.replace('https://', 'wss://')`
/// (`SessionsWebSocket.ts:108`) — JS `replace` substitutes the first match.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn websocket_base_url(api_base_url: &str) -> String {
    api_base_url.replacen("https://", "wss://", 1)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SessionsWebSocket {
    session_id: String,
    org_uuid: String,
    token_source: SharedTokenSource,
    callbacks: SessionsWebSocketCallbacks,
    connector: Box<dyn SocketConnector>,
    scheduler: Box<dyn SessionScheduler>,
    id_generator: Box<dyn IdGenerator>,
    log: Box<dyn RemoteLog>,
    base_api_url: String,
    ws: Option<Box<dyn SessionSocket>>,
    state: WebSocketState,
    reconnect_attempts: u32,
    session_not_found_retries: u32,
    ping_timer: Option<u64>,
    reconnect_timer: Option<u64>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SessionsWebSocket {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(config: SessionsWebSocketConfig) -> Self {
        Self {
            session_id: config.session_id,
            org_uuid: config.org_uuid,
            token_source: config.token_source,
            callbacks: config.callbacks,
            connector: config.connector,
            scheduler: config.scheduler,
            id_generator: config.id_generator,
            log: config.log,
            base_api_url: config.base_api_url,
            ws: None,
            state: WebSocketState::Closed,
            reconnect_attempts: 0,
            session_not_found_retries: 0,
            ping_timer: None,
            reconnect_timer: None,
        }
    }

    pub fn state(&self) -> WebSocketState {
        self.state
    }

    /// `connect()` (`SessionsWebSocket.ts:100-205`). The socket is returned
    /// by the connector in the `connecting` state; [`handle_open`] is the
    /// `open` event that promotes it to `connected`.
    ///
    /// [`handle_open`]: SessionsWebSocket::handle_open
    pub fn connect(&mut self) {
        if self.state == WebSocketState::Connecting {
            self.log.debug("[SessionsWebSocket] Already connecting");
            return;
        }
        if let Some(timer_id) = self.reconnect_timer.take() {
            self.scheduler.cancel(timer_id);
        }
        self.state = WebSocketState::Connecting;

        let base_url = websocket_base_url(&self.base_api_url);
        let url = format!(
            "{base_url}/v1/sessions/ws/{}/subscribe?organization_uuid={}",
            self.session_id, self.org_uuid
        );
        self.log
            .debug(&format!("[SessionsWebSocket] Connecting to {url}"));

        // A fresh token for every connection attempt (`:113-114`).
        let access_token = self.token_source.borrow_mut().access_token();
        let headers = vec![
            (
                "Authorization".to_string(),
                format!("Bearer {access_token}"),
            ),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ];
        let request = ConnectRequest { url, headers };
        match self.connector.open(&request) {
            Ok(socket) => self.ws = Some(socket),
            Err(error) => {
                // Legacy's socket emits `error` and then `close` (1006) when a
                // connection attempt fails; a synchronous connector reports it
                // directly. The state machine is left closed and `onClose`
                // fires because the previous state was `connecting` — the exact
                // result of `handleClose` for a failed initial connect.
                self.handle_socket_error(&error);
                self.handle_close(1006);
            }
        }
    }

    /// `connect()` plus the synchronous `open` event. Legacy constructed the
    /// socket and its runtime fired `open` later (`SessionsWebSocket.ts:100-139`);
    /// here [`SocketConnector::open`] completes the handshake before returning,
    /// so the caller can promote the state in the same step. Returns whether a
    /// socket was opened and the state machine is now `connected`.
    pub fn connect_blocking(&mut self) -> bool {
        self.connect();
        if self.ws.is_some() && self.state == WebSocketState::Connecting {
            self.handle_open();
            true
        } else {
            false
        }
    }

    /// The `open` event (`SessionsWebSocket.ts:130-139`, `:173-183`): auth is
    /// carried by headers, so the connection is immediately usable.
    pub fn handle_open(&mut self) {
        self.log
            .debug("[SessionsWebSocket] Connection opened, authenticated via headers");
        self.state = WebSocketState::Connected;
        self.reconnect_attempts = 0;
        self.session_not_found_retries = 0;
        self.start_ping_interval();
        self.callbacks.emit_connected();
    }

    /// `handleMessage` (`SessionsWebSocket.ts:210-229`).
    pub fn handle_inbound_text(&mut self, data: &str) -> InboundOutcome {
        match serde_json::from_str::<Value>(data) {
            Ok(message) => {
                if is_sessions_message(&message) {
                    self.callbacks.emit_message(message);
                    InboundOutcome::Delivered
                } else {
                    let label = match message.get("type") {
                        Some(t) => js_string(t),
                        None => "unknown".to_string(),
                    };
                    self.log.debug(&format!(
                        "[SessionsWebSocket] Ignoring message type: {label}"
                    ));
                    InboundOutcome::Ignored
                }
            }
            Err(error) => {
                let message = format!("[SessionsWebSocket] Failed to parse message: {error}");
                self.log.error(&message);
                InboundOutcome::ParseFailed(message)
            }
        }
    }

    /// Drive one inbound frame from a live [`SessionSocket`]. The poll is
    /// non-blocking for the plaintext [`TungsteniteConnector`] (its read
    /// timeout bounds the wait); transports without a read half return
    /// [`SessionsPoll::Idle`] and are fed through
    /// [`handle_inbound_text`](Self::handle_inbound_text) instead.
    pub fn poll_socket(&mut self) -> SessionsPoll {
        let poll = match self.ws.as_mut() {
            Some(ws) => ws.try_recv_text(),
            None => SocketPoll::Idle,
        };
        match poll {
            SocketPoll::Text(text) => SessionsPoll::Inbound(self.handle_inbound_text(&text)),
            SocketPoll::Closed(code) => SessionsPoll::Closed(self.handle_close(code)),
            SocketPoll::Idle => SessionsPoll::Idle,
        }
    }

    /// The socket `error` event (`SessionsWebSocket.ts:147-151`, `:189-192`).
    /// Legacy (Bun branch) fabricates `[SessionsWebSocket] WebSocket error`;
    /// the Node branch logs the underlying message and forwards the error
    /// object. Both are one classified callback here.
    pub fn handle_socket_error(&mut self, message: &str) {
        self.log
            .error(&format!("[SessionsWebSocket] Error: {message}"));
        self.callbacks.emit_error(SessionSocketError {
            kind: SessionSocketErrorKind::WebSocket,
            message: message.to_string(),
        });
    }

    /// `handleClose` (`SessionsWebSocket.ts:234-288`).
    pub fn handle_close(&mut self, close_code: i32) -> CloseDisposition {
        self.stop_ping_interval();

        if self.state == WebSocketState::Closed {
            return CloseDisposition::AlreadyClosed;
        }

        self.ws = None;
        let previous_state = self.state;
        self.state = WebSocketState::Closed;

        if PERMANENT_CLOSE_CODES.contains(&close_code) {
            self.log.debug(&format!(
                "[SessionsWebSocket] Permanent close code {close_code}, not reconnecting"
            ));
            self.callbacks.emit_close();
            return CloseDisposition::Permanent { code: close_code };
        }

        if close_code == 4001 {
            self.session_not_found_retries += 1;
            if self.session_not_found_retries > MAX_SESSION_NOT_FOUND_RETRIES {
                self.log.debug(&format!(
                    "[SessionsWebSocket] 4001 retry budget exhausted ({MAX_SESSION_NOT_FOUND_RETRIES}), not reconnecting"
                ));
                self.callbacks.emit_close();
                return CloseDisposition::Stopped;
            }
            let attempt = self.session_not_found_retries;
            let delay = RECONNECT_DELAY_MS * attempt as u64;
            self.schedule_reconnect(
                delay,
                format!("4001 attempt {attempt}/{MAX_SESSION_NOT_FOUND_RETRIES}"),
            );
            return CloseDisposition::SessionNotFoundRetry {
                attempt,
                delay_ms: delay,
            };
        }

        if previous_state == WebSocketState::Connected
            && self.reconnect_attempts < MAX_RECONNECT_ATTEMPTS
        {
            self.reconnect_attempts += 1;
            let attempt = self.reconnect_attempts;
            self.schedule_reconnect(
                RECONNECT_DELAY_MS,
                format!("attempt {attempt}/{MAX_RECONNECT_ATTEMPTS}"),
            );
            CloseDisposition::Reconnecting {
                attempt,
                delay_ms: RECONNECT_DELAY_MS,
            }
        } else {
            self.log.debug("[SessionsWebSocket] Not reconnecting");
            self.callbacks.emit_close();
            CloseDisposition::Stopped
        }
    }

    /// `scheduleReconnect` (`SessionsWebSocket.ts:290-299`).
    fn schedule_reconnect(&mut self, delay: u64, label: String) {
        self.callbacks.emit_reconnecting();
        self.log.debug(&format!(
            "[SessionsWebSocket] Scheduling reconnect ({label}) in {delay}ms"
        ));
        self.reconnect_timer = Some(self.scheduler.schedule(delay));
    }

    /// The timer-fired event for both `setTimeout`s and the heartbeat
    /// `setInterval` (`SessionsWebSocket.ts:295-298`, `:304-312`). Returns
    /// whether `timer_id` belonged to this socket.
    pub fn handle_timer(&mut self, timer_id: u64) -> bool {
        if self.reconnect_timer == Some(timer_id) {
            self.reconnect_timer = None;
            // Legacy's timer calls `connect()` and the runtime later fires
            // `open`; the synchronous connector completes the handshake inside
            // `open`, so promote the state in the same step.
            self.connect_blocking();
            return true;
        }
        if self.ping_timer == Some(timer_id) {
            if self.ws.is_some() && self.state == WebSocketState::Connected {
                if let Some(ws) = self.ws.as_mut() {
                    ws.ping();
                }
            }
            // setInterval keeps firing regardless of state until stopped.
            self.ping_timer = Some(self.scheduler.schedule(PING_INTERVAL_MS));
            return true;
        }
        false
    }

    /// `startPingInterval` (`SessionsWebSocket.ts:301-313`).
    fn start_ping_interval(&mut self) {
        self.stop_ping_interval();
        self.ping_timer = Some(self.scheduler.schedule(PING_INTERVAL_MS));
    }

    /// `stopPingInterval` (`SessionsWebSocket.ts:318-323`).
    fn stop_ping_interval(&mut self) {
        if let Some(timer_id) = self.ping_timer.take() {
            self.scheduler.cancel(timer_id);
        }
    }

    /// `sendControlResponse` (`SessionsWebSocket.ts:328-336`).
    pub fn send_control_response(&mut self, response: &Value) -> bool {
        if self.ws.is_none() || self.state != WebSocketState::Connected {
            self.log
                .error("[SessionsWebSocket] Cannot send: not connected");
            return false;
        }
        self.log
            .debug("[SessionsWebSocket] Sending control response");
        if let Some(ws) = self.ws.as_mut() {
            ws.send(&json_stringify(response));
        }
        true
    }

    /// `sendControlRequest` (`SessionsWebSocket.ts:341-357`).
    pub fn send_control_request(&mut self, request: &Value) -> bool {
        if self.ws.is_none() || self.state != WebSocketState::Connected {
            self.log
                .error("[SessionsWebSocket] Cannot send: not connected");
            return false;
        }
        let subtype = request
            .get("subtype")
            .map(js_string)
            .unwrap_or_else(|| "undefined".to_string());
        let control_request = json!({
            "type": "control_request",
            "request_id": self.id_generator.new_id(),
            "request": request.clone(),
        });
        self.log.debug(&format!(
            "[SessionsWebSocket] Sending control request: {subtype}"
        ));
        if let Some(ws) = self.ws.as_mut() {
            ws.send(&json_stringify(&control_request));
        }
        true
    }

    /// `isConnected` (`SessionsWebSocket.ts:362-364`).
    pub fn is_connected(&self) -> bool {
        self.state == WebSocketState::Connected
    }

    /// `close()` (`SessionsWebSocket.ts:369-387`).
    pub fn close(&mut self) {
        self.log.debug("[SessionsWebSocket] Closing connection");
        self.state = WebSocketState::Closed;
        self.stop_ping_interval();
        if let Some(timer_id) = self.reconnect_timer.take() {
            self.scheduler.cancel(timer_id);
        }
        if let Some(mut ws) = self.ws.take() {
            ws.close();
        }
    }

    /// `reconnect()` (`SessionsWebSocket.ts:393-403`).
    pub fn reconnect(&mut self) {
        self.log.debug("[SessionsWebSocket] Force reconnecting");
        self.reconnect_attempts = 0;
        self.session_not_found_retries = 0;
        self.close();
        self.reconnect_timer = Some(self.scheduler.schedule(FORCED_RECONNECT_DELAY_MS));
    }
}

impl Drop for SessionsWebSocket {
    fn drop(&mut self) {
        self.close();
    }
}

// ---------------------------------------------------------------------------
// RemoteSessionManager.ts — facade over the socket
// ---------------------------------------------------------------------------

/// `RemotePermissionResponse` (`RemoteSessionManager.ts:40-48`).
#[derive(Clone, Debug, PartialEq)]
pub enum RemotePermissionResponse {
    Allow { updated_input: Value },
    Deny { message: String },
}

impl RemotePermissionResponse {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn behavior(&self) -> &'static str {
        match self {
            RemotePermissionResponse::Allow { .. } => "allow",
            RemotePermissionResponse::Deny { .. } => "deny",
        }
    }
}

/// `RemoteSessionConfig` (`RemoteSessionManager.ts:50-62`). The access-token
/// closure lives on [`RemoteSessionManagerDeps`] so the WS and the manager can
/// share one source.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RemoteSessionConfig {
    pub session_id: String,
    pub org_uuid: String,
    pub has_initial_prompt: bool,
    pub viewer_only: bool,
}

/// `createRemoteSessionConfig` (`RemoteSessionManager.ts:329-343`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_remote_session_config(
    session_id: impl Into<String>,
    org_uuid: impl Into<String>,
    has_initial_prompt: bool,
    viewer_only: bool,
) -> RemoteSessionConfig {
    RemoteSessionConfig {
        session_id: session_id.into(),
        org_uuid: org_uuid.into(),
        has_initial_prompt,
        viewer_only,
    }
}

/// `RemoteSessionCallbacks` (`RemoteSessionManager.ts:64-85`).
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RemoteSessionCallbacks {
    pub on_message: Option<Box<dyn FnMut(Value)>>,
    pub on_permission_request: Option<Box<dyn FnMut(Value, &str)>>,
    pub on_permission_cancelled: Option<Box<dyn FnMut(&str, Option<&str>)>>,
    pub on_connected: Option<Box<dyn FnMut()>>,
    pub on_disconnected: Option<Box<dyn FnMut()>>,
    pub on_reconnecting: Option<Box<dyn FnMut()>>,
    pub on_error: Option<Box<dyn FnMut(SessionSocketError)>>,
}

/// `RemoteMessageContent` (`utils/teleport/api.ts:349-351`).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum RemoteMessageContent {
    Text(String),
    Blocks(Vec<Value>),
}

impl RemoteMessageContent {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_value(&self) -> Value {
        match self {
            RemoteMessageContent::Text(text) => json!(text),
            RemoteMessageContent::Blocks(blocks) => Value::Array(blocks.clone()),
        }
    }
}

/// `sendEventToRemoteSession` (`utils/teleport/api.ts:361`), async in legacy.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait RemoteEventSender {
    fn send_event(
        &mut self,
        session_id: &str,
        content: &RemoteMessageContent,
        uuid: Option<&str>,
    ) -> bool;
}

/// The WS transport factory. Legacy's `connect()` did
/// `new SessionsWebSocket(...)` then `void this.websocket.connect()`; the
/// factory owns both halves so the manager stays transport-free.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SessionsWebSocketFactoryConfig {
    pub session_id: String,
    pub org_uuid: String,
    pub token_source: SharedTokenSource,
    pub callbacks: SessionsWebSocketCallbacks,
    pub log: Box<dyn RemoteLog>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait SessionsWebSocketFactory {
    fn create(&mut self, config: SessionsWebSocketFactoryConfig) -> SessionsWebSocket;
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RemoteSessionManagerDeps {
    pub token_source: SharedTokenSource,
    pub ws_factory: Box<dyn SessionsWebSocketFactory>,
    pub event_sender: Box<dyn RemoteEventSender>,
    pub log: Box<dyn RemoteLog>,
}

/// `RemoteSessionManager` (`RemoteSessionManager.ts:95-324`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RemoteSessionManager {
    config: RemoteSessionConfig,
    callbacks: Rc<RefCell<RemoteSessionCallbacks>>,
    token_source: SharedTokenSource,
    ws_factory: Box<dyn SessionsWebSocketFactory>,
    event_sender: Box<dyn RemoteEventSender>,
    log: SharedLog,
    websocket: Option<SessionsWebSocket>,
    pending_permission_requests: BTreeMap<String, Value>,
    inbox: Rc<RefCell<Vec<Value>>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl RemoteSessionManager {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(
        config: RemoteSessionConfig,
        callbacks: RemoteSessionCallbacks,
        deps: RemoteSessionManagerDeps,
    ) -> Self {
        Self {
            config,
            callbacks: Rc::new(RefCell::new(callbacks)),
            token_source: deps.token_source,
            ws_factory: deps.ws_factory,
            event_sender: deps.event_sender,
            log: SharedLog::new(deps.log),
            websocket: None,
            pending_permission_requests: BTreeMap::new(),
            inbox: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// `connect()` (`RemoteSessionManager.ts:108-141`).
    pub fn connect(&mut self) {
        self.log.debug(&format!(
            "[RemoteSessionManager] Connecting to session {}",
            self.config.session_id
        ));

        let inbox = Rc::clone(&self.inbox);
        let callbacks = Rc::clone(&self.callbacks);
        let log = self.log.clone();

        let ws_callbacks = SessionsWebSocketCallbacks {
            on_message: Some(Box::new(move |message: Value| {
                inbox.borrow_mut().push(message);
            })),
            on_connected: Some(Box::new({
                let log = log.clone();
                let callbacks = Rc::clone(&callbacks);
                move || {
                    log.debug("[RemoteSessionManager] Connected");
                    if let Some(cb) = callbacks.borrow_mut().on_connected.as_mut() {
                        cb();
                    }
                }
            })),
            on_close: Some(Box::new({
                let log = log.clone();
                let callbacks = Rc::clone(&callbacks);
                move || {
                    log.debug("[RemoteSessionManager] Disconnected");
                    if let Some(cb) = callbacks.borrow_mut().on_disconnected.as_mut() {
                        cb();
                    }
                }
            })),
            on_reconnecting: Some(Box::new({
                let log = log.clone();
                let callbacks = Rc::clone(&callbacks);
                move || {
                    log.debug("[RemoteSessionManager] Reconnecting");
                    if let Some(cb) = callbacks.borrow_mut().on_reconnecting.as_mut() {
                        cb();
                    }
                }
            })),
            on_error: Some(Box::new({
                let log = log.clone();
                move |error: SessionSocketError| {
                    log.error(&error.message);
                    if let Some(cb) = callbacks.borrow_mut().on_error.as_mut() {
                        cb(error);
                    }
                }
            })),
        };

        let factory_config = SessionsWebSocketFactoryConfig {
            session_id: self.config.session_id.clone(),
            org_uuid: self.config.org_uuid.clone(),
            token_source: Rc::clone(&self.token_source),
            callbacks: ws_callbacks,
            log: Box::new(self.log.clone()),
        };
        self.websocket = Some(self.ws_factory.create(factory_config));
        // Legacy: `void this.websocket.connect()` (`RemoteSessionManager.ts:140`).
        // The factory only constructs; starting the socket is the manager's job.
        if let Some(ws) = self.websocket.as_mut() {
            ws.connect_blocking();
        }
    }

    /// One step of the live inbound feed: poll the socket, then dispatch
    /// everything it queued. Returns the number of SDK/control messages
    /// processed. `on_message` callbacks push into the inbox from inside
    /// [`SessionsWebSocket::poll_socket`], so a single call can deliver one
    /// frame plus anything already queued.
    pub fn poll_inbound(&mut self) -> usize {
        if let Some(ws) = self.websocket.as_mut() {
            ws.poll_socket();
        }
        self.drain_inbound()
    }

    /// `handleMessage` (`RemoteSessionManager.ts:146-184`). Public so a test
    /// or an alternate caller can dispatch the inbox feed directly.
    pub fn handle_inbound_message(&mut self, message: Value) {
        match message.get("type").and_then(Value::as_str) {
            Some("control_request") => self.handle_control_request(&message),
            Some("control_cancel_request") => self.handle_control_cancel_request(&message),
            Some("control_response") => {
                self.log
                    .debug("[RemoteSessionManager] Received control response");
            }
            _ => {
                // `isSDKMessage` (`RemoteSessionManager.ts:22-34`) is the
                // negation of the three control types.
                if let Some(cb) = self.callbacks.borrow_mut().on_message.as_mut() {
                    cb(message);
                }
            }
        }
    }

    /// Drain and dispatch the WS `on_message` queue. Returns the number of
    /// messages processed.
    pub fn drain_inbound(&mut self) -> usize {
        let messages: Vec<Value> = self.inbox.borrow_mut().drain(..).collect();
        let count = messages.len();
        for message in messages {
            self.handle_inbound_message(message);
        }
        count
    }

    /// `handleControlRequest` (`RemoteSessionManager.ts:189-214`). Note the
    /// runtime subtype is `can_use_tool` even though the legacy TS type
    /// (`controlTypes.ts`) spells `SDKControlPermissionRequest.subtype` as
    /// `'permission'`; this port follows the runtime check.
    fn handle_control_request(&mut self, request: &Value) {
        let request_id = request
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let inner = request.get("request").cloned().unwrap_or(Value::Null);
        let subtype = inner.get("subtype").and_then(Value::as_str);

        if subtype == Some("can_use_tool") {
            let tool_name = inner
                .get("tool_name")
                .map(js_string)
                .unwrap_or_else(|| "undefined".to_string());
            self.log.debug(&format!(
                "[RemoteSessionManager] Permission request for tool: {tool_name}"
            ));
            self.pending_permission_requests
                .insert(request_id.clone(), inner.clone());
            if let Some(cb) = self.callbacks.borrow_mut().on_permission_request.as_mut() {
                cb(inner, &request_id);
            }
        } else {
            let label = subtype.unwrap_or("undefined");
            self.log.debug(&format!(
                "[RemoteSessionManager] Unsupported control request subtype: {label}"
            ));
            // Always answer, or the server waits forever (`:198-213`).
            let response = json!({
                "type": "control_response",
                "response": {
                    "subtype": "error",
                    "request_id": request_id,
                    "error": format!("Unsupported control request subtype: {label}"),
                },
            });
            if let Some(ws) = self.websocket.as_mut() {
                ws.send_control_response(&response);
            }
        }
    }

    /// `control_cancel_request` arm (`RemoteSessionManager.ts:160-172`).
    fn handle_control_cancel_request(&mut self, message: &Value) {
        let request_id = message
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let pending = self.pending_permission_requests.remove(&request_id);
        let tool_use_id = pending
            .as_ref()
            .and_then(|p| p.get("tool_use_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        self.log.debug(&format!(
            "[RemoteSessionManager] Permission request cancelled: {request_id}"
        ));
        if let Some(cb) = self.callbacks.borrow_mut().on_permission_cancelled.as_mut() {
            cb(&request_id, tool_use_id.as_deref());
        }
    }

    /// `sendMessage` (`RemoteSessionManager.ts:219-242`). Legacy's `await` is
    /// represented by the synchronous bool return of the sender.
    pub fn send_message(&mut self, content: &RemoteMessageContent, uuid: Option<&str>) -> bool {
        self.log.debug(&format!(
            "[RemoteSessionManager] Sending message to session {}",
            self.config.session_id
        ));
        let success = self
            .event_sender
            .send_event(&self.config.session_id, content, uuid);
        if !success {
            self.log.error(&format!(
                "[RemoteSessionManager] Failed to send message to session {}",
                self.config.session_id
            ));
        }
        success
    }

    /// `respondToPermissionRequest` (`RemoteSessionManager.ts:247-282`).
    /// Returns whether a pending request existed.
    pub fn respond_to_permission_request(
        &mut self,
        request_id: &str,
        result: &RemotePermissionResponse,
    ) -> bool {
        if !self.pending_permission_requests.contains_key(request_id) {
            self.log.error(&format!(
                "[RemoteSessionManager] No pending permission request with ID: {request_id}"
            ));
            return false;
        }
        self.pending_permission_requests.remove(request_id);

        let mut inner = Map::new();
        inner.insert("behavior".to_string(), json!(result.behavior()));
        match result {
            RemotePermissionResponse::Allow { updated_input } => {
                inner.insert("updatedInput".to_string(), updated_input.clone());
            }
            RemotePermissionResponse::Deny { message } => {
                inner.insert("message".to_string(), json!(message));
            }
        }
        let response = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": Value::Object(inner),
            },
        });
        self.log.debug(&format!(
            "[RemoteSessionManager] Sending permission response: {}",
            result.behavior()
        ));
        if let Some(ws) = self.websocket.as_mut() {
            ws.send_control_response(&response);
        }
        true
    }

    /// `isConnected` (`RemoteSessionManager.ts:287-289`).
    pub fn is_connected(&self) -> bool {
        self.websocket
            .as_ref()
            .is_some_and(SessionsWebSocket::is_connected)
    }

    /// `cancelSession` (`RemoteSessionManager.ts:294-297`).
    pub fn cancel_session(&mut self) {
        self.log
            .debug("[RemoteSessionManager] Sending interrupt signal");
        if let Some(ws) = self.websocket.as_mut() {
            ws.send_control_request(&json!({"subtype": "interrupt"}));
        }
    }

    /// `getSessionId` (`RemoteSessionManager.ts:302-304`).
    pub fn get_session_id(&self) -> &str {
        &self.config.session_id
    }

    /// `disconnect` (`RemoteSessionManager.ts:309-314`).
    pub fn disconnect(&mut self) {
        self.log.debug("[RemoteSessionManager] Disconnecting");
        if let Some(mut ws) = self.websocket.take() {
            ws.close();
        }
        self.pending_permission_requests.clear();
    }

    /// `reconnect` (`RemoteSessionManager.ts:320-323`).
    pub fn reconnect(&mut self) {
        self.log
            .debug("[RemoteSessionManager] Reconnecting WebSocket");
        if let Some(ws) = self.websocket.as_mut() {
            ws.reconnect();
        }
    }
}

// ---------------------------------------------------------------------------
// remotePermissionBridge.ts
// ---------------------------------------------------------------------------

/// `createSyntheticAssistantMessage` (`remotePermissionBridge.ts:12-46`).
/// `uuid`/`now_iso` are injected because legacy calls `randomUUID()` and
/// `new Date().toISOString()` inline.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_synthetic_assistant_message(
    request: &Value,
    request_id: &str,
    now_iso: &str,
    uuid: &str,
) -> Value {
    let tool_use_id = request.get("tool_use_id").cloned().unwrap_or(Value::Null);
    let tool_name = request.get("tool_name").cloned().unwrap_or(Value::Null);
    let input = request.get("input").cloned().unwrap_or(Value::Null);
    json!({
        "type": "assistant",
        "uuid": uuid,
        "message": {
            "id": format!("remote-{request_id}"),
            "type": "message",
            "role": "assistant",
            "content": [{
                "type": "tool_use",
                "id": tool_use_id,
                "name": tool_name,
                "input": input,
            }],
            "model": "",
            "stop_reason": Value::Null,
            "stop_sequence": Value::Null,
            "container": Value::Null,
            "context_management": Value::Null,
            "usage": {
                "input_tokens": 0,
                "output_tokens": 0,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
            },
        },
        "timestamp": now_iso,
    })
}

/// Convenience wrapper using the real clock and RNG.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_synthetic_assistant_message_now(request: &Value, request_id: &str) -> Value {
    create_synthetic_assistant_message(request, request_id, &now_iso(), &random_uuid_v4())
}

/// `createToolStub` (`remotePermissionBridge.ts:53-78`). Only the fields with
/// behaviour are modelled; the rest are booleans/empty returns.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ToolStub {
    pub name: String,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl ToolStub {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
    /// `inputSchema: {}`.
    pub fn input_schema(&self) -> Value {
        json!({})
    }
    /// `isEnabled: () => true`.
    pub fn is_enabled(&self) -> bool {
        true
    }
    /// `userFacingName: () => toolName`.
    pub fn user_facing_name(&self) -> &str {
        &self.name
    }
    /// `call: async () => ({ data: '' })`.
    pub fn call(&self) -> Value {
        json!({"data": ""})
    }
    /// `description: async () => ''`.
    pub fn description(&self) -> &str {
        ""
    }
    /// `prompt: () => ''`.
    pub fn prompt(&self) -> &str {
        ""
    }
    /// `isReadOnly: () => false`.
    pub fn is_read_only(&self) -> bool {
        false
    }
    /// `isMcp: false`.
    pub fn is_mcp(&self) -> bool {
        false
    }
    /// `needsPermissions: () => true`.
    pub fn needs_permissions(&self) -> bool {
        true
    }
    /// `renderToolUseMessage` (`remotePermissionBridge.ts:59-70`): first three
    /// object entries as `key: value`, comma-joined. Takes an ordered entry
    /// list because JS `Object.entries` is insertion-ordered while
    /// serde_json's default map is sorted.
    pub fn render_tool_use_message(&self, entries: &[(String, Value)]) -> String {
        if entries.is_empty() {
            return String::new();
        }
        entries
            .iter()
            .take(3)
            .map(|(key, value)| {
                let value_str = match value {
                    Value::String(text) => text.clone(),
                    other => json_stringify(other),
                };
                format!("{key}: {value_str}")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    const NOW: &str = "2026-11-04T00:00:00.000Z";

    #[derive(Clone, Default)]
    struct RecordingLog {
        lines: Rc<RefCell<Vec<(bool, String)>>>,
    }

    impl RecordingLog {
        fn new() -> Self {
            Self::default()
        }
        fn all(&self) -> Vec<String> {
            self.lines.borrow().iter().map(|(_, m)| m.clone()).collect()
        }
        fn debug_lines(&self) -> Vec<String> {
            self.lines
                .borrow()
                .iter()
                .filter(|(is_error, _)| !is_error)
                .map(|(_, m)| m.clone())
                .collect()
        }
        fn error_lines(&self) -> Vec<String> {
            self.lines
                .borrow()
                .iter()
                .filter(|(is_error, _)| *is_error)
                .map(|(_, m)| m.clone())
                .collect()
        }
    }

    impl RemoteLog for RecordingLog {
        fn debug(&mut self, message: &str) {
            self.lines.borrow_mut().push((false, message.to_string()));
        }
        fn error(&mut self, message: &str) {
            self.lines.borrow_mut().push((true, message.to_string()));
        }
    }

    fn token_source(token: &str) -> SharedTokenSource {
        let token = token.to_string();
        Rc::new(RefCell::new(
            Box::new(FnTokenSource(move || token.clone())) as Box<dyn AccessTokenSource>
        ))
    }

    // -----------------------------------------------------------------------
    // sdkMessageAdapter tests
    // -----------------------------------------------------------------------

    fn run_convert(msg: &Value, opts: ConvertOptions) -> (ConvertedMessage, Vec<String>) {
        let mut log = RecordingLog::new();
        let mut counter = 0u32;
        let mut new_uuid = move || {
            counter += 1;
            format!("uuid-{counter}")
        };
        let output = {
            let mut ctx = AdapterContext {
                now_iso: NOW,
                new_uuid: &mut new_uuid,
                log: &mut log,
            };
            convert_sdk_message(msg, opts, &mut ctx)
        };
        (output, log.all())
    }

    fn converted_message(msg: &Value, opts: ConvertOptions) -> Value {
        match run_convert(msg, opts).0 {
            ConvertedMessage::Message(message) => message,
            other => panic!("expected message, got {other:?}"),
        }
    }

    #[test]
    fn assistant_message_converts() {
        let msg = json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]},
            "uuid": "u1",
            "session_id": "s",
        });
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["type"], "assistant");
        assert_eq!(message["message"]["content"][0]["text"], "hi");
        assert_eq!(message["uuid"], "u1");
        assert_eq!(message["timestamp"], NOW);
    }

    #[test]
    fn assistant_omits_missing_uuid_and_error() {
        let msg = json!({"type": "assistant", "message": {"content": []}});
        let message = converted_message(&msg, ConvertOptions::default());
        assert!(message.get("uuid").is_none());
        assert!(message.get("error").is_none());
    }

    #[test]
    fn assistant_keeps_error_field() {
        let msg = json!({"type": "assistant", "message": {}, "error": "rate_limit"});
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["error"], "rate_limit");
    }

    #[test]
    fn stream_event_converts() {
        let msg = json!({"type": "stream_event", "event": {"type": "content_block_delta"}});
        match run_convert(&msg, ConvertOptions::default()).0 {
            ConvertedMessage::StreamEvent(event) => {
                assert_eq!(event["type"], "stream_event");
                assert_eq!(event["event"]["type"], "content_block_delta");
            }
            other => panic!("expected stream event, got {other:?}"),
        }
    }

    #[test]
    fn result_success_is_ignored() {
        let msg = json!({"type": "result", "subtype": "success", "result": "done"});
        assert_eq!(
            run_convert(&msg, ConvertOptions::default()).0,
            ConvertedMessage::Ignored
        );
    }

    #[test]
    fn result_error_joins_errors() {
        let msg = json!({
            "type": "result",
            "subtype": "error_during_execution",
            "errors": ["boom", "bang"],
            "uuid": "r1",
        });
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["type"], "system");
        assert_eq!(message["subtype"], "informational");
        assert_eq!(message["content"], "boom, bang");
        assert_eq!(message["level"], "warning");
        assert_eq!(message["uuid"], "r1");
    }

    #[test]
    fn result_error_without_errors_uses_unknown_error() {
        let msg = json!({"type": "result", "subtype": "error_max_turns"});
        assert_eq!(
            converted_message(&msg, ConvertOptions::default())["content"],
            "Unknown error"
        );
        let empty = json!({"type": "result", "subtype": "error_max_turns", "errors": []});
        assert_eq!(
            converted_message(&empty, ConvertOptions::default())["content"],
            "Unknown error"
        );
    }

    #[test]
    fn result_error_null_element_joins_empty() {
        // Array.prototype.join renders null as "" (`a, b` does not become
        // `null, b`); this is the one join case `String(null)` gets wrong.
        let msg =
            json!({"type": "result", "subtype": "error_during_execution", "errors": [null, "b"]});
        assert_eq!(
            converted_message(&msg, ConvertOptions::default())["content"],
            ", b"
        );
    }

    #[test]
    fn system_init_message() {
        let msg = json!({"type": "system", "subtype": "init", "model": "claude-x", "uuid": "i1"});
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["subtype"], "informational");
        assert_eq!(
            message["content"],
            "Remote session initialized (model: claude-x)"
        );
        assert_eq!(message["level"], "info");
    }

    #[test]
    fn status_compacting_uses_ellipsis() {
        let msg = json!({"type": "system", "subtype": "status", "status": "compacting"});
        assert_eq!(
            converted_message(&msg, ConvertOptions::default())["content"],
            "Compacting conversation\u{2026}"
        );
    }

    #[test]
    fn status_non_compacting() {
        let msg = json!({"type": "system", "subtype": "status", "status": "working"});
        assert_eq!(
            converted_message(&msg, ConvertOptions::default())["content"],
            "Status: working"
        );
    }

    #[test]
    fn status_null_is_ignored() {
        let msg = json!({"type": "system", "subtype": "status", "status": null});
        assert_eq!(
            run_convert(&msg, ConvertOptions::default()).0,
            ConvertedMessage::Ignored
        );
        let missing = json!({"type": "system", "subtype": "status"});
        assert_eq!(
            run_convert(&missing, ConvertOptions::default()).0,
            ConvertedMessage::Ignored
        );
    }

    #[test]
    fn tool_progress_formats_seconds() {
        let msg = json!({
            "type": "tool_progress",
            "tool_name": "Read",
            "elapsed_time_seconds": 3,
            "tool_use_id": "tu1",
        });
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["content"], "Tool Read running for 3s\u{2026}");
        assert_eq!(message["toolUseID"], "tu1");
    }

    #[test]
    fn tool_progress_fractional_seconds() {
        let msg = json!({
            "type": "tool_progress",
            "tool_name": "Bash",
            "elapsed_time_seconds": 3.5,
        });
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["content"], "Tool Bash running for 3.5s\u{2026}");
        assert!(message.get("toolUseID").is_none());
    }

    #[test]
    fn compact_boundary_with_preserved_segment() {
        let msg = json!({
            "type": "system",
            "subtype": "compact_boundary",
            "compact_metadata": {
                "trigger": "auto",
                "pre_tokens": 1200,
                "preserved_segment": {
                    "head_uuid": "h", "anchor_uuid": "a", "tail_uuid": "t",
                },
            },
            "uuid": "c1",
        });
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["subtype"], "compact_boundary");
        assert_eq!(message["content"], "Conversation compacted");
        assert_eq!(message["compactMetadata"]["trigger"], "auto");
        assert_eq!(message["compactMetadata"]["preTokens"], 1200);
        assert_eq!(
            message["compactMetadata"]["preservedSegment"]["headUuid"],
            "h"
        );
        assert_eq!(
            message["compactMetadata"]["preservedSegment"]["anchorUuid"],
            "a"
        );
        assert_eq!(
            message["compactMetadata"]["preservedSegment"]["tailUuid"],
            "t"
        );
    }

    #[test]
    fn compact_boundary_without_preserved_segment() {
        let msg = json!({
            "type": "system",
            "subtype": "compact_boundary",
            "compact_metadata": {"trigger": "manual", "pre_tokens": 5},
        });
        let message = converted_message(&msg, ConvertOptions::default());
        assert_eq!(message["compactMetadata"]["preTokens"], 5);
        assert!(message["compactMetadata"].get("preservedSegment").is_none());
    }

    #[test]
    fn user_message_ignored_by_default() {
        let msg = json!({"type": "user", "message": {"content": "hello"}});
        assert_eq!(
            run_convert(&msg, ConvertOptions::default()).0,
            ConvertedMessage::Ignored
        );
    }

    #[test]
    fn user_tool_result_converted_when_requested() {
        let msg = json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "tu1"}]},
            "tool_use_result": {"ok": true},
            "uuid": "u9",
            "timestamp": "2026-01-01T00:00:00.000Z",
        });
        let opts = ConvertOptions {
            convert_tool_results: true,
            convert_user_text_messages: false,
        };
        let message = converted_message(&msg, opts);
        assert_eq!(message["type"], "user");
        assert_eq!(message["message"]["role"], "user");
        assert_eq!(message["message"]["content"][0]["tool_use_id"], "tu1");
        assert_eq!(message["toolUseResult"]["ok"], true);
        assert_eq!(message["uuid"], "u9");
        assert_eq!(message["timestamp"], "2026-01-01T00:00:00.000Z");
    }

    #[test]
    fn user_text_converted_when_requested() {
        let msg = json!({"type": "user", "message": {"content": "hello"}});
        let opts = ConvertOptions {
            convert_tool_results: false,
            convert_user_text_messages: true,
        };
        let message = converted_message(&msg, opts);
        assert_eq!(message["message"]["content"], "hello");
        assert_eq!(message["uuid"], "uuid-1");
        assert_eq!(message["timestamp"], NOW);
    }

    #[test]
    fn user_tool_result_not_converted_by_text_option() {
        let msg = json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "tu1"}]},
        });
        let opts = ConvertOptions {
            convert_tool_results: false,
            convert_user_text_messages: true,
        };
        assert_eq!(run_convert(&msg, opts).0, ConvertedMessage::Ignored);
    }

    #[test]
    fn user_missing_content_is_ignored_even_with_text_option() {
        let msg = json!({"type": "user", "message": {}});
        let opts = ConvertOptions {
            convert_tool_results: true,
            convert_user_text_messages: true,
        };
        assert_eq!(run_convert(&msg, opts).0, ConvertedMessage::Ignored);
    }

    #[test]
    fn user_empty_string_becomes_no_content() {
        let msg = json!({"type": "user", "message": {"content": ""}});
        let opts = ConvertOptions {
            convert_tool_results: false,
            convert_user_text_messages: true,
        };
        assert_eq!(
            converted_message(&msg, opts)["message"]["content"],
            NO_CONTENT_MESSAGE
        );
    }

    #[test]
    fn user_empty_uuid_falls_back_to_generated() {
        let msg = json!({"type": "user", "message": {"content": "hi"}, "uuid": ""});
        let opts = ConvertOptions {
            convert_tool_results: false,
            convert_user_text_messages: true,
        };
        assert_eq!(converted_message(&msg, opts)["uuid"], "uuid-1");
    }

    #[test]
    fn user_empty_array_is_converted() {
        let msg = json!({"type": "user", "message": {"content": []}});
        let opts = ConvertOptions {
            convert_tool_results: false,
            convert_user_text_messages: true,
        };
        let message = converted_message(&msg, opts);
        assert_eq!(message["message"]["content"], json!([]));
    }

    #[test]
    fn unknown_message_type_ignored_and_logged() {
        let msg = json!({"type": "brand_new_event"});
        let (out, log) = run_convert(&msg, ConvertOptions::default());
        assert_eq!(out, ConvertedMessage::Ignored);
        assert!(
            log.contains(&"[sdkMessageAdapter] Unknown message type: brand_new_event".to_string())
        );
    }

    #[test]
    fn auth_status_ignored_and_logged() {
        let msg = json!({"type": "auth_status", "isAuthenticating": false});
        let (out, log) = run_convert(&msg, ConvertOptions::default());
        assert_eq!(out, ConvertedMessage::Ignored);
        assert!(log.contains(&"[sdkMessageAdapter] Ignoring auth_status message".to_string()));
    }

    #[test]
    fn tool_use_summary_and_rate_limit_ignored() {
        let (out, log) = run_convert(
            &json!({"type": "tool_use_summary"}),
            ConvertOptions::default(),
        );
        assert_eq!(out, ConvertedMessage::Ignored);
        assert!(log.contains(&"[sdkMessageAdapter] Ignoring tool_use_summary message".to_string()));
        let (out, log) = run_convert(
            &json!({"type": "rate_limit_event"}),
            ConvertOptions::default(),
        );
        assert_eq!(out, ConvertedMessage::Ignored);
        assert!(log.contains(&"[sdkMessageAdapter] Ignoring rate_limit_event message".to_string()));
    }

    #[test]
    fn ignored_system_subtype_logged() {
        let (out, log) = run_convert(
            &json!({"type": "system", "subtype": "hook_response"}),
            ConvertOptions::default(),
        );
        assert_eq!(out, ConvertedMessage::Ignored);
        assert!(log.contains(
            &"[sdkMessageAdapter] Ignoring system message subtype: hook_response".to_string()
        ));
    }

    #[test]
    fn session_end_and_success_helpers() {
        assert!(is_session_end_message(&json!({"type": "result"})));
        assert!(!is_session_end_message(&json!({"type": "assistant"})));
        assert!(is_success_result(&json!({"subtype": "success"})));
        assert!(!is_success_result(&json!({"subtype": "error_max_turns"})));
    }

    #[test]
    fn get_result_text_success_and_error() {
        assert_eq!(
            get_result_text(&json!({"subtype": "success", "result": "done"})),
            Some("done".to_string())
        );
        assert_eq!(
            get_result_text(&json!({"subtype": "error_during_execution", "result": "x"})),
            None
        );
    }

    // -----------------------------------------------------------------------
    // remotePermissionBridge tests
    // -----------------------------------------------------------------------

    #[test]
    fn synthetic_assistant_message_shape() {
        let request = json!({
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "tool_use_id": "tu1",
            "input": {"command": "ls"},
        });
        let message = create_synthetic_assistant_message(&request, "req-1", NOW, "uuid-x");
        assert_eq!(message["type"], "assistant");
        assert_eq!(message["uuid"], "uuid-x");
        assert_eq!(message["timestamp"], NOW);
        assert_eq!(message["message"]["id"], "remote-req-1");
        assert_eq!(message["message"]["type"], "message");
        assert_eq!(message["message"]["role"], "assistant");
        assert_eq!(message["message"]["model"], "");
        assert_eq!(message["message"]["content"][0]["type"], "tool_use");
        assert_eq!(message["message"]["content"][0]["id"], "tu1");
        assert_eq!(message["message"]["content"][0]["name"], "Bash");
        assert_eq!(message["message"]["content"][0]["input"]["command"], "ls");
        assert_eq!(message["message"]["stop_reason"], Value::Null);
        assert_eq!(message["message"]["usage"]["input_tokens"], 0);
        assert_eq!(message["message"]["usage"]["cache_read_input_tokens"], 0);
    }

    #[test]
    fn synthetic_message_uses_request_fields() {
        let request = json!({"tool_name": "Read", "tool_use_id": "tu9", "input": {}});
        let message = create_synthetic_assistant_message(&request, "req-9", NOW, "u");
        assert_eq!(message["message"]["content"][0]["name"], "Read");
        assert_eq!(message["message"]["content"][0]["id"], "tu9");
        assert_eq!(message["message"]["content"][0]["input"], json!({}));
    }

    #[test]
    fn tool_stub_defaults() {
        let stub = ToolStub::new("Read");
        assert_eq!(stub.user_facing_name(), "Read");
        assert!(stub.is_enabled());
        assert_eq!(stub.input_schema(), json!({}));
        assert_eq!(stub.call(), json!({"data": ""}));
        assert_eq!(stub.description(), "");
        assert_eq!(stub.prompt(), "");
        assert!(!stub.is_read_only());
        assert!(!stub.is_mcp());
        assert!(stub.needs_permissions());
    }

    #[test]
    fn render_tool_use_message_empty() {
        let stub = ToolStub::new("Read");
        assert_eq!(stub.render_tool_use_message(&[]), "");
    }

    #[test]
    fn render_tool_use_message_limits_to_three() {
        let stub = ToolStub::new("Read");
        let entries = vec![
            ("a".to_string(), json!("one")),
            ("b".to_string(), json!(2)),
            ("c".to_string(), json!(true)),
            ("d".to_string(), json!("ignored")),
        ];
        assert_eq!(
            stub.render_tool_use_message(&entries),
            "a: one, b: 2, c: true"
        );
    }

    #[test]
    fn render_tool_use_message_stringifies_non_strings() {
        let stub = ToolStub::new("Bash");
        let entries = vec![
            ("command".to_string(), json!("ls")),
            ("opts".to_string(), json!({"x": 1})),
            ("list".to_string(), json!([1, 2])),
        ];
        assert_eq!(
            stub.render_tool_use_message(&entries),
            "command: ls, opts: {\"x\":1}, list: [1,2]"
        );
    }

    // -----------------------------------------------------------------------
    // Scheduler / transport fakes
    // -----------------------------------------------------------------------

    #[derive(Default)]
    struct FakeScheduler {
        now: u64,
        next_id: u64,
        pending: Vec<(u64, u64)>,
        cancelled: Vec<u64>,
    }

    impl FakeScheduler {
        fn advance_to_due(&mut self, delta: u64) -> Vec<u64> {
            self.now += delta;
            let now = self.now;
            let (due, rest): (Vec<(u64, u64)>, Vec<(u64, u64)>) =
                self.pending.drain(..).partition(|(_, at)| *at <= now);
            self.pending = rest;
            let mut ids: Vec<u64> = due.into_iter().map(|(id, _)| id).collect();
            ids.sort();
            ids
        }
    }

    impl SessionScheduler for FakeScheduler {
        fn now_ms(&mut self) -> u64 {
            self.now
        }
        fn schedule(&mut self, delay_ms: u64) -> u64 {
            self.next_id += 1;
            self.pending.push((self.next_id, self.now + delay_ms));
            self.next_id
        }
        fn cancel(&mut self, timer_id: u64) {
            self.cancelled.push(timer_id);
            self.pending.retain(|(id, _)| *id != timer_id);
        }
    }

    #[derive(Clone)]
    struct SharedScheduler(Rc<RefCell<FakeScheduler>>);

    impl SharedScheduler {
        fn new() -> Self {
            Self(Rc::new(RefCell::new(FakeScheduler::default())))
        }
        fn due(&self, advance: u64) -> Vec<u64> {
            self.0.borrow_mut().advance_to_due(advance)
        }
        fn cancelled(&self) -> Vec<u64> {
            self.0.borrow().cancelled.clone()
        }
        fn pending_delays(&self) -> Vec<u64> {
            let state = self.0.borrow();
            state
                .pending
                .iter()
                .map(|(_, at)| at.saturating_sub(state.now))
                .collect()
        }
        fn pending_ids(&self) -> Vec<u64> {
            self.0.borrow().pending.iter().map(|(id, _)| *id).collect()
        }
    }

    impl SessionScheduler for SharedScheduler {
        fn now_ms(&mut self) -> u64 {
            self.0.borrow_mut().now_ms()
        }
        fn schedule(&mut self, delay_ms: u64) -> u64 {
            self.0.borrow_mut().schedule(delay_ms)
        }
        fn cancel(&mut self, timer_id: u64) {
            self.0.borrow_mut().cancel(timer_id);
        }
    }

    #[derive(Clone, Default)]
    struct SocketRecorder {
        sent: Rc<RefCell<Vec<String>>>,
        closed: Rc<RefCell<u32>>,
        pings: Rc<RefCell<u32>>,
    }

    struct RecorderSocket {
        recorder: SocketRecorder,
    }

    impl SessionSocket for RecorderSocket {
        fn send(&mut self, data: &str) {
            self.recorder.sent.borrow_mut().push(data.to_string());
        }
        fn close(&mut self) {
            *self.recorder.closed.borrow_mut() += 1;
        }
        fn ping(&mut self) {
            *self.recorder.pings.borrow_mut() += 1;
        }
    }

    struct FakeConnector {
        recorder: SocketRecorder,
        requests: Rc<RefCell<Vec<ConnectRequest>>>,
    }

    #[derive(Clone)]
    struct SharedConnector(Rc<RefCell<FakeConnector>>);

    impl SocketConnector for SharedConnector {
        fn open(&mut self, request: &ConnectRequest) -> Result<Box<dyn SessionSocket>, String> {
            let connector = self.0.borrow_mut();
            connector.requests.borrow_mut().push(request.clone());
            Ok(Box::new(RecorderSocket {
                recorder: connector.recorder.clone(),
            }))
        }
    }

    struct SeqIds(Rc<RefCell<u64>>);

    impl IdGenerator for SeqIds {
        fn new_id(&mut self) -> String {
            let mut next = self.0.borrow_mut();
            *next += 1;
            format!("id-{next}")
        }
    }

    struct WsHarness {
        ws: SessionsWebSocket,
        log: RecordingLog,
        sched: SharedScheduler,
        connector: SharedConnector,
        recorder: SocketRecorder,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl WsHarness {
        fn new() -> Self {
            let log = RecordingLog::new();
            let sched = SharedScheduler::new();
            let recorder = SocketRecorder::default();
            let connector = SharedConnector(Rc::new(RefCell::new(FakeConnector {
                recorder: recorder.clone(),
                requests: Rc::new(RefCell::new(Vec::new())),
            })));
            let events = Rc::new(RefCell::new(Vec::new()));
            let callbacks = SessionsWebSocketCallbacks {
                on_message: Some(Box::new({
                    let events = Rc::clone(&events);
                    move |message: Value| {
                        let label = message
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string();
                        events.borrow_mut().push(format!("message:{label}"));
                    }
                })),
                on_close: Some(Box::new({
                    let events = Rc::clone(&events);
                    move || events.borrow_mut().push("close".to_string())
                })),
                on_error: Some(Box::new({
                    let events = Rc::clone(&events);
                    move |error: SessionSocketError| {
                        events
                            .borrow_mut()
                            .push(format!("error:{}:{:?}", error.message, error.kind))
                    }
                })),
                on_connected: Some(Box::new({
                    let events = Rc::clone(&events);
                    move || events.borrow_mut().push("connected".to_string())
                })),
                on_reconnecting: Some(Box::new({
                    let events = Rc::clone(&events);
                    move || events.borrow_mut().push("reconnecting".to_string())
                })),
            };
            let ws = SessionsWebSocket::new(SessionsWebSocketConfig {
                session_id: "sess-1".to_string(),
                org_uuid: "org-1".to_string(),
                token_source: token_source("access-123"),
                callbacks,
                connector: Box::new(connector.clone()),
                scheduler: Box::new(sched.clone()),
                id_generator: Box::new(SeqIds(Rc::new(RefCell::new(0)))),
                log: Box::new(log.clone()),
                base_api_url: "https://api.anthropic.com".to_string(),
            });
            Self {
                ws,
                log,
                sched,
                connector,
                recorder,
                events,
            }
        }

        fn requests(&self) -> Vec<ConnectRequest> {
            self.connector.0.borrow().requests.borrow().clone()
        }
        fn last_request(&self) -> ConnectRequest {
            self.requests().last().cloned().expect("no connect request")
        }
        fn sent(&self) -> Vec<String> {
            self.recorder.sent.borrow().clone()
        }
        fn last_sent_json(&self) -> Value {
            serde_json::from_str(self.sent().last().expect("nothing sent")).expect("bad json")
        }
        fn pings(&self) -> u32 {
            *self.recorder.pings.borrow()
        }
        fn closes(&self) -> u32 {
            *self.recorder.closed.borrow()
        }
        fn events(&self) -> Vec<String> {
            self.events.borrow().clone()
        }
        fn open(&mut self) {
            self.ws.connect();
            self.ws.handle_open();
        }
    }

    // -----------------------------------------------------------------------
    // SessionsWebSocket tests
    // -----------------------------------------------------------------------

    #[test]
    fn connect_builds_url_and_headers() {
        let mut harness = WsHarness::new();
        harness.ws.connect();
        let request = harness.last_request();
        assert_eq!(
            request.url,
            "wss://api.anthropic.com/v1/sessions/ws/sess-1/subscribe?organization_uuid=org-1"
        );
        assert_eq!(
            request.headers,
            vec![
                ("Authorization".to_string(), "Bearer access-123".to_string()),
                ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ]
        );
        assert_eq!(harness.ws.state(), WebSocketState::Connecting);
    }

    #[test]
    fn connect_twice_while_connecting_is_noop() {
        let mut harness = WsHarness::new();
        harness.ws.connect();
        harness.ws.connect();
        assert_eq!(harness.requests().len(), 1);
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[SessionsWebSocket] Already connecting".to_string())
        );
    }

    #[test]
    fn manual_connect_cancels_a_pending_reconnect_timer() {
        let mut harness = WsHarness::new();
        harness.open();
        harness.ws.handle_close(1000);
        let timer = harness.sched.pending_ids()[0];
        harness.ws.connect();
        assert!(harness.sched.cancelled().contains(&timer));
        assert!(harness.sched.pending_ids().is_empty());
        assert_eq!(harness.ws.state(), WebSocketState::Connecting);
    }

    #[test]
    fn open_marks_connected_and_notifies() {
        let mut harness = WsHarness::new();
        harness.open();
        assert!(harness.ws.is_connected());
        assert_eq!(harness.ws.state(), WebSocketState::Connected);
        assert!(harness.events().contains(&"connected".to_string()));
        assert_eq!(harness.sched.pending_delays(), vec![PING_INTERVAL_MS]);
    }

    #[test]
    fn inbound_message_delivered() {
        let mut harness = WsHarness::new();
        harness.open();
        let outcome = harness
            .ws
            .handle_inbound_text(r#"{"type":"assistant","uuid":"u"}"#);
        assert_eq!(outcome, InboundOutcome::Delivered);
        assert!(harness.events().contains(&"message:assistant".to_string()));
    }

    #[test]
    fn inbound_non_message_ignored() {
        let mut harness = WsHarness::new();
        assert_eq!(harness.ws.handle_inbound_text("5"), InboundOutcome::Ignored);
        assert_eq!(
            harness.ws.handle_inbound_text(r#"{"type":5}"#),
            InboundOutcome::Ignored
        );
        let logs = harness.log.debug_lines();
        assert!(logs.contains(&"[SessionsWebSocket] Ignoring message type: unknown".to_string()));
        assert!(logs.contains(&"[SessionsWebSocket] Ignoring message type: 5".to_string()));
    }

    #[test]
    fn inbound_parse_error_classified() {
        let mut harness = WsHarness::new();
        match harness.ws.handle_inbound_text("{not json") {
            InboundOutcome::ParseFailed(message) => {
                assert!(message.starts_with("[SessionsWebSocket] Failed to parse message: "));
            }
            other => panic!("expected parse failure, got {other:?}"),
        }
        assert!(
            harness
                .log
                .error_lines()
                .iter()
                .any(|line| line.starts_with("[SessionsWebSocket] Failed to parse message: "))
        );
    }

    #[test]
    fn close_permanent_code_does_not_reconnect() {
        let mut harness = WsHarness::new();
        harness.open();
        let disposition = harness.ws.handle_close(4003);
        assert_eq!(disposition, CloseDisposition::Permanent { code: 4003 });
        assert!(harness.sched.pending_ids().is_empty());
        assert!(harness.events().contains(&"close".to_string()));
        assert!(harness.log.debug_lines().contains(
            &"[SessionsWebSocket] Permanent close code 4003, not reconnecting".to_string()
        ));
    }

    #[test]
    fn close_4001_retries_with_growing_delay() {
        let mut harness = WsHarness::new();
        harness.ws.connect();

        assert_eq!(
            harness.ws.handle_close(4001),
            CloseDisposition::SessionNotFoundRetry {
                attempt: 1,
                delay_ms: 2000
            }
        );
        assert_eq!(harness.sched.pending_delays(), vec![RECONNECT_DELAY_MS]);

        // A retry that opens resets the budget (legacy's `open` handler), so
        // set the state back to `Connecting` to exercise the counter arithmetic
        // without an intervening `open`.
        harness.ws.state = WebSocketState::Connecting;
        assert_eq!(
            harness.ws.handle_close(4001),
            CloseDisposition::SessionNotFoundRetry {
                attempt: 2,
                delay_ms: 4000
            }
        );
        assert_eq!(
            harness.sched.pending_delays(),
            vec![RECONNECT_DELAY_MS, RECONNECT_DELAY_MS * 2]
        );

        harness.ws.state = WebSocketState::Connecting;
        assert_eq!(
            harness.ws.handle_close(4001),
            CloseDisposition::SessionNotFoundRetry {
                attempt: 3,
                delay_ms: 6000
            }
        );
    }

    #[test]
    fn close_4001_retry_open_resets_budget_like_legacy() {
        let mut harness = WsHarness::new();
        harness.ws.connect();
        assert_eq!(
            harness.ws.handle_close(4001),
            CloseDisposition::SessionNotFoundRetry {
                attempt: 1,
                delay_ms: RECONNECT_DELAY_MS
            }
        );

        let timers = harness.sched.due(RECONNECT_DELAY_MS);
        assert_eq!(timers.len(), 1);
        assert!(harness.ws.handle_timer(timers[0]));
        // `handle_open` (`SessionsWebSocket.ts:135-136`) resets both counters,
        // so the next 4001 starts a fresh retry budget.
        assert_eq!(harness.ws.session_not_found_retries, 0);
        assert_eq!(
            harness.ws.handle_close(4001),
            CloseDisposition::SessionNotFoundRetry {
                attempt: 1,
                delay_ms: RECONNECT_DELAY_MS
            }
        );
        assert!(harness.events().contains(&"connected".to_string()));
    }

    #[test]
    fn close_4001_budget_exhausted() {
        let mut harness = WsHarness::new();
        harness.ws.connect();
        // A real retry that opens would reset the counter, which is why this
        // branch is unreachable above one attempt in the normal live flow. Set
        // `Connecting` explicitly to drive the budget arithmetic itself.
        for _ in 0..MAX_SESSION_NOT_FOUND_RETRIES {
            harness.ws.state = WebSocketState::Connecting;
            assert!(matches!(
                harness.ws.handle_close(4001),
                CloseDisposition::SessionNotFoundRetry { .. }
            ));
        }
        harness.ws.state = WebSocketState::Connecting;
        assert_eq!(harness.ws.handle_close(4001), CloseDisposition::Stopped);
        assert!(harness.events().contains(&"close".to_string()));
        assert!(harness.log.debug_lines().iter().any(|line| {
            line.contains("[SessionsWebSocket] 4001 retry budget exhausted (3), not reconnecting")
        }));
    }

    #[test]
    fn close_connected_schedules_standard_reconnect() {
        let mut harness = WsHarness::new();
        harness.open();
        assert_eq!(
            harness.ws.handle_close(1000),
            CloseDisposition::Reconnecting {
                attempt: 1,
                delay_ms: 2000
            }
        );
        assert_eq!(harness.sched.pending_delays(), vec![RECONNECT_DELAY_MS]);
        assert!(harness.events().contains(&"reconnecting".to_string()));
        assert!(
            harness
                .log
                .debug_lines()
                .iter()
                .any(|line| line
                    == "[SessionsWebSocket] Scheduling reconnect (attempt 1/5) in 2000ms")
        );
    }

    #[test]
    fn close_while_connecting_stops() {
        let mut harness = WsHarness::new();
        harness.ws.connect();
        assert_eq!(harness.ws.handle_close(1000), CloseDisposition::Stopped);
        assert!(harness.events().contains(&"close".to_string()));
        assert!(harness.sched.pending_ids().is_empty());
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[SessionsWebSocket] Not reconnecting".to_string())
        );
    }

    #[test]
    fn reconnect_attempt_cap_stops() {
        let mut harness = WsHarness::new();
        harness.open();
        harness.ws.reconnect_attempts = MAX_RECONNECT_ATTEMPTS;
        assert_eq!(harness.ws.handle_close(1000), CloseDisposition::Stopped);
        assert!(harness.events().contains(&"close".to_string()));
    }

    #[test]
    fn open_resets_reconnect_counters() {
        let mut harness = WsHarness::new();
        harness.ws.reconnect_attempts = 3;
        harness.ws.session_not_found_retries = 2;
        harness.ws.handle_open();
        assert_eq!(harness.ws.reconnect_attempts, 0);
        assert_eq!(harness.ws.session_not_found_retries, 0);
    }

    #[test]
    fn heartbeat_pings_every_interval() {
        let mut harness = WsHarness::new();
        harness.open();
        assert_eq!(harness.sched.pending_delays(), vec![PING_INTERVAL_MS]);
        assert_eq!(harness.sched.due(PING_INTERVAL_MS - 1), Vec::<u64>::new());
        let timers = harness.sched.due(1);
        assert_eq!(timers.len(), 1);
        assert!(harness.ws.handle_timer(timers[0]));
        assert_eq!(harness.pings(), 1);
        assert_eq!(harness.sched.pending_delays(), vec![PING_INTERVAL_MS]);
        assert!(!harness.ws.handle_timer(9999));
    }

    #[test]
    fn heartbeat_stops_on_close() {
        let mut harness = WsHarness::new();
        harness.open();
        let ping_timer = harness.sched.pending_ids()[0];
        harness.ws.handle_close(1000);
        assert!(harness.sched.cancelled().contains(&ping_timer));
        assert!(!harness.ws.handle_timer(ping_timer));
        assert_eq!(harness.pings(), 0);
    }

    #[test]
    fn send_control_response_when_connected() {
        let mut harness = WsHarness::new();
        harness.open();
        let ok = harness
            .ws
            .send_control_response(&json!({"type": "control_response", "response": {"ok": true}}));
        assert!(ok);
        let sent = harness.last_sent_json();
        assert_eq!(sent["type"], "control_response");
        assert_eq!(sent["response"]["ok"], true);
    }

    #[test]
    fn send_control_response_when_disconnected_errors() {
        let mut harness = WsHarness::new();
        assert!(
            !harness
                .ws
                .send_control_response(&json!({"type": "control_response"}))
        );
        assert!(harness.sent().is_empty());
        assert!(
            harness
                .log
                .error_lines()
                .contains(&"[SessionsWebSocket] Cannot send: not connected".to_string())
        );
    }

    #[test]
    fn send_control_request_wraps_subtype_with_generated_id() {
        let mut harness = WsHarness::new();
        harness.open();
        assert!(
            harness
                .ws
                .send_control_request(&json!({"subtype": "interrupt"}))
        );
        let sent = harness.last_sent_json();
        assert_eq!(sent["type"], "control_request");
        assert_eq!(sent["request_id"], "id-1");
        assert_eq!(sent["request"]["subtype"], "interrupt");
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[SessionsWebSocket] Sending control request: interrupt".to_string())
        );
    }

    #[test]
    fn close_cancels_timers_and_closes_socket() {
        let mut harness = WsHarness::new();
        harness.open();
        let ping_timer = harness.sched.pending_ids()[0];
        harness.ws.close();
        assert_eq!(harness.ws.state(), WebSocketState::Closed);
        assert_eq!(harness.closes(), 1);
        assert!(harness.sched.pending_ids().is_empty());
        assert!(harness.sched.cancelled().contains(&ping_timer));
    }

    #[test]
    fn force_reconnect_resets_and_schedules_500ms() {
        let mut harness = WsHarness::new();
        harness.open();
        harness.ws.reconnect_attempts = 4;
        harness.ws.session_not_found_retries = 2;
        harness.ws.reconnect();
        assert_eq!(harness.ws.reconnect_attempts, 0);
        assert_eq!(harness.ws.session_not_found_retries, 0);
        assert_eq!(harness.ws.state(), WebSocketState::Closed);
        assert_eq!(harness.closes(), 1);
        assert_eq!(
            harness.sched.pending_delays(),
            vec![FORCED_RECONNECT_DELAY_MS]
        );
        let timers = harness.sched.due(FORCED_RECONNECT_DELAY_MS);
        assert_eq!(timers.len(), 1);
        assert!(harness.ws.handle_timer(timers[0]));
        // The synchronous connector opens during `connect_blocking`, so the
        // timer-fired reconnect lands in `Connected` without a separate
        // runtime `open` event.
        assert_eq!(harness.ws.state(), WebSocketState::Connected);
        assert_eq!(harness.requests().len(), 2);
    }

    #[test]
    fn duplicate_close_is_ignored() {
        let mut harness = WsHarness::new();
        harness.open();
        harness.ws.handle_close(1000);
        assert_eq!(
            harness.ws.handle_close(1000),
            CloseDisposition::AlreadyClosed
        );
        assert_eq!(harness.events().iter().filter(|e| *e == "close").count(), 0);
    }

    #[test]
    fn socket_error_is_classified() {
        let mut harness = WsHarness::new();
        harness.ws.handle_socket_error("boom");
        assert!(
            harness
                .events()
                .contains(&"error:boom:WebSocket".to_string())
        );
        assert!(
            harness
                .log
                .error_lines()
                .contains(&"[SessionsWebSocket] Error: boom".to_string())
        );
    }

    // -----------------------------------------------------------------------
    // RemoteSessionManager tests
    // -----------------------------------------------------------------------

    struct RecorderEventSender {
        calls: Rc<RefCell<Vec<(String, Value, Option<String>)>>>,
        result: bool,
    }

    #[derive(Clone)]
    struct SharedEventSender(Rc<RefCell<RecorderEventSender>>);

    impl RemoteEventSender for SharedEventSender {
        fn send_event(
            &mut self,
            session_id: &str,
            content: &RemoteMessageContent,
            uuid: Option<&str>,
        ) -> bool {
            let sender = self.0.borrow_mut();
            sender.calls.borrow_mut().push((
                session_id.to_string(),
                content.as_value(),
                uuid.map(str::to_string),
            ));
            sender.result
        }
    }

    struct TestFactory {
        sched: SharedScheduler,
        connector: SharedConnector,
        captured: Rc<RefCell<Option<SessionsWebSocketCallbacks>>>,
        created_for: Rc<RefCell<Vec<String>>>,
        ids: Rc<RefCell<u64>>,
    }

    impl SessionsWebSocketFactory for TestFactory {
        fn create(&mut self, mut config: SessionsWebSocketFactoryConfig) -> SessionsWebSocket {
            self.created_for
                .borrow_mut()
                .push(config.session_id.clone());
            let callbacks =
                std::mem::replace(&mut config.callbacks, SessionsWebSocketCallbacks::default());
            *self.captured.borrow_mut() = Some(callbacks);
            // The manager starts the socket (`connect_blocking`), matching
            // legacy's `void this.websocket.connect()`.
            SessionsWebSocket::new(SessionsWebSocketConfig {
                session_id: config.session_id,
                org_uuid: config.org_uuid,
                token_source: config.token_source,
                callbacks: SessionsWebSocketCallbacks::default(),
                connector: Box::new(self.connector.clone()),
                scheduler: Box::new(self.sched.clone()),
                id_generator: Box::new(SeqIds(Rc::clone(&self.ids))),
                log: Box::new(NoopLog),
                base_api_url: "https://api.anthropic.com".to_string(),
            })
        }
    }

    struct ManagerHarness {
        manager: RemoteSessionManager,
        events: Rc<RefCell<Vec<String>>>,
        captured: Rc<RefCell<Option<SessionsWebSocketCallbacks>>>,
        recorder: SocketRecorder,
        sched: SharedScheduler,
        log: RecordingLog,
        sender: Rc<RefCell<RecorderEventSender>>,
        created_for: Rc<RefCell<Vec<String>>>,
    }

    impl ManagerHarness {
        fn new() -> Self {
            let events = Rc::new(RefCell::new(Vec::new()));
            let callbacks = RemoteSessionCallbacks {
                on_message: Some(Box::new({
                    let events = Rc::clone(&events);
                    move |message: Value| {
                        let label = message
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string();
                        events.borrow_mut().push(format!("message:{label}"));
                    }
                })),
                on_permission_request: Some(Box::new({
                    let events = Rc::clone(&events);
                    move |request: Value, request_id: &str| {
                        let tool = request
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                            .to_string();
                        events
                            .borrow_mut()
                            .push(format!("permission:{request_id}:{tool}"));
                    }
                })),
                on_permission_cancelled: Some(Box::new({
                    let events = Rc::clone(&events);
                    move |request_id: &str, tool_use_id: Option<&str>| {
                        events.borrow_mut().push(format!(
                            "cancel:{request_id}:{}",
                            tool_use_id.unwrap_or("none")
                        ));
                    }
                })),
                on_connected: Some(Box::new({
                    let events = Rc::clone(&events);
                    move || events.borrow_mut().push("connected".to_string())
                })),
                on_disconnected: Some(Box::new({
                    let events = Rc::clone(&events);
                    move || events.borrow_mut().push("disconnected".to_string())
                })),
                on_reconnecting: Some(Box::new({
                    let events = Rc::clone(&events);
                    move || events.borrow_mut().push("reconnecting".to_string())
                })),
                on_error: Some(Box::new({
                    let events = Rc::clone(&events);
                    move |error: SessionSocketError| {
                        events.borrow_mut().push(format!("error:{}", error.message))
                    }
                })),
            };

            let log = RecordingLog::new();
            let sched = SharedScheduler::new();
            let recorder = SocketRecorder::default();
            let connector = SharedConnector(Rc::new(RefCell::new(FakeConnector {
                recorder: recorder.clone(),
                requests: Rc::new(RefCell::new(Vec::new())),
            })));
            let captured = Rc::new(RefCell::new(None));
            let created_for = Rc::new(RefCell::new(Vec::new()));
            let factory = TestFactory {
                sched: sched.clone(),
                connector,
                captured: Rc::clone(&captured),
                created_for: Rc::clone(&created_for),
                ids: Rc::new(RefCell::new(0)),
            };
            let sender = Rc::new(RefCell::new(RecorderEventSender {
                calls: Rc::new(RefCell::new(Vec::new())),
                result: true,
            }));
            let deps = RemoteSessionManagerDeps {
                token_source: token_source("access-123"),
                ws_factory: Box::new(factory),
                event_sender: Box::new(SharedEventSender(Rc::clone(&sender))),
                log: Box::new(log.clone()),
            };
            let manager = RemoteSessionManager::new(
                create_remote_session_config("sess-1", "org-1", false, false),
                callbacks,
                deps,
            );
            Self {
                manager,
                events,
                captured,
                recorder,
                sched,
                log,
                sender,
                created_for,
            }
        }

        fn connect(&mut self) {
            self.manager.connect();
        }
        fn events(&self) -> Vec<String> {
            self.events.borrow().clone()
        }
        fn last_sent_json(&self) -> Value {
            let sent = self.recorder.sent.borrow();
            serde_json::from_str(sent.last().expect("nothing sent")).expect("bad json")
        }
        fn fire_connected(&mut self) {
            let mut guard = self.captured.borrow_mut();
            if let Some(callbacks) = guard.as_mut() {
                if let Some(cb) = callbacks.on_connected.as_mut() {
                    cb();
                }
            }
        }
        fn fire_close(&mut self) {
            let mut guard = self.captured.borrow_mut();
            if let Some(callbacks) = guard.as_mut() {
                if let Some(cb) = callbacks.on_close.as_mut() {
                    cb();
                }
            }
        }
        fn fire_reconnecting(&mut self) {
            let mut guard = self.captured.borrow_mut();
            if let Some(callbacks) = guard.as_mut() {
                if let Some(cb) = callbacks.on_reconnecting.as_mut() {
                    cb();
                }
            }
        }
        fn fire_error(&mut self, message: &str) {
            let mut guard = self.captured.borrow_mut();
            if let Some(callbacks) = guard.as_mut() {
                if let Some(cb) = callbacks.on_error.as_mut() {
                    cb(SessionSocketError {
                        kind: SessionSocketErrorKind::WebSocket,
                        message: message.to_string(),
                    });
                }
            }
        }
        fn fire_message(&mut self, message: Value) {
            let mut guard = self.captured.borrow_mut();
            if let Some(callbacks) = guard.as_mut() {
                if let Some(cb) = callbacks.on_message.as_mut() {
                    cb(message);
                }
            }
        }
    }

    fn permission_request(request_id: &str, tool_name: &str, tool_use_id: &str) -> Value {
        json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": tool_name,
                "tool_use_id": tool_use_id,
                "input": {"path": "x"},
            },
        })
    }

    #[test]
    fn manager_connect_creates_socket() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        assert_eq!(*harness.created_for.borrow(), vec!["sess-1".to_string()]);
        assert!(harness.manager.is_connected());
        assert_eq!(harness.manager.get_session_id(), "sess-1");
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[RemoteSessionManager] Connecting to session sess-1".to_string())
        );
    }

    #[test]
    fn manager_forwards_connected() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.fire_connected();
        assert!(harness.events().contains(&"connected".to_string()));
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[RemoteSessionManager] Connected".to_string())
        );
    }

    #[test]
    fn manager_forwards_reconnecting_and_disconnected() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.fire_reconnecting();
        harness.fire_close();
        let events = harness.events();
        assert!(events.contains(&"reconnecting".to_string()));
        assert!(events.contains(&"disconnected".to_string()));
        let logs = harness.log.debug_lines();
        assert!(logs.contains(&"[RemoteSessionManager] Reconnecting".to_string()));
        assert!(logs.contains(&"[RemoteSessionManager] Disconnected".to_string()));
    }

    #[test]
    fn manager_forwards_error() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.fire_error("boom");
        assert!(harness.events().contains(&"error:boom".to_string()));
        assert!(harness.log.error_lines().contains(&"boom".to_string()));
    }

    #[test]
    fn manager_routes_sdk_message_via_inbox() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.fire_message(json!({"type": "assistant"}));
        assert!(harness.events().is_empty());
        assert_eq!(harness.manager.drain_inbound(), 1);
        assert!(harness.events().contains(&"message:assistant".to_string()));
    }

    #[test]
    fn manager_permission_request_tracked() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness
            .manager
            .handle_inbound_message(permission_request("req-1", "Read", "tu1"));
        assert!(
            harness
                .events()
                .contains(&"permission:req-1:Read".to_string())
        );
        assert_eq!(harness.manager.pending_permission_requests.len(), 1);
        assert!(
            harness
                .manager
                .pending_permission_requests
                .contains_key("req-1")
        );
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[RemoteSessionManager] Permission request for tool: Read".to_string())
        );
    }

    #[test]
    fn manager_unsupported_control_request_errors() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.manager.handle_inbound_message(json!({
            "type": "control_request",
            "request_id": "req-2",
            "request": {"subtype": "initialize"},
        }));
        let sent = harness.last_sent_json();
        assert_eq!(sent["type"], "control_response");
        assert_eq!(sent["response"]["subtype"], "error");
        assert_eq!(sent["response"]["request_id"], "req-2");
        assert_eq!(
            sent["response"]["error"],
            "Unsupported control request subtype: initialize"
        );
        assert!(harness.manager.pending_permission_requests.is_empty());
        assert!(harness.log.debug_lines().contains(
            &"[RemoteSessionManager] Unsupported control request subtype: initialize".to_string()
        ));
    }

    #[test]
    fn manager_permission_allow_response_payload() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness
            .manager
            .handle_inbound_message(permission_request("req-1", "Read", "tu1"));
        let response = RemotePermissionResponse::Allow {
            updated_input: json!({"path": "y"}),
        };
        assert!(
            harness
                .manager
                .respond_to_permission_request("req-1", &response)
        );
        let sent = harness.last_sent_json();
        assert_eq!(sent["type"], "control_response");
        assert_eq!(sent["response"]["subtype"], "success");
        assert_eq!(sent["response"]["request_id"], "req-1");
        assert_eq!(sent["response"]["response"]["behavior"], "allow");
        assert_eq!(sent["response"]["response"]["updatedInput"]["path"], "y");
        assert!(sent["response"]["response"].get("message").is_none());
        assert!(harness.manager.pending_permission_requests.is_empty());
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[RemoteSessionManager] Sending permission response: allow".to_string())
        );
    }

    #[test]
    fn manager_permission_deny_response_payload() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness
            .manager
            .handle_inbound_message(permission_request("req-1", "Read", "tu1"));
        let response = RemotePermissionResponse::Deny {
            message: "User denied permission".to_string(),
        };
        assert!(
            harness
                .manager
                .respond_to_permission_request("req-1", &response)
        );
        let sent = harness.last_sent_json();
        assert_eq!(sent["response"]["response"]["behavior"], "deny");
        assert_eq!(
            sent["response"]["response"]["message"],
            "User denied permission"
        );
        assert!(sent["response"]["response"].get("updatedInput").is_none());
    }

    #[test]
    fn manager_permission_cancel_removes_and_reports_tool_use_id() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness
            .manager
            .handle_inbound_message(permission_request("req-1", "Read", "tu1"));
        harness.manager.handle_inbound_message(json!({
            "type": "control_cancel_request",
            "request_id": "req-1",
        }));
        assert!(harness.manager.pending_permission_requests.is_empty());
        assert!(harness.events().contains(&"cancel:req-1:tu1".to_string()));
        assert!(
            harness.log.debug_lines().contains(
                &"[RemoteSessionManager] Permission request cancelled: req-1".to_string()
            )
        );
    }

    #[test]
    fn manager_permission_cancel_unknown_reports_none() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.manager.handle_inbound_message(json!({
            "type": "control_cancel_request",
            "request_id": "req-x",
        }));
        assert!(harness.events().contains(&"cancel:req-x:none".to_string()));
    }

    #[test]
    fn manager_control_response_ignored() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.manager.handle_inbound_message(json!({
            "type": "control_response",
            "response": {"ok": true},
        }));
        assert!(harness.events().is_empty());
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[RemoteSessionManager] Received control response".to_string())
        );
    }

    #[test]
    fn manager_respond_unknown_request_errors() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        let response = RemotePermissionResponse::Deny {
            message: "nope".to_string(),
        };
        assert!(
            !harness
                .manager
                .respond_to_permission_request("missing", &response)
        );
        assert!(harness.recorder.sent.borrow().is_empty());
        assert!(harness.log.error_lines().contains(
            &"[RemoteSessionManager] No pending permission request with ID: missing".to_string()
        ));
    }

    #[test]
    fn manager_cancel_session_sends_interrupt() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.manager.cancel_session();
        let sent = harness.last_sent_json();
        assert_eq!(sent["type"], "control_request");
        assert_eq!(sent["request"]["subtype"], "interrupt");
        assert_eq!(sent["request_id"], "id-1");
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[RemoteSessionManager] Sending interrupt signal".to_string())
        );
    }

    #[test]
    fn manager_disconnect_clears_pending() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness
            .manager
            .handle_inbound_message(permission_request("req-1", "Read", "tu1"));
        harness.manager.disconnect();
        assert!(!harness.manager.is_connected());
        assert!(harness.manager.pending_permission_requests.is_empty());
        assert_eq!(*harness.recorder.closed.borrow(), 1);
        assert!(
            harness
                .log
                .debug_lines()
                .contains(&"[RemoteSessionManager] Disconnecting".to_string())
        );
    }

    #[test]
    fn manager_send_message_success() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        let ok = harness
            .manager
            .send_message(&RemoteMessageContent::Text("hello".to_string()), Some("u1"));
        assert!(ok);
        let calls = harness.sender.borrow().calls.borrow().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "sess-1");
        assert_eq!(calls[0].1, json!("hello"));
        assert_eq!(calls[0].2, Some("u1".to_string()));
        assert!(harness.log.error_lines().is_empty());
    }

    #[test]
    fn manager_send_message_failure_logs() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        harness.sender.borrow_mut().result = false;
        let ok = harness.manager.send_message(
            &RemoteMessageContent::Blocks(vec![json!({"type": "text", "text": "x"})]),
            None,
        );
        assert!(!ok);
        assert!(harness.log.error_lines().contains(
            &"[RemoteSessionManager] Failed to send message to session sess-1".to_string()
        ));
    }

    #[test]
    fn manager_out_of_order_requests_are_independent() {
        let mut harness = ManagerHarness::new();
        harness.connect();
        // Deliver request 2 before request 1, and with reversed tool ids.
        harness
            .manager
            .handle_inbound_message(permission_request("req-2", "Bash", "tu-b"));
        harness
            .manager
            .handle_inbound_message(permission_request("req-1", "Read", "tu-a"));
        assert_eq!(harness.manager.pending_permission_requests.len(), 2);

        let allow = RemotePermissionResponse::Allow {
            updated_input: json!({}),
        };
        assert!(
            harness
                .manager
                .respond_to_permission_request("req-1", &allow)
        );
        assert_eq!(harness.last_sent_json()["response"]["request_id"], "req-1");
        assert!(
            harness
                .manager
                .pending_permission_requests
                .contains_key("req-2")
        );

        let deny = RemotePermissionResponse::Deny {
            message: "no".to_string(),
        };
        assert!(
            harness
                .manager
                .respond_to_permission_request("req-2", &deny)
        );
        assert_eq!(harness.last_sent_json()["response"]["request_id"], "req-2");
        assert!(harness.manager.pending_permission_requests.is_empty());
    }

    // -----------------------------------------------------------------------
    // Loopback WebSocket fixtures — the live tungstenite transport
    // -----------------------------------------------------------------------

    /// Bind a loopback listener and hand one accepted WebSocket to `session`
    /// after the real handshake. The captured URI and Authorization header let
    /// a test assert the exact request the connector built.
    fn spawn_loopback_ws<F>(session: F) -> (u16, std::thread::JoinHandle<()>)
    where
        F: FnOnce(tungstenite::WebSocket<std::net::TcpStream>, String, Option<String>)
            + Send
            + 'static,
    {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback WebSocket server");
        let port = listener
            .local_addr()
            .expect("loopback server address")
            .port();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept loopback WebSocket");
            let mut uri = String::new();
            let mut authorization = None;
            let socket = tungstenite::accept_hdr(
                stream,
                |request: &tungstenite::handshake::server::Request, response| {
                    uri = request.uri().to_string();
                    authorization = request
                        .headers()
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    Ok::<_, tungstenite::handshake::server::ErrorResponse>(response)
                },
            )
            .expect("WebSocket handshake");
            session(socket, uri, authorization);
        });
        (port, handle)
    }

    fn read_loopback_text(
        socket: &mut tungstenite::WebSocket<std::net::TcpStream>,
    ) -> Option<String> {
        loop {
            match socket.read() {
                Ok(tungstenite::Message::Text(text)) => return Some(text.to_string()),
                Ok(tungstenite::Message::Close(_)) => return None,
                Ok(_) => {}
                Err(tungstenite::Error::ConnectionClosed)
                | Err(tungstenite::Error::AlreadyClosed) => return None,
                Err(error) => panic!("server WebSocket read failed: {error}"),
            }
        }
    }

    #[test]
    fn loopback_tungstenite_connect_send_receive_close() {
        let (port, server) = spawn_loopback_ws(|mut socket, uri, authorization| {
            assert_eq!(
                uri,
                "/v1/sessions/ws/sess-1/subscribe?organization_uuid=org-1"
            );
            assert_eq!(authorization.as_deref(), Some("Bearer loop-token"));
            socket
                .send(tungstenite::Message::Text(
                    r#"{"type":"assistant","uuid":"u1"}"#.to_string().into(),
                ))
                .expect("server send");
            let response = read_loopback_text(&mut socket).expect("client control response");
            let response: Value = serde_json::from_str(&response).expect("response JSON");
            assert_eq!(response["type"], "control_response");
            assert_eq!(response["response"]["subtype"], "success");
            assert!(
                read_loopback_text(&mut socket).is_none(),
                "expected the client close frame"
            );
        });

        let mut connector = TungsteniteConnector::new(500);
        let request = ConnectRequest {
            url: format!(
                "ws://127.0.0.1:{port}/v1/sessions/ws/sess-1/subscribe?organization_uuid=org-1"
            ),
            headers: vec![
                ("Authorization".to_string(), "Bearer loop-token".to_string()),
                ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ],
        };
        let mut socket = connector.open(&request).expect("loopback connect");
        match socket.try_recv_text() {
            SocketPoll::Text(text) => {
                assert_eq!(text, r#"{"type":"assistant","uuid":"u1"}"#)
            }
            other => panic!("expected a text frame, got {other:?}"),
        }
        socket.send(r#"{"type":"control_response","response":{"subtype":"success"}}"#);
        socket.close();
        server.join().expect("loopback server thread");
    }

    #[test]
    fn loopback_tungstenite_connect_failure_is_reported() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        drop(listener);

        let mut connector = TungsteniteConnector::default();
        match connector.open(&ConnectRequest {
            url: format!("ws://127.0.0.1:{port}/v1/sessions/ws/sess-1/subscribe"),
            headers: Vec::new(),
        }) {
            Err(error) => assert!(!error.is_empty()),
            Ok(_) => panic!("connect to a closed port unexpectedly succeeded"),
        }
    }

    #[test]
    fn loopback_connector_rejects_header_newlines() {
        let mut connector = TungsteniteConnector::default();
        match connector.open(&ConnectRequest {
            url: "ws://127.0.0.1:1/v1/sessions/ws/sess-1/subscribe".to_string(),
            headers: vec![("Authorization".to_string(), "Bearer a\r\nb".to_string())],
        }) {
            Err(error) => assert!(error.contains("newlines"), "unexpected error: {error}"),
            Ok(_) => panic!("header injection unexpectedly succeeded"),
        }
    }

    #[test]
    fn loopback_sessions_websocket_receives_and_classifies_permanent_close() {
        let (port, server) = spawn_loopback_ws(|mut socket, uri, authorization| {
            assert_eq!(
                uri,
                "/v1/sessions/ws/sess-1/subscribe?organization_uuid=org-1"
            );
            assert_eq!(authorization.as_deref(), Some("Bearer access-123"));
            socket
                .send(tungstenite::Message::Text(
                    r#"{"type":"system","subtype":"init","model":"claude-x","uuid":"i1"}"#
                        .to_string()
                        .into(),
                ))
                .expect("server send");
            socket
                .close(Some(tungstenite::protocol::CloseFrame {
                    code: tungstenite::protocol::frame::coding::CloseCode::Library(4003),
                    reason: "unauthorized".into(),
                }))
                .expect("server close");
            let _ = socket.read();
        });

        let events = Rc::new(RefCell::new(Vec::new()));
        let callbacks = SessionsWebSocketCallbacks {
            on_message: Some(Box::new({
                let events = Rc::clone(&events);
                move |message: Value| {
                    events.borrow_mut().push(format!(
                        "message:{}",
                        message.get("type").and_then(Value::as_str).unwrap_or("?")
                    ));
                }
            })),
            on_close: Some(Box::new({
                let events = Rc::clone(&events);
                move || events.borrow_mut().push("close".to_string())
            })),
            ..SessionsWebSocketCallbacks::default()
        };
        let scheduler = SharedScheduler::new();
        let mut ws = SessionsWebSocket::new(SessionsWebSocketConfig {
            session_id: "sess-1".to_string(),
            org_uuid: "org-1".to_string(),
            token_source: token_source("access-123"),
            callbacks,
            connector: Box::new(TungsteniteConnector::new(500)),
            scheduler: Box::new(scheduler.clone()),
            id_generator: Box::new(SeqIds(Rc::new(RefCell::new(0)))),
            log: Box::new(NoopLog),
            // The connector normalizes http to ws, so a loopback base URL works
            // through the legacy-derived `websocket_base_url` unchanged.
            base_api_url: format!("http://127.0.0.1:{port}"),
        });

        assert!(ws.connect_blocking());
        assert_eq!(
            ws.poll_socket(),
            SessionsPoll::Inbound(InboundOutcome::Delivered)
        );
        assert_eq!(
            ws.poll_socket(),
            SessionsPoll::Closed(CloseDisposition::Permanent { code: 4003 })
        );
        assert!(scheduler.pending_ids().is_empty());
        let events = events.borrow().clone();
        assert!(events.contains(&"message:system".to_string()));
        assert!(events.contains(&"close".to_string()));
        server.join().expect("loopback server thread");
    }

    struct LoopbackFactory {
        base_api_url: String,
        scheduler: SharedScheduler,
    }

    impl SessionsWebSocketFactory for LoopbackFactory {
        fn create(&mut self, config: SessionsWebSocketFactoryConfig) -> SessionsWebSocket {
            SessionsWebSocket::new(SessionsWebSocketConfig {
                session_id: config.session_id,
                org_uuid: config.org_uuid,
                token_source: config.token_source,
                callbacks: config.callbacks,
                connector: Box::new(TungsteniteConnector::new(500)),
                scheduler: Box::new(self.scheduler.clone()),
                id_generator: Box::new(RandomIdGenerator),
                log: config.log,
                base_api_url: self.base_api_url.clone(),
            })
        }
    }

    #[test]
    fn loopback_manager_permission_round_trip() {
        let (port, server) = spawn_loopback_ws(|mut socket, uri, authorization| {
            assert_eq!(
                uri,
                "/v1/sessions/ws/sess-1/subscribe?organization_uuid=org-1"
            );
            assert_eq!(authorization.as_deref(), Some("Bearer access-123"));
            socket
                .send(tungstenite::Message::Text(
                    permission_request("req-1", "Read", "tu1")
                        .to_string()
                        .into(),
                ))
                .expect("server send");
            let response = read_loopback_text(&mut socket).expect("permission response");
            let response: Value = serde_json::from_str(&response).expect("response JSON");
            assert_eq!(response["type"], "control_response");
            assert_eq!(response["response"]["subtype"], "success");
            assert_eq!(response["response"]["request_id"], "req-1");
            assert_eq!(response["response"]["response"]["behavior"], "allow");
            assert_eq!(
                response["response"]["response"]["updatedInput"]["path"],
                "y"
            );
            assert!(
                read_loopback_text(&mut socket).is_none(),
                "expected disconnect close frame"
            );
        });

        let events = Rc::new(RefCell::new(Vec::new()));
        let callbacks = RemoteSessionCallbacks {
            on_permission_request: Some(Box::new({
                let events = Rc::clone(&events);
                move |request: Value, request_id: &str| {
                    events.borrow_mut().push(format!(
                        "permission:{request_id}:{}",
                        request
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                    ));
                }
            })),
            on_connected: Some(Box::new({
                let events = Rc::clone(&events);
                move || events.borrow_mut().push("connected".to_string())
            })),
            on_disconnected: Some(Box::new({
                let events = Rc::clone(&events);
                move || events.borrow_mut().push("disconnected".to_string())
            })),
            ..RemoteSessionCallbacks::default()
        };
        let deps = RemoteSessionManagerDeps {
            token_source: token_source("access-123"),
            ws_factory: Box::new(LoopbackFactory {
                base_api_url: format!("http://127.0.0.1:{port}"),
                scheduler: SharedScheduler::new(),
            }),
            event_sender: Box::new(SharedEventSender(Rc::new(RefCell::new(
                RecorderEventSender {
                    calls: Rc::new(RefCell::new(Vec::new())),
                    result: true,
                },
            )))),
            log: Box::new(NoopLog),
        };
        let mut manager = RemoteSessionManager::new(
            create_remote_session_config("sess-1", "org-1", false, false),
            callbacks,
            deps,
        );

        manager.connect();
        assert!(manager.is_connected());
        for _ in 0..20 {
            manager.poll_inbound();
            if events
                .borrow()
                .iter()
                .any(|event| event.starts_with("permission:"))
            {
                break;
            }
        }
        assert!(
            events
                .borrow()
                .contains(&"permission:req-1:Read".to_string())
        );

        let allow = RemotePermissionResponse::Allow {
            updated_input: json!({"path": "y"}),
        };
        assert!(manager.respond_to_permission_request("req-1", &allow));
        manager.disconnect();
        assert!(manager.pending_permission_requests.is_empty());
        server.join().expect("loopback server thread");
    }
}
