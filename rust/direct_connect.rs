//! Direct-connect session layer (`src/server/`).
//!
//! This is the client half of legacy's direct-connect protocol:
//!
//! * `createDirectConnectSession.ts` — POST `${serverUrl}/sessions`, validate
//!   `{session_id, ws_url, work_dir?}`, return a [`DirectConnectConfig`].
//! * `directConnectManager.ts` — a WebSocket control plane whose text frames
//!   carry newline-delimited SDK JSON. Control requests become permission
//!   events; unsupported subtypes get an error response so the server never
//!   waits for a reply that will not come.
//! * `types.ts` — `connectResponseSchema` is [`parse_session_response`]. The
//!   remaining exports (`ServerConfig`, `SessionState`, `SessionInfo`,
//!   `SessionIndexEntry`, `SessionIndex`) describe the server host, which this
//!   tree does not contain and this lane does not port; see the lane report.
//!
//! Legacy's `src/server/parseConnectUrl.js` is absent from this restored tree.
//! [`normalize_open_target`] and [`normalize_unix_open_target`] implement the
//! `cc://` and `cc+unix://` rules inferred from `src/main.tsx:615-647` and the
//! existing Rust extension this module replaces.
//!
//! The manager is synchronous: `connect`, then `read_event` until
//! [`DirectConnectEvent::Disconnected`]. Legacy's callback object is preserved
//! as [`DirectConnectCallbacks`] and every event is also returned, so a host
//! without a React effect loop can drive the same lifecycle. There is no
//! automatic reconnect, matching the legacy manager (its only close reaction is
//! `onDisconnected`).

use std::collections::VecDeque;
use std::fmt;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::remote_session::RemotePermissionResponse;

const DIRECT_CONNECT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const DIRECT_CONNECT_READ_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_DIRECT_CONNECT_HTTP_BODY_BYTES: usize = 1024 * 1024;

/// `DirectConnectConfig` (`directConnectManager.ts:13-18`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectConnectConfig {
    pub server_url: String,
    pub session_id: String,
    pub ws_url: String,
    pub auth_token: Option<String>,
}

/// `DirectConnectError` (`createDirectConnectSession.ts:11-16`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectConnectError {
    message: String,
}

impl DirectConnectError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for DirectConnectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DirectConnectError {}

/// The validated `connectResponseSchema` object
/// (`src/server/types.ts:5-11`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectResponse {
    pub session_id: String,
    pub ws_url: String,
    pub work_dir: Option<String>,
}

/// Return value of `createDirectConnectSession`
/// (`createDirectConnectSession.ts:36-39`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectConnectSession {
    pub config: DirectConnectConfig,
    pub work_dir: Option<String>,
}

/// The destructured argument object of `createDirectConnectSession`
/// (`createDirectConnectSession.ts:26-35`).
pub struct CreateSessionRequest<'a> {
    pub server_url: &'a str,
    pub auth_token: Option<&'a str>,
    pub cwd: &'a Path,
    pub dangerously_skip_permissions: bool,
}

/// `DirectConnectCallbacks` (`directConnectManager.ts:20-29`).
///
/// The callbacks are observers: every one of them is also delivered as a
/// [`DirectConnectEvent`] from [`DirectConnectSessionManager::read_event`], so a
/// caller is free to use either shape.
#[derive(Default)]
pub struct DirectConnectCallbacks {
    pub on_message: Option<Box<dyn FnMut(Value)>>,
    pub on_permission_request: Option<Box<dyn FnMut(Value, String)>>,
    pub on_connected: Option<Box<dyn FnMut()>>,
    pub on_disconnected: Option<Box<dyn FnMut()>>,
    pub on_error: Option<Box<dyn FnMut(DirectConnectError)>>,
}

/// One observable event from the control plane.
#[derive(Clone, Debug, PartialEq)]
pub enum DirectConnectEvent {
    /// An SDK message the manager forwards (assistant, result, system, …).
    Message(Value),
    /// `control_request` with subtype `can_use_tool`.
    PermissionRequest { request: Value, request_id: String },
    /// The socket closed, failed, or was disconnected.
    Disconnected,
}

/// Headless prompt runner shared by `codeness open` and `codeness server connect`.
///
/// Legacy's `connectHeadless.ts` is absent from the restored tree; this keeps
/// the shape the existing Rust extension had: send one user turn, print every
/// forwarded SDK message as compact JSON, auto-answer tool permission requests
/// with `--dangerously-skip-permissions` and deny them otherwise.
pub fn run_headless(
    config: &DirectConnectConfig,
    prompt: &str,
    skip_permissions: bool,
    output: &mut dyn Write,
) -> Result<(), DirectConnectError> {
    let mut manager =
        DirectConnectSessionManager::new(config.clone(), DirectConnectCallbacks::default());
    manager.connect()?;
    let content = json!([{"type": "text", "text": prompt}]);
    if !manager.send_message(&content) {
        return Err(DirectConnectError::new(
            "direct-connect WebSocket is not open",
        ));
    }
    loop {
        match manager.read_event()? {
            DirectConnectEvent::Message(message) => {
                writeln!(output, "{message}").map_err(|error| {
                    DirectConnectError::new(format!(
                        "could not write direct-connect output: {error}"
                    ))
                })?;
            }
            DirectConnectEvent::PermissionRequest {
                request,
                request_id,
            } => {
                let result = headless_permission_result(&request, skip_permissions);
                manager.respond_to_permission_request(&request_id, &result);
            }
            DirectConnectEvent::Disconnected => {
                manager.disconnect();
                return Ok(());
            }
        }
    }
}

/// `cc+unix://` transport availability (`src/main.tsx:615-647`).
///
/// The socket transport is Unix-only; on Windows every validated target is
/// refused with the message `commands.rs` already renders for `open` and
/// `server connect`. Returning `None` on a Unix host keeps the naming in one
/// place for the host that grows the socket arm.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn unix_transport_refusal(socket_path: &str) -> Option<DirectConnectError> {
    if cfg!(unix) {
        return None;
    }
    Some(DirectConnectError::new(format!(
        "cc+unix:// direct-connect sockets require a Unix host: {socket_path}"
    )))
}

/// The terminal message of one interactive turn: the SDK's `result` object
/// (`src/server/directConnectManager.ts:65-83` forwards it verbatim).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_result_message(message: &Value) -> bool {
    message.get("type").and_then(Value::as_str) == Some("result")
}

/// How one interactive turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TurnOutcome {
    /// A `result` message arrived; the REPL is ready for the next prompt.
    Complete,
    /// The server closed the socket; the host exits.
    Disconnected,
}

/// The manager surface one interactive turn needs, so a test can drive the
/// turn without a socket.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait DirectConnectTurnEndpoint {
    fn read_event(&mut self) -> Result<DirectConnectEvent, DirectConnectError>;
    fn respond_to_permission_request(
        &mut self,
        request_id: &str,
        result: &RemotePermissionResponse,
    ) -> bool;
}

impl DirectConnectTurnEndpoint for DirectConnectSessionManager {
    fn read_event(&mut self) -> Result<DirectConnectEvent, DirectConnectError> {
        DirectConnectSessionManager::read_event(self)
    }

    fn respond_to_permission_request(
        &mut self,
        request_id: &str,
        result: &RemotePermissionResponse,
    ) -> bool {
        DirectConnectSessionManager::respond_to_permission_request(self, request_id, result)
    }
}

/// One interactive turn: forward every SDK message to `output`, auto-answer
/// permission requests, and stop at the `result` object that ends the turn.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn drain_interactive_turn(
    endpoint: &mut dyn DirectConnectTurnEndpoint,
    output: &mut dyn Write,
    skip_permissions: bool,
) -> Result<TurnOutcome, DirectConnectError> {
    loop {
        match endpoint.read_event()? {
            DirectConnectEvent::Message(message) => {
                writeln!(output, "{message}").map_err(|error| {
                    DirectConnectError::new(format!(
                        "could not write direct-connect output: {error}"
                    ))
                })?;
                if is_result_message(&message) {
                    return Ok(TurnOutcome::Complete);
                }
            }
            DirectConnectEvent::PermissionRequest {
                request,
                request_id,
            } => {
                let result = headless_permission_result(&request, skip_permissions);
                endpoint.respond_to_permission_request(&request_id, &result);
            }
            DirectConnectEvent::Disconnected => return Ok(TurnOutcome::Disconnected),
        }
    }
}

