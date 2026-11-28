#![allow(dead_code)]

//! Blocking `voice_stream` WebSocket client (`src/services/voiceStreamSTT.ts`).
//!
//! Legacy's client is callback-driven on a Node `ws` socket; this one is a
//! pump the caller drives:
//!
//! * [`connect`] performs the upgrade with `Authorization`, `x-app: cli` and
//!   the CLI User-Agent, sets a 25 ms read timeout, and sends the initial
//!   `KeepAlive`.
//! * [`VoiceStream::send_audio`] writes one binary frame; after `CloseStream`
//!   it drops the chunk, as legacy does (`voiceStreamSTT.ts:210-219`).
//! * [`VoiceStream::poll`] drains whatever frames are available, emits
//!   [`VoiceEvent`]s, and sends a periodic `KeepAlive` every 8 s.
//! * [`VoiceStream::finalize`] sends `CloseStream` and waits for one of the
//!   four legacy resolution sources: a post-close `TranscriptEndpoint`, the
//!   1.5 s no-data timer, the 5 s safety timer, or the socket closing.
//!
//! No audio capture lives here: SoX / the native recorder / the microphone
//! permission probe are out of scope, so callers feed bytes themselves.
//!
//! The User-Agent template is duplicated from `crate::api::user_agent_with`
//! (private to that module) rather than widening it. Legacy's voice client
//! sends `getUserAgent()` (`src/utils/http.ts:18-35`), whose `claude-cli/`
//! prefix is load-bearing for server-side log filtering; the public
//! `crate::bootstrap_api::live_user_agent()` is the `claude-code/` bootstrap
//! agent and is not the same header.

use std::io;
use std::time::{Duration, Instant};

use tungstenite::stream::MaybeTlsStream;
use tungstenite::{ClientRequestBuilder, Message};

use crate::voice::protocol::{
    self, CLOSE_STREAM_MSG, KEEPALIVE_MSG, ServerMessage, TranscriptAccumulator, TranscriptEvent,
};

/// `READ_TIMEOUT` for the polling read. Short enough that `poll` returns
/// promptly and the capture loop can stay responsive.
pub const READ_TIMEOUT: Duration = Duration::from_millis(25);

/// `KEEPALIVE_INTERVAL_MS` (`voiceStreamSTT.ts:26`).
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(8);

/// `FINALIZE_TIMEOUTS_MS.noData` (`voiceStreamSTT.ts:36`).
pub const NO_DATA_TIMEOUT: Duration = Duration::from_millis(1_500);

/// `FINALIZE_TIMEOUTS_MS.safety` (`voiceStreamSTT.ts:35`).
pub const SAFETY_TIMEOUT: Duration = Duration::from_secs(5);

pub type WsSocket = tungstenite::WebSocket<MaybeTlsStream<std::net::TcpStream>>;

/// Why `finalize` returned (`FinalizeSource`, `voiceStreamSTT.ts:48-53`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalizeSource {
    PostCloseStreamEndpoint,
    NoDataTimeout,
    SafetyTimeout,
    WsClose,
}

/// One observable protocol event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceEvent {
    Interim(String),
    Final(String),
    TranscriptError(String),
    ServerError(String),
    ReadError(String),
    Closed(Option<u16>),
}

/// A failed upgrade or transport setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// The HTTP upgrade was answered with a non-101 status.
    UpgradeRejected { status: u16 },
    /// DNS, TLS, I/O or request-construction failure.
    Transport(String),
}

impl ConnectError {
    /// Legacy marks 4xx upgrades fatal (`voiceStreamSTT.ts:514-521`): the same
    /// token and TLS fingerprint will not start working on retry.
    pub fn is_client_error(&self) -> bool {
        matches!(self, Self::UpgradeRejected { status } if (400..500).contains(status))
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UpgradeRejected { status } => {
                write!(formatter, "WebSocket upgrade rejected with HTTP {status}")
            }
            Self::Transport(message) => {
                write!(formatter, "Voice stream connection error: {message}")
            }
        }
    }
}

impl std::error::Error for ConnectError {}

/// The blocking client handle.
pub struct VoiceStream {
    socket: WsSocket,
    accumulator: TranscriptAccumulator,
    events: Vec<VoiceEvent>,
    closed: bool,
    finalized: bool,
    saw_transcript_since_close: bool,
    saw_endpoint_since_close: bool,
    next_keepalive: Instant,
    keepalive_interval: Duration,
}