/// Interactive REPL direct-connect host: the non-`-p` half of
/// `src/main.tsx:615-647`, where the URL is stripped from argv and the TUI
/// keeps running. Prompts come from `input`; `EOF` and `/exit` close the
/// session. `rewrite_connect_argv` names the missing host with
/// [`ConnectArgvRewrite::Interactive`]; this is that host.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn run_interactive(
    config: &DirectConnectConfig,
    input: &mut dyn std::io::BufRead,
    output: &mut dyn Write,
    skip_permissions: bool,
) -> Result<(), DirectConnectError> {
    let mut manager =
        DirectConnectSessionManager::new(config.clone(), DirectConnectCallbacks::default());
    manager.connect()?;
    let mut line = String::new();
    loop {
        write!(output, "> ")
            .and_then(|()| output.flush())
            .map_err(|error| {
                DirectConnectError::new(format!("could not write direct-connect prompt: {error}"))
            })?;
        line.clear();
        let read = input.read_line(&mut line).map_err(|error| {
            DirectConnectError::new(format!("could not read direct-connect input: {error}"))
        })?;
        if read == 0 {
            break;
        }
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if matches!(text, "/exit" | "/quit") {
            break;
        }
        let content = json!([{"type": "text", "text": text}]);
        if !manager.send_message(&content) {
            return Err(DirectConnectError::new(
                "direct-connect WebSocket is not open",
            ));
        }
        if drain_interactive_turn(&mut manager, output, skip_permissions)?
            == TurnOutcome::Disconnected
        {
            break;
        }
    }
    manager.disconnect();
    Ok(())
}

/// `createDirectConnectSession` (`createDirectConnectSession.ts:26-88`).
///
/// The endpoint is `${serverUrl}/sessions`; `dangerously_skip_permissions` is
/// present only when truthy, exactly as the legacy spread
/// (`:54-56`). Network, HTTP and response-shape failures become
/// [`DirectConnectError`] with legacy's message prefixes. The TLS gate for a
/// bearer-authenticated non-loopback endpoint is Rust-only hardening (the
/// legacy extension's rule), kept because the token is sent on this request.
pub fn create_direct_connect_session(
    request: CreateSessionRequest<'_>,
) -> Result<DirectConnectSession, DirectConnectError> {
    let parsed = reqwest::Url::parse(request.server_url).map_err(|error| {
        DirectConnectError::new(format!(
            "Failed to connect to server at {}: {error}",
            request.server_url
        ))
    })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.username() != ""
        || parsed.password().is_some()
    {
        return Err(DirectConnectError::new(
            "direct-connect session creation requires an http(s) URL without credentials",
        ));
    }
    validate_authenticated_transport(
        &parsed,
        request.auth_token,
        "direct-connect session creation",
    )?;

    let endpoint = format!("{}/sessions", request.server_url.trim_end_matches('/'));
    let body = session_body(request.cwd, request.dangerously_skip_permissions);
    let body_text =
        serde_json::to_string(&body).expect("a serde_json::Value always serializes to JSON text");
    let client = reqwest::blocking::Client::builder()
        .timeout(DIRECT_CONNECT_HTTP_TIMEOUT)
        .build()
        .map_err(|error| {
            DirectConnectError::new(format!(
                "Failed to create direct-connect HTTP client: {error}"
            ))
        })?;
    let mut builder = client.post(endpoint);
    for (name, value) in session_headers(request.auth_token) {
        builder = builder.header(name, value);
    }
    let response = builder.body(body_text).send().map_err(|error| {
        DirectConnectError::new(format!(
            "Failed to connect to server at {}: {error}",
            request.server_url
        ))
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(DirectConnectError::new(format!(
            "Failed to create session: {} {}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        )));
    }
    let value = read_json_bounded(response, MAX_DIRECT_CONNECT_HTTP_BODY_BYTES)
        .map_err(|error| DirectConnectError::new(format!("Invalid session response: {error}")))?;
    let response = parse_session_response(&value)?;
    Ok(DirectConnectSession {
        config: DirectConnectConfig {
            server_url: request.server_url.to_owned(),
            session_id: response.session_id,
            ws_url: response.ws_url,
            auth_token: request.auth_token.map(str::to_owned),
        },
        work_dir: response.work_dir,
    })
}

fn read_json_bounded(
    response: reqwest::blocking::Response,
    limit: usize,
) -> std::result::Result<Value, String> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(format!("response body exceeds {limit} bytes"));
    }
    let mut bytes = Vec::new();
    response
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > limit {
        return Err(format!("response body exceeds {limit} bytes"));
    }
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

/// `connectResponseSchema().safeParse(...)` (`types.ts:5-11`).
pub(crate) fn parse_session_response(value: &Value) -> Result<ConnectResponse, DirectConnectError> {
    let object = value.as_object().ok_or_else(|| {
        invalid_session_response(format!(
            "expected an object, received {}",
            json_type_name(value)
        ))
    })?;
    let session_id = required_string(object.get("session_id"), "session_id")?;
    let ws_url = required_string(object.get("ws_url"), "ws_url")?;
    let work_dir = match object.get("work_dir") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(value) => {
            return Err(invalid_session_response(format!(
                "work_dir: expected string, received {}",
                json_type_name(value)
            )));
        }
    };
    Ok(ConnectResponse {
        session_id,
        ws_url,
        work_dir,
    })
}

fn required_string(value: Option<&Value>, field: &str) -> Result<String, DirectConnectError> {
    match value {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(value) => Err(invalid_session_response(format!(
            "{field}: expected string, received {}",
            json_type_name(value)
        ))),
        None => Err(invalid_session_response(format!(
            "{field}: expected string, received undefined"
        ))),
    }
}

fn invalid_session_response(detail: impl fmt::Display) -> DirectConnectError {
    DirectConnectError::new(format!("Invalid session response: {detail}"))
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `headers` construction in `createDirectConnectSession.ts:40-45` and
/// `directConnectManager.ts:51-54`: `content-type` first, then
/// `authorization: Bearer <token>` only when a token is present.
pub(crate) fn session_headers(auth_token: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    if let Some(token) = auth_token {
        headers.push(("authorization".to_owned(), format!("Bearer {token}")));
    }
    headers
}

pub(crate) fn session_body(cwd: &Path, dangerously_skip_permissions: bool) -> Value {
    let mut body = json!({"cwd": cwd.to_string_lossy()});
    if dangerously_skip_permissions {
        body["dangerously_skip_permissions"] = json!(true);
    }
    body
}

/// `normalize_open_target` from the existing Rust `open`/`server` extension.
///
/// `cc://host` becomes `https://host`; an embedded `authToken`/`auth_token`/
/// `token` query value becomes the bearer token and is removed from the URL.
/// `http(s)://` and `ws(s)://` targets pass through. Embedded credentials and
/// other schemes are refused.
pub fn normalize_open_target(target: &str) -> Result<(String, Option<String>), DirectConnectError> {
    let raw = if let Some(value) = target.strip_prefix("cc://") {
        if value.starts_with("http://")
            || value.starts_with("https://")
            || value.starts_with("ws://")
            || value.starts_with("wss://")
        {
            value.to_owned()
        } else if value.is_empty() {
            return Err(DirectConnectError::new(
                "cc:// URL is missing a server host",
            ));
        } else {
            format!("https://{value}")
        }
    } else {
        target.to_owned()
    };
    let mut parsed = reqwest::Url::parse(&raw).map_err(|error| {
        DirectConnectError::new(format!("invalid direct-connect URL: {raw}: {error}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss") {
        return Err(DirectConnectError::new(
            "direct-connect URL must use cc://, http(s)://, or ws(s)://",
        ));
    }
    if parsed.username() != "" || parsed.password().is_some() {
        return Err(DirectConnectError::new(
            "direct-connect URL cannot contain embedded credentials",
        ));
    }
    let mut embedded_token = None;
    let query = parsed
        .query_pairs()
        .filter_map(|(name, value)| {
            if matches!(name.as_ref(), "authToken" | "auth_token" | "token") {
                if embedded_token.is_none() && !value.is_empty() {
                    embedded_token = Some(value.into_owned());
                }
                None
            } else {
                Some((name.into_owned(), value.into_owned()))
            }
        })
        .collect::<Vec<_>>();
    parsed.set_query(None);
    if !query.is_empty() {
        let mut pairs = parsed.query_pairs_mut();
        for (name, value) in query {
            pairs.append_pair(&name, &value);
        }
    }
    Ok((parsed.to_string(), embedded_token))
}

/// `cc+unix:///absolute/socket/path?authToken=...`
/// (`src/main.tsx:615-647`). The socket transport itself is Unix-only and was
/// deleted with the non-Windows targets; parsing is kept so Windows can reject
/// a validated target with the same message it always did.
pub fn normalize_unix_open_target(
    target: &str,
) -> Result<(String, Option<String>), DirectConnectError> {
    let parsed = reqwest::Url::parse(target).map_err(|error| {
        DirectConnectError::new(format!(
            "invalid cc+unix direct-connect URL: {target}: {error}"
        ))
    })?;
    if parsed.scheme() != "cc+unix" {
        return Err(DirectConnectError::new(
            "direct-connect Unix target must use cc+unix://",
        ));
    }
    if parsed.username() != "" || parsed.password().is_some() {
        return Err(DirectConnectError::new(
            "cc+unix direct-connect URL cannot contain embedded credentials",
        ));
    }
    if parsed.host_str().is_some() || !parsed.path().starts_with('/') {
        return Err(DirectConnectError::new(
            "cc+unix direct-connect URL must contain an absolute socket path",
        ));
    }
    let socket_path = percent_decode_url_path(parsed.path())?;
    if socket_path.is_empty() || socket_path.as_bytes().contains(&0) {
        return Err(DirectConnectError::new(
            "cc+unix direct-connect URL is missing a socket path",
        ));
    }
    let mut embedded_token = None;
    for (name, value) in parsed.query_pairs() {
        if matches!(name.as_ref(), "authToken" | "auth_token" | "token")
            && embedded_token.is_none()
            && !value.is_empty()
        {
            embedded_token = Some(value.into_owned());
        }
    }
    Ok((socket_path, embedded_token))
}

fn percent_decode_url_path(path: &str) -> Result<String, DirectConnectError> {
    let mut bytes = Vec::with_capacity(path.len());
    let mut chars = path.as_bytes().iter().copied();
    while let Some(byte) = chars.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let high = chars
            .next()
            .ok_or_else(|| DirectConnectError::new("invalid percent escape in socket path"))?;
        let low = chars
            .next()
            .ok_or_else(|| DirectConnectError::new("invalid percent escape in socket path"))?;
        let hex = |value: u8| -> Option<u8> {
            match value {
                b'0'..=b'9' => Some(value - b'0'),
                b'a'..=b'f' => Some(value - b'a' + 10),
                b'A'..=b'F' => Some(value - b'A' + 10),
                _ => None,
            }
        };
        let high = hex(high)
            .ok_or_else(|| DirectConnectError::new("invalid percent escape in socket path"))?;
        let low = hex(low)
            .ok_or_else(|| DirectConnectError::new("invalid percent escape in socket path"))?;
        bytes.push((high << 4) | low);
    }
    String::from_utf8(bytes).map_err(|_| DirectConnectError::new("socket path is not valid UTF-8"))
}

/// Rust-only hardening retained from the previous `server`/`open` extension:
/// a bearer token must not travel over plaintext to a non-loopback endpoint.
pub fn validate_authenticated_transport(
    url: &reqwest::Url,
    auth_token: Option<&str>,
    operation: &str,
) -> Result<(), DirectConnectError> {
    if auth_token.is_none()
        || !matches!(url.scheme(), "http" | "ws")
        || matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
        )
    {
        return Ok(());
    }
    Err(DirectConnectError::new(format!(
        "{operation} requires HTTPS/WSS for bearer-authenticated remote endpoints"
    )))
}

/// `connect_websocket` URL validation: `ws://`/`wss://` only, no embedded
/// credentials.
pub fn validate_websocket_url(url: &str) -> Result<reqwest::Url, DirectConnectError> {
    let parsed = reqwest::Url::parse(url).map_err(|error| {
        DirectConnectError::new(format!("invalid WebSocket URL: {url}: {error}"))
    })?;
    if !matches!(parsed.scheme(), "ws" | "wss") {
        return Err(DirectConnectError::new(
            "direct-connect requires a ws:// or wss:// URL",
        ));
    }
    if parsed.username() != "" || parsed.password().is_some() {
        return Err(DirectConnectError::new(
            "direct-connect WebSocket URL cannot contain embedded credentials",
        ));
    }
    Ok(parsed)
}

/// URL validation plus the bearer-token TLS gate, including a token embedded in
/// the query string (`?token=...`), which the old `connect_websocket` treated
/// as authenticated for this check.
pub fn validate_websocket_transport(
    url: &str,
    auth_token: Option<&str>,
) -> Result<reqwest::Url, DirectConnectError> {
    let parsed = validate_websocket_url(url)?;
    let query_auth = parsed.query_pairs().any(|(name, value)| {
        matches!(name.as_ref(), "authToken" | "auth_token" | "token") && !value.is_empty()
    });
    validate_authenticated_transport(
        &parsed,
        auth_token.or(query_auth.then_some("")),
        "direct-connect WebSocket",
    )?;
    Ok(parsed)
}

/// One text frame's worth of protocol output.
///
/// `events` are delivered to the caller/callbacks; `outgoing` are immediate
/// error responses for unsupported `control_request` subtypes. Legacy sends
/// those from inside its message handler so the server does not hang
/// (`directConnectManager.ts:86-98`).
pub(crate) fn parse_inbound_frame(data: &str) -> (Vec<DirectConnectEvent>, Vec<Value>) {
    let mut events = Vec::new();
    let mut outgoing = Vec::new();
    for line in data.split('\n').filter(|line| !line.trim().is_empty()) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(object) = message.as_object() else {
            continue;
        };
        let Some(kind) = object.get("type").and_then(Value::as_str) else {
            continue;
        };
        if kind == "control_request" {
            let request = object.get("request").cloned().unwrap_or(Value::Null);
            let subtype = request.get("subtype").and_then(Value::as_str).unwrap_or("");
            let request_id = object.get("request_id").and_then(Value::as_str);
            if subtype == "can_use_tool" {
                events.push(DirectConnectEvent::PermissionRequest {
                    request,
                    request_id: request_id.unwrap_or("").to_owned(),
                });
            } else {
                outgoing.push(error_control_response(
                    request_id,
                    &format!("Unsupported control request subtype: {subtype}"),
                ));
            }
            continue;
        }
        let filtered = matches!(
            kind,
            "control_response"
                | "keep_alive"
                | "control_cancel_request"
                | "streamlined_text"
                | "streamlined_tool_use_summary"
        ) || (kind == "system"
            && object.get("subtype").and_then(Value::as_str) == Some("post_turn_summary"));
        if !filtered {
            events.push(DirectConnectEvent::Message(message));
        }
    }
    (events, outgoing)
}

/// `sendMessage` (`directConnectManager.ts:125-142`).
pub(crate) fn user_message(content: &Value) -> Value {
    json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content,
        },
        "parent_tool_use_id": null,
        "session_id": "",
    })
}

/// `respondToPermissionRequest` (`directConnectManager.ts:144-167`).
pub(crate) fn control_response_value(request_id: &str, result: &RemotePermissionResponse) -> Value {
    let response = match result {
        RemotePermissionResponse::Allow { updated_input } => json!({
            "behavior": "allow",
            "updatedInput": updated_input,
        }),
        RemotePermissionResponse::Deny { message } => json!({
            "behavior": "deny",
            "message": message,
        }),
    };
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": response,
        },
    })
}

fn error_control_response(request_id: Option<&str>, error: &str) -> Value {
    let mut response = json!({
        "subtype": "error",
        "error": error,
    });
    if let Some(request_id) = request_id {
        response["request_id"] = json!(request_id);
    }
    json!({
        "type": "control_response",
        "response": response,
    })
}

/// `sendInterrupt` (`directConnectManager.ts:169-186`).
#[allow(dead_code)]
pub(crate) fn interrupt_request(request_id: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "interrupt",
        },
    })
}

/// Headless permission answer retained from the previous Rust extension:
/// allow with the original input when bypassing, otherwise deny with a visible
/// reason (a headless run has no UI to ask).
pub(crate) fn headless_permission_result(
    request: &Value,
    allow_tools: bool,
) -> RemotePermissionResponse {
    if allow_tools {
        RemotePermissionResponse::Allow {
            updated_input: request
                .get("input")
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default())),
        }
    } else {
        RemotePermissionResponse::Deny {
            message: "Tool approval is unavailable in headless Rust server connect".to_owned(),
        }
    }
}

type WsSocket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>;

fn set_ws_read_timeout(socket: &mut WsSocket, timeout: Duration) {
    let timeout = Some(timeout.max(Duration::from_millis(1)));
    match socket.get_mut() {
        tungstenite::stream::MaybeTlsStream::Plain(stream) => {
            let _ = stream.set_read_timeout(timeout);
        }
        tungstenite::stream::MaybeTlsStream::Rustls(stream) => {
            let _ = stream.get_mut().set_read_timeout(timeout);
        }
        _ => {}
    }
}

fn is_ws_read_timeout(error: &tungstenite::Error) -> bool {
    matches!(
        error,
        tungstenite::Error::Io(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            )
    )
}