impl VoiceStream {
    /// The pending `take_pending` text, i.e. legacy's `accumulatedRef`.
    pub fn take_pending(&mut self) -> String {
        self.accumulator.take_pending()
    }

    /// Drain events produced by `finalize` (`poll` returns live ones).
    pub fn take_events(&mut self) -> Vec<VoiceEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn is_connected(&self) -> bool {
        !self.closed
    }

    /// Send one binary audio frame. Returns false when the chunk was dropped
    /// (not connected, already finalized, or the write failed) — legacy
    /// silently drops the first two and reports the last through `onError`.
    pub fn send_audio(&mut self, audio: &[u8]) -> bool {
        if self.closed || self.finalized {
            return false;
        }
        self.maybe_keepalive();
        if self.closed {
            return false;
        }
        match self.socket.send(Message::Binary(audio.to_vec().into())) {
            Ok(()) => true,
            Err(error) => {
                self.closed = true;
                self.events.push(VoiceEvent::ReadError(error.to_string()));
                false
            }
        }
    }

    /// Read everything currently available (bounded by [`READ_TIMEOUT`] for
    /// the final read) and send a keepalive when one is due.
    pub fn poll(&mut self) -> Vec<VoiceEvent> {
        let mut events = std::mem::take(&mut self.events);
        events.extend(self.pump());
        events
    }

    /// `connection.finalize()` (`voiceStreamSTT.ts:221-278`).
    ///
    /// Legacy defers the `CloseStream` send by one event-loop tick so queued
    /// native capture callbacks flush first. There is no capture callback
    /// queue in this port, so the control frame goes out immediately.
    pub fn finalize(&mut self) -> FinalizeSource {
        if self.finalized || self.closed {
            return FinalizeSource::WsClose;
        }
        let started = Instant::now();
        // A failed send means the socket is already gone; `pump` observes the
        // close and this still resolves through `WsClose`.
        let _ = self.socket.send(Message::Text(CLOSE_STREAM_MSG.into()));
        self.finalized = true;
        loop {
            let events = self.pump();
            self.events.extend(events);
            if self.saw_endpoint_since_close {
                return FinalizeSource::PostCloseStreamEndpoint;
            }
            if self.closed {
                return FinalizeSource::WsClose;
            }
            let elapsed = started.elapsed();
            if elapsed >= SAFETY_TIMEOUT {
                return FinalizeSource::SafetyTimeout;
            }
            if !self.saw_transcript_since_close && elapsed >= NO_DATA_TIMEOUT {
                return FinalizeSource::NoDataTimeout;
            }
        }
    }

    /// `connection.close()`: send a close frame and stop accepting frames.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.socket.close(None);
    }

    fn maybe_keepalive(&mut self) {
        if self.closed || Instant::now() < self.next_keepalive {
            return;
        }
        if self
            .socket
            .send(Message::Text(KEEPALIVE_MSG.into()))
            .is_ok()
        {
            self.next_keepalive = Instant::now() + self.keepalive_interval;
        } else {
            self.closed = true;
        }
    }

    fn pump(&mut self) -> Vec<VoiceEvent> {
        let mut events = Vec::new();
        self.maybe_keepalive();
        if self.closed {
            return events;
        }
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => self.handle_text(text.as_str(), &mut events),
                Ok(Message::Binary(bytes)) => {
                    if let Ok(text) = std::str::from_utf8(&bytes) {
                        self.handle_text(text, &mut events);
                    }
                }
                Ok(Message::Ping(_)) => {
                    // tungstenite queues the pong automatically; flush it.
                    let _ = self.socket.flush();
                }
                Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {}
                Ok(Message::Close(frame)) => {
                    self.closed = true;
                    self.promote_pending(&mut events);
                    events.push(VoiceEvent::Closed(frame.map(|frame| u16::from(frame.code))));
                    break;
                }
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(tungstenite::Error::ConnectionClosed)
                | Err(tungstenite::Error::AlreadyClosed) => {
                    self.closed = true;
                    self.promote_pending(&mut events);
                    events.push(VoiceEvent::Closed(None));
                    break;
                }
                Err(error) => {
                    self.closed = true;
                    self.promote_pending(&mut events);
                    events.push(VoiceEvent::ReadError(error.to_string()));
                    events.push(VoiceEvent::Closed(None));
                    break;
                }
            }
        }
        events
    }

    fn handle_text(&mut self, text: &str, events: &mut Vec<VoiceEvent>) {
        let Some(message) = protocol::parse_server_message(text) else {
            return;
        };
        match message {
            ServerMessage::TranscriptText(data) => {
                if self.finalized {
                    self.saw_transcript_since_close = true;
                }
                for event in self.accumulator.push_text(&data) {
                    events.push(transcript_event(event));
                }
            }
            ServerMessage::TranscriptEndpoint => {
                if self.finalized {
                    self.saw_endpoint_since_close = true;
                }
                if let Some(event) = self.accumulator.endpoint() {
                    events.push(transcript_event(event));
                }
            }
            ServerMessage::TranscriptError(description) => {
                // Legacy suppresses errors once finalizing: `onError` would
                // wipe the accumulated transcript before the caller reads it.
                if !self.finalized {
                    events.push(VoiceEvent::TranscriptError(description));
                }
            }
            ServerMessage::Error(message) => {
                if !self.finalized {
                    events.push(VoiceEvent::ServerError(message));
                }
            }
        }
    }

    fn promote_pending(&mut self, events: &mut Vec<VoiceEvent>) {
        if let Some(event) = self.accumulator.promote_pending() {
            events.push(transcript_event(event));
        }
    }
}