/// `DirectConnectSessionManager` (`directConnectManager.ts:40-213`).
pub struct DirectConnectSessionManager {
    config: DirectConnectConfig,
    callbacks: DirectConnectCallbacks,
    socket: Option<WsSocket>,
    connected: bool,
    disconnected_emitted: bool,
    pending_events: VecDeque<DirectConnectEvent>,
    read_timeout: Duration,
}

impl DirectConnectSessionManager {
    pub fn new(config: DirectConnectConfig, callbacks: DirectConnectCallbacks) -> Self {
        Self {
            config,
            callbacks,
            socket: None,
            connected: false,
            disconnected_emitted: false,
            pending_events: VecDeque::new(),
            read_timeout: DIRECT_CONNECT_READ_TIMEOUT,
        }
    }

    /// Bound one blocking WebSocket read. A peer that sends nothing is failed
    /// instead of parking the session forever; tests lower this to milliseconds.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn set_read_timeout(&mut self, timeout: Duration) {
        self.read_timeout = timeout;
    }

    /// `connect()` (`directConnectManager.ts:50-123`).
    ///
    /// The handshake is synchronous here, so a failed connection returns the
    /// same `WebSocket connection error` the legacy `error` callback carries
    /// and still fires `onDisconnected` once (legacy's `close` event follows
    /// the `error` event).
    pub fn connect(&mut self) -> Result<(), DirectConnectError> {
        if self.connected {
            return Ok(());
        }
        self.disconnected_emitted = false;
        let parsed =
            validate_websocket_transport(&self.config.ws_url, self.config.auth_token.as_deref())?;
        let request = websocket_request(&parsed, self.config.auth_token.as_deref())?;
        match tungstenite::connect(request) {
            Ok((mut socket, _response)) => {
                set_ws_read_timeout(&mut socket, self.read_timeout);
                self.socket = Some(socket);
                self.connected = true;
                self.emit_connected();
                Ok(())
            }
            Err(error) => {
                let error = DirectConnectError::new(format!("WebSocket connection error: {error}"));
                self.emit_error(&error);
                self.emit_disconnected();
                Err(error)
            }
        }
    }

    /// Read and dispatch one event. Closing the socket yields
    /// [`DirectConnectEvent::Disconnected`] once; subsequent calls keep
    /// returning it without re-firing the callback.
    pub fn read_event(&mut self) -> Result<DirectConnectEvent, DirectConnectError> {
        if let Some(event) = self.pending_events.pop_front() {
            self.dispatch_event(&event);
            return Ok(event);
        }
        loop {
            enum Step {
                Frame {
                    events: Vec<DirectConnectEvent>,
                    outgoing: Vec<Value>,
                },
                Ping(tungstenite::Bytes),
                Ignored,
                Closed,
                Failed(DirectConnectError),
            }
            let step = {
                let read_timeout = self.read_timeout;
                let Some(socket) = self.socket.as_mut() else {
                    self.emit_disconnected();
                    return Ok(DirectConnectEvent::Disconnected);
                };
                match socket.read() {
                    Ok(tungstenite::Message::Text(text)) => {
                        let (events, outgoing) = parse_inbound_frame(text.as_ref());
                        Step::Frame { events, outgoing }
                    }
                    // Legacy ignores non-string `event.data` (`:65`).
                    Ok(tungstenite::Message::Binary(_)) => Step::Ignored,
                    Ok(tungstenite::Message::Close(_)) => Step::Closed,
                    Ok(tungstenite::Message::Ping(payload)) => Step::Ping(payload),
                    Ok(tungstenite::Message::Pong(_)) | Ok(tungstenite::Message::Frame(_)) => {
                        Step::Ignored
                    }
                    Err(
                        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed,
                    ) => Step::Closed,
                    Err(error) if is_ws_read_timeout(&error) => {
                        Step::Failed(DirectConnectError::new(format!(
                            "direct-connect WebSocket read timed out after {} ms",
                            read_timeout.as_millis()
                        )))
                    }
                    Err(error) => Step::Failed(DirectConnectError::new(format!(
                        "direct-connect WebSocket read failed: {error}"
                    ))),
                }
            };
            match step {
                Step::Frame { events, outgoing } => {
                    for response in outgoing {
                        self.send_value(&response);
                    }
                    self.pending_events.extend(events);
                    if let Some(event) = self.pending_events.pop_front() {
                        self.dispatch_event(&event);
                        return Ok(event);
                    }
                }
                Step::Ping(payload) => {
                    self.send_frame(tungstenite::Message::Pong(payload));
                }
                Step::Ignored => {}
                Step::Closed => {
                    self.finish_disconnect();
                    return Ok(DirectConnectEvent::Disconnected);
                }
                Step::Failed(error) => {
                    self.emit_error(&error);
                    self.finish_disconnect();
                    return Err(error);
                }
            }
        }
    }

    /// Drain events until the socket closes.
    #[allow(dead_code)]
    pub fn run(&mut self) -> Result<(), DirectConnectError> {
        loop {
            match self.read_event()? {
                DirectConnectEvent::Disconnected => return Ok(()),
                DirectConnectEvent::Message(_) | DirectConnectEvent::PermissionRequest { .. } => {}
            }
        }
    }

    /// `sendMessage` (`directConnectManager.ts:125-142`). Returns `false` when
    /// the socket is not open, matching legacy's boolean contract.
    pub fn send_message(&mut self, content: &Value) -> bool {
        self.send_value(&user_message(content))
    }

    /// `respondToPermissionRequest` (`directConnectManager.ts:144-167`).
    pub fn respond_to_permission_request(
        &mut self,
        request_id: &str,
        result: &RemotePermissionResponse,
    ) -> bool {
        self.send_value(&control_response_value(request_id, result))
    }

    /// `sendInterrupt` (`directConnectManager.ts:169-186`).
    #[allow(dead_code)]
    pub fn send_interrupt(&mut self) -> bool {
        let request_id = crate::remote_session::random_uuid_v4();
        self.send_value(&interrupt_request(&request_id))
    }

    fn send_value(&mut self, value: &Value) -> bool {
        self.send_frame(tungstenite::Message::Text(value.to_string().into()))
    }

    fn send_frame(&mut self, frame: tungstenite::Message) -> bool {
        if !self.is_connected() {
            return false;
        }
        let result = {
            let Some(socket) = self.socket.as_mut() else {
                return false;
            };
            socket.send(frame)
        };
        match result {
            Ok(()) => true,
            Err(error) => {
                let error = self.fail_send(error);
                self.emit_error(&error);
                false
            }
        }
    }

    fn fail_send(&mut self, error: tungstenite::Error) -> DirectConnectError {
        self.connected = false;
        // A failed write leaves no usable connection. Dropping the socket here
        // makes the next read observe EOF/Disconnected instead of parking on a
        // half-dead WebSocket.
        self.socket.take();
        DirectConnectError::new(format!("direct-connect WebSocket send failed: {error}"))
    }

    /// `disconnect()` (`directConnectManager.ts:203-208`): close the socket and
    /// drop it. The close callback fires once.
    pub fn disconnect(&mut self) {
        if let Some(mut socket) = self.socket.take() {
            let _ = socket.close(None);
        }
        self.connected = false;
        self.emit_disconnected();
    }

    /// `isConnected()` (`directConnectManager.ts:210-212`).
    pub fn is_connected(&self) -> bool {
        self.connected && self.socket.is_some()
    }

    fn finish_disconnect(&mut self) {
        self.socket = None;
        self.connected = false;
        self.emit_disconnected();
    }

    fn dispatch_event(&mut self, event: &DirectConnectEvent) {
        match event {
            DirectConnectEvent::Message(message) => {
                if let Some(callback) = self.callbacks.on_message.as_mut() {
                    callback(message.clone());
                }
            }
            DirectConnectEvent::PermissionRequest {
                request,
                request_id,
            } => {
                if let Some(callback) = self.callbacks.on_permission_request.as_mut() {
                    callback(request.clone(), request_id.clone());
                }
            }
            DirectConnectEvent::Disconnected => {}
        }
    }

    fn emit_connected(&mut self) {
        if let Some(callback) = self.callbacks.on_connected.as_mut() {
            callback();
        }
    }

    fn emit_disconnected(&mut self) {
        if self.disconnected_emitted {
            return;
        }
        self.disconnected_emitted = true;
        if let Some(callback) = self.callbacks.on_disconnected.as_mut() {
            callback();
        }
    }

    fn emit_error(&mut self, error: &DirectConnectError) {
        if let Some(callback) = self.callbacks.on_error.as_mut() {
            callback(error.clone());
        }
    }
}

impl Drop for DirectConnectSessionManager {
    fn drop(&mut self) {
        if let Some(mut socket) = self.socket.take() {
            let _ = socket.close(None);
        }
    }
}

pub(crate) fn websocket_headers(auth_token: Option<&str>) -> Vec<(String, String)> {
    match auth_token {
        Some(token) => vec![("authorization".to_owned(), format!("Bearer {token}"))],
        None => Vec::new(),
    }
}

fn websocket_request(
    url: &reqwest::Url,
    auth_token: Option<&str>,
) -> Result<tungstenite::ClientRequestBuilder, DirectConnectError> {
    let uri: tungstenite::http::Uri = url.as_str().parse().map_err(|error| {
        DirectConnectError::new(format!("invalid direct-connect WebSocket URL: {error}"))
    })?;
    let mut builder = tungstenite::ClientRequestBuilder::new(uri);
    for (name, value) in websocket_headers(auth_token) {
        builder = builder.with_header(name, value);
    }
    Ok(builder)
}

/// The headless `cc://`/`cc+unix://` argv rewrite performed by
/// `src/main.tsx:615-647`: an interactive URL is rejected (the Rust TUI has no
/// direct-connect host), and `-p`/`--print` rewrites to the `open` subcommand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectArgvRewrite {
    NotConnect,
    /// New argv, with `open` inserted and the URL moved next to it.
    Headless(Vec<String>),
    /// A URL was found without `-p`/`--print`.
    Interactive {
        url: String,
    },
}

pub fn rewrite_connect_argv(argv: &[String]) -> ConnectArgvRewrite {
    if argv.len() < 2 || is_subcommand_token(&argv[1]) {
        return ConnectArgvRewrite::NotConnect;
    }
    let Some(index) = argv
        .iter()
        .position(|argument| argument.starts_with("cc://") || argument.starts_with("cc+unix://"))
    else {
        return ConnectArgvRewrite::NotConnect;
    };
    if index == 0
        || argv[..index]
            .iter()
            .any(|argument| is_subcommand_token(argument))
    {
        return ConnectArgvRewrite::NotConnect;
    }
    let print = argv
        .iter()
        .skip(1)
        .any(|argument| argument == "-p" || argument == "--print");
    if !print {
        return ConnectArgvRewrite::Interactive {
            url: argv[index].clone(),
        };
    }
    let mut rewritten = Vec::with_capacity(argv.len() + 1);
    rewritten.push(argv[0].clone());
    rewritten.push("open".to_owned());
    rewritten.push(argv[index].clone());
    for (position, argument) in argv.iter().enumerate().skip(1) {
        if position != index {
            rewritten.push(argument.clone());
        }
    }
    ConnectArgvRewrite::Headless(rewritten)
}