fn transcript_event(event: TranscriptEvent) -> VoiceEvent {
    match event {
        TranscriptEvent::Interim(text) => VoiceEvent::Interim(text),
        TranscriptEvent::Final(text) => VoiceEvent::Final(text),
    }
}

/// `connectVoiceStream`'s socket setup (`voiceStreamSTT.ts:132-190`).
pub fn connect(url: &str, token: &str) -> Result<VoiceStream, ConnectError> {
    let uri: tungstenite::http::Uri = url.parse().map_err(|error| {
        ConnectError::Transport(format!("invalid voice stream URL {url}: {error}"))
    })?;
    let request = ClientRequestBuilder::new(uri)
        .with_header("Authorization", format!("Bearer {token}"))
        .with_header("x-app", "cli")
        .with_header("User-Agent", user_agent());
    let (mut socket, _response) = tungstenite::connect(request).map_err(map_connect_error)?;
    set_read_timeout(&mut socket, Some(READ_TIMEOUT)).map_err(|error| {
        ConnectError::Transport(format!(
            "could not set the voice stream read timeout: {error}"
        ))
    })?;
    socket
        .send(Message::Text(KEEPALIVE_MSG.into()))
        .map_err(map_connect_error)?;
    Ok(VoiceStream {
        socket,
        accumulator: TranscriptAccumulator::default(),
        events: Vec::new(),
        closed: false,
        finalized: false,
        saw_transcript_since_close: false,
        saw_endpoint_since_close: false,
        next_keepalive: Instant::now() + KEEPALIVE_INTERVAL,
        keepalive_interval: KEEPALIVE_INTERVAL,
    })
}

fn map_connect_error(error: tungstenite::Error) -> ConnectError {
    match error {
        tungstenite::Error::Http(response) => ConnectError::UpgradeRejected {
            status: response.status().as_u16(),
        },
        other => ConnectError::Transport(other.to_string()),
    }
}

fn set_read_timeout(socket: &mut WsSocket, timeout: Option<Duration>) -> io::Result<()> {
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => stream.set_read_timeout(timeout),
        // rustls' `StreamOwned` exposes its transport; this is the TLS path a
        // production `wss://` connection takes.
        MaybeTlsStream::Rustls(stream) => stream.sock.set_read_timeout(timeout),
        // `MaybeTlsStream` is `#[non_exhaustive]`; native-tls is not enabled by
        // this crate's feature set, so no other variant can be constructed.
        _ => Ok(()),
    }
}

fn user_agent() -> String {
    let user_type = std::env::var("USER_TYPE").ok();
    let entrypoint = std::env::var("CLAUDE_CODE_ENTRYPOINT").ok();
    let mut suffix = String::new();
    if let Some(version) = std::env::var("CLAUDE_AGENT_SDK_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
    {
        suffix.push_str(&format!(", agent-sdk/{version}"));
    }
    if let Some(app) = std::env::var("CLAUDE_AGENT_SDK_CLIENT_APP")
        .ok()
        .filter(|value| !value.is_empty())
    {
        suffix.push_str(&format!(", client-app/{app}"));
    }
    format!(
        "claude-cli/{} ({}, {}{suffix})",
        crate::bootstrap::legacy_version(),
        user_type.as_deref().unwrap_or("undefined"),
        entrypoint.as_deref().unwrap_or("cli"),
    )
}