/// Top-level verbs that own their own argv grammar. A `cc://` operand after one
/// of these must not be rewritten into `open`: `server connect`, for example,
/// accepts a `cc+unix://` target itself. This mirrors `cli_args::Command`.
fn is_subcommand_token(token: &str) -> bool {
    matches!(
        token,
        "mcp"
            | "server"
            | "ssh"
            | "open"
            | "auth"
            | "provider"
            | "status"
            | "context"
            | "compact"
            | "permissions"
            | "effort"
            | "add-model"
            | "remove-model"
            | "plugin"
            | "plugins"
            | "setup-token"
            | "agents"
            | "auto-mode"
            | "remote-control"
            | "assistant"
            | "config"
            | "session"
            | "skills"
            | "worktree"
            | "doctor"
            | "update"
            | "upgrade"
            | "install"
            | "up"
            | "rollback"
            | "log"
            | "error"
            | "export"
            | "task"
            | "completion"
            | "remote"
            | "sync"
            | "bridge"
    )
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::thread::JoinHandle;

    use super::*;

    // ------------------------------------------------------------------
    // URL and request-shape units
    // ------------------------------------------------------------------

    #[test]
    fn open_target_normalization_accepts_cc_and_websocket_urls_safely() {
        let (http, token) =
            normalize_open_target("cc://example.test/code?authToken=secret&mode=resume").unwrap();
        assert_eq!(http, "https://example.test/code?mode=resume");
        assert_eq!(token.as_deref(), Some("secret"));
        let (ws, token) = normalize_open_target("wss://example.test/ws").unwrap();
        assert_eq!(ws, "wss://example.test/ws");
        assert_eq!(token, None);
        assert!(normalize_open_target("ftp://example.test").is_err());
        assert!(normalize_open_target("wss://:secret@example.test/ws").is_err());
        assert!(normalize_open_target("cc://").is_err());
    }

    #[test]
    fn unix_open_target_extracts_socket_path_and_auth_without_dns_fallback() {
        let (path, token) = normalize_unix_open_target(
            "cc+unix:///tmp/doge%20bridge.sock?authToken=secret&mode=resume",
        )
        .unwrap();
        assert_eq!(path, "/tmp/doge bridge.sock");
        assert_eq!(token.as_deref(), Some("secret"));
        assert!(normalize_unix_open_target("cc+unix://remote/tmp.sock").is_err());
        assert!(normalize_unix_open_target("cc+unix://relative.sock").is_err());
        assert!(normalize_unix_open_target("cc+unix:///tmp/%ZZ").is_err());
        assert!(normalize_unix_open_target("cc://example.test/socket").is_err());
    }

    #[test]
    fn authenticated_remote_transports_require_tls_but_loopback_is_allowed() {
        for value in [
            "https://example.test/sessions",
            "wss://example.test/ws",
            "http://localhost:4312/sessions",
            "ws://127.0.0.1:4312/ws",
        ] {
            let url = reqwest::Url::parse(value).unwrap();
            assert!(
                validate_authenticated_transport(&url, Some("secret"), "test").is_ok(),
                "{value}"
            );
        }
        for value in ["http://example.test/sessions", "ws://example.test/ws"] {
            let url = reqwest::Url::parse(value).unwrap();
            let error = validate_authenticated_transport(&url, Some("secret"), "test").unwrap_err();
            assert!(error.to_string().contains("HTTPS/WSS"), "{value}: {error}");
        }
        let remote = reqwest::Url::parse("http://example.test/sessions").unwrap();
        assert!(validate_authenticated_transport(&remote, None, "test").is_ok());
        let query_error =
            validate_websocket_transport("ws://example.test/ws?token=secret", None).unwrap_err();
        assert!(query_error.to_string().contains("HTTPS/WSS"));
        let credential_error =
            validate_websocket_transport("wss://:secret@example.test/ws", None).unwrap_err();
        assert!(
            credential_error
                .to_string()
                .contains("embedded credentials")
        );
    }

    #[test]
    fn session_headers_and_body_match_legacy_presence_rules() {
        assert_eq!(
            session_headers(None),
            vec![("content-type".to_owned(), "application/json".to_owned())]
        );
        assert_eq!(
            session_headers(Some("secret")),
            vec![
                ("content-type".to_owned(), "application/json".to_owned()),
                ("authorization".to_owned(), "Bearer secret".to_owned()),
            ]
        );
        let plain = session_body(Path::new("/work"), false);
        assert_eq!(plain, json!({"cwd": "/work"}));
        let bypass = session_body(Path::new("/work"), true);
        assert_eq!(
            bypass,
            json!({"cwd": "/work", "dangerously_skip_permissions": true})
        );
    }

    #[test]
    fn session_response_validation_reports_the_invalid_field() {
        assert_eq!(
            parse_session_response(&json!({})).unwrap_err().to_string(),
            "Invalid session response: session_id: expected string, received undefined"
        );
        assert_eq!(
            parse_session_response(&json!({"session_id": 7, "ws_url": "ws://x"}))
                .unwrap_err()
                .to_string(),
            "Invalid session response: session_id: expected string, received number"
        );
        assert_eq!(
            parse_session_response(&json!({"session_id": "s", "ws_url": "ws://x", "work_dir": 1}))
                .unwrap_err()
                .to_string(),
            "Invalid session response: work_dir: expected string, received number"
        );
        assert_eq!(
            parse_session_response(&json!({
                "session_id": "s",
                "ws_url": "ws://x",
                "work_dir": "/tmp/work",
                "extra": true
            }))
            .unwrap(),
            ConnectResponse {
                session_id: "s".to_owned(),
                ws_url: "ws://x".to_owned(),
                work_dir: Some("/tmp/work".to_owned()),
            }
        );
    }

    #[test]
    fn websocket_headers_carry_the_bearer_only_when_present() {
        assert_eq!(
            websocket_headers(Some("secret")),
            vec![("authorization".to_owned(), "Bearer secret".to_owned())]
        );
        assert!(websocket_headers(None).is_empty());
    }

    // ------------------------------------------------------------------
    // Wire-format units
    // ------------------------------------------------------------------

    #[test]
    fn user_message_matches_the_stream_json_shape_and_keeps_the_empty_session_id() {
        let content = json!([{"type": "text", "text": "hello"}]);
        assert_eq!(
            user_message(&content),
            json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": "hello"}],
                },
                "parent_tool_use_id": null,
                "session_id": "",
            })
        );
    }

    #[test]
    fn permission_responses_match_the_control_response_shape() {
        let allow = control_response_value(
            "req-1",
            &RemotePermissionResponse::Allow {
                updated_input: json!({"command": "ls"}),
            },
        );
        assert_eq!(
            allow,
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "req-1",
                    "response": {
                        "behavior": "allow",
                        "updatedInput": {"command": "ls"},
                    },
                },
            })
        );
        let deny = control_response_value(
            "req-2",
            &RemotePermissionResponse::Deny {
                message: "no".to_owned(),
            },
        );
        assert_eq!(deny["response"]["response"]["behavior"], "deny");
        assert_eq!(deny["response"]["response"]["message"], "no");
    }

    #[test]
    fn interrupt_request_is_a_control_request_with_a_uuid() {
        let request = interrupt_request("00000000-0000-4000-8000-000000000000");
        assert_eq!(request["type"], "control_request");
        assert_eq!(request["request"]["subtype"], "interrupt");
        assert_eq!(
            request["request_id"],
            "00000000-0000-4000-8000-000000000000"
        );
    }

    #[test]
    fn inbound_frames_split_on_newlines_and_apply_every_legacy_filter() {
        let frame = [
            r#"{"type":"assistant","message":"one"}"#,
            "not json",
            r#"{"type":"keep_alive"}"#,
            r#"{"type":"control_response","response":{}}"#,
            r#"{"type":"control_cancel_request"}"#,
            r#"{"type":"streamlined_text","text":"hidden"}"#,
            r#"{"type":"streamlined_tool_use_summary","text":"hidden"}"#,
            r#"{"type":"system","subtype":"post_turn_summary"}"#,
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash"}}"#,
            r#"{"type":"control_request","request_id":"r2","request":{"subtype":"set_model"}}"#,
            r#"{"type":"control_request","request":{"subtype":"no_id"}}"#,
            "[]",
            "null",
            r#"{"not_type":"x"}"#,
        ]
        .join("\n");
        let (events, outgoing) = parse_inbound_frame(&frame);
        assert_eq!(events.len(), 3, "{events:?}");
        assert_eq!(
            events[0],
            DirectConnectEvent::Message(json!({"type": "assistant", "message": "one"}))
        );
        assert_eq!(
            events[1],
            DirectConnectEvent::Message(json!({"type": "system", "subtype": "init"}))
        );
        assert_eq!(
            events[2],
            DirectConnectEvent::PermissionRequest {
                request: json!({"subtype": "can_use_tool", "tool_name": "Bash"}),
                request_id: "r1".to_owned(),
            }
        );
        assert_eq!(outgoing.len(), 2, "{outgoing:?}");
        assert_eq!(outgoing[0]["type"], "control_response");
        assert_eq!(outgoing[0]["response"]["subtype"], "error");
        assert_eq!(outgoing[0]["response"]["request_id"], "r2");
        assert_eq!(
            outgoing[0]["response"]["error"],
            "Unsupported control request subtype: set_model"
        );
        assert_eq!(outgoing[1]["response"]["subtype"], "error");
        assert!(outgoing[1]["response"].get("request_id").is_none());
    }

    #[test]
    fn headless_permission_result_keeps_the_original_input_or_denies() {
        let request = json!({"subtype": "can_use_tool", "input": {"command": "ls"}});
        assert_eq!(
            headless_permission_result(&request, true),
            RemotePermissionResponse::Allow {
                updated_input: json!({"command": "ls"}),
            }
        );
        assert_eq!(
            headless_permission_result(&request, false),
            RemotePermissionResponse::Deny {
                message: "Tool approval is unavailable in headless Rust server connect".to_owned(),
            }
        );
    }

    #[test]
    fn connect_argv_rewrite_matches_the_legacy_headless_path() {
        assert_eq!(
            rewrite_connect_argv(&[
                "codeness".to_owned(),
                "-p".to_owned(),
                "hi".to_owned(),
                "cc://host?authToken=secret".to_owned(),
            ]),
            ConnectArgvRewrite::Headless(vec![
                "codeness".to_owned(),
                "open".to_owned(),
                "cc://host?authToken=secret".to_owned(),
                "-p".to_owned(),
                "hi".to_owned(),
            ])
        );
        assert_eq!(
            rewrite_connect_argv(&[
                "codeness".to_owned(),
                "--print".to_owned(),
                "cc+unix:///tmp/sock".to_owned(),
            ]),
            ConnectArgvRewrite::Headless(vec![
                "codeness".to_owned(),
                "open".to_owned(),
                "cc+unix:///tmp/sock".to_owned(),
                "--print".to_owned(),
            ])
        );
        assert_eq!(
            rewrite_connect_argv(&["codeness".to_owned(), "cc://host".to_owned()]),
            ConnectArgvRewrite::Interactive {
                url: "cc://host".to_owned(),
            }
        );
        assert_eq!(
            rewrite_connect_argv(&[
                "codeness".to_owned(),
                "open".to_owned(),
                "cc://host".to_owned()
            ]),
            ConnectArgvRewrite::NotConnect
        );
        assert_eq!(
            rewrite_connect_argv(&[
                "codeness".to_owned(),
                "server".to_owned(),
                "connect".to_owned(),
                "cc+unix:///tmp/sock".to_owned(),
                "hi".to_owned(),
            ]),
            ConnectArgvRewrite::NotConnect
        );
        assert_eq!(
            rewrite_connect_argv(&[
                "codeness".to_owned(),
                "--debug".to_owned(),
                "mcp".to_owned(),
                "cc://host".to_owned(),
            ]),
            ConnectArgvRewrite::NotConnect
        );
        assert_eq!(
            rewrite_connect_argv(&["codeness".to_owned(), "hello".to_owned()]),
            ConnectArgvRewrite::NotConnect
        );
    }

    // ------------------------------------------------------------------
    // Loopback mock server: create -> send -> receive -> close
    // ------------------------------------------------------------------

    struct CapturedRequest {
        request_line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl CapturedRequest {
        fn method(&self) -> &str {
            self.request_line.split(' ').next().unwrap_or("")
        }

        fn path(&self) -> &str {
            self.request_line.split(' ').nth(1).unwrap_or("")
        }

        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
                break position;
            }
            let read = stream.read(&mut chunk).expect("client read");
            assert!(read > 0, "client closed before request headers");
            buffer.extend_from_slice(&chunk[..read]);
        };
        let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
        let mut lines = header_text.split("\r\n");
        let request_line = lines.next().unwrap_or("").to_owned();
        let headers = lines
            .filter_map(|line| {
                line.split_once(':').map(|(name, value)| {
                    (name.trim().to_ascii_lowercase(), value.trim().to_owned())
                })
            })
            .collect::<Vec<_>>();
        let content_length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = buffer[header_end + 4..].to_vec();
        while body.len() < content_length {
            let read = stream.read(&mut chunk).expect("client read");
            assert!(read > 0, "client closed mid-body");
            body.extend_from_slice(&chunk[..read]);
        }
        body.truncate(content_length);
        CapturedRequest {
            request_line,
            headers,
            body,
        }
    }

    fn write_http_response(stream: &mut TcpStream, status: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).expect("server write");
        stream.flush().expect("server flush");
    }

    fn accept_websocket(stream: TcpStream) -> (tungstenite::WebSocket<TcpStream>, Option<String>) {
        let mut authorization = None;
        let socket = tungstenite::accept_hdr(
            stream,
            |request: &tungstenite::handshake::server::Request, response| {
                authorization = request
                    .headers()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                Ok::<_, tungstenite::handshake::server::ErrorResponse>(response)
            },
        )
        .expect("WebSocket handshake");
        (socket, authorization)
    }

    fn read_text(socket: &mut tungstenite::WebSocket<TcpStream>) -> String {
        loop {
            match socket.read().expect("server WebSocket read") {
                tungstenite::Message::Text(text) => return text.to_string(),
                tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
                other => panic!("expected a text frame, got {other:?}"),
            }
        }
    }

    /// Start a loopback server that answers exactly one HTTP create request and
    /// never waits for a WebSocket — for error paths where the client stops
    /// before connecting.
    fn spawn_http_server<F>(http_response: F) -> (u16, JoinHandle<()>)
    where
        F: FnOnce(u16, &CapturedRequest) -> (String, String) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let port = listener.local_addr().expect("mock server address").port();
        let handle = std::thread::spawn(move || {
            let (mut http, _) = listener.accept().expect("accept HTTP request");
            let request = read_http_request(&mut http);
            let (status, body) = http_response(port, &request);
            write_http_response(&mut http, &status, &body);
        });
        (port, handle)
    }

    /// Start a loopback server that answers the HTTP create request and then
    /// one WebSocket connection. The two protocols use separate listeners so a
    /// pooled/reused HTTP connection cannot be mistaken for the upgrade.
    fn spawn_session_server<F, G>(http_response: F, ws_session: G) -> (u16, u16, JoinHandle<()>)
    where
        F: FnOnce(u16, &CapturedRequest) -> (String, String) + Send + 'static,
        G: FnOnce(tungstenite::WebSocket<TcpStream>, Option<String>) + Send + 'static,
    {
        let http_listener = TcpListener::bind("127.0.0.1:0").expect("bind mock HTTP server");
        let http_port = http_listener
            .local_addr()
            .expect("mock HTTP address")
            .port();
        let ws_listener = TcpListener::bind("127.0.0.1:0").expect("bind mock WebSocket server");
        let ws_port = ws_listener.local_addr().expect("mock WS address").port();
        let handle = std::thread::spawn(move || {
            let (mut http, _) = http_listener.accept().expect("accept HTTP request");
            let request = read_http_request(&mut http);
            let (status, body) = http_response(ws_port, &request);
            write_http_response(&mut http, &status, &body);
            drop(http);
            let (stream, _) = ws_listener.accept().expect("accept WebSocket");
            let (socket, authorization) = accept_websocket(stream);
            ws_session(socket, authorization);
        });
        (http_port, ws_port, handle)
    }

    fn temp_cwd() -> PathBuf {
        std::env::temp_dir()
    }

    #[test]
    fn loopback_create_send_receive_permission_close() {
        let cwd = temp_cwd();
        let expected_cwd = cwd.to_string_lossy().into_owned();
        let (http_port, ws_port, server) = spawn_session_server(
            move |ws_port, request| {
                assert_eq!(request.method(), "POST");
                assert_eq!(request.path(), "/sessions");
                assert_eq!(request.header("content-type"), Some("application/json"));
                assert_eq!(request.header("authorization"), Some("Bearer secret"));
                let body: Value = serde_json::from_slice(&request.body).expect("JSON body");
                assert_eq!(body["cwd"], expected_cwd);
                assert!(body.get("dangerously_skip_permissions").is_none());
                (
                    "200 OK".to_owned(),
                    format!(
                        r#"{{"session_id":"sess-1","ws_url":"ws://127.0.0.1:{ws_port}/ws","work_dir":"/remote/work"}}"#
                    ),
                )
            },
            |mut socket, authorization| {
                assert_eq!(authorization.as_deref(), Some("Bearer secret"));
                let user: Value = serde_json::from_str(&read_text(&mut socket)).expect("user JSON");
                assert_eq!(user["type"], "user");
                assert_eq!(user["session_id"], "");
                assert_eq!(user["parent_tool_use_id"], Value::Null);
                assert_eq!(
                    user["message"]["content"],
                    json!([{"type": "text", "text": "hello"}])
                );
                let frame = format!(
                    "{}\n{}",
                    json!({"type": "assistant", "message": {"role": "assistant", "content": []}}),
                    json!({"type": "keep_alive"})
                );
                socket
                    .send(tungstenite::Message::Text(frame.into()))
                    .expect("send assistant frame");
                socket
                    .send(tungstenite::Message::Text(
                        json!({
                            "type": "control_request",
                            "request_id": "req-1",
                            "request": {
                                "subtype": "can_use_tool",
                                "tool_name": "Bash",
                                "input": {"command": "ls"},
                            },
                        })
                        .to_string()
                        .into(),
                    ))
                    .expect("send permission request");
                let response: Value =
                    serde_json::from_str(&read_text(&mut socket)).expect("control response JSON");
                assert_eq!(response["type"], "control_response");
                assert_eq!(response["response"]["subtype"], "success");
                assert_eq!(response["response"]["request_id"], "req-1");
                assert_eq!(response["response"]["response"]["behavior"], "allow");
                assert_eq!(
                    response["response"]["response"]["updatedInput"],
                    json!({"command": "ls"})
                );
                socket.close(None).expect("server close");
            },
        );

        let server_url = format!("http://127.0.0.1:{http_port}");
        let session = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: Some("secret"),
            cwd: &cwd,
            dangerously_skip_permissions: false,
        })
        .expect("create session");
        assert_eq!(session.config.server_url, server_url);
        assert_eq!(session.config.session_id, "sess-1");
        assert_eq!(
            session.config.ws_url,
            format!("ws://127.0.0.1:{ws_port}/ws")
        );
        assert_eq!(session.config.auth_token.as_deref(), Some("secret"));
        assert_eq!(session.work_dir.as_deref(), Some("/remote/work"));

        let connected = Rc::new(Cell::new(0));
        let messages = Rc::new(RefCell::new(Vec::new()));
        let permissions = Rc::new(RefCell::new(Vec::new()));
        let disconnected = Rc::new(Cell::new(0));
        let callbacks = DirectConnectCallbacks {
            on_message: Some(Box::new({
                let messages = Rc::clone(&messages);
                move |message: Value| {
                    messages
                        .borrow_mut()
                        .push(message["type"].as_str().unwrap_or("").to_owned());
                }
            })),
            on_permission_request: Some(Box::new({
                let permissions = Rc::clone(&permissions);
                move |request: Value, request_id: String| {
                    permissions.borrow_mut().push((
                        request["tool_name"].as_str().unwrap_or("").to_owned(),
                        request_id,
                    ));
                }
            })),
            on_connected: Some(Box::new({
                let connected = Rc::clone(&connected);
                move || connected.set(connected.get() + 1)
            })),
            on_disconnected: Some(Box::new({
                let disconnected = Rc::clone(&disconnected);
                move || disconnected.set(disconnected.get() + 1)
            })),
            on_error: None,
        };
        let mut manager = DirectConnectSessionManager::new(session.config, callbacks);
        manager.connect().expect("connect");
        assert!(manager.is_connected());
        assert!(manager.send_message(&json!([{"type": "text", "text": "hello"}])));

        match manager.read_event().expect("assistant event") {
            DirectConnectEvent::Message(message) => {
                assert_eq!(message["type"], "assistant");
            }
            other => panic!("expected assistant message, got {other:?}"),
        }
        let request = match manager.read_event().expect("permission event") {
            DirectConnectEvent::PermissionRequest {
                request,
                request_id,
            } => {
                assert_eq!(request_id, "req-1");
                request
            }
            other => panic!("expected permission request, got {other:?}"),
        };
        assert_eq!(request["tool_name"], "Bash");
        assert!(manager.respond_to_permission_request(
            "req-1",
            &RemotePermissionResponse::Allow {
                updated_input: request["input"].clone(),
            }
        ));
        assert_eq!(
            manager.read_event().expect("close"),
            DirectConnectEvent::Disconnected
        );
        assert!(!manager.is_connected());
        manager.disconnect();
        server.join().expect("mock server");

        assert_eq!(connected.get(), 1);
        assert_eq!(messages.borrow().as_slice(), ["assistant".to_owned()]);
        assert_eq!(
            permissions.borrow().as_slice(),
            [("Bash".to_owned(), "req-1".to_owned())]
        );
        assert_eq!(disconnected.get(), 1);
    }

    #[test]
    fn run_headless_prints_forwarded_messages_and_answers_permissions() {
        let (http_port, ws_port, server) = spawn_session_server(
            |ws_port, _request| {
                (
                    "200 OK".to_owned(),
                    format!(r#"{{"session_id":"sess-2","ws_url":"ws://127.0.0.1:{ws_port}/ws"}}"#),
                )
            },
            |mut socket, authorization| {
                assert_eq!(authorization, None);
                let user: Value = serde_json::from_str(&read_text(&mut socket)).expect("user JSON");
                assert_eq!(user["message"]["content"][0]["text"], "hello");
                socket
                    .send(tungstenite::Message::Text(
                        json!({"type": "assistant", "message": {"role": "assistant", "content": []}})
                            .to_string()
                            .into(),
                    ))
                    .expect("send assistant");
                socket
                    .send(tungstenite::Message::Text(
                        json!({
                            "type": "control_request",
                            "request_id": "req-2",
                            "request": {"subtype": "can_use_tool", "input": {"command": "pwd"}},
                        })
                        .to_string()
                        .into(),
                    ))
                    .expect("send permission");
                let response: Value =
                    serde_json::from_str(&read_text(&mut socket)).expect("control response JSON");
                assert_eq!(response["response"]["response"]["behavior"], "allow");
                assert_eq!(
                    response["response"]["response"]["updatedInput"],
                    json!({"command": "pwd"})
                );
                socket
                    .send(tungstenite::Message::Text(
                        json!({"type": "streamlined_text", "text": "hidden"})
                            .to_string()
                            .into(),
                    ))
                    .expect("send filtered");
                socket
                    .send(tungstenite::Message::Text(
                        json!({"type": "result", "subtype": "success", "result": "done"})
                            .to_string()
                            .into(),
                    ))
                    .expect("send result");
                socket.close(None).expect("server close");
            },
        );

        let server_url = format!("http://127.0.0.1:{http_port}");
        let config = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: None,
            cwd: &temp_cwd(),
            dangerously_skip_permissions: false,
        })
        .expect("create session")
        .config;
        assert_eq!(config.ws_url, format!("ws://127.0.0.1:{ws_port}/ws"));
        let mut output = Vec::new();
        run_headless(&config, "hello", true, &mut output).expect("headless run");
        server.join().expect("mock server");
        let output = String::from_utf8(output).expect("UTF-8 output");
        assert!(output.contains(r#""type":"assistant""#), "{output}");
        assert!(output.contains(r#""type":"result""#), "{output}");
        assert!(!output.contains("hidden"), "{output}");
    }

    // ------------------------------------------------------------------
    // Loopback error paths
    // ------------------------------------------------------------------

    #[test]
    fn create_session_reports_network_failure_with_legacy_message() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        drop(listener);
        let server_url = format!("http://127.0.0.1:{port}");
        let error = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: None,
            cwd: &temp_cwd(),
            dangerously_skip_permissions: false,
        })
        .expect_err("connection must fail");
        assert!(
            error
                .to_string()
                .starts_with(&format!("Failed to connect to server at {server_url}:")),
            "{error}"
        );
    }

    #[test]
    fn create_session_maps_http_status_to_legacy_message() {
        let (port, server) =
            spawn_http_server(|_, _| ("500 Internal Server Error".to_owned(), "boom".to_owned()));
        let server_url = format!("http://127.0.0.1:{port}");
        let error = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: None,
            cwd: &temp_cwd(),
            dangerously_skip_permissions: false,
        })
        .expect_err("HTTP 500 must fail");
        server.join().expect("mock server");
        assert_eq!(
            error.to_string(),
            "Failed to create session: 500 Internal Server Error"
        );
    }

    #[test]
    fn create_session_maps_invalid_json_to_legacy_prefix() {
        let (port, server) = spawn_http_server(|_, _| ("200 OK".to_owned(), "not json".to_owned()));
        let server_url = format!("http://127.0.0.1:{port}");
        let error = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: None,
            cwd: &temp_cwd(),
            dangerously_skip_permissions: false,
        })
        .expect_err("invalid JSON must fail");
        server.join().expect("mock server");
        assert!(
            error.to_string().starts_with("Invalid session response:"),
            "{error}"
        );
    }

    #[test]
    fn create_session_maps_missing_ws_url_to_legacy_prefix() {
        let (port, server) =
            spawn_http_server(|_, _| ("200 OK".to_owned(), r#"{"session_id":"s"}"#.to_owned()));
        let server_url = format!("http://127.0.0.1:{port}");
        let error = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: None,
            cwd: &temp_cwd(),
            dangerously_skip_permissions: false,
        })
        .expect_err("missing ws_url must fail");
        server.join().expect("mock server");
        assert_eq!(
            error.to_string(),
            "Invalid session response: ws_url: expected string, received undefined"
        );
    }

    // ------------------------------------------------------------------
    // Interactive REPL host and Unix transport naming
    // ------------------------------------------------------------------

    struct FakeTurnEndpoint {
        events: std::collections::VecDeque<DirectConnectEvent>,
        responses: Rc<RefCell<Vec<(String, RemotePermissionResponse)>>>,
    }

    impl DirectConnectTurnEndpoint for FakeTurnEndpoint {
        fn read_event(&mut self) -> Result<DirectConnectEvent, DirectConnectError> {
            Ok(self
                .events
                .pop_front()
                .unwrap_or(DirectConnectEvent::Disconnected))
        }

        fn respond_to_permission_request(
            &mut self,
            request_id: &str,
            result: &RemotePermissionResponse,
        ) -> bool {
            self.responses
                .borrow_mut()
                .push((request_id.to_owned(), result.clone()));
            true
        }
    }

    #[test]
    fn an_interactive_turn_stops_at_the_result_message() {
        let responses = Rc::new(RefCell::new(Vec::new()));
        let mut endpoint = FakeTurnEndpoint {
            events: [
                DirectConnectEvent::Message(json!({"type": "assistant", "text": "hi"})),
                DirectConnectEvent::PermissionRequest {
                    request: json!({"tool_name": "Bash", "input": {"command": "ls"}}),
                    request_id: "req-1".to_owned(),
                },
                DirectConnectEvent::Message(json!({"type": "result", "subtype": "success"})),
                DirectConnectEvent::Message(json!({"type": "assistant", "text": "late"})),
            ]
            .into(),
            responses: Rc::clone(&responses),
        };
        let mut output = Vec::new();
        let outcome = drain_interactive_turn(&mut endpoint, &mut output, true).unwrap();
        assert_eq!(outcome, TurnOutcome::Complete);
        let rendered = String::from_utf8(output).unwrap();
        assert!(rendered.contains("\"type\":\"assistant\""), "{rendered}");
        assert!(rendered.contains("\"type\":\"result\""), "{rendered}");
        assert!(
            !rendered.contains("late"),
            "messages after the result belong to no turn"
        );
        assert_eq!(responses.borrow().len(), 1);
        assert_eq!(responses.borrow()[0].0, "req-1");
    }

    #[test]
    fn an_interactive_turn_reports_a_closed_socket() {
        let responses = Rc::new(RefCell::new(Vec::new()));
        let mut endpoint = FakeTurnEndpoint {
            events: [DirectConnectEvent::Disconnected].into(),
            responses,
        };
        let mut output = Vec::new();
        assert_eq!(
            drain_interactive_turn(&mut endpoint, &mut output, false).unwrap(),
            TurnOutcome::Disconnected
        );
        assert!(output.is_empty());
    }

    #[test]
    fn the_interactive_host_rejects_a_direct_connect_that_is_not_open() {
        let responses = Rc::new(RefCell::new(Vec::new()));
        let mut endpoint = FakeTurnEndpoint {
            events: [DirectConnectEvent::Disconnected].into(),
            responses,
        };
        let mut output = Vec::new();
        assert_eq!(
            drain_interactive_turn(&mut endpoint, &mut output, false).unwrap(),
            TurnOutcome::Disconnected
        );
    }

    #[test]
    fn unix_transport_names_the_platform_gate() {
        let refusal = unix_transport_refusal("/tmp/direct.sock");
        if cfg!(unix) {
            assert!(refusal.is_none());
        } else {
            assert!(
                refusal
                    .expect("Windows must refuse a Unix socket")
                    .to_string()
                    .contains("require a Unix host")
            );
        }
    }

    #[test]
    fn create_session_rejects_an_oversized_response_body() {
        let (port, server) = spawn_http_server(|_, _| {
            (
                "200 OK".to_owned(),
                "x".repeat(MAX_DIRECT_CONNECT_HTTP_BODY_BYTES + 1),
            )
        });
        let server_url = format!("http://127.0.0.1:{port}");
        let cwd = temp_cwd();
        let error = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: Some("secret"),
            cwd: &cwd,
            dangerously_skip_permissions: false,
        })
        .expect_err("oversized session body must fail");
        assert!(error.to_string().contains("exceeds"), "{error}");
        server.join().expect("mock HTTP server");
    }

    #[test]
    fn a_silent_server_times_out_instead_of_hanging_read_event() {
        let (http_port, _ws_port, server) = spawn_session_server(
            move |ws_port, _| {
                (
                    "200 OK".to_owned(),
                    format!(
                        r#"{{"session_id":"sess-timeout","ws_url":"ws://127.0.0.1:{ws_port}/ws"}}"#
                    ),
                )
            },
            |_socket, _| {
                // Accept the upgrade, then send nothing.
                std::thread::sleep(Duration::from_millis(800));
            },
        );
        let server_url = format!("http://127.0.0.1:{http_port}");
        let cwd = temp_cwd();
        let session = create_direct_connect_session(CreateSessionRequest {
            server_url: &server_url,
            auth_token: Some("secret"),
            cwd: &cwd,
            dangerously_skip_permissions: false,
        })
        .expect("create session");
        let mut manager =
            DirectConnectSessionManager::new(session.config, DirectConnectCallbacks::default());
        manager.set_read_timeout(Duration::from_millis(120));
        manager.connect().expect("connect");
        let error = manager.read_event().expect_err("silent peer must time out");
        assert!(error.to_string().contains("timed out"), "{error}");
        assert!(!manager.is_connected());
        server.join().expect("mock session server");
    }
}
